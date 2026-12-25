// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! Lists and maps inside each other, in the readers, in the packagers, and in
//! the calls between two portals: at each limit, one level above it, and as
//! deep as the largest frame allows. A function that calls itself for each
//! level overflows the stack of a test's thread with the deepest ones, and a
//! stack overflow ends the whole test program.

use std::collections::VecDeque;
use std::sync::mpsc::{self, TryRecvError};
use std::thread;
use std::time::Duration;

use portals::{
    Allow, Arrived, Call, Cbor, Core, Error, Ether, Event, Exposed, Exposing, Json, LocalEther,
    MAX_DEPTH, Opening, Packager, Portal, limits, pack, unpack, unpack_frame, unpack_within,
};
use serde_json::{Value, json};

/// How many levels of lists and maps `unpack` reads in a value, and a portal by
/// default.
const DEFAULT: usize = 64;
/// How many levels the text that `Json` unpacks can have, and a frame that a
/// custom packager unpacked. A frame has 3 of them around a payload.
const UNPACKED: usize = MAX_DEPTH + 64;
/// More levels than the stack of a test's thread has space for, if a function
/// calls itself for each one.
const DEEP: usize = 100_000;
/// How a frame ends whose last payload could not be converted from text: a byte
/// string with the byte FF.
const NOT_A_VALUE: &[u8] = b"\x41\xff";
/// The error of a call whose payload or result arrived and cannot be read.
const UNREADABLE: &str = "failed: the received bytes are not exactly one readable value";
/// The timeout of every call through a portal.
const TIMEOUT: Duration = Duration::from_secs(5);
/// The longest that one iteration of a loop waits.
const TURN: Duration = Duration::from_millis(5);

/// Lists inside each other, or maps inside each other, each under an empty key.
#[derive(Clone, Copy, Debug)]
enum Nested {
    Lists,
    Maps,
}

impl Nested {
    /// Returns `levels` levels as bytes: one byte for each list, two for each
    /// map.
    fn bytes(self, levels: usize) -> Vec<u8> {
        match self {
            Nested::Lists => [vec![0x81; levels - 1], vec![0x80]].concat(),
            Nested::Maps => [b"\xa1\x60".repeat(levels - 1), vec![0xa0]].concat(),
        }
    }

    /// Returns `levels` levels as JSON text: two characters for each list, five
    /// for each map.
    fn text(self, levels: usize) -> String {
        let (open, innermost, close) = match self {
            Nested::Lists => ("[", "[]", "]"),
            Nested::Maps => (r#"{"":"#, "{}", "}"),
        };
        open.repeat(levels - 1) + innermost + &close.repeat(levels - 1)
    }

    /// Returns `levels` levels as a value.
    fn value(self, levels: usize) -> Value {
        let (empty, around): (Value, fn(Value) -> Value) = match self {
            Nested::Lists => (json!([]), |inner| Value::Array(vec![inner])),
            Nested::Maps => (json!({}), |inner| {
                Value::Object([(String::new(), inner)].into_iter().collect())
            }),
        };
        (1..levels).fold(empty, |inner, _| around(inner))
    }
}

/// Drops a value that is nested deep. serde_json calls itself for each level
/// when it drops one.
fn take_apart(mut value: Value) {
    while let Some(inner) = match value {
        Value::Array(mut items) => items.pop(),
        Value::Object(members) => members.into_iter().next().map(|(_, member)| member),
        _ => None,
    } {
        value = inner;
    }
}

/// Returns the largest number of levels, up to `most`, for which `fits` returns
/// true.
fn deepest(most: usize, fits: impl FnMut(&usize) -> bool) -> usize {
    (1..=most).rev().find(fits).unwrap()
}

/// A visitor of `sensor`, whose action `return payload` returns its payload.
struct Visitor<H> {
    core: Core,
    visit: u32,
    /// Passes a frame to the host, and returns the frames that the host sends
    /// in return.
    host: H,
}

impl<H: FnMut(&[u8]) -> Vec<Vec<u8>>> Visitor<H> {
    /// Enters `sensor`.
    fn new(host: H) -> Visitor<H> {
        let mut core = Core::new().unwrap();
        let visit = core.open("sensor", 1).unwrap();
        let mut visitor = Visitor { core, visit, host };
        let opened = visitor.exchange();
        assert!(matches!(opened[..], [Event::Open { .. }]), "{opened:?}");
        visitor.exchange();
        visitor
    }

