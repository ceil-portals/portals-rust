// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! A portal, which is a core on an ether, and the builders the application
//! passes it to expose actions under a name and to enter a name.
//!
//! One thread runs a portal's loop: it polls the ether, passes what arrived
//! to the core, sends the frames the core builds, and ticks the core once a
//! second. The actions and the `on_` closures run inside that loop and
//! receive plain data, so nothing they do reaches the portal.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::{
    Allow, Arrived, Call, Cbor, Code, Core, Error, Ether, Event, Exposed, Limits, Packager, limits,
    pack, pack_frame, unpack, unpack_frame,
};

/// How often the portal ticks its core.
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
    /// provides on it, and [`Portal::leave`] ends it.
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

    /// Sets its type, such as `env`. `@describe` then reports the type and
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

    /// Adds an action, `name`, handled by `act`.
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
    /// side ended it with [`Portal::leave`] or [`Portal::unexpose`].
    pub fn on_close(mut self, told: impl FnMut(&Visitor, &Error) + Send + 'static) -> Exposing {
        self.on_close = Some(Box::new(told));
        self
    }
}

/// Options for entering a name, for [`Portal::enter`].
///
/// They set the actions this side provides for the host to call back, how
/// long it waits to be accepted, the link it enters over, and the callback
/// for when the visit ends. A plain `&str` is the name with default options.
pub struct Entering {
    name: String,
    actions: HashMap<String, Brought>,
    timeout: Duration,
    link: u32,
    on_close: Option<OnVisitClose>,
}

impl Entering {
    /// Creates options for entering `name`, which must be an id: no actions,
    /// a wait of 10 seconds to be accepted, and link 1.
    pub fn new(name: impl Into<String>) -> Entering {
        Entering {
            name: name.into(),
            actions: HashMap::new(),
            timeout: Duration::from_secs(10),
            link: 1,
            on_close: None,
        }
    }

    /// Adds an action that this side provides, `name`, handled by `act`.
    ///
    /// `act` is called with the payload of the host's call (`None` if there is
    /// none), and its return value is the result of that call, as for an
    /// action of [`Exposing`]. A call to an action that this side does not
    /// provide is unknown.
    pub fn action(
        mut self,
        name: impl Into<String>,
        act: impl FnMut(Option<Value>) -> Result<Option<Value>, Error> + Send + 'static,
    ) -> Entering {
        self.actions.insert(name.into(), Box::new(act));
        self
    }

    /// Sets how long to wait to be accepted.
    ///
    /// When it expires, this side leaves, so that nothing of the visit remains
    /// on the other side, and the error is timeout.
    pub fn timeout(mut self, timeout: Duration) -> Entering {
        self.timeout = timeout;
        self
    }

    /// Sets the link of the ether to enter over.
    pub fn link(mut self, link: u32) -> Entering {
        self.link = link;
        self
    }

    /// Called when the visit ends, with the reason, unless this side ended it
    /// with [`Portal::leave`].
    pub fn on_close(mut self, told: impl FnMut(&Error) + Send + 'static) -> Entering {
        self.on_close = Some(Box::new(told));
        self
    }
}

