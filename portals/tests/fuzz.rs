// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! Fuzz tests of the code that reads what arrives: `unpack`, `unpack_frame`
//! and `Core::arrive`. The inputs are mutated test cases of the paradigm, and
//! sequences of valid and mutated frames that arrive at one core.
//!
//! Each input is generated from its number alone, and so are the random bits
//! that the core uses during it. So every run is identical, and a test that
//! fails prints the number of the input. The environment variable
//! `PORTALS_FUZZ_INPUTS` sets the number of inputs of each test. The test
//! cases are read from the paradigm's folder, as in `paradigm.rs`.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::{Path, PathBuf};

use portals::{
    Allow, Call, Cbor, Code, Core, Error, Event, Exposed, Json, Packager, limits, pack, unpack,
    unpack_frame,
};
use serde_json::{Value, json};

// ── the inputs ───────────────────────────────────────────────────────────────

thread_local! {
    /// The state of the generator, for the input that this thread runs.
    static STATE: Cell<u64> = const { Cell::new(0) };
}

/// Returns the generator's next number, reduced to one below `limit`. The
/// generator is SplitMix64.
fn random(limit: usize) -> usize {
    let state = STATE.get().wrapping_add(0x9e37_79b9_7f4a_7c15);
    STATE.set(state);
    let mixed = (state ^ (state >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    ((mixed ^ (mixed >> 31)) % limit as u64) as usize
}

/// Replaces the operating system's function of this name in this program: the
/// core gets its random bits from it, for its ids and for the index that a
/// host counts from.
///
/// # Safety
/// `buffer` must point to `length` bytes that can be written.
#[unsafe(no_mangle)]
unsafe extern "C" fn getentropy(buffer: *mut u8, length: usize) -> i32 {
    // SAFETY: guaranteed by the caller.
    unsafe { std::slice::from_raw_parts_mut(buffer, length) }.fill_with(|| random(256) as u8);
    0
}

/// Runs `test` once for each input, `default` times unless the environment
/// variable sets another number. `test` returns whether the input was read, and
/// the inputs must include some that are and some that are not.
fn fuzz(default: usize, test: impl Fn() -> bool) {
    let inputs = std::env::var("PORTALS_FUZZ_INPUTS").map_or(default, |inputs| {
        inputs
            .parse()
            .expect("PORTALS_FUZZ_INPUTS must be a number")
    });
    let mut read = 0;
    for input in 0..inputs {
        STATE.set(input as u64);
        match catch_unwind(AssertUnwindSafe(&test)) {
            Ok(was_read) => read += usize::from(was_read),
            Err(panic) => {
                eprintln!("input {input}");
                resume_unwind(panic);
            }
        }
    }
    println!("{inputs} inputs, {read} read");
    let both = (1..inputs).contains(&read);
    assert!(both || inputs < default, "{read} of {inputs} were read");
}

/// Returns the paradigm's test cases for `part`, `frames` or `payloads`, of
/// these kinds, such as `valid` and `invalid`.
fn cases<const N: usize>(part: &str, kinds: [&str; N]) -> Vec<Value> {
    let folder = std::env::var_os("PARADIGM").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../portals-paradigm"),
        PathBuf::from,
    );
    let file = folder.join("examples.json");
    let text = fs::read_to_string(&file).unwrap_or_else(|error| {
        let at = file.display();
        panic!("{at}: {error}: the tests read the paradigm's folder from the environment variable PARADIGM")
    });
    let examples: Value = serde_json::from_str(&text).unwrap();
    let cases = kinds.map(|kind| {
        let cases = examples[part][kind].as_array().cloned();
        cases.unwrap_or_else(|| panic!("examples.json has no {part} of the kind {kind}"))
    });
    cases.concat()
}

/// Returns the bytes of the test cases that have them: the valid frames, the
/// frames of another version, and the byte strings that are dropped.
fn frames_as_bytes() -> Vec<Vec<u8>> {
    let hex = |digits: &str| {
        (0..digits.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&digits[at..at + 2], 16).unwrap())
            .collect()
    };
    cases("frames", ["valid", "another", "dropped"])
        .iter()
        .map(|case| hex(case["bytes"].as_str().unwrap()))
        .collect()
}

