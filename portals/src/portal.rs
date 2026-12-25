// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! A portal, which is a core on an ether, and the builders the application
//! passes it to expose actions under a name and to enter a name.
//!
//! One thread runs a portal's loop: it polls the ether, passes what arrived
//! to the core, sends the frames the core builds, and ticks the core once per
//! resend interval. The actions and the `on_` closures run inside that loop
//! and receive plain data, so nothing they do reaches the portal.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::value::{DEPTH, nests_within};
use crate::{
    Allow, Arrived, Call, Cbor, Code, Core, Error, Ether, Event, Exposed, Limits, MAX_DEPTH,
    Packager, described, forbidden, limits, pack, pack_frame, unpack_frame, unpack_within,
};

/// The default resend interval, and the longest wait of one iteration of
/// [`Portal::run`].
const SECOND: Duration = Duration::from_secs(1);

/// The reason given to every connection that ends because the ether closed.
const OVER: &str = "the medium closed";

/// An upper bound on what a frame carries in addition to a call's payload and
/// the name of its action: its two ids, of at most 36 bytes each, and its
/// numbers. A call that the core rejects and that comes this close to the
/// frame size is reported as rejected for its size.
const AROUND: usize = 256;

/// The closure that handles an action exposed under a name.
type Action = Box<dyn FnMut(Option<Value>, &Visitor) -> Result<Option<Value>, Error> + Send>;
/// The closure that handles an action a visitor provides.
type Brought = Box<dyn FnMut(Option<Value>) -> Result<Option<Value>, Error> + Send>;
/// Called when a visitor's connection opens.
type OnOpen = Box<dyn FnMut(&Visitor) + Send>;
/// Called when a visitor's connection ends, with the reason.
type OnClose = Box<dyn FnMut(&Visitor, &Error) + Send>;
/// Called when a visit of this side ends, with the reason.
type OnVisitClose = Box<dyn FnMut(&Error) + Send>;

/// A visitor of a name this side exposes, as passed to an action and to the
/// `on_` closures of [`Exposing`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Visitor {
    /// The name it entered.
    pub name: String,
    /// The sender's identity, as reported by the ether, or 0 if the ether
    /// identifies nobody.
    pub who: u32,
    /// Its connection: [`Portal::call`] calls an action that the visitor
    /// provides on it, or `@describe`, and [`Portal::close`] ends it.
    pub connection: u32,
}

/// Actions under a name, for [`Portal::expose`].
///
/// It holds the closure that handles each action, who is allowed in, and the
/// callbacks that report its visitors to this side.
pub struct Exposing {
    name: String,
    description: Option<String>,
    kind: Option<String>,
    allow: Allow,
    actions: Vec<(String, Action)>,
    on_open: Option<OnOpen>,
    on_close: Option<OnClose>,
}

impl Exposing {
    /// Creates an `Exposing` for `name`, which must be an id, with no actions
    /// and nobody allowed in.
    pub fn new(name: impl Into<String>) -> Exposing {
        Exposing {
            name: name.into(),
            description: None,
            kind: None,
            allow: Allow::Nobody,
            actions: Vec::new(),
            on_open: None,
            on_close: None,
        }
    }

    /// Sets a human-readable description, which `@describe` reports.
    pub fn description(mut self, text: impl Into<String>) -> Exposing {
        self.description = Some(text.into());
        self
    }

    /// Sets its type, such as `space`. `@describe` then reports the type and
    /// lists no actions.
    pub fn kind(mut self, text: impl Into<String>) -> Exposing {
        self.kind = Some(text.into());
        self
    }

    /// Sets who may call its actions. Defaults to [`Allow::Nobody`].
    pub fn allow(mut self, allow: Allow) -> Exposing {
        self.allow = allow;
        self
    }

