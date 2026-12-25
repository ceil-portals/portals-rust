// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! Portals lets one compute environment reach another: a browser page, a
//! server, a phone app, a microcontroller. One side exposes actions under a
//! name, and the other enters that name and calls them.
//!
//! The host exposes actions with [`Portal::expose`]; a visitor enters the
//! name with [`Portal::open`] and calls the actions with [`Portal::call`].
//! Each call returns a value or an [`Error`]. A visitor can also provide its
//! own actions for the host to call back ([`Opening::action`]). This crate
//! speaks version 1 of the portals frames: [`Core::arrive`] describes what
//! happens if a frame of another version arrives.
//!
//! A [`Portal`] is a core on an ether. The ether carries the frames over a
//! medium: [`StreamEther`] over a byte stream such as a pipe, a serial port
//! or a socket, [`ProgramEther`] over a child process that this side starts,
//! [`LocalEther`] in memory, or a custom ether ([`Ether`]). One thread runs a
//! portal's loop ([`Portal::run`], [`Portal::step`]), and the actions run
//! inside it.
//!
//! A packager packs each frame into the form that its link carries, and
//! unpacks what arrives ([`Packager`]): [`Cbor`], the paradigm's bytes,
//! which is a portal's default, and which [`Portal::packager`] replaces;
//! [`Json`], the paradigm's text; or a custom one.
//!
//! No visitor is accepted unless the application allows it: see [`Allow`].
//!
//! [`Core`] is the portals core on its own, for an application that carries
//! its frames itself. It is a safe wrapper around the portals core in C,
//! which the `portals-sys` crate compiles in, and a portal is built on one.
//! It does no input or output and has no thread: the application passes it
//! every frame that arrived ([`Core::arrive`]), lets it send
//! ([`Core::flush`]), collects the frames it built ([`Core::sent`]), and
//! tells it that time has passed ([`Core::tick`]). Its frames are bytes, as
//! [`Cbor`] packs them, and [`unpack_frame`] and [`pack_frame`] apply the
//! packager of a link to each frame. Every method takes the core as `&mut`,
//! so whoever holds it is its only caller, and no callback from the core
//! calls into it again: an action is handled by a closure that does not
//! receive the core.
//!
//! A payload is a CBOR value: [`pack`] and [`unpack`] convert a JSON value to
//! its bytes and back. Lists and maps can be nested 64 levels deep in it.
//! [`Portal::max_depth`] sets another limit for a portal, and [`unpack_within`]
//! accepts one, both up to [`MAX_DEPTH`]. [`write_frame`] and [`read_frame`]
//! carry frames over a pipe.

use std::collections::{BTreeMap, HashMap};
use std::ffi::{CStr, CString, c_char, c_void};
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{NonNull, null};

use portals_sys as sys;
use serde_json::{Value, json};

mod ether;
mod frame;
mod packager;
mod portal;
mod value;

pub use ether::{Arrived, Ether, LocalEther, ProgramEther, StreamEther};
pub use frame::{read_frame, write_frame};
pub use packager::{Cbor, Json, Packager, pack_frame, unpack_frame};
pub use portal::{Exposing, Opening, Portal, Visitor};
pub use value::{MAX_DEPTH, pack, unpack, unpack_within};

/// The outcome of a call, or the reason a connection ended.
///
/// These are the six codes of the frames, each with its number on the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Code {
    /// The call succeeded and returned its result.
    Ok = 0,
    /// The host does not allow this caller to make this call, or rejected the
    /// visitor.
    Denied = 1,
    /// The called side has no such action.
    Unknown = 2,
    /// The action failed, something could not be read, there was not enough
    /// space, or the other side uses another version of the frames.
    Failed = 3,
    /// The other side left, unexposed the name, ran out of entry numbers, or
    /// does not recognise the connection.
    Gone = 4,
    /// The caller stopped waiting.
    Timeout = 5,
}

impl Code {
    /// Returns the code for a number from the frames. A number that is not
    /// one of the six is read as failed.
    fn of(number: u32) -> Code {
        match number {
            0 => Code::Ok,
            1 => Code::Denied,
            2 => Code::Unknown,
            4 => Code::Gone,
            5 => Code::Timeout,
            _ => Code::Failed,
        }
    }
}

impl fmt::Display for Code {
    /// Writes the code's name: `ok`, `denied`, `unknown`, `failed`, `gone` or
    /// `timeout`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Code::Ok => "ok",
            Code::Denied => "denied",
            Code::Unknown => "unknown",
            Code::Failed => "failed",
            Code::Gone => "gone",
            Code::Timeout => "timeout",
        })
    }
}

/// The error a call ended with instead of a value, or the reason a connection
/// ended.
///
/// It holds a code and a human-readable message, which is empty if there is
/// none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub code: Code,
    pub message: String,
}

