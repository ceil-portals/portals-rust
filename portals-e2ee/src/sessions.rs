// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! The sessions of one side.
//!
//! A session is two keys, one for each direction, that a handshake derived. It
//! is confirmed once this side has proof that the remote side derived the keys
//! too: for the side that sent the initiation, when it has decrypted the
//! response, and for the other side, when it has decrypted the first data
//! message. An initiation alone proves nothing, because the relay can send an
//! old one again, and whoever has this side's private key can write one that
//! names any other side. So an initiation creates an unconfirmed session, in a
//! separate table: nothing is sent under it, and no remote side is forgotten
//! for it.

use std::time::{SystemTime, UNIX_EPOCH};

use ring::rand::{SystemRandom, generate};

use crate::key::is_canonical;
use crate::message::{
    DATA, Handshake, INITIATION, Key, KeyPair, NO_SESSION, PROLOGUE, RESPONSE, Received, Receiver,
    write_data,
};

// The limits. Every time is in milliseconds.

/// The largest frame that is sent, in bytes. Its data message has 25 bytes
/// more: 65,535 bytes.
const LARGEST_FRAME: usize = 65_510;
/// The maximum number of remote sides held. One more replaces the one used
/// longest ago.
const REMOTE_SIDES: usize = 256;
/// The maximum number of remote sides held at one address.
const REMOTE_SIDES_PER_ADDRESS: usize = 4;
/// The most unconfirmed sessions held. One more replaces the oldest.
const UNCONFIRMED: usize = 64;
/// How long an unconfirmed session is held.
const UNCONFIRMED_AGE: u64 = 30_000;
/// How long an initiation of this side waits for its response.
const STARTED_AGE: u64 = 30_000;
/// The shortest time between two initiations to one remote side.
const INITIATION_INTERVAL: u64 = 1_000;
/// The shortest time between two "no session" payloads to one address.
const NO_SESSION_INTERVAL: u64 = 1_000;
/// The most addresses that a "no session" payload is sent to within
/// [`NO_SESSION_INTERVAL`].
const NO_SESSION_ADDRESSES: usize = 64;
/// How long this side sends frames to a silent remote side before it starts a
/// new handshake.
const SILENCE: u64 = 5_000;
/// The age of a session after which a new handshake starts.
const RENEWAL_AGE: u64 = 3_600_000;
/// The age of a session after which it is forgotten.
const SESSION_AGE: u64 = 7_200_000;
/// The most data messages that one session sends.
/// [`Sessions::max_data_messages`] sets a lower limit.
const MAX_DATA_MESSAGES: u64 = 1 << 32;

/// Another side, as this side reaches it through the relay.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RemoteSide {
    /// The address that its payloads are sent to. The relay reports it, so it
    /// identifies nobody.
    pub address: String,
    /// Its public key, which identifies it.
    pub key: [u8; 32],
}

/// One thing to do after a call of [`Sessions::send`] or [`Sessions::arrive`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Output {
    /// Send this payload to this address.
    Payload { address: String, payload: Vec<u8> },
    /// Pass this frame to the core. It came from the holder of `from.key`.
    Frame { from: RemoteSide, frame: Vec<u8> },
    /// Request that the core sends its state to this remote side: a session
    /// with it has begun, and earlier frames may have been dropped.
    State { to: RemoteSide },
}

/// The two keys that a handshake derived, and what is counted under them.
struct Session {
    outgoing: Key,
    /// The number of data messages sent, which is the counter of the next one.
    sent: u64,
    incoming: Receiver,
    /// When this side derived the keys.
    at: u64,
    /// Whether the remote side may have forgotten the session. Frames are still
    /// sent under it until a new session is confirmed.
    doubted: bool,
    /// Since when the remote side is silent, as [`Session::encrypt`] counts it.
    silent_since: Option<u64>,
    /// When this side sent the last data message.
    sent_at: u64,
}

impl Session {
    fn new(outgoing: Key, incoming: Key, at: u64) -> Session {
        Session {
            outgoing,
            sent: 0,
            incoming: Receiver::new(incoming),
            at,
            doubted: false,
            silent_since: None,
            sent_at: at,
        }
    }

    /// Returns the payload of the next data message.
    ///
    /// The session is doubted once the remote side has been silent for
    /// [`SILENCE`] while this side was sending. That time starts again after a
    /// pause of the same length between two data messages: the last one before
    /// a pause is often an acknowledgement, which gets no reply.
    fn encrypt(&mut self, frame: &[u8], now: u64) -> Vec<u8> {
        let paused = now - self.sent_at >= SILENCE;
        let since = self.silent_since.filter(|_| !paused).unwrap_or(now);
        self.silent_since = Some(since);
        self.sent_at = now;
        self.doubted |= now - since >= SILENCE;
        let payload = write_data(&self.outgoing, self.sent, frame);
        self.sent += 1;
        payload
    }
}