    /// Adds an action, `name`, handled by `act`. The name must not be empty or
    /// start with `@`: [`Portal::expose`] returns an error if it is or does.
    ///
    /// `act` is called with the payload (`None` if there is none) and the
    /// visitor that called, and its return value is the result of the call: a
    /// value, `None` for no value, or an error, whose message reaches the
    /// caller. An action that panics replies failed, with the message
    /// `the action panicked`. `@describe` lists the actions in the order they
    /// are added. An action added twice keeps the later closure, listed at the
    /// later position.
    pub fn action(
        mut self,
        name: impl Into<String>,
        act: impl FnMut(Option<Value>, &Visitor) -> Result<Option<Value>, Error> + Send + 'static,
    ) -> Exposing {
        let name = name.into();
        self.actions.retain(|(named, _)| *named != name);
        self.actions.push((name, Box::new(act)));
        self
    }

    /// Called when a visitor's connection opens.
    pub fn on_open(mut self, told: impl FnMut(&Visitor) + Send + 'static) -> Exposing {
        self.on_open = Some(Box::new(told));
        self
    }

    /// Called when a visitor's connection ends, with the reason, unless this
    /// side ended it with [`Portal::close`] or [`Portal::unexpose`].
    pub fn on_close(mut self, told: impl FnMut(&Visitor, &Error) + Send + 'static) -> Exposing {
        self.on_close = Some(Box::new(told));
        self
    }
}

/// Options for entering a name, for [`Portal::open`].
///
/// They set what this side provides: the actions for the host to call back,
/// and the description and the type that its reply to `@describe` reports.
/// They also set how long it waits to be accepted, the link it enters over,
/// and the callback for when the visit ends. A plain `&str` is the name with
/// default options.
pub struct Opening {
    name: String,
    description: Option<String>,
    kind: Option<String>,
    actions: HashMap<String, Brought>,
    timeout: Duration,
    link: u32,
    on_close: Option<OnVisitClose>,
}

impl Opening {
    /// Creates options for entering `name`, which must be an id: no actions,
    /// no description, no type, a wait of 10 seconds to be accepted, and
    /// link 1.
    pub fn new(name: impl Into<String>) -> Opening {
        Opening {
            name: name.into(),
            description: None,
            kind: None,
            actions: HashMap::new(),
            timeout: Duration::from_secs(10),
            link: 1,
            on_close: None,
        }
    }

    /// Sets a human-readable description of what this side provides, which
    /// `@describe` reports.
    pub fn description(mut self, text: impl Into<String>) -> Opening {
        self.description = Some(text.into());
        self
    }

    /// Sets the type of what this side provides, such as `space`. `@describe`
    /// then reports the type and lists no actions.
    pub fn kind(mut self, text: impl Into<String>) -> Opening {
        self.kind = Some(text.into());
        self
    }

    /// Adds an action that this side provides, `name`, handled by `act`. The
    /// name must not be empty or start with `@`: [`Portal::open`] returns an
    /// error if it is or does.
    ///
    /// `act` is called with the payload of the host's call (`None` if there is
    /// none), and its return value is the result of that call, as for an
    /// action of [`Exposing`]. A call to an action that this side does not
    /// provide is unknown. `@describe` lists the action, unless a type is set.
    pub fn action(
        mut self,
        name: impl Into<String>,
        act: impl FnMut(Option<Value>) -> Result<Option<Value>, Error> + Send + 'static,
    ) -> Opening {
        self.actions.insert(name.into(), Box::new(act));
        self
    }

    /// Sets how long to wait to be accepted.
    ///
    /// When it expires, this side leaves, so that nothing of the visit remains
    /// on the other side, and the error is timeout.
    pub fn timeout(mut self, timeout: Duration) -> Opening {
        self.timeout = timeout;
        self
    }

    /// Sets the link of the ether to enter over.
    pub fn link(mut self, link: u32) -> Opening {
        self.link = link;
        self
    }

    /// Called when the visit ends, with the reason, unless this side ended it
    /// with [`Portal::close`].
    pub fn on_close(mut self, told: impl FnMut(&Error) + Send + 'static) -> Opening {
        self.on_close = Some(Box::new(told));
        self
    }
}

impl From<&str> for Opening {
    fn from(name: &str) -> Opening {
        Opening::new(name)
    }
}

/// The callbacks for the visitors of a name exposed here.
struct Hooks {
    on_open: Option<OnOpen>,
    on_close: Option<OnClose>,
}

