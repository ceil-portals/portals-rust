// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! **A portal: a core on an ether**, and what a program hands it to expose
//! actions under a name and to enter one.
//!
//! One thread turns a portal's loop: it looks at the ether, hands the core
//! what arrived, sends what the core says, and ticks the core once a second.
//! The actions and the `on_` closures run inside that loop and are handed
//! plain data, so nothing they do reaches the portal.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::{
    Allow, Arrived, Call, Code, Core, Error, Ether, Event, Exposed, Limits, limits, pack, unpack,
};

/// How often the portal ticks its core.
const SECOND: Duration = Duration::from_secs(1);

/// Why every connection ends once the ether is over.
const OVER: &str = "the medium is over";

/// More than a frame carries besides a call's payload and the name of its
/// action: its two ids, of 36 bytes each at most, and its numbers. A call the
/// core refuses that comes this close to a frame is refused for its size.
const AROUND: usize = 256;

/// What answers an action exposed under a name.
type Action = Box<dyn FnMut(Option<Value>, &Visitor) -> Result<Option<Value>, Error> + Send>;
/// What answers an action a visitor brings.
type Brought = Box<dyn FnMut(Option<Value>) -> Result<Option<Value>, Error> + Send>;
/// Told when a visitor has come in.
type OnOpen = Box<dyn FnMut(&Visitor) + Send>;
/// Told when a visitor is gone, and why.
type OnClose = Box<dyn FnMut(&Visitor, &Error) + Send>;
/// Told when a visit of this side is over, and why.
type OnVisitClose = Box<dyn FnMut(&Error) + Send>;

/// **A visitor of a name this side exposes**, as an action and the `on_`
/// closures of [`Exposing`] are handed it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Visitor {
    /// The name it entered.
    pub name: String,
    /// Who the medium vouches for, or 0.
    pub who: u32,
    /// Its connection: [`Portal::call`] calls an action it brought on it, and
    /// [`Portal::leave`] ends it.
    pub connection: u32,
}

/// **Actions under a name**, for [`Portal::expose`]: what answers each
/// action, who gets in, and what this side is told of its visitors.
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
    /// Actions under `name`, an id: none yet, and nobody let in.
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

    /// What it is, in words, which `@describe` says.
    pub fn description(mut self, text: impl Into<String>) -> Exposing {
        self.description = Some(text.into());
        self
    }

    /// Its type, such as `env`: `@describe` then says the type and lists no
    /// actions.
    pub fn kind(mut self, text: impl Into<String>) -> Exposing {
        self.kind = Some(text.into());
        self
    }

    /// Who may call its actions. Nobody, unless this says so.
    pub fn allow(mut self, allow: Allow) -> Exposing {
        self.allow = allow;
        self
    }

    /// **An action**, `name`, answered by `act`: it is handed the payload,
    /// `None` for none, and who called, and what it gives is what the call
    /// comes to: a value, `None` for none, or an error, whose message reaches
    /// the caller. An action that panics answers failed, with the message
    /// `the action panicked`. `@describe` lists the actions in the order they
    /// are given. An action given twice is the later one, listed in its
    /// place.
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

    /// Told when a visitor has come in.
    pub fn on_open(mut self, told: impl FnMut(&Visitor) + Send + 'static) -> Exposing {
        self.on_open = Some(Box::new(told));
        self
    }

    /// Told when a visitor is gone, and why, by anything but this side's own
    /// [`Portal::leave`] or [`Portal::unexpose`].
    pub fn on_close(mut self, told: impl FnMut(&Visitor, &Error) + Send + 'static) -> Exposing {
        self.on_close = Some(Box::new(told));
        self
    }
}

/// **Entering a name**, for [`Portal::enter`]: the actions this side brings
/// for the host to call back, how long it waits to be let in, the link it
/// enters over, and what it is told when the visit is over. A plain `&str` is
/// the name with nothing more.
pub struct Entering {
    name: String,
    actions: HashMap<String, Brought>,
    timeout: Duration,
    link: u32,
    on_close: Option<OnVisitClose>,
}

impl Entering {
    /// Entering `name`, an id, bringing nothing, waiting 10 seconds to be let
    /// in, over link 1.
    pub fn new(name: impl Into<String>) -> Entering {
        Entering {
            name: name.into(),
            actions: HashMap::new(),
            timeout: Duration::from_secs(10),
            link: 1,
            on_close: None,
        }
    }