    /// Passes what the visitor sends to the host, and what the host sends in
    /// return to the visitor. Returns the visitor's events.
    fn exchange(&mut self) -> Vec<Event> {
        self.core.flush();
        let sent = self.core.sent();
        let returned: Vec<_> = sent
            .iter()
            .flat_map(|(_, sent)| (self.host)(sent))
            .collect();
        let arrive = |frame: &Vec<u8>| self.core.arrive(1, 0, frame, false);
        returned.iter().flat_map(arrive).collect()
    }

    /// Queues a call of the action. Returns false if `payload` does not fit in
    /// a frame.
    fn call(&mut self, payload: &[u8]) -> bool {
        let index = self.core.call(self.visit, "return payload", Some(payload));
        index.is_some()
    }

    /// Returns the result of the call that is queued.
    fn result(&mut self) -> Result<Option<Vec<u8>>, Error> {
        match self.exchange().pop() {
            Some(Event::Reply { answer, .. }) => answer,
            event => panic!("{event:?}"),
        }
    }
}

#[test]
fn the_deepest_payload_that_fits_in_a_frame_comes_back_from_an_action_of_a_core() {
    for (nested, size, at_least) in [(Nested::Lists, 1, 65_400), (Nested::Maps, 2, 32_700)] {
        let mut host = Core::new().unwrap();
        let sensor = Exposed {
            actions: &["return payload"],
            allow: Allow::Everyone,
            ..Exposed::default()
        };
        assert!(host.expose("sensor", sensor, |call| Ok(call.payload.to_vec())));
        let mut visitor = Visitor::new(|frame: &[u8]| {
            host.arrive(1, 501, frame, false);
            host.flush();
            let sent = host.sent().into_iter();
            sent.map(|(_, frame)| frame).collect()
        });
        let fits = |levels: &usize| visitor.call(&nested.bytes(*levels));
        let levels = deepest(limits().frame / size, fits);
        println!("{nested:?}: {levels} levels fit in a frame of bytes");
        assert!(levels > at_least, "{levels}");
        let result = visitor.result();
        assert!(result == Ok(Some(nested.bytes(levels))), "{nested:?}");
    }
}

#[test]
fn a_portal_replies_failed_to_the_deepest_payload_that_fits_and_keeps_running() {
    for (nested, size) in [(Nested::Lists, 1), (Nested::Maps, 2)] {
        let mut medium = LocalEther::new();
        let mut end = medium.peer(501);
        let mut host = Portal::new(medium);
        let sensor = Exposing::new("sensor")
            .allow(Allow::Everyone)
            .action("return payload", |payload, _| Ok(payload));
        host.expose(sensor).unwrap();
        let mut visitor = Visitor::new(|frame: &[u8]| {
            end.send(1, frame);
            host.step(Duration::ZERO);
            let arrived = std::iter::from_fn(|| match end.poll(Duration::ZERO) {
                Arrived::Frame { frame, .. } => Some(frame),
                _ => None,
            });
            arrived.collect()
        });
        // The call that fits is the one that is queued.
        let levels = deepest(limits().frame / size, |levels| {
            visitor.call(&nested.bytes(*levels))
        });
        assert_eq!(visitor.result().unwrap_err().to_string(), UNREADABLE);
        for levels in [DEFAULT + 1, 300, 1_000, levels] {
            assert!(visitor.call(&nested.bytes(levels)));
            assert_eq!(visitor.result().unwrap_err().to_string(), UNREADABLE);
            assert!(visitor.call(&nested.bytes(DEFAULT)));
            assert_eq!(visitor.result(), Ok(Some(nested.bytes(DEFAULT))));
        }
    }
}

/// An ether whose other side is a core. The frames that the core sends in
/// return for a frame arrive one after another.
struct CoreEther {
    core: Core,
    returned: VecDeque<Vec<u8>>,
}

impl Ether for CoreEther {
    fn send(&mut self, _link: u32, frame: &[u8]) {
        self.core.arrive(1, 501, frame, false);
        self.core.flush();
        let sent = self.core.sent().into_iter();
        self.returned.extend(sent.map(|(_, frame)| frame));
    }