/// A visit of this side.
struct Visit {
    /// Whether the host has accepted it.
    open: bool,
    on_close: Option<OnVisitClose>,
}

/// Reads the value in the bytes of a payload or a reply: no value for no
/// bytes, and failed for bytes that are not exactly one complete value, nested
/// at most `levels` deep.
fn value(bytes: &[u8], levels: usize) -> Result<Option<Value>, Error> {
    if bytes.is_empty() {
        return Ok(None);
    }
    unpack_within(bytes, levels).map(Some).ok_or_else(|| Error {
        code: Code::Failed,
        message: "the received bytes are not exactly one readable value".into(),
    })
}

/// Packs the result of an action: no bytes for no value, and failed for a value
/// that is nested deeper than `levels`.
fn packed(result: Option<Value>, levels: usize) -> Result<Vec<u8>, Error> {
    match result {
        None => Ok(Vec::new()),
        Some(value) if nests_within(&value, levels) => Ok(pack(&value)),
        Some(_) => Err(Error {
            code: Code::Failed,
            message: format!("the result is nested deeper than {levels} levels"),
        }),
    }
}

/// Checks that a name is an id, as the frames require: 1 to 36 bytes, each a
/// visible ASCII character, from `!` to `~`. Returns a failed error with an
/// explanation if it is not.
fn id(name: &str) -> Result<(), Error> {
    if (1..=36).contains(&name.len()) && name.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Ok(());
    }
    Err(Error {
        code: Code::Failed,
        message: format!(
            "{name:?} is not a valid id: an id must be 1 to 36 visible ASCII characters (! to ~)"
        ),
    })
}

/// A portal: a core on an ether.
///
/// It exposes actions under names, enters names that other cores expose and
/// calls their actions, and runs its own loop. One portal serves one ether,
/// and one thread runs it: [`Portal::run`] or [`Portal::step`], and
/// [`Portal::open`] and [`Portal::call`] while they wait, so that this side
/// keeps replying to calls to the names it exposes. It can be moved to
/// another thread if its ether can.
///
/// It packs every frame for its ether with its packager, and uses it to
/// unpack every frame that arrives. The default packager is [`Cbor`], and
/// [`Portal::packager`] sets another.
///
/// It has its own timer: once a second, or at the interval that
/// [`Portal::resend_interval`] sets, it ticks the core, so entries that the
/// other side has not acknowledged are resent, and how long a visitor has been
/// quiet is counted in these intervals. When a link of the ether ends, every
/// connection on it ends with [`Code::Gone`] and the ether's reason; when the
/// ether closes, every connection ends with [`Code::Gone`] too. A frame of
/// another version ends its connection with [`Code::Failed`], as
/// [`Core::arrive`] describes.
///
/// The actions and the `on_` closures run inside the loop and receive plain
/// data: nothing they receive gives access to the portal. An action that
/// panics replies failed, with the message `the action panicked`; a panic in
/// an `on_` closure propagates to the caller that ran the loop.
pub struct Portal<E> {
    core: Core,
    ether: E,
    /// Packs the frames for the ether, and unpacks the frames that arrive.
    packager: Box<dyn Packager + Send>,
    /// The callbacks of each name exposed here, keyed by the name.
    names: HashMap<String, Hooks>,
    /// The visitors whose connections are open, keyed by their connection.
    visitors: HashMap<u32, Visitor>,
    /// The visits of this side, entering or open, keyed by their connection.
    visits: HashMap<u32, Visit>,
    /// What the single waiting `open` or `call` is waiting for: its
    /// connection, and the call's index, or 0 for being accepted.
    awaited: Option<(u32, u32)>,
    /// The result of that wait, once there is one.
    outcome: Option<Result<Option<Value>, Error>>,
    /// How deep lists and maps can be nested in a payload or a result.
    max_depth: usize,
    /// How often the core ticks.
    interval: Duration,
    /// When the core last ticked, or when the portal was created.
    ticked: Instant,
    /// Whether the ether has closed.
    over: bool,
}