/// Applies one to three mutations to `data`: a flipped bit, a cut, a changed
/// length, inserted bytes, or one of `cases` joined to its end.
fn mutate(data: &mut Vec<u8>, cases: &[Vec<u8>]) {
    for _ in 0..=random(3) {
        let at = random(data.len().max(1));
        match random(5) {
            0 if !data.is_empty() => data[at] ^= 1 << random(8),
            1 => data.truncate(at),
            2 => {
                let lengths = lengths(data);
                if !lengths.is_empty() {
                    let head = &mut data[lengths[random(lengths.len())]];
                    *head = (*head & 0xe0) | random(32) as u8;
                }
            }
            3 => {
                let bytes: Vec<u8> = (0..=random(4)).map(|_| random(256) as u8).collect();
                data.splice(at..at, bytes);
            }
            _ => data.extend(&cases[random(cases.len())]),
        }
    }
}

/// Returns the position of every length in packed data: the heads of its
/// strings, lists and maps, including those inside its byte strings, which hold
/// the entries and the payloads.
fn lengths(data: &[u8]) -> Vec<usize> {
    let (mut found, mut rest) = (Vec::new(), data);
    while let Some(head) = rest.first() {
        let (kind, at) = (head >> 5, data.len() - rest.len());
        if (BYTES..=MAP).contains(&kind) {
            found.push(at);
        }
        // The characters of a text string are skipped. After any other head
        // comes the next one.
        let read = if kind == TEXT {
            string(&mut rest, TEXT).is_some()
        } else {
            number(&mut rest, kind).is_some()
        };
        if !read {
            rest = &data[at + 1..];
        }
    }
    found
}

// ── two readers of a frame, written from the paradigm ────────────────────────

const UINT: u8 = 0;
const BYTES: u8 = 2;
const TEXT: u8 = 3;
const LIST: u8 = 4;
const MAP: u8 = 5;

/// Removes the head of an item of type `kind` from `rest`, and returns its
/// number, which is 1, 2, 3 or 5 bytes long.
fn number(rest: &mut &[u8], kind: u8) -> Option<u32> {
    let (head, after) = rest.split_first()?;
    let (size, first) = match head & 31 {
        small @ 0..24 => (0, u32::from(small)),
        info @ 24..27 => (1 << (info - 24), 0),
        _ => return None,
    };
    let (bytes, after) = after.split_at_checked(size)?;
    if head >> 5 != kind {
        return None;
    }
    *rest = after;
    let shifted = |number, byte: &u8| (number << 8) | u32::from(*byte);
    Some(bytes.iter().fold(first, shifted))
}

/// Removes a string of type `kind` from `rest`, and returns its bytes.
fn string<'a>(rest: &mut &'a [u8], kind: u8) -> Option<&'a [u8]> {
    let mut after = *rest;
    let length = number(&mut after, kind)?;
    let (bytes, after) = after.split_at_checked(length as usize)?;
    *rest = after;
    Some(bytes)
}

/// Returns `text` as an id, or `None` if it is not one (rule 1).
fn id(text: &[u8]) -> Option<String> {
    let valid = (1..=36).contains(&text.len()) && text.iter().all(u8::is_ascii_graphic);
    valid.then(|| String::from_utf8_lossy(text).into_owned())
}

/// The kind of a frame, for a receiver that does not know its connection.
#[derive(Debug, PartialEq, Eq)]
enum Kind {
    /// The ended frame.
    Ended,
    /// A frame with the `sync` 0 whose first entry is the call `@enter` with
    /// the index 1, which begins a connection (rule 3).
    First,
    /// Any other connection frame.
    Other,
    /// A frame of another version (rule 20).
    AnotherVersion,
}

/// A frame's ids and its kind.
#[derive(Debug, PartialEq, Eq)]
struct Frame {
    from: String,
    to: String,
    kind: Kind,
}