/// An initiation that this side sent, and what reading its response requires.
struct Started {
    initiation: Vec<u8>,
    handshake: Handshake,
    ephemeral: KeyPair,
    at: u64,
}

/// A remote side, and what this side holds for it: at least one of `current`,
/// `previous` and `started`.
struct Held {
    remote_side: RemoteSide,
    /// The confirmed session that frames are sent under.
    current: Option<Session>,
    /// The confirmed sessions that `current` replaced last, the newest first.
    /// They only receive.
    previous: Vec<Session>,
    started: Option<Started>,
    /// When an initiation was last sent.
    initiated_at: Option<u64>,
}

impl Held {
    /// Makes a session the current one.
    ///
    /// Two previous sessions are held. When both sides start a handshake at
    /// the same time, each side then sends under the session that the other
    /// side holds as previous, and the next handshake must not forget it while
    /// data messages are in transit.
    fn confirm(&mut self, session: Session) {
        if let Some(replaced) = self.current.replace(session) {
            self.previous.insert(0, replaced);
            self.previous.truncate(2);
        }
    }

    /// Decrypts a data message under the current session or a previous one.
    fn receive(&mut self, message: &[u8]) -> Received {
        let sessions = self.current.iter_mut().chain(&mut self.previous);
        let received = sessions
            .map(|session| session.incoming.receive(message))
            .find(|received| *received != Received::NotDecrypted)
            .unwrap_or(Received::NotDecrypted);
        if let (Received::Accepted(_), Some(current)) = (&received, &mut self.current) {
            current.silent_since = None;
        }
        received
    }
}

/// A session from an initiation that this side responded to. The first data
/// message that is decrypted under it confirms it.
struct Unconfirmed {
    /// The address that the initiation came from, and the key in it.
    remote_side: RemoteSide,
    initiation: Vec<u8>,
    response: Vec<u8>,
    session: Session,
}

/// The sessions of one side with its remote sides.
///
/// Pass it every frame that the core sends ([`Sessions::send`]) and every
/// payload that arrives ([`Sessions::arrive`]), in the order in which they
/// occur. Each call returns the outputs for its input: carry them out in
/// order.
///
/// It has no thread and no timer, and does no input or output. It reads its
/// clock once for each input. Dropping it ends all sessions: nothing is sent,
/// and the private key and the keys of unfinished handshakes are overwritten.
pub struct Sessions {
    own: KeyPair,
    ephemeral: Box<dyn FnMut() -> [u8; 32] + Send>,
    clock: Box<dyn FnMut() -> u64 + Send>,
    /// The most data messages that one session sends: [`MAX_DATA_MESSAGES`] or
    /// fewer.
    max_data_messages: u64,
    /// What the clock returned for the last input.
    last: u64,
    /// The time that passed from one input to the next, added up. Every time
    /// in the tables is a value of it. An input with an earlier time than the
    /// one before it adds nothing, so a clock that is set back delays nothing.
    now: u64,
    /// In the order of their last use.
    remote_sides: Vec<Held>,
    /// The oldest first, and at most one for each address.
    unconfirmed: Vec<Unconfirmed>,
    /// The address and the time of each "no session" payload that still counts
    /// towards the limits.
    no_session: Vec<(String, u64)>,
}

impl Sessions {
    /// Creates the sessions of the side with this private key: an X25519 key,
    /// which is 32 random bytes.
    pub fn new(private: &[u8; 32]) -> Sessions {
        Sessions {
            own: KeyPair::new(*private),
            ephemeral: Box::new(|| {
                let random = generate(&SystemRandom::new());
                random
                    .expect("the operating system should return random bytes")
                    .expose()
            }),
            clock: Box::new(|| {
                let time = SystemTime::now().duration_since(UNIX_EPOCH);
                time.map_or(0, |time| time.as_millis() as u64)
            }),
            max_data_messages: MAX_DATA_MESSAGES,
            last: 0,
            now: 0,
            remote_sides: Vec::new(),
            unconfirmed: Vec::new(),
            no_session: Vec::new(),
        }
    }

