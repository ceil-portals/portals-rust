// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! **Portals: one program calls the actions of another by name.**
//!
//! A program exposes actions under a name ([`Portal::expose`]); a visitor
//! enters that name ([`Portal::enter`]) and calls them ([`Portal::call`]),
//! and each call ends with a value or an [`Error`]. A visitor may bring
//! actions of its own for the host to call back ([`Entering::action`]). It
//! speaks version 1 of the portals frames.
//!
//! **A [`Portal`] is a core on an ether.** The ether carries the frames over
//! a medium: [`StreamEther`] over a stream of bytes such as a pipe, a serial
//! port or a socket, [`ProgramEther`] over a program this side starts,
//! [`LocalEther`] in memory, or an ether of the program's own ([`Ether`]).
//! One thread turns a portal's loop ([`Portal::run`], [`Portal::step`]), and
//! the actions run inside it.
//!
//! **Nobody gets in unless the program says so**: see [`Allow`].
//!
//! **[`Core`] is the portals core alone**, for a program that carries its
//! frames itself: the portals core in C, which the crate `portals-sys` builds
//! in, made safe. A portal stands on one. It does no input or output and has
//! no thread: the program hands it every frame that arrived
//! ([`Core::arrive`]), lets it send ([`Core::flush`]) and takes the frames it
//! made ([`Core::sent`]), and tells it that time passed ([`Core::tick`]).
//! Every call takes the core `&mut`, so whoever holds it is its one caller,
//! and nothing the core calls back calls into it again: an action is answered
//! by a closure that is handed no core.
//!
//! A payload is a CBOR value: [`pack`] and [`unpack`] turn a JSON value into
//! its bytes and back. [`write_frame`] and [`read_frame`] carry frames over a
//! pipe.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{NonNull, null};

use portals_sys as sys;
use serde_json::Value;

mod ether;
mod frame;
mod portal;
mod value;

pub use ether::{Arrived, Ether, LocalEther, ProgramEther, StreamEther};
pub use frame::{read_frame, write_frame};
pub use portal::{Entering, Exposing, Portal, Visitor};
pub use value::{pack, unpack};

/// How a call ends, and why a connection is over: the six codes of the
/// frames, each with its number there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Code {
    /// A value: the call did not fail.
    Ok = 0,
    /// The host does not allow this caller this call, or does not let the
    /// visitor in.
    Denied = 1,
    /// The side called has no such action.
    Unknown = 2,
    /// The action failed, something could not be read, or there was no room.
    Failed = 3,
    /// The other side left, took the name back, has no number left, or does
    /// not know the connection.
    Gone = 4,
    /// The caller stopped waiting.
    Timeout = 5,
}

impl Code {
    /// The code a number of the frames is. A number that is none of the six
    /// reads as failed.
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
    /// The code's word: `ok`, `denied`, `unknown`, `failed`, `gone` or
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

/// How a call ended without a value, or why a connection is over: its code,
/// and a message for people, empty where there is none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub code: Code,
    pub message: String,
}

impl From<Code> for Error {
    /// The code, with no message.
    fn from(code: Code) -> Error {
        Error {
            code,
            message: String::new(),
        }
    }
}