impl From<Code> for Error {
    /// Returns an error with this code and no message.
    fn from(code: Code) -> Error {
        Error {
            code,
            message: String::new(),
        }
    }
}

impl fmt::Display for Error {
    /// Writes the code's name, followed by the message if there is one:
    /// `gone: left`, or `gone`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.message.is_empty() {
            write!(f, "{}", self.code)
        } else {
            write!(f, "{}: {}", self.code, self.message)
        }
    }
}

impl std::error::Error for Error {}

/// The closure of [`Allow::If`]: returns whether `who` may call `action`.
type Asked = Box<dyn FnMut(u32, &str) -> bool + Send>;

/// Who may call the actions of a name.
///
/// The default is [`Allow::Nobody`].
#[derive(Default)]
pub enum Allow {
    /// Nobody is allowed: a visitor that enters receives the ended frame with
    /// [`Code::Denied`].
    #[default]
    Nobody,
    /// Everyone is allowed. This must be chosen explicitly.
    Everyone,
    /// Whoever the closure allows.
    ///
    /// The closure is called with the sender's identity, as reported by the
    /// ether, and the action, each time a call to the name arrives, starting
    /// with `@enter`, and a call it rejects gets [`Code::Denied`]. The other
    /// side resends a call until this side acknowledges it, so the closure may
    /// be called more than once for a call that runs only once: it must make
    /// the decision and do nothing else. If the closure panics, the call is
    /// denied.
    If(Asked),
}

/// What a name exposes, apart from the closure that handles its actions.
#[derive(Default)]
pub struct Exposed<'a> {
    /// A human-readable description. `@describe` reports it, or an empty
    /// string if there is none.
    pub description: Option<&'a str>,
    /// Its type, such as `space`. If it is set, `@describe` reports the type
    /// and lists no actions.
    pub kind: Option<&'a str>,
    /// The names of its actions, none of which can be empty or start with `@`.
    /// `@describe` lists them if there is no type, and the core replies
    /// [`Code::Unknown`] to a call to any other name.
    pub actions: &'a [&'a str],
    /// Who may call them.
    pub allow: Allow,
}

/// A call to a name this side exposes, or from a host into a visit of this
/// side, as passed to the closure that handles it.
#[derive(Clone, Copy, Debug)]
pub struct Call<'a> {
    /// The name it is exposed under, or the name the visit entered.
    pub name: &'a str,
    /// The action called: one of the name's actions, or the action that the
    /// host called.
    pub action: &'a str,
    /// The sender's identity, as reported by the ether, or 0 if the ether
    /// identifies nobody. In a call from the host into a visit, it is the
    /// host's.
    pub who: u32,
    /// The connection the call came on: the visitor's, as [`Event::Open`]
    /// reported it, or the visit's, as [`Core::open_with`] returned it.
    pub connection: u32,
    /// The packed payload, or empty if there is none.
    pub payload: &'a [u8],
}

/// An event that the core reports to its caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A visitor entered a name this side exposes, or the host of a name this
    /// side entered accepted it. `who` is the identity of that visitor or of
    /// that host, as reported by the ether, or 0 if the ether identifies nobody.
    Open {
        connection: u32,
        name: String,
        who: u32,
    },
    /// A connection ended and the application did not end it, or this side's
    /// attempt to enter was rejected. `who` is as in [`Event::Open`], and also 0
    /// for a visit that ended before its host replied to `@enter`.
    Close {
        connection: u32,
        name: String,
        who: u32,
        error: Error,
    },
    /// A call made by this side ended, with a packed value (`None` for no
    /// value) or with an error. `index` is the index that [`Core::call`]
    /// returned. Each call is reported once at most: a reply to anything else
    /// is ignored.
    Reply {
        connection: u32,
        index: u32,
        answer: Result<Option<Vec<u8>>, Error>,
    },
}

/// The limits the crate's core was built with.
///
/// They are fixed at build time: an application cannot change them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The number of names one core can expose at the same time.
    pub names: usize,
    /// The number of connections at the same time, hosted and entered
    /// combined.
    pub connections: usize,
    /// The largest frame a core sends, in bytes.
    pub frame: usize,
    /// The bytes that a connection's unacknowledged calls and replies may
    /// take.
    pub queue: usize,
}

/// Returns the limits the crate's core was built with.
pub fn limits() -> Limits {
    let built = sys::portals_sys_limits();
    Limits {
        names: built.names as usize,
        connections: built.connections as usize,
        frame: built.frame as usize,
        queue: built.queue as usize,
    }
}