/// Reads a frame as bytes, or returns `None` if the bytes are not a frame.
/// Whatever comes after the first entry is not read, and nothing after the ids
/// is read in a frame of another version.
fn read_bytes(mut data: &[u8]) -> Option<Frame> {
    let rest = &mut data;
    let (items, kind) = (number(rest, LIST)?, number(rest, UINT)?);
    let (from, to) = (id(string(rest, TEXT)?)?, id(string(rest, TEXT)?)?);
    let mut first = || {
        let (sync, count) = (number(rest, UINT)?, number(rest, LIST)?);
        let mut entry = string(rest, BYTES)?;
        let parts = number(&mut entry, LIST)?;
        let enters = number(&mut entry, UINT)? == 1 && string(&mut entry, TEXT)? == b"@enter";
        Some(enters && items > 4 && sync == 0 && count > 0 && parts > 1)
    };
    let kind = match kind {
        0 if first() == Some(true) => Kind::First,
        0 => Kind::Other,
        3 => Kind::Ended,
        _ => Kind::AnotherVersion,
    };
    (items > 2).then_some(Frame { from, to, kind })
}

/// Reads a frame as JSON text, or returns `None` if the text is not a frame.
fn read_text(text: &[u8]) -> Option<Frame> {
    let frame: Value = serde_json::from_slice(text).ok()?;
    let read_id = |key: &str| id(frame[key].as_str()?.as_bytes());
    let (from, to) = (read_id("from")?, read_id("to")?);
    let entry = &frame["queue"][0];
    let enters = frame["sync"].as_f64() == Some(0.0)
        && entry["index"].as_f64() == Some(1.0)
        && entry["call"] == "@enter"
        && entry.get("reply").is_none()
        && entry.get("error").is_none();
    let kind = match (frame.get("queue"), frame.get("error")) {
        _ if frame.get("v").is_some() => Kind::AnotherVersion,
        (Some(_), None) if enters => Kind::First,
        (Some(_), None) => Kind::Other,
        (None, Some(_)) => Kind::Ended,
        _ => return None,
    };
    Some(Frame { from, to, kind })
}

// ── one frame ────────────────────────────────────────────────────────────────

/// Handles every call: `read` returns 21, and any other action returns its
/// payload twice.
fn act(call: Call<'_>) -> Result<Vec<u8>, Error> {
    Ok(match call.action {
        "read" => pack(&json!(21)),
        _ => call.payload.repeat(2),
    })
}

/// Exposes `name`. Everyone may call the actions of `sensor`. Of any other
/// name, only 501 may, and only `read`.
fn expose(core: &mut Core, name: &str) -> bool {
    let exposed = Exposed {
        actions: &["read", "double"],
        allow: match name {
            "sensor" => Allow::Everyone,
            _ => Allow::If(Box::new(|who, action| who == 501 && action != "double")),
        },
        ..Exposed::default()
    };
    core.expose(name, exposed, act)
}

/// Passes `data` to a core that exposes `sensor` and has no connection, and
/// checks what the core does with it. `frame` is the frame in `data`, or `None`
/// if there is none.
///
/// A first frame to `sensor` begins a connection, and its visitor gets the
/// reply to `@enter`. Any other connection frame gets the ended frame with
/// `gone` (rule 11). A frame of another version gets the ended frame with
/// `failed` if it is addressed to `sensor`, and nothing is sent for one that is
/// not (rule 20). Nothing is sent for the ended frame (rule 10), or for data
/// that is not a frame (rule 13). No case reports an event, because no
/// connection opens.
fn check_arrival(data: &[u8], frame: Option<&Frame>) {
    let mut core = Core::new().unwrap();
    assert!(expose(&mut core, "sensor"));
    assert_eq!(core.arrive(1, 0, data, false), []);
    core.flush();
    let sent: Vec<Value> = core
        .sent()
        .iter()
        .map(|(_, frame)| Cbor.unpack(frame).unwrap())
        .collect();
    let expected = frame.and_then(|Frame { from, to, kind }| {
        let ended = |code: &str| json!({ "from": to, "to": from, "error": { "code": code } });
        match kind {
            Kind::First if to == "sensor" => {
                // The host counts from a random number.
                let index = sent.first().map(|frame| &frame["queue"][0]["index"]);
                let queue = json!([{ "index": index, "reply": 1 }]);
                Some(json!({ "from": to, "to": from, "sync": 1, "queue": queue }))
            }
            Kind::First | Kind::Other => Some(ended("gone")),
            Kind::AnotherVersion if to == "sensor" => Some(ended("failed")),
            Kind::AnotherVersion | Kind::Ended => None,
        }
    });
    assert_eq!(sent, Vec::from_iter(expected), "{data:02x?}");
}