    fn poll(&mut self, wait: Duration) -> Arrived {
        let Some(frame) = self.returned.pop_front() else {
            thread::sleep(wait);
            return Arrived::Nothing;
        };
        Arrived::Frame {
            link: 1,
            who: 0,
            frame,
        }
    }
}

#[test]
fn a_result_nested_too_deep_that_arrives_as_bytes_fails_its_call_and_the_next_call_succeeds() {
    for nested in [Nested::Lists, Nested::Maps] {
        let mut core = Core::new().unwrap();
        let sensor = Exposed {
            actions: &["levels"],
            allow: Allow::Everyone,
            ..Exposed::default()
        };
        // It returns as many levels as the number in its payload.
        let act = move |call: Call| {
            let levels = unpack(call.payload).unwrap().as_u64().unwrap();
            Ok(nested.bytes(levels as usize))
        };
        assert!(core.expose("sensor", sensor, act));
        let returned = VecDeque::new();
        let mut alice = Portal::new(CoreEther { core, returned });
        let sensor = alice.open("sensor").unwrap();
        let mut read = |levels: usize| {
            let result = alice.call_within(sensor, "levels", Some(json!(levels)), TIMEOUT);
            result.map_err(|error| error.to_string())
        };
        for levels in [DEFAULT + 1, 300, 1_000, 30_000] {
            assert_eq!(read(levels), Err(UNREADABLE.to_string()), "{levels}");
            assert_eq!(read(DEFAULT), Ok(Some(nested.value(DEFAULT))));
        }
    }
}

#[test]
fn unpack_reads_64_levels_and_unpack_within_up_to_its_limit_from_1_to_the_maximum() {
    for nested in [Nested::Lists, Nested::Maps] {
        assert!(unpack(&nested.bytes(DEFAULT)).is_some());
        assert_eq!(unpack(&nested.bytes(DEFAULT + 1)), None);
        assert_eq!(unpack(&nested.bytes(limits().frame)), None);
        for levels in [1, 4, MAX_DEPTH] {
            let value = unpack_within(&nested.bytes(levels), levels).unwrap();
            assert_eq!(value, nested.value(levels));
            assert_eq!(pack(&value), nested.bytes(levels));
            assert_eq!(unpack_within(&nested.bytes(levels + 1), levels), None);
        }
    }
    for levels in [0, MAX_DEPTH + 1] {
        assert_eq!(unpack_within(&pack(&json!(21)), levels), None);
    }
}

#[test]
fn as_text_a_payload_is_converted_up_to_the_maximum_depth_and_the_deepest_that_fits_is_no_frame() {
    let frame = |payload: String| {
        format!(
            r#"{{"from":"a1","to":"sensor","sync":1,"queue":[{{"index":2,"call":"read","payload":{payload}}}]}}"#
        )
    };
    for (nested, size) in [(Nested::Lists, 2), (Nested::Maps, 5)] {
        let as_bytes = |levels| unpack_frame(&Json, frame(nested.text(levels)).as_bytes());
        let whole = Cbor.unpack(&as_bytes(MAX_DEPTH).unwrap()).unwrap();
        assert_eq!(whole["queue"][0]["payload"], nested.value(MAX_DEPTH));
        // A payload that is nested deeper becomes the byte FF, which is not a
        // value. A frame has 3 levels around it, and text nested deeper than
        // 1,024 levels is not a frame.
        for levels in [MAX_DEPTH + 1, 1_021] {
            assert!(as_bytes(levels).unwrap().ends_with(NOT_A_VALUE));
        }
        assert_eq!(unpack(b"\xff"), None);
        assert_eq!(as_bytes(1_022), None);
        let unpacked = |levels| Json.unpack(frame(nested.text(levels)).as_bytes());
        assert!(unpacked(UNPACKED - 3).is_some());
        assert_eq!(unpacked(UNPACKED - 2), None);
        let fits = |levels: &usize| frame(nested.text(*levels)).len() <= limits().frame;
        let levels = deepest(limits().frame / size, fits);
        println!("{nested:?}: {levels} levels fit in a frame of text");
        assert_eq!(as_bytes(levels), None);
        assert_eq!(unpacked(levels), None);
    }
}

#[test]
fn only_an_open_bracket_outside_a_string_is_a_level_of_text() {
    // An escaped quote does not end the string.
    let in_a_string = json!(r#""[{"#.repeat(4 * UNPACKED));
    let next_to_each_other = Value::Array(vec![json!([{}]); UNPACKED]);
    for value in [in_a_string, next_to_each_other] {
        let text = Json.pack(&value).unwrap();
        assert_eq!(Json.unpack(&text), Some(value));
    }
    // After an escaped backslash, the quote ends the string.
    let text = |levels| format!(r#"["]\\",{}]"#, Nested::Lists.text(levels));
    assert!(Json.unpack(text(UNPACKED - 1).as_bytes()).is_some());
    assert_eq!(Json.unpack(text(UNPACKED).as_bytes()), None);
}

#[test]
fn a_value_of_the_application_packs_however_deep_it_is_nested() {
    for nested in [Nested::Lists, Nested::Maps] {
        let value = nested.value(DEEP);
        assert!(pack(&value) == nested.bytes(DEEP), "{nested:?}");
        take_apart(value);
    }
}

/// Returns a frame with a call of `read` that carries `payload`.
fn frame_with(payload: Value) -> Value {
    let call = json!({ "index": 2, "call": "read" });
    let mut frame = json!({ "from": "a1", "to": "sensor", "sync": 1, "queue": [call] });
    frame["queue"][0]["payload"] = payload;
    frame
}

#[test]
fn json_and_cbor_pack_a_payload_of_the_maximum_depth_and_none_that_is_deeper() {
    for nested in [Nested::Lists, Nested::Maps] {
        let whole = frame_with(nested.value(MAX_DEPTH));
        for packed in [
            Json.pack(&whole).map(|text| Json.unpack(&text)),
            Cbor.pack(&whole).map(|bytes| Cbor.unpack(&bytes)),
        ] {
            assert_eq!(packed, Some(Some(whole.clone())), "{nested:?}");
        }
        assert!(Json.pack(&nested.value(MAX_DEPTH)).is_some());
        for levels in [MAX_DEPTH + 1, DEEP] {
            let mut frame = frame_with(nested.value(levels));
            assert_eq!(Json.pack(&frame), None);
            assert_eq!(Cbor.pack(&frame), None);
            let value = frame["queue"][0]["payload"].take();
            assert_eq!(Json.pack(&value), None);
            take_apart(value);
        }
    }
}

#[test]
fn half_of_the_default_stack_of_a_thread_is_enough_to_read_and_pack_the_maximum_depth() {
    let work = || {
        for nested in [Nested::Lists, Nested::Maps] {
            let value = unpack_within(&nested.bytes(MAX_DEPTH), MAX_DEPTH).unwrap();
            assert_eq!(pack(&value), nested.bytes(MAX_DEPTH));
            let frame = frame_with(value);
            for packager in [&Json as &dyn Packager, &Cbor] {
                let packed = packager.pack(&frame).unwrap();
                assert!(packager.unpack(&packed).unwrap() == frame);
            }
        }
    };
    // The default is 2 MB.
    let thread = thread::Builder::new().stack_size(1 << 20).spawn(work);
    thread.unwrap().join().unwrap();
}

/// A packager outside the crate. Its data is one byte for each level of the
/// payload in its only frame.
struct Levels(Nested);

impl Packager for Levels {
    fn pack(&self, _frame: &Value) -> Option<Vec<u8>> {
        None
    }

    fn unpack(&self, data: &[u8]) -> Option<Value> {
        Some(frame_with(self.0.value(data.len())))
    }
}

#[test]
fn a_payload_above_the_maximum_depth_from_a_custom_packager_is_converted_like_one_from_text() {
    for nested in [Nested::Lists, Nested::Maps] {
        let bytes = |levels| unpack_frame(&Levels(nested), &vec![0; levels]);
        assert!(Cbor.unpack(&bytes(MAX_DEPTH).unwrap()).is_some());
        // The core accepts the entry, and only its call fails.
        for levels in [MAX_DEPTH + 1, 300, UNPACKED - 3] {
            assert!(bytes(levels).unwrap().ends_with(NOT_A_VALUE));
        }
        assert_eq!(bytes(UNPACKED - 2), None);
    }
    // Writing this one as text level by level would overflow the stack in a
    // build without optimisation. Dropping it does not.
    assert_eq!(unpack_frame(&Levels(Nested::Lists), &[0; 4_000]), None);
}

#[test]
fn a_byte_string_is_read_as_a_list_so_it_is_one_more_level() {
    let inside = |levels: usize| [vec![0x81; levels], vec![0x42, 1, 2]].concat();
    assert!(unpack(&inside(DEFAULT - 1)).is_some());
    assert_eq!(unpack(&inside(DEFAULT)), None);
}

/// Returns the result of `work`. In the meantime, `other` runs its loop on a
/// separate thread.
fn while_running<T>(other: &mut Portal<LocalEther>, work: impl FnOnce() -> T) -> T {
    let (working, done) = mpsc::channel::<()>();
    thread::scope(|scope| {
        // It is dropped when `work` returns or panics, and the loop ends.
        let _working = working;
        scope.spawn(move || {
            while done.try_recv() == Err(TryRecvError::Empty) {
                other.step(TURN);
            }
        });
        work()
    })
}

/// Makes calls from `caller`, whose limit is `limits[0]`, to a side whose limit
/// is `limits[1]`. Asserts that a payload and a result pass up to the lower
/// limit, and that one level more fails only its call.
fn check_calls(caller: &mut Portal<LocalEther>, connection: u32, limits: [usize; 2]) {
    let [limit, other_limit] = limits;
    let lower = limit.min(other_limit);
    // A side does not send a value that is nested deeper than its own limit, and
    // does not read one that the other side sent.
    let refused = |value: &str, sender_limit: usize| {
        if sender_limit > lower {
            UNREADABLE.to_string()
        } else {
            format!("failed: the {value} is nested deeper than {lower} levels")
        }
    };
    for nested in [Nested::Lists, Nested::Maps] {
        let passes = ("echo", lower, Ok(Some(nested.value(lower))));
        for (action, levels, expected) in [
            passes.clone(),
            ("echo", lower + 1, Err(refused("payload", limit))),
            passes.clone(),
            ("wrap", lower, Err(refused("result", other_limit))),
            passes,
        ] {
            let payload = Some(nested.value(levels));
            let result = caller.call_within(connection, action, payload, TIMEOUT);
            let result = result.map_err(|error| error.to_string());
            assert_eq!(result, expected, "{action}, {limit} and {other_limit}");
        }
    }
}

/// Makes calls between a host and a visitor with these limits, or with the
/// default one for `None`, in both directions, with each built-in packager.
fn check_limits(host_limit: Option<usize>, visitor_limit: Option<usize>) {
    // Each side provides two actions: `echo` returns its payload, and `wrap`
    // returns it inside a list, which is one more level.
    let echo = |payload: Option<Value>| Ok(payload);
    let wrap = |payload: Option<Value>| Ok(payload.map(|value| Value::Array(vec![value])));
    for json_link in [false, true] {
        let portal = |ether, limit: Option<usize>| {
            let mut portal = Portal::new(ether);
            if json_link {
                portal = portal.packager(Json);
            }
            match limit {
                Some(levels) => portal.max_depth(levels),
                None => portal,
            }
        };
        let mut medium = LocalEther::new();
        let mut alice = portal(medium.peer(501), visitor_limit);
        let mut host = portal(medium, host_limit);
        let (opened, came) = mpsc::channel();
        let sensor = Exposing::new("sensor")
            .allow(Allow::Everyone)
            .action("echo", move |payload, _| echo(payload))
            .action("wrap", move |payload, _| wrap(payload))
            .on_open(move |visitor| opened.send(visitor.connection).unwrap());
        host.expose(sensor).unwrap();
        let entering = Opening::new("sensor")
            .action("echo", echo)
            .action("wrap", wrap);
        let sensor = while_running(&mut host, || alice.open(entering)).unwrap();
        let [hosts, visitors] = [host_limit, visitor_limit].map(|limit| limit.unwrap_or(DEFAULT));
        while_running(&mut host, || {
            check_calls(&mut alice, sensor, [visitors, hosts])
        });
        let visitor = came.try_recv().unwrap();
        while_running(&mut alice, || {
            check_calls(&mut host, visitor, [hosts, visitors])
        });
    }
}

#[test]
fn by_default_a_value_of_64_levels_passes_between_two_portals_and_one_of_65_fails_only_its_call() {
    check_limits(None, None);
}

#[test]
fn with_a_limit_a_value_passes_up_to_it_and_one_level_more_fails_only_its_call() {
    for levels in [1, 4, MAX_DEPTH] {
        check_limits(Some(levels), Some(levels));
    }
}

#[test]
fn between_two_limits_a_value_passes_up_to_the_lower_one_and_a_deeper_one_fails_only_its_call() {
    check_limits(Some(4), Some(MAX_DEPTH));
    check_limits(Some(MAX_DEPTH), Some(4));
}