/// The closure that handles the actions of one name, or the calls into one
/// visit.
type Act = Box<dyn FnMut(Call<'_>) -> Result<Vec<u8>, Error> + Send>;

/// How many replies are kept for one visit while its queue has no space for
/// them.
const KEPT: usize = 256;

/// What the library keeps for a connection until it ends: for a visit of this
/// side from the start, and for a visitor's connection once it opens.
struct Connection {
    /// The name that the visitor entered.
    name: String,
    /// The closure that handles the host's calls into a visit, or `None` for a
    /// visitor's connection.
    act: Option<Act>,
    /// The indexes of the calls of this side that have no reply yet, smallest
    /// first.
    calls: Vec<u32>,
}

/// A call from the host into a visit, copied out of its frame.
struct Received {
    connection: u32,
    index: u32,
    who: u32,
    action: String,
    payload: Vec<u8>,
}

/// What the core passes back while it is busy, kept until its caller
/// collects it.
#[derive(Default)]
struct Hooks {
    /// Every frame sent that the caller has not collected, each with its link.
    sent: Vec<(u32, Vec<u8>)>,
    /// Every event reported that the caller has not collected.
    events: Vec<Event>,
    /// For each exposed name, who may call its actions and the closure that
    /// handles them, keyed by the name.
    exposed: HashMap<String, (Allow, Act)>,
    /// The visits of this side, and the open connections of visitors, keyed by
    /// their number.
    connections: BTreeMap<u32, Connection>,
    /// The calls into visits in the frame that the core is reading. Their
    /// actions run once it has read the frame.
    received: Vec<Received>,
    /// Every reply to a call into a visit that the core has not accepted yet:
    /// the connection, the call's index, and the code and the reply bytes as
    /// `answer` returns them. [`KEPT`] for each visit at most.
    kept: Vec<(u32, u32, Code, Vec<u8>)>,
}

/// Calls `act` with `call`, and returns the reply in the form the core
/// accepts: the code, and the packed value or the message as a packed
/// string.
///
/// Without an `act`, the call is unknown. An `act` that panics replies
/// failed, with the message `the action panicked`, and an error whose code is
/// ok becomes failed.
fn answer(act: Option<&mut Act>, call: Call<'_>) -> (Code, Vec<u8>) {
    let answer = match act {
        Some(act) => catch_unwind(AssertUnwindSafe(|| act(call))).unwrap_or_else(|_| {
            Err(Error {
                code: Code::Failed,
                message: "the action panicked".into(),
            })
        }),
        None => Err(Code::Unknown.into()),
    };
    match answer {
        Ok(value) => (Code::Ok, value),
        Err(Error { code, message }) => (
            if code == Code::Ok { Code::Failed } else { code },
            if message.is_empty() {
                Vec::new()
            } else {
                pack(&Value::String(message))
            },
        ),
    }
}

/// Returns why `name` is not allowed as the name of an action, or `None` if
/// it is allowed. The name in a call is never empty, and the names that start with `@`
/// are reserved.
fn forbidden(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        Some("the name of an action is empty")
    } else if name.starts_with('@') {
        Some("the name of an action starts with @, which is reserved")
    } else {
        None
    }
}

/// Returns the packed reply of a visit to `@describe`: what the visitor
/// provides, written as the core writes a host's reply, with no id. The
/// description is an empty string if there is none, `type` is omitted if there
/// is none, and `actions` holds an empty map for each action, or none if there
/// is a type.
fn described<'a>(
    description: Option<&str>,
    kind: Option<&str>,
    actions: impl IntoIterator<Item = &'a str>,
) -> Vec<u8> {
    let listed = actions.into_iter().map(|action| (action, json!({})));
    let mut described = json!({ "description": description.unwrap_or_default(), "actions": {} });
    match kind {
        Some(kind) => described["type"] = json!(kind),
        None => described["actions"] = listed.collect(),
    }
    pack(&described)
}

/// Returns the bytes that C passes as a pointer and a length, or no bytes if
/// the pointer is null.
///
/// # Safety
/// A pointer that is not null must point to `length` bytes that stay
/// unchanged for `'a`.
unsafe fn bytes<'a>(at: *const u8, length: usize) -> &'a [u8] {
    if at.is_null() {
        &[]
    } else {
        // SAFETY: guaranteed by the caller.
        unsafe { std::slice::from_raw_parts(at, length) }
    }
}

/// Converts a frame between JSON text and the bytes that the core reads.
///
/// `convert` is one of the shim's two conversion functions. The result is
/// written into a buffer of `capacity` bytes, which holds any result. Returns
/// `None` if the input cannot be converted to the other form.
fn converted(
    convert: unsafe extern "C" fn(*const u8, usize, *mut u8, usize, *mut usize) -> bool,
    input: &[u8],
    capacity: usize,
) -> Option<Vec<u8>> {
    let (mut output, mut length) = (vec![0; capacity], 0);
    // SAFETY: the conversion reads `input` and writes at most `capacity`
    // bytes into `output` before it returns, and it uses no core.
    let ok = unsafe {
        convert(
            input.as_ptr(),
            input.len(),
            output.as_mut_ptr(),
            capacity,
            &mut length,
        )
    };
    output.truncate(length);
    (ok && length <= capacity).then_some(output)
}