#[test]
fn a_mutated_value_unpacks_to_exactly_one_value_or_to_nothing() {
    // A frame as bytes is one value too.
    let payloads = cases("payloads", ["valid", "invalid"]);
    let mut cases = frames_as_bytes();
    cases.extend(payloads.iter().map(|case| pack(&case["payload"])));
    fuzz(20_000, || {
        let mut data = cases[random(cases.len())].clone();
        mutate(&mut data, &cases);
        let Some(value) = unpack(&data) else {
            return false;
        };
        // It is the whole input: with one byte less or one byte more, there is
        // no value.
        assert_eq!(unpack(&data[..data.len() - 1]), None, "{data:02x?}");
        assert_eq!(unpack(&[&data[..], &[0]].concat()), None, "{data:02x?}");
        // What was unpacked can be packed, and the bytes stay the same from
        // then on.
        let packed = pack(&value);
        let again = unpack(&packed).map(|value| pack(&value));
        assert_eq!(again, Some(packed), "{data:02x?}");
        true
    });
}

#[test]
fn mutated_text_unpacks_only_if_it_is_a_frame_and_begins_a_connection_only_if_it_is_a_first_frame()
{
    let cases = cases("frames", ["valid", "invalid"]);
    let cases: Vec<Vec<u8>> = cases
        .iter()
        .map(|case| Json.pack(&case["frame"]).unwrap())
        .collect();
    fuzz(10_000, || {
        let mut text = cases[random(cases.len())].clone();
        mutate(&mut text, &cases);
        let shown = String::from_utf8_lossy(&text);
        // `Json` unpacks what serde_json reads as one value.
        let value = serde_json::from_slice(&text).ok();
        assert_eq!(Json.unpack(&text), value, "{shown}");
        let (frame, expected) = (unpack_frame(&Json, &text), read_text(&text));
        // serde_json rejects text with a number that a 64-bit float cannot
        // hold. The library reads that text: a payload with such a number is
        // not a value, and such a `sync` or index is a part of the frame that
        // cannot be read.
        if let Err(error) = serde_json::from_slice::<Value>(&text)
            && error.to_string().starts_with("number out of range")
        {
            return false;
        }
        assert_eq!(frame.is_some(), expected.is_some(), "{shown}");
        if let Some(frame) = &frame {
            assert_eq!(read_bytes(frame), expected, "{shown}");
            check_arrival(frame, expected.as_ref());
        }
        frame.is_some()
    });
}

#[test]
fn mutated_bytes_begin_a_connection_only_if_they_are_a_first_frame() {
    let cases = frames_as_bytes();
    fuzz(10_000, || {
        let mut data = cases[random(cases.len())].clone();
        mutate(&mut data, &cases);
        let frame = read_bytes(&data);
        // `Cbor` passes any data on, and the core drops what is not a frame.
        assert_eq!(unpack_frame(&Cbor, &data).as_ref(), Some(&data));
        check_arrival(&data, frame.as_ref());
        if let Some(unpacked) = Cbor.unpack(&data) {
            let text = Json.pack(&unpacked).unwrap();
            assert_eq!(read_text(&text), frame, "{data:02x?}");
        }
        frame.is_some()
    });
}