impl fmt::Display for Error {
    /// The code's word, and the message after it where there is one:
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

/// What [`Allow::If`] asks: may `who` make a call of `action`.
type Asked = Box<dyn FnMut(u32, &str) -> bool + Send>;

/// **Who may call the actions of a name.** Nobody, unless the program says
/// so.
#[derive(Default)]
pub enum Allow {
    /// Nobody: a visitor that enters gets the ended frame with
    /// [`Code::Denied`].
    #[default]
    Nobody,
    /// Everyone, named on purpose.
    Everyone,
    /// Whom the closure lets in. It is asked with who the medium vouches for
    /// and the action, each time a call into the name arrives, `@enter`
    /// first, and a call it refuses is answered [`Code::Denied`]. The other
    /// side says a call again until this side has taken it, so the closure
    /// may be asked more than once for a call that runs once: it decides, and
    /// does nothing else. One that panics lets nobody in.
    If(Asked),
}

/// **What a name exposes**, besides the closure that answers its actions.
#[derive(Default)]
pub struct Exposed<'a> {
    /// What it is, in words. `@describe` says it, or an empty text.
    pub description: Option<&'a str>,
    /// Its type, such as `env`: `@describe` then says the type and lists no
    /// actions.
    pub kind: Option<&'a str>,
    /// The names of its actions. `@describe` lists them when there is no
    /// type, and the core answers a call to any other name
    /// [`Code::Unknown`].
    pub actions: &'a [&'a str],
    /// Who may call them.
    pub allow: Allow,
}

/// **A call into a name this side exposes, or of a host into a visit of this
/// side**, as the closure that answers it is handed it.
#[derive(Clone, Copy, Debug)]
pub struct Call<'a> {
    /// The name it is exposed under, or the name the visit entered.
    pub name: &'a str,
    /// The action called: one of the name's actions, or the one the host
    /// names.
    pub action: &'a str,
    /// Who the medium vouches for, or 0; 0 in a call of the host into a
    /// visit.
    pub who: u32,
    /// Which connection called: the visitor's, as [`Event::Open`] named it,
    /// or the visit's, as [`Core::enter_with`] answered it.
    pub connection: u32,
    /// The payload, packed. Empty: none.
    pub payload: &'a [u8],
}

/// One thing the core tells its caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A visitor came into a name this side exposes, or a name this side
    /// entered let it in. `who` is who the medium vouches for, 0 on a visit.
    Open {
        connection: u32,
        name: String,
        who: u32,
    },
    /// A connection is over, and this side did not end it, or this side's
    /// entering was turned away.
    Close {
        connection: u32,
        name: String,
        who: u32,
        error: Error,
    },
    /// A call of this side ended: with a packed value (`None`: with
    /// nothing), or with an error. `index` is what [`Core::call`] answered.
    Reply {
        connection: u32,
        index: u32,
        answer: Result<Option<Vec<u8>>, Error>,
    },
}

/// The limits the crate's core was built with. They are fixed in the build: a
/// program cannot change them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Names one core exposes at once.
    pub names: usize,
    /// Connections at once, hosted and entered together.
    pub connections: usize,
    /// The largest frame a core sends, in bytes.
    pub frame: usize,
    /// The bytes of a connection's calls and replies not confirmed yet.
    pub queue: usize,
}

/// The limits the crate's core was built with.
pub fn limits() -> Limits {
    let built = sys::portals_sys_limits();
    Limits {
        names: built.names as usize,
        connections: built.connections as usize,
        frame: built.frame as usize,
        queue: built.queue as usize,
    }
}