    /// **An action this side brings**, `name`, answered by `act`: it is
    /// handed the payload of the host's call, `None` for none, and what it
    /// gives is what that call comes to, as an action of [`Exposing`] gives
    /// it. A call to an action this side did not bring is unknown.
    pub fn action(
        mut self,
        name: impl Into<String>,
        act: impl FnMut(Option<Value>) -> Result<Option<Value>, Error> + Send + 'static,
    ) -> Entering {
        self.actions.insert(name.into(), Box::new(act));
        self
    }

    /// How long to wait to be let in. When it runs out, this side leaves, so
    /// that nothing of it stays on the other side, and the error is timeout.
    pub fn timeout(mut self, timeout: Duration) -> Entering {
        self.timeout = timeout;
        self
    }

    /// The link of the ether to enter over.
    pub fn link(mut self, link: u32) -> Entering {
        self.link = link;
        self
    }

    /// Told when the visit is over, and why, by anything but this side's own
    /// [`Portal::leave`].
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

/// What a name exposed here tells of its visitors.
struct Hooks {
    on_open: Option<OnOpen>,
    on_close: Option<OnClose>,
}

/// A visit of this side.
struct Visit {
    /// The host has let it in.
    open: bool,
    on_close: Option<OnVisitClose>,
}

/// What the bytes of a payload or of an answer carry: no value for no bytes,
/// and failed for bytes that are not one whole value.
fn value(bytes: &[u8]) -> Result<Option<Value>, Error> {
    if bytes.is_empty() {
        return Ok(None);
    }
    unpack(bytes).map(Some).ok_or_else(|| Error {
        code: Code::Failed,
        message: "what arrived is not one whole value".into(),
    })
}

/// A name is an id, as the frames want it: 1 to 36 bytes, each a visible
/// ASCII character, from `!` to `~`. Failed, saying so, where it is not.
fn id(name: &str) -> Result<(), Error> {
    if (1..=36).contains(&name.len()) && name.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Ok(());
    }
    Err(Error {
        code: Code::Failed,
        message: format!(
            "{name:?} is not an id: an id is 1 to 36 visible ASCII characters, from ! to ~"
        ),
    })
}

/// **A portal: a core on an ether.** It exposes actions under names, enters
/// names that other sides expose and calls their actions, and turns its own
/// loop. One portal serves one ether, and one thread turns it:
/// [`Portal::run`] or [`Portal::step`], and [`Portal::enter`] and
/// [`Portal::call`] while they wait, so that what this side exposes keeps
/// answering. It can go to another thread when its ether can.
///
/// Its clock is its own: it ticks the core once a second, so what the other
/// side has not confirmed is said again, and a quiet visitor is counted in
/// seconds. When a link of the ether ends, every connection on it is gone,
/// with the ether's reason; when the ether is over, every connection is.
///
/// The actions and the `on_` closures run inside the loop and are handed
/// plain data: nothing they are given reaches the portal. An action that
/// panics answers failed, with the message `the action panicked`; a panic in
/// an `on_` closure goes up to whoever turned the loop.
pub struct Portal<E> {
    core: Core,
    ether: E,
    /// What each name exposed here tells, by the name.
    names: HashMap<String, Hooks>,
    /// The visitors that stand, by their connection.
    visitors: HashMap<u32, Visitor>,
    /// The visits of this side, entering or standing, by their connection.
    visits: HashMap<u32, Visit>,
    /// The links a frame arrived on or a visit entered over, and that have
    /// not ended.
    links: HashSet<u32>,
    /// What the one `enter` or `call` that waits waits for: its connection,
    /// and the call's index, or 0 for being let in.
    awaited: Option<(u32, u32)>,
    /// What that came to, once it has.
    outcome: Option<Result<Option<Value>, Error>>,
    /// When the core ticks next.
    tick: Instant,
    /// The ether is over.
    over: bool,
}

impl<E: Ether> Portal<E> {
    /// A portal on `ether`, with nothing exposed and nothing entered. It
    /// panics where there is no memory for a core.
    pub fn new(ether: E) -> Portal<E> {
        Portal {
            core: Core::new().expect("no memory for a core"),
            ether,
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

    /// **Exposes actions under a name**, for visitors to enter. The core
    /// answers `@describe` itself, and a call to an action that is not there
    /// unknown, before it reaches an action. Failed, with a message that
    /// names which: the name is not an id, it is exposed already, the
    /// description, the type or the name of an action holds a NUL, or every
    /// place is taken.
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
            format!("{name:?} is exposed already")
        } else if description.as_deref().unwrap_or_default().contains('\0') {
            "the description holds a NUL".into()
        } else if kind.as_deref().unwrap_or_default().contains('\0') {
            "the type holds a NUL".into()
        } else if listed.iter().any(|action| action.contains('\0')) {
            "the name of an action holds a NUL".into()
        } else if !self.core.expose(&name, exposed, act) {
            let limit = limits().names;
            format!("every place is taken: one core exposes {limit} names at once")
        } else {
            self.names.insert(name, Hooks { on_open, on_close });
            return Ok(());
        };
        Err(Error {
            code: Code::Failed,
            message,
        })
    }