    /// Sets the source of the ephemeral private keys, for tests.
    ///
    /// `ephemeral` is called once for each new initiation and each new
    /// response, and must return 32 bytes that are secret and never repeat.
    /// Defaults to random bytes from the operating system.
    pub fn ephemeral(mut self, ephemeral: impl FnMut() -> [u8; 32] + Send + 'static) -> Sessions {
        self.ephemeral = Box::new(ephemeral);
        self
    }

    /// Sets the clock, which returns the time in milliseconds.
    ///
    /// It must also count while the device sleeps. Defaults to the system's
    /// clock.
    pub fn clock(mut self, clock: impl FnMut() -> u64 + Send + 'static) -> Sessions {
        self.clock = Box::new(clock);
        self
    }

    /// Sets the number of data messages after which a session sends no more.
    ///
    /// The frame after the last one is dropped, and a new handshake starts. The
    /// empty data message that confirms a session counts too: with a limit of 1,
    /// the side that started the handshake sends no frame. Defaults to 2^32, and
    /// can only be lowered.
    ///
    /// # Panics
    ///
    /// Panics if `limit` is 0 or above 2^32.
    pub fn max_data_messages(mut self, limit: u64) -> Sessions {
        assert!(
            (1..=MAX_DATA_MESSAGES).contains(&limit),
            "the limit of data messages must be from 1 to 2^32, not {limit}"
        );
        self.max_data_messages = limit;
        self
    }

    /// Returns the public key of this side, which its links carry.
    pub fn key(&self) -> [u8; 32] {
        self.own.public
    }

    /// Handles a frame that the core sends to a remote side.
    ///
    /// Without a session, the frame is dropped and a handshake starts: the
    /// core resends what the remote side has not acknowledged. The frame is
    /// also dropped, with no output, if it is larger than 65,510 bytes, or if
    /// the remote side's key is not canonical (see [`read_key`]), is this
    /// side's own, or cannot be used for a handshake.
    ///
    /// # Panics
    ///
    /// Panics if the operating system returns no random bytes.
    ///
    /// [`read_key`]: crate::read_key
    pub fn send(&mut self, to: &RemoteSide, frame: &[u8]) -> Vec<Output> {
        self.begin();
        if frame.len() > LARGEST_FRAME || !is_canonical(&to.key) || to.key == self.own.public {
            return Vec::new();
        }
        let now = self.now;
        let mut held = self.take(to);
        let mut payloads = Vec::new();
        let mut renew = true;
        let current = held.current.as_mut();
        if let Some(session) = current.filter(|session| session.sent < self.max_data_messages) {
            payloads.push(session.encrypt(frame, now));
            renew = session.doubted || now - session.at > RENEWAL_AGE;
        }
        let waited = |at| now - at >= INITIATION_INTERVAL;
        if renew && held.initiated_at.is_none_or(waited) {
            let Some(started) = held.started.take().or_else(|| self.start(&to.key)) else {
                return Vec::new();
            };
            payloads.push(started.initiation.clone());
            held.started = Some(started);
            held.initiated_at = Some(now);
        }
        self.hold(held);
        let output = |payload| Output::Payload {
            address: to.address.clone(),
            payload,
        };
        payloads.into_iter().map(output).collect()
    }

    /// Handles a payload that arrived from an address.
    ///
    /// A payload that is not one of this crate's is dropped, with no output.
    ///
    /// # Panics
    ///
    /// Panics if the operating system returns no random bytes.
    pub fn arrive(&mut self, address: &str, payload: &[u8]) -> Vec<Output> {
        self.begin();
        match payload {
            // The payload inside both messages of a handshake is empty, so each
            // has only one size.
            [INITIATION, message @ ..] if message.len() == 96 => {
                self.initiation_arrived(address, message)
            }
            [RESPONSE, message @ ..] if message.len() == 48 => {
                self.response_arrived(address, message)
            }
            // The counter 2^64 - 1 is never sent. A message with it is dropped
            // without being decrypted.
            [DATA, message @ ..] if message.len() >= 24 && message[..8] != [0xff; 8] => {
                self.data_arrived(address, message)
            }
            [NO_SESSION] => self.no_session_arrived(address),
            _ => Vec::new(),
        }
    }

    /// Reads the clock, and forgets everything that is past its time.
    fn begin(&mut self) {
        let time = (self.clock)();
        self.now = self.now.saturating_add(time.saturating_sub(self.last));
        self.last = time;
        let now = self.now;
        let expired = |session: &Session| now - session.at > SESSION_AGE;
        self.remote_sides.retain_mut(|held| {
            held.current.take_if(|session| expired(session));
            held.previous.retain(|session| !expired(session));
            held.started
                .take_if(|started| now - started.at >= STARTED_AGE);
            held.current.is_some() || !held.previous.is_empty() || held.started.is_some()
        });
        self.unconfirmed
            .retain(|held| now - held.session.at < UNCONFIRMED_AGE);
        self.no_session
            .retain(|(_, at)| now - at < NO_SESSION_INTERVAL);
    }