impl<E: Ether> Portal<E> {
    /// Creates a portal on `ether`, with nothing exposed, nothing entered,
    /// and [`Cbor`] as its packager.
    ///
    /// # Panics
    ///
    /// Panics if there is not enough memory for a core.
    pub fn new(ether: E) -> Portal<E> {
        Portal {
            core: Core::new().expect("out of memory: could not allocate the portals core"),
            ether,
            packager: Box::new(Cbor),
            names: HashMap::new(),
            visitors: HashMap::new(),
            visits: HashMap::new(),
            awaited: None,
            outcome: None,
            max_depth: DEPTH,
            interval: SECOND,
            ticked: Instant::now(),
            over: false,
        }
    }

    /// Sets the packager that the portal uses to pack every frame for its
    /// ether and to unpack every frame that arrives, and returns the portal.
    ///
    /// The other end of each link must pack its frames the same way. Data
    /// that arrives and is not a frame is dropped, and a frame that cannot be
    /// packed is lost, like a frame that the ether cannot send.
    pub fn packager(mut self, packager: impl Packager + Send) -> Portal<E> {
        self.packager = Box::new(packager);
        self
    }

    /// Sets how often the portal resends the calls and replies that the other
    /// side has not acknowledged, and returns the portal. Default: one second.
    ///
    /// `interval` must be longer than the round-trip time of the medium.
    /// Otherwise, the portal also resends what the other side has already
    /// received. A visitor from which no frame arrived for eight intervals is
    /// quiet: a new visitor replaces it when no slot is free.
    ///
    /// # Panics
    ///
    /// Panics if `interval` is zero.
    pub fn resend_interval(mut self, interval: Duration) -> Portal<E> {
        assert!(
            !interval.is_zero(),
            "the resend interval must be above zero"
        );
        self.interval = interval;
        self
    }

    /// Sets how deep lists and maps can be nested in a payload or a result, and
    /// returns the portal. Default: 64 levels.
    ///
    /// The limit applies to every value that this side sends or receives. If a
    /// value is nested deeper, only its call fails, with [`Code::Failed`], and
    /// the connection stays open. The other side applies its own limit, so a
    /// deeper value needs a higher limit on both sides.
    ///
    /// # Panics
    ///
    /// Panics if `levels` is 0 or above [`MAX_DEPTH`], or if the portal exposes
    /// a name or has an open visit.
    pub fn max_depth(mut self, levels: usize) -> Portal<E> {
        assert!(
            (1..=MAX_DEPTH).contains(&levels),
            "the maximum depth must be from 1 to {MAX_DEPTH} levels"
        );
        // Each closure that handles calls holds a copy of the limit.
        assert!(
            self.names.is_empty() && self.visits.is_empty(),
            "the maximum depth must be set before a name is exposed or entered"
        );
        self.max_depth = levels;
        self
    }