/// The first frame of a connection from `a1` to `sensor`:
/// `[0, "a1", "sensor", 0, [<[1, "@enter"]>]]`.
const FIRST: &[u8] = b"\x85\x00\x62a1\x66sensor\x00\x81\x49\x82\x01\x66@enter";

/// Asserts that a core handles `data` as a connection frame from `a1` that does
/// not begin a connection.
fn check_not_a_first_frame(data: &[u8]) {
    let (from, to) = ("a1".to_string(), "sensor".to_string());
    let kind = Kind::Other;
    check_arrival(data, Some(&Frame { from, to, kind }));
}

#[test]
fn an_entry_whose_list_ends_before_the_name_is_not_a_call() {
    for items in 0..2 {
        let mut data = FIRST.to_vec();
        data[15] = LIST << 5 | items;
        check_not_a_first_frame(&data);
    }
}

#[test]
fn an_entry_whose_list_ends_before_the_name_ends_an_open_connection_with_failed() {
    let mut core = Core::new().unwrap();
    assert!(expose(&mut core, "sensor"));
    core.arrive(1, 0, FIRST, false);
    core.flush();
    let admitted = Cbor.unpack(&core.sent()[0].1).unwrap();
    let sync = &admitted["queue"][0]["index"];
    let call = json!({ "index": 2, "call": "read" });
    let frame = json!({ "from": "a1", "to": "sensor", "sync": sync, "queue": [call] });
    // The entry is at the end: 82 02 64 72656164. It becomes 81 02 64 72656164.
    let mut data = Cbor.pack(&frame).unwrap();
    let list = data.len() - 7;
    assert_eq!(data[list..], *b"\x82\x02\x64read");
    data[list] = 0x81;
    // It is the next entry, and cannot be read (rule 15).
    let events = core.arrive(1, 0, &data, false);
    core.flush();
    let sent = Cbor.unpack(&core.sent()[0].1).unwrap();
    let ended = json!({ "from": "sensor", "to": "a1", "error": { "code": "failed" } });
    assert_eq!(sent, ended, "{events:?}");
}

#[test]
fn a_first_frame_cut_anywhere_after_its_ids_gets_the_ended_frame() {
    for length in 12..FIRST.len() {
        check_not_a_first_frame(&FIRST[..length]);
    }
}

// ── sequences of frames ──────────────────────────────────────────────────────

/// The state of a connection, as the methods and the events of its core report
/// it.
#[derive(Debug, PartialEq, Eq)]
enum State {
    /// A visit of this side that the host has not accepted.
    Entering,
    /// A visit of this side that is open.
    Visit,
    /// An open connection of a visitor: the name it entered, and who it is.
    Visitor(String, u32),
    Ended,
}

/// One of the two cores of a sequence.
struct Side {
    core: Core,
    /// The names it exposes.
    exposed: BTreeSet<&'static str>,
    /// Every connection it has reported, keyed by its number.
    connections: BTreeMap<u32, State>,
    /// The connection and the index of each call that has no reply yet.
    calls: BTreeSet<(u32, u32)>,
    /// How many connections have opened.
    opened: usize,
}

impl Side {
    /// Creates a core that exposes `sensor`.
    fn new() -> Side {
        let mut core = Core::new().unwrap();
        assert!(expose(&mut core, "sensor"));
        Side {
            core,
            exposed: BTreeSet::from(["sensor"]),
            connections: BTreeMap::new(),
            calls: BTreeSet::new(),
            opened: 0,
        }
    }

    /// Flushes the core, and returns the frames that it sent on link 1.
    fn sent(&mut self) -> Vec<Vec<u8>> {
        self.core.flush();
        let sent = self.core.sent().into_iter();
        sent.filter(|(link, _)| *link == 1)
            .map(|(_, frame)| frame)
            .collect()
    }