/// Called when a frame leaves: copies it out of the core's own buffer and
/// keeps it.
///
/// # Safety
/// Only the core may call it, with the hooks the core was created with.
unsafe extern "C" fn send(context: *mut c_void, link: u32, frame: *const u8, length: usize) {
    // SAFETY: the core is busy, so its caller holds it `&mut` and nothing
    // else reaches its hooks; the frame is the core's buffer for this call.
    let (hooks, frame) = unsafe { (&mut *context.cast::<Hooks>(), bytes(frame, length)) };
    hooks.sent.push((link, frame.to_vec()));
}

/// Returns whether `who` may call `action` of `name`, as the name's [`Allow`]
/// decides.
///
/// # Safety
/// Only the core may call it, with the hooks the core was created with.
unsafe extern "C" fn allow(
    context: *mut c_void,
    name: *const u8,
    name_length: usize,
    who: u32,
    action: *const u8,
    action_length: usize,
) -> bool {
    // SAFETY: as in `send`; the name and the action stay valid for the
    // duration of this call.
    let (hooks, name, action) = unsafe {
        (
            &mut *context.cast::<Hooks>(),
            String::from_utf8_lossy(bytes(name, name_length)),
            String::from_utf8_lossy(bytes(action, action_length)),
        )
    };
    match hooks.exposed.get_mut(name.as_ref()) {
        Some((Allow::Everyone, _)) => true,
        Some((Allow::If(lets), _)) => {
            catch_unwind(AssertUnwindSafe(|| lets(who, &action))).unwrap_or(false)
        }
        _ => false,
    }
}

/// Handles a call by `who` to `action` of `name` on `connection`.
///
/// A reply that fits in `room` is written there. Its length is stored either
/// way, and the core replies failed to a call whose reply is longer than
/// `capacity`. A closure that panics replies failed, with the message
/// `the action panicked`, and the core keeps running.
///
/// # Safety
/// Only the core may call it, with the hooks the core was created with.
unsafe extern "C" fn act(
    context: *mut c_void,
    name: *const u8,
    name_length: usize,
    action: *const u8,
    action_length: usize,
    who: u32,
    connection: u32,
    payload: *const u8,
    payload_length: usize,
    room: *mut u8,
    capacity: usize,
    length: *mut usize,
) -> u32 {
    // SAFETY: as in `send`; the name, the action and the payload stay valid
    // for the duration of this call.
    let (hooks, name, action, payload) = unsafe {
        (
            &mut *context.cast::<Hooks>(),
            String::from_utf8_lossy(bytes(name, name_length)),
            String::from_utf8_lossy(bytes(action, action_length)),
            bytes(payload, payload_length),
        )
    };
    let call = Call {
        name: &name,
        action: &action,
        who,
        connection,
        payload,
    };
    let (code, written) = answer(hooks.exposed.get_mut(call.name).map(|(_, act)| act), call);
    // SAFETY: `room` holds `capacity` bytes, and `length` belongs to the core
    // for this call.
    unsafe {
        if written.len() <= capacity {
            std::ptr::copy_nonoverlapping(written.as_ptr(), room, written.len());
        }
        *length = written.len();
    }
    code as u32
}

/// Handles an event, or a call from the host into a visit: copies it out of the
/// frame and keeps it.
///
/// # Safety
/// Only the core may call it, with the hooks the core was created with.
unsafe extern "C" fn told(
    context: *mut c_void,
    kind: u32,
    connection: u32,
    index: u32,
    name: *const u8,
    name_length: usize,
    who: u32,
    action: *const u8,
    action_length: usize,
    code: u32,
    body: *const u8,
    body_length: usize,
) {
    // SAFETY: as in `send`; the name, the action and the body stay valid for
    // the duration of this call.
    let (hooks, name, action, said) = unsafe {
        (
            &mut *context.cast::<Hooks>(),
            String::from_utf8_lossy(bytes(name, name_length)).into_owned(),
            String::from_utf8_lossy(bytes(action, action_length)),
            bytes(body, body_length),
        )
    };
    let error = || Error {
        code: Code::of(code),
        message: String::from_utf8_lossy(said).into_owned(),
    };
    hooks.events.push(match kind {
        1 => {
            hooks.received.push(Received {
                connection,
                index,
                who,
                action: action.into_owned(),
                payload: said.to_vec(),
            });
            return;
        }
        2 => {
            // The core reports every reply. One that refers to no pending call
            // must be ignored (rule 17 of the paradigm).
            let Some(Connection { calls, .. }) = hooks.connections.get_mut(&connection) else {
                return;
            };
            let Ok(at) = calls.binary_search(&index) else {
                return;
            };
            calls.remove(at);
            Event::Reply {
                connection,
                index,
                answer: match code {
                    0 => Ok((!body.is_null()).then(|| said.to_vec())),
                    _ => Err(error()),
                },
            }
        }
        3 => {
            let visitor = || Connection {
                name: name.clone(),
                act: None,
                calls: Vec::new(),
            };
            let known = hooks.connections.entry(connection);
            known.or_insert_with(visitor);
            Event::Open {
                connection,
                name,
                who,
            }
        }
        _ => Event::Close {
            connection,
            name,
            who,
            error: error(),
        },
    });
}