    /// Exposes actions under a name, for visitors to enter.
    ///
    /// The core replies to `@describe` itself, and replies unknown to a call
    /// to an action that does not exist, before the call reaches an action.
    ///
    /// # Errors
    ///
    /// Returns a [`Code::Failed`] error, with a message that names the cause,
    /// if:
    ///
    /// - the name is not an id;
    /// - the name is already exposed;
    /// - the description, the type or the name of an action contains a NUL;
    /// - the name of an action is empty or starts with `@`;
    /// - no slot is free.
    pub fn expose(&mut self, exposing: Exposing) -> Result<(), Error> {
        let Exposing {
            name,
            description,
            kind,
            allow,
            mut actions,
            on_open,
            on_close,
        } = exposing;
        id(&name)?;
        let names: Vec<String> = actions.iter().map(|(action, _)| action.clone()).collect();
        let listed: Vec<&str> = names.iter().map(String::as_str).collect();
        let exposed = Exposed {
            description: description.as_deref(),
            kind: kind.as_deref(),
            actions: &listed,
            allow,
        };
        let levels = self.max_depth;
        let act = move |call: Call<'_>| {
            let visitor = Visitor {
                name: call.name.to_string(),
                who: call.who,
                connection: call.connection,
            };
            let (_, action) = actions
                .iter_mut()
                .find(|(action, _)| action == call.action)
                .ok_or_else(|| Error::from(Code::Unknown))?;
            packed(action(value(call.payload, levels)?, &visitor)?, levels)
        };
        let message = if self.names.contains_key(&name) {
            format!("{name:?} is already exposed")
        } else if description.as_deref().unwrap_or_default().contains('\0') {
            "the description contains a NUL".into()
        } else if kind.as_deref().unwrap_or_default().contains('\0') {
            "the type contains a NUL".into()
        } else if listed.iter().any(|action| action.contains('\0')) {
            "the name of an action contains a NUL".into()
        } else if let Some(why) = listed.iter().find_map(|action| forbidden(action)) {
            why.into()
        } else if !self.core.expose(&name, exposed, act) {
            let limit = limits().names;
            format!("limit reached: a core can expose at most {limit} names")
        } else {
            self.names.insert(name, Hooks { on_open, on_close });
            return Ok(());
        };
        Err(Error {
            code: Code::Failed,
            message,
        })
    }

    /// Removes an exposed name.
    ///
    /// Its visitors receive the ended frame, and no callback on this side is
    /// called for them.
    pub fn unexpose(&mut self, name: &str) {
        self.core.unexpose(name);
        self.names.remove(name);
        self.visitors.retain(|_, visitor| visitor.name != name);
        self.send();
    }

    /// Enters what another side exposes under a name, and blocks until the
    /// host accepts this side.
    ///
    /// Returns the connection, for [`Portal::call`] and [`Portal::close`].
    /// This side replies to `@describe` from the host with what it provides,
    /// as a host's reply describes what it exposes but with no `id`: the
    /// description, or an empty string if there is none, the type if there is
    /// one, and an empty map for each action, or none if there is a type.
    ///
    /// # Errors
    ///
    /// - If the host rejects this side, the error that the host sent:
    ///   [`Code::Denied`], or [`Code::Gone`] if nothing is exposed under the
    ///   name.
    /// - [`Code::Failed`] if the host uses another version of the frames. The
    ///   message may be empty.
    /// - [`Code::Timeout`] if this side was not accepted within its timeout,
    ///   in which case it has left.
    /// - [`Code::Failed`], with a message that names the cause, if the name is
    ///   not an id, the name of an action is empty or starts with `@`, or no
    ///   slot is free.
    pub fn open(&mut self, entering: impl Into<Opening>) -> Result<u32, Error> {
        let Opening {
            name,
            description,
            kind,
            mut actions,
            timeout,
            link,
            on_close,
        } = entering.into();
        id(&name)?;
        if let Some(why) = actions.keys().find_map(|action| forbidden(action)) {
            return Err(Error {
                code: Code::Failed,
                message: why.into(),
            });
        }
        let listed = actions.keys().map(String::as_str);
        let provided = described(description.as_deref(), kind.as_deref(), listed);
        let levels = self.max_depth;
        let act = move |call: Call<'_>| {
            if call.action == "@describe" {
                return Ok(provided.clone());
            }
            let action = actions
                .get_mut(call.action)
                .ok_or_else(|| Error::from(Code::Unknown))?;
            packed(action(value(call.payload, levels)?)?, levels)
        };
        let Some(connection) = self.core.open_with(&name, link, act) else {
            let limit = limits().connections;
            let message = format!("limit reached: a core can hold at most {limit} connections");
            return Err(Error {
                code: Code::Failed,
                message,
            });
        };
        self.visits.insert(
            connection,
            Visit {
                open: false,
                on_close,
            },
        );
        self.send();
        let outcome = self.wait(connection, 0, Instant::now().checked_add(timeout));
        match outcome {
            Ok(_) => Ok(connection),
            Err(error) => {
                self.close(connection);
                Err(error)
            }
        }
    }

    /// Calls an action on a connection, and waits for the result for as long
    /// as the connection is open.
    ///
    /// On a visit of this side, it calls an action of the host; on a
    /// visitor's connection, it calls an action that the visitor provides, or
    /// `@describe`, which returns the visitor's description. Returns the
    /// value, or `None` for no value.
    ///
    /// # Errors
    ///
    /// Returns the error that the call ended with, and also:
    ///
    /// - [`Code::Gone`] if the connection ended while the call was waiting,
    ///   with the reason, or if the connection was not open.
    /// - [`Code::Failed`], with a message that names the cause, if:
    ///   - the action's name is empty or contains a NUL;
    ///   - this side is the host and the name starts with `@` and is not
    ///     `@describe`, the one reserved name that a host calls on its
    ///     visitor;
    ///   - lists and maps are nested deeper in the payload than
    ///     [`Portal::max_depth`] allows;
    ///   - the payload and the action's name do not fit in a frame together
    ///     with the rest of what it carries;
    ///   - there is no space for the call right now, as a connection holds
    ///     only so many bytes of calls and replies until the other side
    ///     acknowledges them.
    pub fn call(
        &mut self,
        connection: u32,
        action: &str,
        payload: Option<Value>,
    ) -> Result<Option<Value>, Error> {
        self.call_within(connection, action, payload, Duration::MAX)
    }

    /// Calls an action, and waits at most `timeout`.
    ///
    /// When the timeout expires, the call is not cancelled, and a reply that
    /// arrives later is dropped. Otherwise it behaves like [`Portal::call`].
    ///
    /// # Errors
    ///
    /// Returns [`Code::Timeout`] if the result does not arrive within
    /// `timeout`, and otherwise the errors of [`Portal::call`].
    pub fn call_within(
        &mut self,
        connection: u32,
        action: &str,
        payload: Option<Value>,
        timeout: Duration,
    ) -> Result<Option<Value>, Error> {
        let stands = self.visitors.contains_key(&connection)
            || self.visits.get(&connection).is_some_and(|visit| visit.open);
        if !stands {
            return Err(Code::Gone.into());
        }
        let packed = payload.as_ref().map(pack);
        let size = packed.as_ref().map_or(0, Vec::len) + action.len();
        let Limits { frame, queue, .. } = limits();
        let message = if action.is_empty() {
            "the name of the action is empty".into()
        } else if action.contains('\0') {
            "the name of the action contains a NUL".into()
        } else if self.visitors.contains_key(&connection)
            && action.starts_with('@')
            && action != "@describe"
        {
            "a host cannot call a name that starts with @ on a visitor, except @describe".into()
        } else if payload.is_some_and(|payload| !nests_within(&payload, self.max_depth)) {
            let levels = self.max_depth;
            format!("the payload is nested deeper than {levels} levels")
        } else if let Some(index) = self.core.call(connection, action, packed.as_deref()) {
            self.send();
            return self.wait(connection, index, Instant::now().checked_add(timeout));
        } else if size + AROUND > frame {
            format!(
                "the payload and the action's name total {size} bytes, but a frame can hold at most {frame} bytes, including its ids and numbers"
            )
        } else {
            format!(
                "not enough space in the queue for the call: a connection holds at most {queue} bytes of unacknowledged calls and replies"
            )
        };
        Err(Error {
            code: Code::Failed,
            message,
        })
    }

    /// Ends a connection from this side: a visit of this side, or a visitor's.
    ///
    /// The other side receives the ended frame, and no callback on this side
    /// is called for it.
    pub fn close(&mut self, connection: u32) {
        self.core.close(connection);
        self.visits.remove(&connection);
        self.visitors.remove(&connection);
        self.send();
    }

    /// Runs one iteration of the loop.
    ///
    /// It polls the ether for at most `wait`, and no longer than until the
    /// core's next tick, processes what arrived, and sends what is pending.
    /// The core ticks once per resend interval, whatever `wait` is. Returns
    /// false once the ether has closed, and on every call after that.
    pub fn step(&mut self, wait: Duration) -> bool {
        if self.over {
            return false;
        }
        let now = Instant::now();
        if now - self.ticked >= self.interval {
            self.core.tick();
            self.ticked = now;
            self.send();
        }
        let left = self.interval - (now - self.ticked);
        match self.ether.poll(wait.min(left)) {
            Arrived::Nothing => {}
            Arrived::Frame { link, who, frame } => {
                if let Some(frame) = unpack_frame(self.packager.as_ref(), &frame) {
                    let only_responds = self.ether.only_responds();
                    let events = self.core.arrive(link, who, &frame, only_responds);
                    self.told(events);
                }
            }
            Arrived::Resend { link } => self.core.resend(link),
            Arrived::Ended { link, why } => {
                let events = self.core.link_ended(link, &why);
                self.told(events);
            }
            Arrived::Over => {
                self.over = true;
                let events = self.core.medium_closed(OVER);
                self.told(events);
            }
        }
        self.send();
        !self.over
    }

    /// Runs the loop until the ether closes.
    pub fn run(&mut self) {
        while self.step(SECOND) {}
    }

    /// Builds a frame for each connection that has something to send, and
    /// packs every frame the core built and passes it to the ether.
    fn send(&mut self) {
        self.core.flush();
        for (link, frame) in self.core.sent() {
            if let Some(packed) = pack_frame(self.packager.as_ref(), &frame) {
                self.ether.send(link, &packed);
            }
        }
    }

    /// Runs the loop until `connection` is accepted (`index` 0) or its call
    /// `index` has a result, or until `until`, if there is one, in which case
    /// the error is timeout.
    fn wait(
        &mut self,
        connection: u32,
        index: u32,
        until: Option<Instant>,
    ) -> Result<Option<Value>, Error> {
        self.awaited = Some((connection, index));
        self.outcome = None;
        let outcome = loop {
            if let Some(outcome) = self.outcome.take() {
                break outcome;
            }
            let left = until.map_or(Duration::MAX, |until| {
                until.saturating_duration_since(Instant::now())
            });
            if left.is_zero() {
                break Err(Code::Timeout.into());
            }
            if !self.step(left) {
                break self.outcome.take().unwrap_or_else(|| {
                    Err(Error {
                        code: Code::Gone,
                        message: OVER.into(),
                    })
                });
            }
        };
        self.awaited = None;
        outcome
    }

    /// Processes the events the core reported: which connections opened and
    /// ended, on both sides, and the result of the waiting `open` or `call`.
    fn told(&mut self, events: Vec<Event>) {
        for event in events {
            match event {
                Event::Open {
                    connection,
                    name,
                    who,
                } => {
                    if let Some(visit) = self.visits.get_mut(&connection) {
                        visit.open = true;
                    } else {
                        let visitor = Visitor {
                            name,
                            who,
                            connection,
                        };
                        self.visitors.insert(connection, visitor);
                        let visitor = &self.visitors[&connection];
                        let hooks = self.names.get_mut(&visitor.name);
                        if let Some(on_open) = hooks.and_then(|hooks| hooks.on_open.as_mut()) {
                            on_open(visitor);
                        }
                    }
                    if self.awaited == Some((connection, 0)) {
                        self.outcome = Some(Ok(None));
                    }
                }
                Event::Close {
                    connection, error, ..
                } => {
                    if let Some(visit) = self.visits.remove(&connection) {
                        if let (true, Some(mut on_close)) = (visit.open, visit.on_close) {
                            on_close(&error);
                        }
                    } else if let Some(visitor) = self.visitors.remove(&connection) {
                        let hooks = self.names.get_mut(&visitor.name);
                        if let Some(on_close) = hooks.and_then(|hooks| hooks.on_close.as_mut()) {
                            on_close(&visitor, &error);
                        }
                    }
                    match self.awaited {
                        Some((awaited, 0)) if awaited == connection => {
                            self.outcome = Some(Err(error));
                        }
                        // A reply earlier in the same frame is the call's
                        // result.
                        Some((awaited, _)) if awaited == connection && self.outcome.is_none() => {
                            self.outcome = Some(Err(Error {
                                code: Code::Gone,
                                message: error.message,
                            }));
                        }
                        _ => {}
                    }
                }
                Event::Reply {
                    connection,
                    index,
                    answer,
                } => {
                    if self.awaited == Some((connection, index)) {
                        let packed = answer.map(|packed| packed.unwrap_or_default());
                        let read = packed.and_then(|packed| value(&packed, self.max_depth));
                        self.outcome = Some(read);
                    }
                }
            }
        }
    }
}

/// The crate's README, whose Rust code the doctests compile and run.
#[cfg(doctest)]
#[doc = include_str!("../../README.md")]
struct Readme;