    /// Checks events against the connections: a connection opens once, only an
    /// open connection reports a reply, once for each call of this side, and a
    /// connection that ends was open or was a visit of this side. Nothing is
    /// reported for a connection that has ended.
    fn check(&mut self, events: Vec<Event>) {
        for event in events {
            let (connection, state) = match &event {
                Event::Open {
                    connection,
                    name,
                    who,
                } => match self.connections.get(connection) {
                    Some(State::Entering) => (connection, State::Visit),
                    None if self.exposed.contains(name.as_str()) => {
                        (connection, State::Visitor(name.clone(), *who))
                    }
                    state => panic!("{state:?}: {event:?}"),
                },
                Event::Close {
                    connection,
                    name,
                    who,
                    ..
                } => match self.connections.get(connection) {
                    Some(State::Entering | State::Visit) => (connection, State::Ended),
                    Some(State::Visitor(entered, sender)) if (entered, sender) == (name, who) => {
                        (connection, State::Ended)
                    }
                    state => panic!("{state:?}: {event:?}"),
                },
                Event::Reply {
                    connection, index, ..
                } => match self.connections.get(connection) {
                    Some(State::Visit | State::Visitor(..))
                        if self.calls.remove(&(*connection, *index)) =>
                    {
                        continue;
                    }
                    state => panic!("{state:?}: {event:?}"),
                },
            };
            self.opened += usize::from(state != State::Ended);
            self.connections.insert(*connection, state);
        }
    }

    /// Opens a visit to `name`, if a slot is free.
    fn open(&mut self, name: &str, link: u32) {
        if let Some(visit) = self.core.open_with(name, link, act) {
            assert_eq!(self.connections.insert(visit, State::Entering), None);
        }
    }

    /// Ends a connection from this side.
    fn close(&mut self, connection: u32) {
        self.core.close(connection);
        self.connections.insert(connection, State::Ended);
    }

    /// Makes room for a new visitor if every slot is in use. Eight ticks are
    /// enough if a visitor holds a slot: it is quiet then, and gives up its slot
    /// to the new one. Visits of this side keep their slots, so one of them ends
    /// if there is no visitor.
    fn make_room(&mut self) {
        let live = self.connections.iter();
        let live: Vec<_> = live.filter(|(_, state)| **state != State::Ended).collect();
        if live.len() < limits().connections {
            return;
        }
        let hosts = live
            .iter()
            .any(|(_, state)| matches!(state, State::Visitor(..)));
        let visit = *live[0].0;
        (0..8).for_each(|_| self.core.tick());
        if !hosts {
            self.close(visit);
        }
    }

    /// Calls a method of the core, chosen at random, on a name or on a
    /// connection chosen at random.
    fn step(&mut self) {
        let name = ["sensor", "lamp"][random(2)];
        let known: Vec<u32> = self.connections.keys().copied().collect();
        let connection = known.get(random(known.len().max(1))).copied();
        match (random(8), connection) {
            // After eight ticks, a visitor that has sent nothing is quiet.
            (0, _) => (0..=random(9)).for_each(|_| self.core.tick()),
            (1, _) => self.core.flush(),
            // At times, visits on a link that carries nothing use every slot.
            (2, _) if random(8) == 0 => {
                (0..limits().connections).for_each(|_| self.open(name, 2));
            }
            (2, _) => self.open(name, 1),
            (3, Some(connection)) => self.close(connection),
            (4, _) => assert_eq!(expose(&mut self.core, name), self.exposed.insert(name)),
            (5, _) => {
                self.core.unexpose(name);
                self.exposed.remove(name);
                for state in self.connections.values_mut() {
                    if matches!(state, State::Visitor(entered, _) if entered == name) {
                        *state = State::Ended;
                    }
                }
            }
            (6, _) if random(4) == 0 => {
                let events = self.core.link_ended(1 + random(2) as u32, "the link ended");
                self.check(events);
            }
            (_, Some(connection)) => {
                // A queue does not hold two payloads of 40,000 bytes. What
                // `double` returns for 32,747 bytes fits in a queue, but not
                // in a frame.
                let size = [0, 10, 32_747, 40_000][random(4)];
                let payload = pack(&json!("a".repeat(size)));
                let action = ["read", "double", "@describe", "@enter", "nothing", ""][random(6)];
                let index = self.core.call(connection, action, Some(&payload));
                self.calls.extend(index.map(|index| (connection, index)));
            }
            _ => {}
        }
    }
}

