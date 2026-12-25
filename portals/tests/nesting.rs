// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! Lists and maps nested as deep as the largest frame allows, in the readers
//! and in an action that returns its payload. A function that calls itself for
//! each level overflows the stack of a test's thread with them, and a stack
//! overflow ends the whole test program.

use std::thread;
use std::time::Duration;

use portals::{
    Allow, Arrived, Cbor, Core, Error, Ether, Event, Exposed, Exposing, Json, LocalEther, Packager,
    Portal, limits, pack, unpack, unpack_frame,
};
use serde_json::{Value, json};

/// How many levels of lists and maps the library reads in a value.
const READ: usize = 64;
/// More levels than the stack of a test's thread has space for, if a function
/// calls itself for each one.
const DEEP: usize = 100_000;
/// How a frame ends whose last payload could not be converted from text: a byte
/// string with the byte FF.
const NOT_A_VALUE: &[u8] = b"\x41\xff";
/// The timeout of every call through a portal.
const TIMEOUT: Duration = Duration::from_secs(5);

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
        deepest(limits().frame / size, |levels| {
            visitor.call(&nested.bytes(*levels))
        });
        assert_eq!(
            visitor.result().unwrap_err().to_string(),
            "failed: the received bytes are not exactly one readable value"
        );
        assert!(visitor.call(&nested.bytes(READ)));
        assert_eq!(visitor.result(), Ok(Some(nested.bytes(READ))));
    }
}

#[test]
fn a_value_is_read_up_to_64_levels_as_bytes_and_as_text_and_the_deepest_that_fits_is_not() {
    let frame = |payload: &str| {
        format!(
            r#"{{"from":"a1","to":"sensor","sync":1,"queue":[{{"index":2,"call":"read","payload":{payload}}}]}}"#
        )
    };
    for (nested, size) in [(Nested::Lists, 2), (Nested::Maps, 5)] {
        let value = unpack(&nested.bytes(READ)).unwrap();
        assert_eq!(pack(&value), nested.bytes(READ));
        assert_eq!(unpack(&nested.bytes(READ + 1)), None);
        assert_eq!(unpack(&nested.bytes(limits().frame)), None);

        // As text, a payload one level too deep becomes the byte FF, which is
        // not a value, and text nested deeper than 128 levels is not a frame.
        let as_bytes = |levels| unpack_frame(&Json, frame(&nested.text(levels)).as_bytes());
        let whole = Cbor.unpack(&as_bytes(READ).unwrap()).unwrap();
        assert_eq!(whole["queue"][0]["payload"], value);
        assert!(as_bytes(READ + 1).unwrap().ends_with(NOT_A_VALUE));
        assert_eq!(unpack(b"\xff"), None);
        let fits = |levels: &usize| frame(&nested.text(*levels)).len() <= limits().frame;
        let levels = deepest(limits().frame / size, fits);
        println!("{nested:?}: {levels} levels fit in a frame of text");
        assert_eq!(as_bytes(levels), None);
        assert_eq!(Json.unpack(frame(&nested.text(levels)).as_bytes()), None);
    }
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
fn json_and_cbor_pack_a_payload_of_64_levels_and_none_that_is_deeper() {
    for nested in [Nested::Lists, Nested::Maps] {
        let whole = frame_with(nested.value(READ));
        for packed in [
            Json.pack(&whole).map(|text| Json.unpack(&text)),
            Cbor.pack(&whole).map(|bytes| Cbor.unpack(&bytes)),
        ] {
            assert_eq!(packed, Some(Some(whole.clone())), "{nested:?}");
        }
        assert!(Json.pack(&nested.value(READ)).is_some());
        for levels in [READ + 1, DEEP] {
            let mut frame = frame_with(nested.value(levels));
            assert_eq!(Json.pack(&frame), None);
            assert_eq!(Cbor.pack(&frame), None);
            let value = frame["queue"][0]["payload"].take();
            assert_eq!(Json.pack(&value), None);
            take_apart(value);
        }
    }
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
fn a_payload_of_65_levels_from_a_custom_packager_is_converted_like_one_from_text() {
    for nested in [Nested::Lists, Nested::Maps] {
        let bytes = |levels| unpack_frame(&Levels(nested), &vec![0; levels]);
        assert!(Cbor.unpack(&bytes(READ).unwrap()).is_some());
        // The core accepts the entry, and only its call fails.
        assert!(bytes(READ + 1).unwrap().ends_with(NOT_A_VALUE));
        // Its text would be deeper than 128 levels, so it is not a frame.
        assert_eq!(bytes(126), None);
    }
    // Writing this one as text level by level would overflow the stack in a
    // build without optimisation. Dropping it does not.
    assert_eq!(unpack_frame(&Levels(Nested::Lists), &[0; 4_000]), None);
}

#[test]
fn a_byte_string_is_read_as_a_list_so_it_is_one_more_level() {
    let inside = |levels: usize| [vec![0x81; levels], vec![0x42, 1, 2]].concat();
    assert!(unpack(&inside(READ - 1)).is_some());
    assert_eq!(unpack(&inside(READ)), None);
}

#[test]
fn a_call_with_a_payload_or_a_result_of_65_levels_fails_and_the_next_call_succeeds() {
    for json_link in [false, true] {
        let mut medium = LocalEther::new();
        let end = medium.peer(501);
        let (mut host, mut alice) = (Portal::new(medium), Portal::new(end));
        if json_link {
            (host, alice) = (host.packager(Json), alice.packager(Json));
        }
        let sensor = Exposing::new("sensor").allow(Allow::Everyone).action(
            "levels",
            |levels, _| match levels {
                Some(Value::Number(levels)) => {
                    let levels = levels.as_u64().unwrap() as usize;
                    Ok(Some(Nested::Lists.value(levels)))
                }
                payload => Ok(payload),
            },
        );
        host.expose(sensor).unwrap();
        // The host runs until its medium closes, when the visitor is dropped.
        let host = thread::spawn(move || host.run());
        let sensor = alice.open("sensor").unwrap();
        let mut call = |payload| {
            let result = alice.call_within(sensor, "levels", Some(payload), TIMEOUT);
            result.map_err(|error| error.to_string())
        };
        let deepest = Nested::Lists.value(READ);
        for _ in 0..2 {
            assert_eq!(call(deepest.clone()), Ok(Some(deepest.clone())));
            assert_eq!(call(json!(READ)), Ok(Some(deepest.clone())));
            let payload = call(Nested::Lists.value(READ + 1));
            let refused = "failed: the payload is nested deeper than 64 levels";
            assert_eq!(payload, Err(refused.to_string()));
            let result = call(json!(READ + 1)).unwrap_err();
            assert!(result.starts_with("failed: "), "{result}");
        }
        drop(alice);
        host.join().unwrap();
    }
}
