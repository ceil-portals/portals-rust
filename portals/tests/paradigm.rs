// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! The paradigm's test cases, from its `examples.json`: every valid frame
//! with `Json` and with `Cbor`, every byte string that is dropped, and every
//! invalid frame passed to a core that knows its connection.
//!
//! The test cases are read from the paradigm's folder: the folder set in the
//! environment variable `PARADIGM`, or else `portals-paradigm` beside this
//! repository. The tests of the C library find it in the same way.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use portals::{
    Allow, Call, Cbor, Core, Error, Event, Exposed, Json, Packager, pack_frame, unpack_frame,
};
use serde_json::{Value, json};

/// Returns the paradigm's test cases for frames of one kind: `valid`,
/// `invalid` or `dropped`.
fn cases(kind: &str) -> Vec<Value> {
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
    assert_eq!(examples["version"], 1, "{}", file.display());
    let cases = examples["frames"][kind].as_array().cloned();
    cases.filter(|cases| !cases.is_empty()).unwrap()
}

/// Returns the bytes that a string of hex digits represents.
fn hex(digits: &Value) -> Vec<u8> {
    let digits = digits.as_str().unwrap();
    (0..digits.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&digits[at..at + 2], 16).unwrap())
        .collect()
}

#[test]
fn every_valid_frame_unpacks_to_itself_and_packs_to_its_text_with_json_and_to_its_bytes_with_cbor()
{
    for case in cases("valid") {
        let (name, frame, bytes) = (&case["name"], &case["frame"], hex(&case["bytes"]));
        let text = Json.pack(frame).unwrap();
        assert_eq!(Json.unpack(&text).as_ref(), Some(frame), "{name}");
        assert_eq!(unpack_frame(&Json, &text).as_ref(), Some(&bytes), "{name}");
        // The bytes carry the keys that the paradigm defines, and no others.
        let mut known = frame.clone();
        let keys = ["from", "to", "sync", "queue", "error"];
        let members = known.as_object_mut().unwrap();
        members.retain(|key, _| keys.contains(&key.as_str()));
        let written = pack_frame(&Json, &bytes).unwrap();
        assert_eq!(Json.unpack(&written).as_ref(), Some(&known), "{name}");
        assert_eq!(Cbor.unpack(&bytes).as_ref(), Some(&known), "{name}");
        assert_eq!(Cbor.pack(frame).as_ref(), Some(&bytes), "{name}");
        // Cbor passes the bytes through untouched.
        assert_eq!(unpack_frame(&Cbor, &bytes).as_ref(), Some(&bytes), "{name}");
        assert_eq!(pack_frame(&Cbor, &bytes).as_ref(), Some(&bytes), "{name}");
    }
}

#[test]
fn cbor_unpacks_no_byte_string_that_is_dropped_and_a_core_drops_each_one() {
    let mut core = Core::new().unwrap();
    for case in cases("dropped") {
        let (name, bytes) = (&case["name"], hex(&case["bytes"]));
        assert_eq!(Cbor.unpack(&bytes), None, "{name}");
        assert_eq!(core.arrive(1, 0, &bytes), [], "{name}");
        core.flush();
        assert_eq!(core.sent(), [], "{name}");
    }
}

/// Returns a closure that handles every call by returning no value, and
/// counts each call in `calls`.
fn count_calls(
    calls: &Arc<AtomicUsize>,
) -> impl FnMut(Call) -> Result<Vec<u8>, Error> + Send + 'static {
    let calls = calls.clone();
    move |_| {
        calls.fetch_add(1, Ordering::Relaxed);
        Ok(Vec::new())
    }
}

/// Passes a frame to `core` as text, and returns the events. Text that is
/// not a frame does not reach the core.
fn deliver(core: &mut Core, frame: &Value) -> Vec<Event> {
    let frame = unpack_frame(&Json, &Json.pack(frame).unwrap());
    frame.map_or_else(Vec::new, |frame| core.arrive(1, 0, &frame))
}