/// Checks that a new visitor can enter `sensor`, and gets a reply to a call.
fn check_new_visitor(host: &mut Side) {
    let mut visitor = Core::new().unwrap();
    let connection = visitor.open("sensor", 1).unwrap();
    let mut index = None;
    // The first exchange admits the visitor, and the second carries its call
    // and the reply.
    for _ in 0..2 {
        visitor.flush();
        for (_, frame) in visitor.sent() {
            let events = host.core.arrive(3, 503, &frame, false);
            host.check(events);
        }
        host.core.flush();
        let sent = host.core.sent().into_iter();
        for (_, frame) in sent.filter(|(link, _)| *link == 3) {
            for event in visitor.arrive(1, 0, &frame, false) {
                match event {
                    Event::Open { .. } => index = visitor.call(connection, "read", None),
                    Event::Reply {
                        index: replied,
                        answer,
                        ..
                    } => {
                        assert_eq!((Some(replied), answer), (index, Ok(Some(pack(&json!(21))))));
                        return;
                    }
                    Event::Close { error, .. } => panic!("the new visitor was rejected: {error}"),
                }
            }
        }
    }
    panic!("the new visitor got no reply");
}

#[test]
fn after_any_sequence_of_frames_the_events_are_consistent_and_a_new_visitor_gets_a_reply() {
    let cases = frames_as_bytes();
    fuzz(5_000, || {
        // The other core sends the valid frames, as a visitor of this one and
        // as its host.
        let (mut this, mut other) = (Side::new(), Side::new());
        other.open("sensor", 1);
        let mut on_the_way = Vec::new();
        for _ in 0..2 + random(7) {
            (0..random(3)).for_each(|_| this.step());
            other.step();
            for frame in this.sent() {
                // A core sends only frames of version 1.
                let kind = read_bytes(&frame).map(|frame| frame.kind);
                assert!(!matches!(kind, None | Some(Kind::AnotherVersion)));
                let events = other.core.arrive(1, 0, &frame, false);
                other.check(events);
            }
            // After a tick, the other core resends what is not acknowledged,
            // so a valid frame can follow its mutated copy.
            other.core.tick();
            on_the_way.extend(other.sent());
            let mut frame = match on_the_way.pop() {
                Some(frame) if random(8) > 0 => frame,
                _ => cases[random(cases.len())].clone(),
            };
            if random(3) == 0 {
                mutate(&mut frame, &cases);
            }
            // The second byte of a frame is its first item. With a 4, the frame
            // is of another version.
            if random(16) == 0
                && let Some(item) = frame.get_mut(1)
            {
                *item = 4;
            }
            let who = [501, 502][usize::from(random(8) == 0)];
            let events = this.core.arrive(1, who, &frame, false);
            if read_bytes(&frame).is_some_and(|frame| frame.kind == Kind::AnotherVersion) {
                // It ends its connection with failed, and causes no other event
                // (rule 20).
                let as_required = match &events[..] {
                    [] => true,
                    [Event::Close { error, .. }] => error.code == Code::Failed,
                    _ => false,
                };
                assert!(as_required, "{events:?}");
            }
            this.check(events);
        }
        // A new visitor needs the name, and a slot.
        if this.exposed.insert("sensor") {
            assert!(expose(&mut this.core, "sensor"));
        }
        this.make_room();
        let opened = this.opened;
        check_new_visitor(&mut this);
        opened > 0
    });
}

#[test]
fn a_core_gets_the_same_random_bits_each_time_an_input_runs() {
    let first_frame = |input| {
        STATE.set(input);
        let mut core = Core::new().unwrap();
        core.open("sensor", 1).unwrap();
        core.flush();
        core.sent()
    };
    assert_eq!(first_frame(1), first_frame(1));
    assert_ne!(first_frame(1), first_frame(2));
}