/// What answers the actions of one name, or the calls into one visit.
type Act = Box<dyn FnMut(Call<'_>) -> Result<Vec<u8>, Error> + Send>;

/// What the core hands back while it is at work, kept until its caller takes
/// it.
#[derive(Default)]
struct Hooks {
    /// Every frame sent and not yet taken, each with its link.
    sent: Vec<(u32, Vec<u8>)>,
    /// Every event told and not yet taken.
    events: Vec<Event>,
    /// Who may call the actions of each name exposed, and what answers them,
    /// by the name.
    exposed: HashMap<String, (Allow, Act)>,
    /// What answers the calls into each visit of this side, by the
    /// connection.
    visits: HashMap<u32, Act>,
    /// Every answer to a call into a visit that the core has not taken yet:
    /// the connection, the call's index, and the code and the answer as
    /// `answer` gives them.
    kept: Vec<(u32, u32, Code, Vec<u8>)>,
}

/// What `act` answers `call` with, as the core takes an answer: the code, and
/// the packed value or the message as a packed text. With no `act` the call
/// is unknown. An `act` that panics answers failed, with the message
/// `the action panicked`, and an error whose code is ok is failed.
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

/// The bytes C names by a pointer and a length; none where the pointer is
/// null.
///
/// # Safety
/// A pointer that is not null names `length` bytes that stay as they are for
/// `'a`.
unsafe fn bytes<'a>(at: *const u8, length: usize) -> &'a [u8] {
    if at.is_null() {
        &[]
    } else {
        // SAFETY: the caller's.
        unsafe { std::slice::from_raw_parts(at, length) }
    }
}

/// A frame leaves: it is copied out of the core's own buffer and kept.
///
/// # Safety
/// Called by the core alone, with the hooks it was made with.
unsafe extern "C" fn send(context: *mut c_void, link: u32, frame: *const u8, length: usize) {
    // SAFETY: the core is at work, so its caller holds it `&mut` and nothing
    // else reaches its hooks; the frame is the core's buffer for this call.
    let (hooks, frame) = unsafe { (&mut *context.cast::<Hooks>(), bytes(frame, length)) };
    hooks.sent.push((link, frame.to_vec()));
}

/// May `who` call `action` of `name`: as the name's [`Allow`] says.
///
/// # Safety
/// Called by the core alone, with the hooks it was made with.
unsafe extern "C" fn allow(
    context: *mut c_void,
    name: *const u8,
    name_length: usize,
    who: u32,
    action: *const u8,
    action_length: usize,
) -> bool {
    // SAFETY: as in `send`; the name and the action stay where they are for
    // this call.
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

/// `who` calls `action` of `name` on `connection`. An answer that fits the
/// room is written there; its length is said either way, and one longer than
/// the room is what the core answers failed for. A closure that panics
/// answers failed, with the message `the action panicked`, and the core goes
/// on.
///
/// # Safety
/// Called by the core alone, with the hooks it was made with.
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
    // SAFETY: as in `send`; the name, the action and the payload stay where
    // they are for this call.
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
    // SAFETY: the room holds `capacity` bytes, and `length` is the core's own
    // for this call.
    unsafe {
        if written.len() <= capacity {
            std::ptr::copy_nonoverlapping(written.as_ptr(), room, written.len());
        }
        *length = written.len();
    }
    code as u32
}

/// One thing happened: it is copied out of the frame and kept. A call of the
/// host into a visit is answered by the visit's closure, and the answer is
/// kept until the core takes it.
///
/// # Safety
/// Called by the core alone, with the hooks it was made with.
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
    // SAFETY: as in `send`; the name, the action and the body stay where they
    // are for this call.
    let (hooks, name, action, said) = unsafe {
        (
            &mut *context.cast::<Hooks>(),
            String::from_utf8_lossy(bytes(name, name_length)).into_owned(),
            String::from_utf8_lossy(bytes(action, action_length)),
            bytes(body, body_length),
        )
    };
    if kind == 1 {
        let call = Call {
            name: &name,
            action: &action,
            who,
            connection,
            payload: said,
        };
        let (code, written) = answer(hooks.visits.get_mut(&connection), call);
        hooks.kept.push((connection, index, code, written));
        return;
    }
    let error = || Error {
        code: Code::of(code),
        message: String::from_utf8_lossy(said).into_owned(),
    };
    hooks.events.push(match kind {
        2 if code == 0 => Event::Reply {
            connection,
            index,
            answer: Ok((!body.is_null()).then(|| said.to_vec())),
        },
        2 => Event::Reply {
            connection,
            index,
            answer: Err(error()),
        },
        3 => Event::Open {
            connection,
            name,
            who,
        },
        _ => {
            hooks.visits.remove(&connection);
            Event::Close {
                connection,
                name,
                who,
                error: error(),
            }
        }
    });
}