    /// Removes a remote side from the table and returns it, or returns a new
    /// one that holds nothing.
    /// [`Sessions::hold`] puts it back.
    fn take(&mut self, remote_side: &RemoteSide) -> Held {
        let at = self
            .remote_sides
            .iter()
            .position(|held| held.remote_side == *remote_side);
        match at {
            Some(at) => self.remote_sides.remove(at),
            None => Held {
                remote_side: remote_side.clone(),
                current: None,
                previous: Vec::new(),
                started: None,
                initiated_at: None,
            },
        }
    }

    /// Puts a remote side into the table as the one used last. If that exceeds
    /// a limit, the one used longest ago is forgotten: at the same address, or
    /// else in the whole table.
    fn hold(&mut self, held: Held) {
        let address = held.remote_side.address.clone();
        let same = |held: &Held| held.remote_side.address == address;
        self.remote_sides.push(held);
        let at_address = self.remote_sides.iter().filter(|held| same(held)).count();
        let forgotten = if at_address > REMOTE_SIDES_PER_ADDRESS {
            self.remote_sides.iter().position(same)
        } else {
            (self.remote_sides.len() > REMOTE_SIDES).then_some(0)
        };
        if let Some(at) = forgotten {
            self.remote_sides.remove(at);
        }
    }

    /// Writes a new initiation. Returns `None` if the responder's key produces
    /// a DH result of zero.
    fn start(&mut self, responder: &[u8; 32]) -> Option<Started> {
        let ephemeral = KeyPair::new((self.ephemeral)());
        let mut handshake = Handshake::new(PROLOGUE, responder);
        let message = handshake.write_initiation(&self.own, &ephemeral, responder, &[])?;
        Some(Started {
            initiation: [&[INITIATION], &message[..]].concat(),
            handshake,
            ephemeral,
            at: self.now,
        })
    }

    /// Responds to an initiation. The same initiation again gets the same
    /// response, and changes nothing.
    fn initiation_arrived(&mut self, address: &str, initiation: &[u8]) -> Vec<Output> {
        let mut unconfirmed = self.unconfirmed.iter();
        let response = match unconfirmed.find(|held| held.remote_side.address == address) {
            Some(held) if held.initiation == initiation => Some(held.response.clone()),
            _ => self.respond(address, initiation),
        };
        let Some(payload) = response else {
            return Vec::new();
        };
        let address = address.to_string();
        vec![Output::Payload { address, payload }]
    }

    /// Writes the response to a new initiation, and holds its session as the
    /// unconfirmed one of the address, instead of any other. Returns `None` if
    /// the initiation is refused.
    fn respond(&mut self, address: &str, initiation: &[u8]) -> Option<Vec<u8>> {
        let mut handshake = Handshake::new(PROLOGUE, &self.own.public);
        let (initiator, _) = handshake.read_initiation(&self.own, initiation)?;
        let ephemeral = KeyPair::new((self.ephemeral)());
        let message = handshake.write_response(&ephemeral, &initiator, &[])?;
        let response = [&[RESPONSE], &message[..]].concat();
        let (from_initiator, from_responder) = handshake.split();
        self.unconfirmed
            .retain(|held| held.remote_side.address != address);
        self.unconfirmed.push(Unconfirmed {
            remote_side: RemoteSide {
                address: address.to_string(),
                key: initiator.key,
            },
            initiation: initiation.to_vec(),
            response: response.clone(),
            session: Session::new(from_responder, from_initiator, self.now),
        });
        if self.unconfirmed.len() > UNCONFIRMED {
            self.unconfirmed.remove(0);
        }
        Some(response)
    }

    /// Completes the handshake that the response belongs to. The empty data
    /// message confirms the session at the remote side.
    fn response_arrived(&mut self, address: &str, response: &[u8]) -> Vec<Output> {
        let remote_sides = self.remote_sides.iter_mut();
        for held in remote_sides.filter(|held| held.remote_side.address == address) {
            let completed = held.started.as_ref().and_then(|started| {
                let (handshake, ephemeral) = (&started.handshake, &started.ephemeral);
                handshake.read_response(&self.own, ephemeral, response)
            });
            let Some((handshake, _)) = completed else {
                continue;
            };
            let (from_initiator, from_responder) = handshake.split();
            let mut session = Session::new(from_initiator, from_responder, self.now);
            let payload = session.encrypt(&[], self.now);
            held.started = None;
            held.confirm(session);
            let to = held.remote_side.clone();
            let address = address.to_string();
            return vec![Output::Payload { address, payload }, Output::State { to }];
        }
        Vec::new()
    }