impl From<&str> for Entering {
    fn from(name: &str) -> Entering {
        Entering::new(name)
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
/// bytes, and failed for bytes that are not exactly one complete value.
fn value(bytes: &[u8]) -> Result<Option<Value>, Error> {
    if bytes.is_empty() {
        return Ok(None);
    }
    unpack(bytes).map(Some).ok_or_else(|| Error {
        code: Code::Failed,
        message: "the received bytes are not exactly one readable value".into(),
    })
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
/// [`Portal::enter`] and [`Portal::call`] while they wait, so that this side
/// keeps replying to calls to the names it exposes. It can be moved to
/// another thread if its ether can.
///
/// It packs every frame for its ether with its packager, and uses it to
/// unpack every frame that arrives. The default packager is [`Cbor`], and
/// [`Portal::packager`] sets another.
///
/// It has its own timer: it ticks the core once a second, so entries that the
/// other side has not acknowledged are resent, and how long a visitor has
/// been quiet is counted in seconds. When a link of the ether ends, every
/// connection on it ends with [`Code::Gone`] and the ether's reason; when the
/// ether closes, every connection ends with [`Code::Gone`] too.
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
    /// The links that a frame arrived on or a visit entered over, and that
    /// have not ended.
    links: HashSet<u32>,
    /// What the single waiting `enter` or `call` is waiting for: its
    /// connection, and the call's index, or 0 for being accepted.
    awaited: Option<(u32, u32)>,
    /// The result of that wait, once there is one.
    outcome: Option<Result<Option<Value>, Error>>,
    /// When the core ticks next.
    tick: Instant,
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
            links: HashSet::new(),
            awaited: None,
            outcome: None,
            tick: Instant::now() + SECOND,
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
            let given = action(value(call.payload)?, &visitor)?;
            Ok(given.as_ref().map_or_else(Vec::new, pack))
        };
        let message = if self.names.contains_key(&name) {
            format!("{name:?} is already exposed")
        } else if description.as_deref().unwrap_or_default().contains('\0') {
            "the description contains a NUL".into()
        } else if kind.as_deref().unwrap_or_default().contains('\0') {
            "the type contains a NUL".into()
        } else if listed.iter().any(|action| action.contains('\0')) {
            "the name of an action contains a NUL".into()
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
    /// Returns the connection, for [`Portal::call`] and [`Portal::leave`].
    ///
    /// # Errors
    ///
    /// - If the host rejects this side, the error that the host sent:
    ///   [`Code::Denied`], or [`Code::Gone`] if nothing is exposed under the
    ///   name.
    /// - [`Code::Timeout`] if this side was not accepted within its timeout,
    ///   in which case it has left.
    /// - [`Code::Failed`], with a message that names the cause, if the name is
    ///   not an id or no slot is free.
    pub fn enter(&mut self, entering: impl Into<Entering>) -> Result<u32, Error> {
        let Entering {
            name,
            mut actions,
            timeout,
            link,
            on_close,
        } = entering.into();
        id(&name)?;
        let act = move |call: Call<'_>| {
            let action = actions
                .get_mut(call.action)
                .ok_or_else(|| Error::from(Code::Unknown))?;
            let given = action(value(call.payload)?)?;
            Ok(given.as_ref().map_or_else(Vec::new, pack))
        };
        let Some(connection) = self.core.enter_with(&name, link, act) else {
            let limit = limits().connections;
            let message = format!("limit reached: a core can hold at most {limit} connections");
            return Err(Error {
                code: Code::Failed,
                message,
            });
        };
        self.links.insert(link);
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
                self.leave(connection);
                Err(error)
            }
        }
    }

    /// Calls an action on a connection, and waits for the result for as long
    /// as the connection is open.
    ///
    /// On a visit of this side, it calls an action of the host; on a
    /// visitor's connection, it calls an action that the visitor provides.
    /// Returns the value, or `None` for no value.
    ///
    /// # Errors
    ///
    /// Returns the error that the call ended with, and also:
    ///
    /// - [`Code::Gone`] if the connection ended while the call was waiting,
    ///   with the reason, or if the connection was not open.
    /// - [`Code::Failed`], with a message that names the cause, if:
    ///   - the action's name contains a NUL;
    ///   - this side is the host and the name starts with `@`, which a host
    ///     does not call on its visitor;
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
        let message = if action.contains('\0') {
            "the name of the action contains a NUL".into()
        } else if self.visitors.contains_key(&connection) && action.starts_with('@') {
            "a host cannot call a name that starts with @ on a visitor".into()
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
    pub fn leave(&mut self, connection: u32) {
        self.core.leave(connection);
        self.visits.remove(&connection);
        self.visitors.remove(&connection);
        self.send();
    }

    /// Runs one iteration of the loop.
    ///
    /// It polls the ether for at most `wait`, and no longer than until the
    /// core's next tick, processes what arrived, and sends what is pending.
    /// The core ticks once a second, whatever `wait` is. Returns false once
    /// the ether has closed, and on every call after that.
    pub fn step(&mut self, wait: Duration) -> bool {
        if self.over {
            return false;
        }
        let now = Instant::now();
        if now >= self.tick {
            self.core.tick();
            self.tick = now + SECOND;
            self.send();
        }
        match self.ether.poll(wait.min(self.tick - now)) {
            Arrived::Nothing => {}
            Arrived::Frame { link, who, frame } => {
                self.links.insert(link);
                if let Some(frame) = unpack_frame(self.packager.as_ref(), &frame) {
                    let events = self.core.arrive(link, who, &frame);
                    self.told(events);
                }
            }
            Arrived::Ended { link, why } => {
                self.links.remove(&link);
                let events = self.core.link_ended(link, &why);
                self.told(events);
            }
            Arrived::Over => {
                self.over = true;
                for link in std::mem::take(&mut self.links) {
                    let events = self.core.link_ended(link, OVER);
                    self.told(events);
                }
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
    /// ended, on both sides, and the result of the waiting `enter` or `call`.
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
                        Some((awaited, _)) if awaited == connection => {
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
                        self.outcome = Some(packed.and_then(|packed| value(&packed)));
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