/// One portals core.
///
/// It exposes actions under names, and enters names that other cores expose,
/// over links that its caller numbers.
pub struct Core {
    raw: NonNull<sys::Core>,
    hooks: NonNull<Hooks>,
}

// SAFETY: a core has no thread of its own and holds nothing that a thread
// owns, so whoever holds it may call it.
unsafe impl Send for Core {}

impl Core {
    /// Creates a core with nothing exposed and nothing entered.
    ///
    /// Returns `None` if there is not enough memory for one.
    pub fn new() -> Option<Core> {
        let hooks = NonNull::from(Box::leak(Box::<Hooks>::default()));
        // SAFETY: the hooks stay alive until `drop` has freed the core.
        let raw = unsafe { sys::portals_sys_new(hooks.as_ptr().cast(), send, allow, act, told) };
        match NonNull::new(raw) {
            Some(raw) => Some(Core { raw, hooks }),
            None => {
                // SAFETY: no core was made, so nothing else holds the hooks.
                drop(unsafe { Box::from_raw(hooks.as_ptr()) });
                None
            }
        }
    }

    fn hooks(&mut self) -> &mut Hooks {
        // SAFETY: the core is not busy while its caller holds it here.
        unsafe { self.hooks.as_mut() }
    }

    /// Exposes actions under a name, for visitors to enter.
    ///
    /// `exposed` describes what the name exposes. `act` handles each call to
    /// one of its actions, and returns the packed value or an [`Error`], whose
    /// message reaches the caller (an error whose code is ok becomes failed).
    /// `act` runs while the core is busy. The core replies to `@describe`
    /// itself.
    ///
    /// Returns false if the name is not an id, it is already exposed, no slot
    /// is free, a string contains a NUL, or the name of an action is empty or
    /// starts with `@`.
    pub fn expose(
        &mut self,
        name: &str,
        exposed: Exposed<'_>,
        act: impl FnMut(Call<'_>) -> Result<Vec<u8>, Error> + Send + 'static,
    ) -> bool {
        if exposed.actions.iter().any(|name| forbidden(name).is_some()) {
            return false;
        }
        let texts = (
            CString::new(name),
            exposed.description.map(CString::new).transpose(),
            exposed.kind.map(CString::new).transpose(),
            exposed
                .actions
                .iter()
                .map(|action| CString::new(*action))
                .collect::<Result<Vec<_>, _>>(),
        );
        // C reads a NUL as the end of a string, so a string that contains one
        // is rejected.
        let (Ok(id), Ok(description), Ok(kind), Ok(actions)) = texts else {
            return false;
        };
        let listed: Vec<*const c_char> = actions.iter().map(|action| action.as_ptr()).collect();
        // SAFETY: the shim copies every string before it returns.
        let taken = unsafe {
            sys::portals_sys_expose(
                self.raw.as_ptr(),
                id.as_ptr(),
                description.as_deref().map_or(null(), CStr::as_ptr),
                kind.as_deref().map_or(null(), CStr::as_ptr),
                listed.as_ptr(),
                listed.len(),
            )
        };
        if taken {
            let answering = (exposed.allow, Box::new(act) as Act);
            self.hooks().exposed.insert(name.to_string(), answering);
        }
        taken
    }

    /// Removes an exposed name.
    ///
    /// Its visitors receive the ended frame, and no event is reported for
    /// them.
    pub fn unexpose(&mut self, name: &str) {
        if let Ok(id) = CString::new(name) {
            // SAFETY: the name is read before the call returns.
            unsafe { sys::portals_sys_unexpose(self.raw.as_ptr(), id.as_ptr()) };
        }
        let hooks = self.hooks();
        hooks.exposed.remove(name);
        // The connections of its visitors have ended.
        let connections = &mut hooks.connections;
        connections.retain(|_, known| known.act.is_some() || known.name != name);
    }

    /// Processes a whole frame that arrived on `link` from `who`, the sender's
    /// identity as reported by the ether (0 if it identifies nobody).
    ///
    /// `who` must be the same for every frame of one sender. Each side of a
    /// connection remembers one sender, a host the one that entered and a
    /// visitor the one that accepted it, and drops every later frame of the
    /// connection that comes from another one.
    ///
    /// The frame is bytes, as [`Cbor`] packs it: [`unpack_frame`] unpacks
    /// data that a link carries in another form.
    ///
    /// Of a frame of another version, the core reads only the two ids. If it
    /// knows a connection between them, that connection ends with
    /// [`Code::Failed`], and the other side receives the ended frame. If it
    /// does not, no connection begins, and the core responds with the ended
    /// frame and [`Code::Failed`] only if the frame is addressed to a name that
    /// this side exposes.
    ///
    /// `only_responds` is true if this side can send on `link` only in the
    /// response to a frame that arrives, as a server over HTTP, and false for
    /// any other link: see [`Ether::only_responds`].
    ///
    /// Returns the resulting events: every visitor whose connection opened or
    /// ended, every visit of this side that was accepted or ended, and every
    /// reply to a call made by this side. The calls from a host into a visit
    /// are handled before it returns.
    pub fn arrive(&mut self, link: u32, who: u32, frame: &[u8], only_responds: bool) -> Vec<Event> {
        let (raw, at, length) = (self.raw.as_ptr(), frame.as_ptr(), frame.len());
        // SAFETY: the frame stays valid until the call returns.
        unsafe { sys::portals_sys_arrive(raw, link, who, at, length, only_responds) };
        self.say_kept();
        let mut received = std::mem::take(&mut self.hooks().received);
        received.drain(..).for_each(|call| self.run(call));
        // The list keeps its memory for the next frame.
        self.hooks().received = received;
        self.reported()
    }

    /// Handles a link that has ended.
    ///
    /// Every connection on it ends with [`Code::Gone`] and the message `why`,
    /// or with no message if `why` is empty. Each one that this side should
    /// hear about is returned as an [`Event::Close`], and nothing is sent for
    /// it. C reads a NUL as the end of a string, so a message that contains
    /// one is omitted.
    pub fn link_ended(&mut self, link: u32, why: &str) -> Vec<Event> {
        let why = CString::new(why).unwrap_or_default();
        // SAFETY: the core reads the message before it returns.
        unsafe { sys::portals_sys_link_ended(self.raw.as_ptr(), link, why.as_ptr()) };
        self.reported()
    }

    /// Handles a medium that has closed: every connection ends as in
    /// [`Core::link_ended`], whatever its link is.
    fn medium_closed(&mut self, why: &str) -> Vec<Event> {
        let why = CString::new(why).unwrap_or_default();
        // SAFETY: the core reads the message before it returns.
        unsafe { sys::portals_sys_medium_closed(self.raw.as_ptr(), why.as_ptr()) };
        self.reported()
    }

    /// Returns the events that were reported, and forgets the connections that
    /// have ended.
    fn reported(&mut self) -> Vec<Event> {
        let hooks = self.hooks();
        let events = std::mem::take(&mut hooks.events);
        for event in &events {
            if let Event::Close { connection, .. } = event {
                hooks.connections.remove(connection);
            }
        }
        events
    }

    /// Builds one frame for each connection that has something to send, for
    /// [`Core::sent`] to return.
    pub fn flush(&mut self) {
        self.say_kept();
        // SAFETY: this `Core` owns the core.
        unsafe { sys::portals_sys_flush(self.raw.as_ptr()) };
    }

    /// Advances the core's only clock.
    ///
    /// Call it about once a second, and always with a period well above the
    /// round-trip time. Entries that the other side has not acknowledged are
    /// resent at the next flush, and a visitor not heard from for eight ticks is
    /// quiet: it gives up its slot to a new visitor when no slot is free.
    pub fn tick(&mut self) {
        // SAFETY: this `Core` owns the core.
        unsafe { sys::portals_sys_tick(self.raw.as_ptr()) };
        self.say_kept();
    }

    /// Resends, at the next flush, the entries that the other side of each
    /// connection on `link` has not acknowledged.
    ///
    /// Call it when frames on the link may have been lost, for example because
    /// a new session has begun on an encrypted link. Otherwise, they are resent
    /// after the next [`Core::tick`]. Nothing is sent for a connection whose
    /// entries are all acknowledged.
    pub fn resend(&mut self, link: u32) {
        // SAFETY: this `Core` owns the core.
        unsafe { sys::portals_sys_resend(self.raw.as_ptr(), link) };
    }

    /// Enters what another core exposes under `name`, over `link`, and
    /// returns the connection.
    ///
    /// [`Event::Open`] or [`Event::Close`] follows. Calls made before the
    /// connection opens wait behind the `@enter` call. This side provides no
    /// actions: it replies to `@describe` from the host with
    /// `{ "description": "", "actions": {} }`, and to any other call from the
    /// host with [`Code::Unknown`].
    ///
    /// Returns `None` if the name is not an id, or no slot is free.
    pub fn open(&mut self, name: &str, link: u32) -> Option<u32> {
        let provided = described(None, None, []);
        self.open_with(name, link, move |call| match call.action {
            "@describe" => Ok(provided.clone()),
            _ => Err(Code::Unknown.into()),
        })
    }

    /// Enters like [`Core::open`], and provides actions for the host to call
    /// back.
    ///
    /// `act` handles each call that the host makes into this visit, like the
    /// `act` of [`Core::expose`]. It receives the name entered, the action, the
    /// host's identity as `who`, the connection and the payload, and runs
    /// inside [`Core::arrive`]. It receives `@describe` like any other call, and
    /// must reply with what this side provides, as a host's reply describes
    /// what it exposes but with no `id`, such as
    /// `{ "description": "a lamp", "actions": { "toggle": {} } }`. The core
    /// replies to every other name that starts with `@` itself.
    ///
    /// The visitor accepts a call from the host as soon as it arrives, even
    /// while its own calls are waiting to be acknowledged, and then the reply
    /// may not fit in the queue. The reply is kept, and offered to the core
    /// again after every frame that arrives and at every flush and tick, until
    /// the core accepts it or the connection ends: it is never dropped, and the
    /// host gets it once. At most 256 replies of a visit are kept. If one more
    /// has to be kept, the visit ends with [`Code::Gone`] on both sides, and
    /// [`Event::Close`] reports it.
    pub fn open_with(
        &mut self,
        name: &str,
        link: u32,
        act: impl FnMut(Call<'_>) -> Result<Vec<u8>, Error> + Send + 'static,
    ) -> Option<u32> {
        let id = CString::new(name).ok()?;
        // SAFETY: the shim copies the name before it returns.
        let connection = unsafe { sys::portals_sys_open(self.raw.as_ptr(), id.as_ptr(), link) };
        if connection == 0 {
            return None;
        }
        let visit = Connection {
            name: name.to_string(),
            act: Some(Box::new(act)),
            calls: Vec::new(),
        };
        self.hooks().connections.insert(connection, visit);
        Some(connection)
    }

    /// Runs the action for a call into a visit, and replies. A reply that finds
    /// no space in the queue is kept, behind the ones kept before it.
    fn run(&mut self, received: Received) {
        let Received {
            connection,
            index,
            who,
            action,
            payload,
        } = received;
        let hooks = self.hooks();
        // A visit that ended for its kept replies runs no more actions.
        let Some(Connection { name, act, .. }) = hooks.connections.get_mut(&connection) else {
            return;
        };
        let call = Call {
            name,
            action: &action,
            who,
            connection,
            payload: &payload,
        };
        let (code, written) = answer(act.as_mut(), call);
        let kept = hooks.kept.iter().filter(|kept| kept.0 == connection);
        match kept.count() {
            0 if self.say(connection, index, code, &written) => {}
            KEPT => self.end_visit(connection, who),
            _ => self.hooks().kept.push((connection, index, code, written)),
        }
    }

    /// Replies to a call into a visit. Returns true if the core accepted the
    /// reply, or the visit has ended.
    fn say(&mut self, connection: u32, index: u32, code: Code, written: &[u8]) -> bool {
        let (raw, code) = (self.raw.as_ptr(), code as u32);
        let (at, length) = (written.as_ptr(), written.len());
        // SAFETY: the reply stays valid until the call returns.
        unsafe { sys::portals_sys_reply(raw, connection, index, code, at, length) }
    }

    /// Sends the kept replies that the core accepts now, and drops those whose
    /// connection has ended. The replies of a visit are sent in the order of
    /// their actions, so none is offered after one that finds no space.
    fn say_kept(&mut self) {
        let mut full = Vec::new();
        let mut kept = std::mem::take(&mut self.hooks().kept);
        kept.retain(|(connection, index, code, written)| {
            if full.contains(connection) {
                return true;
            }
            let sent = self.say(*connection, *index, *code, written);
            if !sent {
                full.push(*connection);
            }
            !sent
        });
        // A reply reports no event, so nothing was kept in the meantime.
        self.hooks().kept = kept;
    }

    /// Ends a visit for which no more replies can be kept, with [`Code::Gone`]
    /// and a message that states the reason. `who` is the host's identity.
    fn end_visit(&mut self, connection: u32, who: u32) {
        let hooks = self.hooks();
        let name = hooks.connections[&connection].name.clone();
        let message = format!("more than {KEPT} replies wait for space in the queue");
        self.close(connection);
        let hooks = self.hooks();
        // The core has just sent the ended frame, [3, from, to, gone, "left"].
        if let Some((_, frame)) = hooks.sent.last_mut()
            && let Some(Value::Array(mut ended)) = unpack(frame)
        {
            ended.truncate(4);
            ended.push(json!(message));
            *frame = pack(&Value::Array(ended));
        }
        let code = Code::Gone;
        hooks.events.push(Event::Close {
            connection,
            name,
            who,
            error: Error { code, message },
        });
        self.say_kept();
    }

    /// Calls `action` on a connection, with a packed payload, and returns the
    /// call's index, which its [`Event::Reply`] carries.
    ///
    /// Returns `None` if the call could not be queued, the connection has
    /// ended, `action` is empty, or this side is the host and `action` starts
    /// with `@` and is not `@describe`, the one reserved name that a host calls
    /// on its visitor.
    pub fn call(&mut self, connection: u32, action: &str, payload: Option<&[u8]>) -> Option<u32> {
        // The other side ends the connection when it receives a call with no
        // name.
        if action.is_empty() {
            return None;
        }
        let action = CString::new(action).ok()?;
        let (at, length) = payload.map_or((null(), 0), |packed| (packed.as_ptr(), packed.len()));
        // SAFETY: the core copies the action's name and the payload before it
        // returns.
        let index = unsafe {
            sys::portals_sys_call(self.raw.as_ptr(), connection, action.as_ptr(), at, length)
        };
        if index == 0 {
            return None;
        }
        if let Some(known) = self.hooks().connections.get_mut(&connection) {
            known.calls.push(index);
        }
        Some(index)
    }

    /// Ends a connection from this side.
    ///
    /// The other side receives the ended frame, and no event is reported for
    /// it.
    pub fn close(&mut self, connection: u32) {
        // SAFETY: this `Core` owns the core.
        unsafe { sys::portals_sys_close(self.raw.as_ptr(), connection) };
        self.hooks().connections.remove(&connection);
    }

    /// Returns every frame the core sent since the last call, each with its
    /// link, in the order they were sent.
    ///
    /// Each frame is bytes, as [`Cbor`] packs it: [`pack_frame`] packs it for
    /// a link that carries another form.
    pub fn sent(&mut self) -> Vec<(u32, Vec<u8>)> {
        std::mem::take(&mut self.hooks().sent)
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        // SAFETY: both were made in `new` and are freed only here, the core
        // first, since it holds the hooks' address.
        unsafe {
            sys::portals_sys_free(self.raw.as_ptr());
            drop(Box::from_raw(self.hooks.as_ptr()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_is_read_from_its_number_and_an_error_says_its_code_and_message() {
        assert_eq!(Code::of(5), Code::Timeout);
        assert_eq!(Code::of(9), Code::Failed);
        let left = Error {
            code: Code::Gone,
            message: "left".into(),
        };
        assert_eq!(left.to_string(), "gone: left");
        assert_eq!(Error::from(Code::Timeout).to_string(), "timeout");
    }

    /// Carries four frames each way between a host and a visitor.
    fn carry(host: &mut Core, visitor: &mut Core) {
        for _ in 0..4 {
            visitor.flush();
            for (_, frame) in visitor.sent() {
                host.arrive(1, 501, &frame, false);
            }
            host.flush();
            for (_, frame) in host.sent() {
                visitor.arrive(1, 0, &frame, false);
            }
        }
    }

    #[test]
    fn nothing_is_kept_of_a_connection_once_it_has_ended_whichever_way() {
        type End = fn(&mut Core, &mut Core, u32, u32);
        let ends: [(&str, End); 5] = [
            ("the visitor leaves", |_, visitor, _, visit| {
                visitor.close(visit)
            }),
            ("the host closes it", |host, _, connection, _| {
                host.close(connection)
            }),
            ("the name is unexposed", |host, _, _, _| host.unexpose("a")),
            ("the link ends", |host, visitor, _, _| {
                host.link_ended(1, "");
                visitor.link_ended(1, "");
            }),
            ("a reply too many", |host, visitor, connection, _| {
                for _ in 0..2 * KEPT {
                    host.call(connection, "large", None);
                }
                host.flush();
                for (_, frame) in host.sent() {
                    visitor.arrive(1, 0, &frame, false);
                }
            }),
        ];
        for (way, end) in ends {
            let (mut host, mut visitor) = (Core::new().unwrap(), Core::new().unwrap());
            let exposed = Exposed {
                allow: Allow::Everyone,
                ..Exposed::default()
            };
            assert!(host.expose("a", exposed, |_| Ok(Vec::new())));
            let large = |_: Call| Ok(vec![0; 20_000]);
            let visit = visitor.open_with("a", 1, large).unwrap();
            carry(&mut host, &mut visitor);
            let connection = *host.hooks().connections.keys().next().unwrap();
            // Each side has a call with no reply, and the visitor keeps replies.
            visitor.call(visit, "read", None).unwrap();
            for _ in 0..10 {
                host.call(connection, "large", None).unwrap();
            }
            host.flush();
            for (_, frame) in host.sent() {
                visitor.arrive(1, 0, &frame, false);
            }
            assert!(!visitor.hooks().kept.is_empty(), "{way}");
            end(&mut host, &mut visitor, connection, visit);
            carry(&mut host, &mut visitor);
            for core in [&mut host, &mut visitor] {
                let hooks = core.hooks();
                assert!(hooks.connections.is_empty(), "{way}");
                assert!(hooks.kept.is_empty() && hooks.received.is_empty(), "{way}");
            }
        }
    }
}