    /// Takes a name back. Its visitors get the ended frame, and nothing on
    /// this side is told of them.
    pub fn unexpose(&mut self, name: &str) {
        self.core.unexpose(name);
        self.names.remove(name);
        self.visitors.retain(|_, visitor| visitor.name != name);
        self.send();
    }

    /// **Enters** what another side exposes under a name, and waits until the
    /// host lets this side in: answers the connection, for [`Portal::call`]
    /// and [`Portal::leave`]. Turned away, the error is the host's answer:
    /// denied, or gone where nobody exposes the name. Timeout: nobody let
    /// this side in within its timeout, and it left. Failed, with a message
    /// that names which: the name is not an id, or every place is taken.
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
            let message =
                format!("every place is taken: one core holds {limit} connections at once");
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

    /// **Calls an action** on a connection, and waits for what it comes to
    /// for as long as the connection lives: a value, `None` for none, or the
    /// error. On a visit of this side it calls an action of the host; on a
    /// visitor's connection, an action the visitor brought. Gone: the
    /// connection ended while the call waited, with why, or it was not one
    /// that stands. Failed, with a message that names which: the action's
    /// name holds a NUL; this side is the host, and the name starts with
    /// `@`, which a host does not call on its visitor; the payload and the
    /// action's name do not fit a frame with what else it carries; or there
    /// is no room for the call now, as a connection keeps only so many bytes
    /// of calls and replies until the other side confirms them.
    pub fn call(
        &mut self,
        connection: u32,
        action: &str,
        payload: Option<Value>,
    ) -> Result<Option<Value>, Error> {
        self.call_within(connection, action, payload, Duration::MAX)
    }

    /// **Calls an action, and waits `timeout` at most**: then the error is
    /// timeout. The call is not taken back, and an answer that comes later is
    /// dropped. Otherwise as [`Portal::call`].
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
            "the name of the action holds a NUL".into()
        } else if self.visitors.contains_key(&connection) && action.starts_with('@') {
            "a host does not call a name that starts with @ on a visitor".into()
        } else if let Some(index) = self.core.call(connection, action, packed.as_deref()) {
            self.send();
            return self.wait(connection, index, Instant::now().checked_add(timeout));
        } else if size + AROUND > frame {
            format!(
                "the payload and the action's name come to {size} bytes, and a frame holds {frame} at most, with its ids and numbers"
            )
        } else {
            format!(
                "there is no room for the call now: a connection keeps {queue} bytes of calls and replies until the other side confirms them"
            )
        };
        Err(Error {
            code: Code::Failed,
            message,
        })
    }

    /// **Ends a connection** from this side: a visit of this side, or a
    /// visitor's. The other side gets the ended frame, and nothing on this
    /// side is told of it.
    pub fn leave(&mut self, connection: u32) {
        self.core.leave(connection);
        self.visits.remove(&connection);
        self.visitors.remove(&connection);
        self.send();
    }

    /// **One turn of the loop**: looks at the ether for at most `wait`, and no
    /// longer than until the core's next tick, takes what arrived, and sends
    /// what waits. The core ticks once a second, whatever `wait` is. False
    /// once the ether is over, and from then on.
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
                let events = self.core.arrive(link, who, &frame);
                self.told(events);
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

    /// Turns the loop until the ether is over.
    pub fn run(&mut self) {
        while self.step(SECOND) {}
    }

    /// Makes a frame for each connection that has something to say, and
    /// hands every frame the core made to the ether.
    fn send(&mut self) {
        self.core.flush();
        for (link, frame) in self.core.sent() {
            self.ether.send(link, &frame);
        }
    }

    /// Turns the loop until `connection` is let in (`index` 0) or its call
    /// `index` comes to something, or until `until`, when there is one: then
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

    /// Takes what the core told: who came in and who is gone, on both sides,
    /// and what the `enter` or `call` that waits came to.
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

/// The README of the crate's folder, whose Rust the doc tests compile and
/// run.
#[cfg(doctest)]
#[doc = include_str!("../../README.md")]
struct Readme;