/// Returns the frame that `core` sent, as text.
fn sent(core: &mut Core) -> Value {
    core.flush();
    let [(_, frame)] = &core.sent()[..] else {
        panic!("expected exactly one frame");
    };
    Json.unpack(&pack_frame(&Json, frame).unwrap()).unwrap()
}

#[test]
fn a_core_that_knows_the_connection_accepts_no_entry_of_an_invalid_frame() {
    for case in cases("invalid") {
        let (name, mut frame) = (&case["name"], case["frame"].clone());
        let calls = Arc::new(AtomicUsize::new(0));
        // The test cases use a1 as the visitor's id, and count the host's
        // entries from 40961. Each one goes to the side that knows the
        // connection: a visitor waiting for the reply to its @enter, or a host
        // that has replied to the @enter of a1. The test acts as the other
        // side of that connection.
        let to_host = frame["to"] != "a1";
        let (mut core, next) = if !to_host {
            let mut visitor = Core::new().unwrap();
            visitor
                .enter_with("sensor", 1, count_calls(&calls))
                .unwrap();
            let id = sent(&mut visitor)["from"].clone();
            frame["to"] = id.clone();
            let admitted = json!({ "index": 40961, "reply": 1 });
            let call = json!({ "index": 40962, "call": "name" });
            let next = json!({ "from": "sensor", "to": id, "sync": 1, "queue": [admitted, call] });
            (visitor, next)
        } else {
            let mut host = Core::new().unwrap();
            let sensor = Exposed {
                actions: &["read"],
                allow: Allow::Everyone,
                ..Exposed::default()
            };
            assert!(host.expose("sensor", sensor, count_calls(&calls)));
            let enter = json!({ "index": 1, "call": "@enter" });
            let first = json!({ "from": "a1", "to": "sensor", "sync": 0, "queue": [enter] });
            deliver(&mut host, &first);
            let start = sent(&mut host)["queue"][0]["index"].as_u64().unwrap();
            let host_indexes = 40961..=u64::from(u32::MAX);
            if let Some(sync) = frame["sync"]
                .as_u64()
                .filter(|sync| host_indexes.contains(sync))
            {
                frame["sync"] = json!(sync - 40961 + start);
            }
            let call = json!({ "index": 2, "call": "read" });
            let next = json!({ "from": "a1", "to": "sensor", "sync": start, "queue": [call] });
            (host, next)
        };
        let events = deliver(&mut core, &frame);
        assert_eq!(calls.load(Ordering::Relaxed), 0, "{name}");
        // The core ends the connection, with an event if it was open, or with
        // the ended frame if it responds; or else it drops the frame.
        let mut end_codes = Vec::new();
        for event in &events {
            match event {
                Event::Close { error, .. } => end_codes.push(error.code.to_string()),
                // A host's connection opens once a frame's sync acknowledges
                // the host's entries, even if the host accepts no entry of
                // that frame. A visitor's opens when it accepts the reply to
                // its @enter.
                Event::Open { .. } if to_host => {}
                _ => panic!("{name}: {events:?}"),
            }
        }
        core.flush();
        for (_, sent) in core.sent() {
            let sent_frame = Json.unpack(&pack_frame(&Json, &sent).unwrap()).unwrap();
            end_codes.extend(sent_frame["error"]["code"].as_str().map(str::to_string));
        }
        // As the rules require: text that is not a frame never reaches the
        // core (rule 13), and a host accepts nothing from a frame whose sync
        // is 0 (rule 5). Anything else in these test cases that cannot be read
        // ends a known connection (rules 10, 14 and 15).
        let is_frame = unpack_frame(&Json, &Json.pack(&frame).unwrap()).is_some();
        let early = to_host && frame["sync"] == 0 && frame["queue"].is_array();
        assert_eq!(
            end_codes.is_empty(),
            !is_frame || early,
            "{name}: {end_codes:?}"
        );
        if end_codes.is_empty() {
            // The next entry of the other side is still the next one, and is
            // accepted.
            deliver(&mut core, &next);
            assert_eq!(calls.load(Ordering::Relaxed), 1, "{name}");
        } else {
            assert!(
                end_codes.iter().all(|code| code == "failed"),
                "{name}: {end_codes:?}"
            );
        }
    }
}