/// **One portals core.** It exposes actions under names, and enters names
/// that other cores expose, over links its caller numbers.
pub struct Core {
    raw: NonNull<sys::Core>,
    hooks: NonNull<Hooks>,
}

// SAFETY: a core has no thread of its own and keeps nothing a thread owns:
// whoever holds it may call it.
unsafe impl Send for Core {}

impl Core {
    /// A core with nothing exposed and nothing entered, or `None` where
    /// there is no memory for one.
    pub fn new() -> Option<Core> {
        let hooks = NonNull::from(Box::leak(Box::<Hooks>::default()));
        // SAFETY: the hooks live until `drop` has freed the core.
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
        // SAFETY: the core is not at work while its caller holds it here.
        unsafe { self.hooks.as_mut() }
    }

    /// **Exposes actions under a name**, for visitors to enter: what the
    /// name exposes, and `act`, which answers each call to one of its
    /// actions with the packed value, or with an [`Error`], whose message
    /// reaches the caller (one whose code is ok answers failed). `act` runs
    /// while the core is at work. The core answers `@describe` itself.
    /// False: the name is not an id, it is exposed already, every place is
    /// taken, or a text holds a NUL.
    pub fn expose(
        &mut self,
        name: &str,
        exposed: Exposed<'_>,
        act: impl FnMut(Call<'_>) -> Result<Vec<u8>, Error> + Send + 'static,
    ) -> bool {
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
        // C reads a NUL as the end of a text, so a text that holds one is
        // refused.
        let (Ok(id), Ok(description), Ok(kind), Ok(actions)) = texts else {
            return false;
        };
        let listed: Vec<*const c_char> = actions.iter().map(|action| action.as_ptr()).collect();
        // SAFETY: the shim copies every text before it returns.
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

    /// Takes a name back. Its visitors get the ended frame, and no event
    /// tells of them.
    pub fn unexpose(&mut self, name: &str) {
        if let Ok(id) = CString::new(name) {
            // SAFETY: the name is read before the call returns.
            unsafe { sys::portals_sys_unexpose(self.raw.as_ptr(), id.as_ptr()) };
        }
        self.hooks().exposed.remove(name);
    }

    /// **A whole frame arrived** on `link`, from `who` the medium vouches
    /// for (0: nobody). Answers what it came to: every visitor that came in
    /// or went, every visit of this side let in or ended, and every reply to
    /// a call of this side.
    pub fn arrive(&mut self, link: u32, who: u32, frame: &[u8]) -> Vec<Event> {
        // SAFETY: the frame stays where it is until the call returns.
        unsafe {
            sys::portals_sys_arrive(self.raw.as_ptr(), link, who, frame.as_ptr(), frame.len())
        };
        self.say_kept();
        std::mem::take(&mut self.hooks().events)
    }

    /// A link is over: every connection on it ends with [`Code::Gone`] and
    /// the message `why`, or no message when it is empty; each one this side
    /// is to hear of is answered as an [`Event::Close`], and nothing is sent
    /// for it. C reads a NUL as the end of a text, so a message that holds
    /// one is left out.
    pub fn link_ended(&mut self, link: u32, why: &str) -> Vec<Event> {
        let why = CString::new(why).unwrap_or_default();
        // SAFETY: the core reads the message before it returns.
        unsafe { sys::portals_sys_link_ended(self.raw.as_ptr(), link, why.as_ptr()) };
        std::mem::take(&mut self.hooks().events)
    }

    /// Makes one frame for each connection that has something to say, for
    /// [`Core::sent`] to hand out.
    pub fn flush(&mut self) {
        self.say_kept();
        // SAFETY: the core is this one's own.
        unsafe { sys::portals_sys_flush(self.raw.as_ptr()) };
    }

    /// **The core's only clock**: what the other side has not confirmed is
    /// said again at the next flush, and a visitor not heard for eight of
    /// these is quiet, and gives its place to a new visitor when every place
    /// is taken. Call it about once a second.
    pub fn tick(&mut self) {
        // SAFETY: the core is this one's own.
        unsafe { sys::portals_sys_tick(self.raw.as_ptr()) };
        self.say_kept();
    }

    /// **Enters** what another core exposes under `name`, over `link`, and
    /// answers the connection: [`Event::Open`] or [`Event::Close`] follows.
    /// Calls made before it opens wait behind the entering. A call of the
    /// host into this visit is answered [`Code::Unknown`]. `None`: the name
    /// is not an id, or no place is free.
    pub fn enter(&mut self, name: &str, link: u32) -> Option<u32> {
        self.enter_with(name, link, |_| Err(Code::Unknown.into()))
    }

    /// **Enters as [`Core::enter`] does, and brings actions** for the host
    /// to call back: `act` answers each call the host makes into this visit,
    /// as the `act` of [`Core::expose`] does. It is handed the name entered,
    /// the action, `who` 0, the connection and the payload, and runs while
    /// the core is at work.
    ///
    /// The visitor takes a call of the host as it comes, also while calls of
    /// its own wait to be confirmed, and then the answer may find no room. It
    /// is kept, and said again after every frame that arrives and at every
    /// flush and tick, until the core takes it or the connection is over: it
    /// is never dropped, and never said twice.
    pub fn enter_with(
        &mut self,
        name: &str,
        link: u32,
        act: impl FnMut(Call<'_>) -> Result<Vec<u8>, Error> + Send + 'static,
    ) -> Option<u32> {
        let id = CString::new(name).ok()?;
        // SAFETY: the shim copies the name before it returns.
        let connection = unsafe { sys::portals_sys_enter(self.raw.as_ptr(), id.as_ptr(), link) };
        if connection == 0 {
            return None;
        }
        self.hooks().visits.insert(connection, Box::new(act));
        Some(connection)
    }

    /// Says every kept answer the core takes now, and lets go of those whose
    /// connection is over.
    fn say_kept(&mut self) {
        let raw = self.raw.as_ptr();
        let mut kept = std::mem::take(&mut self.hooks().kept);
        kept.retain(|(connection, index, code, answer)| {
            // SAFETY: the answer stays where it is until the call returns.
            !unsafe {
                sys::portals_sys_reply(
                    raw,
                    *connection,
                    *index,
                    *code as u32,
                    answer.as_ptr(),
                    answer.len(),
                )
            }
        });
        // A reply tells nothing, so nothing was kept meanwhile.
        self.hooks().kept = kept;
    }

    /// **Calls `action`** on a connection, with a packed payload, and
    /// answers the call's index, which its [`Event::Reply`] carries. `None`:
    /// it could not be queued, or the connection is over.
    pub fn call(&mut self, connection: u32, action: &str, payload: Option<&[u8]>) -> Option<u32> {
        let action = CString::new(action).ok()?;
        let (at, length) = payload.map_or((null(), 0), |packed| (packed.as_ptr(), packed.len()));
        // SAFETY: the core copies the action's name and the payload before it
        // returns.
        let index = unsafe {
            sys::portals_sys_call(self.raw.as_ptr(), connection, action.as_ptr(), at, length)
        };
        (index != 0).then_some(index)
    }

    /// Ends a connection from this side: the other side gets the ended
    /// frame, and no event tells of it.
    pub fn leave(&mut self, connection: u32) {
        // SAFETY: the core is this one's own.
        unsafe { sys::portals_sys_leave(self.raw.as_ptr(), connection) };
        self.hooks().visits.remove(&connection);
    }

    /// Every frame the core sent since this was last asked, each with its
    /// link, in the order it sent them.
    pub fn sent(&mut self) -> Vec<(u32, Vec<u8>)> {
        std::mem::take(&mut self.hooks().sent)
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        // SAFETY: both were made in `new` and are freed here alone, the core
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
}