    /// Decrypts a data message under a session with a remote side at the
    /// address, or under the unconfirmed session of the address, which it
    /// confirms.
    fn data_arrived(&mut self, address: &str, message: &[u8]) -> Vec<Output> {
        let remote_sides = self.remote_sides.iter_mut().enumerate();
        for (at, held) in remote_sides.filter(|(_, held)| held.remote_side.address == address) {
            match held.receive(message) {
                Received::NotDecrypted => {}
                Received::Dropped => return Vec::new(),
                Received::Accepted(frame) => {
                    let outputs = decrypted(&held.remote_side, frame);
                    // The remote side used last is the last one in the table.
                    self.remote_sides[at..].rotate_left(1);
                    return outputs;
                }
            }
        }
        let mut unconfirmed = self.unconfirmed.iter_mut().enumerate();
        let held = unconfirmed.find(|(_, held)| held.remote_side.address == address);
        if let Some((at, held)) = held
            && let Received::Accepted(frame) = held.session.incoming.receive(message)
        {
            let confirmed = self.unconfirmed.remove(at);
            let to = confirmed.remote_side;
            let mut held = self.take(&to);
            held.confirm(confirmed.session);
            self.hold(held);
            let mut outputs = decrypted(&to, frame);
            outputs.push(Output::State { to });
            return outputs;
        }
        if self.no_session.len() >= NO_SESSION_ADDRESSES
            || self.no_session.iter().any(|(to, _)| to == address)
        {
            return Vec::new();
        }
        let (address, payload) = (address.to_string(), vec![NO_SESSION]);
        self.no_session.push((address.clone(), self.now));
        vec![Output::Payload { address, payload }]
    }

    /// Doubts the current session of each remote side at the address. Anyone
    /// can send this payload, so nothing is forgotten for it.
    fn no_session_arrived(&mut self, address: &str) -> Vec<Output> {
        let remote_sides = self.remote_sides.iter_mut();
        for held in remote_sides.filter(|held| held.remote_side.address == address) {
            if let Some(session) = &mut held.current {
                session.doubted = true;
            }
        }
        Vec::new()
    }
}

/// Returns the output for a decrypted frame: none for a frame of zero bytes,
/// which only confirms a session.
fn decrypted(from: &RemoteSide, frame: Vec<u8>) -> Vec<Output> {
    if frame.is_empty() {
        return Vec::new();
    }
    let from = from.clone();
    vec![Output::Frame { from, frame }]
}

#[cfg(test)]
mod tests {
    use std::thread;
    use std::time::Duration;

    use super::*;

    #[test]
    fn the_default_clock_returns_the_system_s_time_in_milliseconds() {
        let time = || {
            let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
            time.as_millis() as u64
        };
        let mut alice = Sessions::new(&[1; 32]);
        for _ in 0..2 {
            // The system's time moves on, so a clock that is read only once
            // would be behind. It does not matter if the sleep lasts longer.
            thread::sleep(Duration::from_millis(2));
            let before = time();
            let read = (alice.clock)();
            let after = time();
            assert!(before <= read && read <= after, "{before} {read} {after}");
        }
    }

    /// No test can send that many data messages, so this one sets the counter
    /// of a session to the last value.
    #[test]
    fn by_default_a_session_sends_2_to_the_32_data_messages() {
        let mut alice = Sessions::new(&[1; 32]).clock(|| 0);
        let to_bob = RemoteSide {
            address: "bob".into(),
            key: Sessions::new(&[2; 32]).key(),
        };
        let key = || Key::new(&[7; 32]);
        let mut session = Session::new(key(), key(), 0);
        session.sent = (1 << 32) - 1;
        let mut held = alice.take(&to_bob);
        held.confirm(session);
        alice.hold(held);
        let mut send = || match &alice.send(&to_bob, b"hello")[..] {
            [Output::Payload { payload, .. }] => payload.clone(),
            outputs => panic!("{outputs:?}"),
        };
        assert_eq!(send(), write_data(&key(), (1 << 32) - 1, b"hello"));
        // This frame is dropped, and a new handshake starts.
        assert_eq!(send()[0], INITIATION);
    }
}
