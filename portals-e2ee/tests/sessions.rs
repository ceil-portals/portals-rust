// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! The sessions, tested against the scenarios of `sessions.json`. A scenario
//! is a list of inputs to its sides, each with its time and with every output
//! of the side for it. Each side has a fixed private key and a fixed list of
//! ephemeral keys, so its outputs have the same bytes in every run.

mod cases;

use std::collections::{HashMap, HashSet};
use std::panic::catch_unwind;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

use cases::{key, list, unhex};
use portals_e2ee::{Output, RemoteSide, Sessions};
use serde_json::{Value, json};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Returns an output in the form of the scenarios.
fn recorded(output: Output) -> Value {
    match output {
        Output::Payload { address, payload } => {
            json!({ "kind": "payload", "address": address, "payload": hex(&payload) })
        }
        Output::Frame { from, frame } => {
            let (key, frame) = (hex(&from.key), hex(&frame));
            json!({ "kind": "frame", "address": from.address, "key": key, "frame": frame })
        }
        Output::State { to } => {
            json!({ "kind": "state", "address": to.address, "key": hex(&to.key) })
        }
    }
}

/// Creates a side of a scenario. Returns its sessions, and the time that they
/// read.
fn side(of: &Value) -> (Sessions, Arc<AtomicU64>) {
    let time = Arc::new(AtomicU64::new(0));
    let clock = time.clone();
    let mut keys = list(&of["ephemeralPrivate"]).to_vec().into_iter();
    let mut sessions = Sessions::new(&key(&of["staticPrivate"]))
        .ephemeral(move || {
            key(&keys
                .next()
                .expect("one ephemeral key too many was requested"))
        })
        .clock(move || clock.load(Ordering::Relaxed));
    for (name, limit) in of["limits"].as_object().into_iter().flatten() {
        match name.as_str() {
            "dataMessages" => sessions = sessions.max_data_messages(limit.as_u64().unwrap()),
            _ => panic!("{name}: this limit cannot be set"),
        }
    }
    assert_eq!(sessions.key(), key(&of["staticPublic"]));
    (sessions, time)
}

/// Passes every input of the scenario with this number to its side, and
/// compares all outputs.
fn play(number: u64) {
    let cases = cases::read("sessions.json");
    let mut scenarios = list(&cases["scenarios"]).iter();
    let scenario = scenarios.find(|scenario| scenario["test"] == number);
    let scenario = scenario.expect("sessions.json should have this scenario");
    let sides = scenario["sides"].as_object().unwrap().iter();
    let mut sides: HashMap<_, _> = sides.map(|(name, of)| (name.as_str(), side(of))).collect();
    for (at, step) in list(&scenario["steps"]).iter().enumerate() {
        let name = step["side"].as_str().unwrap();
        let (sessions, time) = sides.get_mut(name).unwrap();
        time.store(step["at"].as_u64().unwrap(), Ordering::Relaxed);
        let input = &step["input"];
        let address = input["address"].as_str().unwrap().to_string();
        let outputs = match input["kind"].as_str().unwrap() {
            "send" => {
                let key = key(&input["key"]);
                sessions.send(&RemoteSide { address, key }, &unhex(&input["frame"]))
            }
            _ => sessions.arrive(&address, &unhex(&input["payload"])),
        };
        let outputs: Vec<Value> = outputs.into_iter().map(recorded).collect();
        let (step_number, time, note) = (at + 1, &step["at"], &step["note"]);
        assert_eq!(
            Value::Array(outputs),
            step["outputs"],
            "scenario {number}, step {step_number}, {name} at {time} ms: {note}"
        );
    }
}

/// Each number has one scenario, and a test below that plays it.
#[test]
fn every_scenario_is_played() {
    let cases = cases::read("sessions.json");
    let scenarios = list(&cases["scenarios"]).iter();
    let numbers: Vec<_> = scenarios.map(|scenario| &scenario["test"]).collect();
    assert_eq!(numbers, Vec::from_iter(9..=22));
}

#[test]
fn without_a_session_a_frame_is_dropped_and_a_handshake_starts() {
    play(9);
}

#[test]
fn a_forged_initiation_returns_no_frame_and_no_remote_side() {
    play(10);
}

#[test]
fn the_same_initiation_gets_the_same_response_and_uses_one_ephemeral_key() {
    play(11);
}

#[test]
fn a_replayed_initiation_does_not_disturb_the_current_session() {
    play(12);
}

#[test]
fn both_sides_can_start_at_the_same_time_and_every_frame_arrives() {
    play(13);
}

#[test]
fn a_data_message_is_decrypted_under_the_sessions_that_the_current_one_replaced() {
    play(14);
}

#[test]
fn a_no_session_payload_starts_a_handshake_and_no_frame_is_lost() {
    play(15);
}

#[test]
fn a_data_message_that_arrives_twice_gets_no_no_session_payload() {
    play(16);
}

#[test]
fn five_seconds_of_silence_start_a_handshake() {
    play(17);
}

#[test]
fn a_new_entry_beyond_a_limit_replaces_the_one_used_longest_ago() {
    play(18);
}

#[test]
fn a_session_sends_no_more_data_messages_than_the_limit() {
    play(19);
}

#[test]
fn the_limit_of_data_messages_is_a_number_from_1_to_2_to_the_32() {
    let limits = [0, 1, 1 << 32, (1 << 32) + 1, u64::MAX];
    let accepted = limits.map(|limit| {
        let set = || Sessions::new(&[1; 32]).max_data_messages(limit);
        catch_unwind(set).is_ok()
    });
    assert_eq!(accepted, [false, true, true, false, false]);
}

#[test]
fn a_session_is_renewed_after_one_hour_and_forgotten_after_two() {
    play(20);
}

#[test]
fn a_frame_or_a_payload_that_is_not_allowed_is_dropped() {
    play(21);
}

#[test]
fn a_frame_is_reported_with_the_remote_side_of_the_session_that_decrypted_it() {
    play(22);
}

/// Returns the first output, which must be a payload.
fn payload(outputs: Vec<Output>) -> Vec<u8> {
    match outputs.into_iter().next() {
        Some(Output::Payload { payload, .. }) => payload,
        output => panic!("the first output should be a payload: {output:?}"),
    }
}

#[test]
fn a_remote_side_with_one_previous_session_and_nothing_else_is_still_held() {
    let time = Arc::new(AtomicU64::new(0));
    let side = |number: u8| {
        let (clock, mut ephemeral) = (time.clone(), 10 * number);
        Sessions::new(&[number; 32])
            .ephemeral(move || {
                ephemeral += 1;
                [ephemeral; 32]
            })
            .clock(move || clock.load(Ordering::Relaxed))
    };
    let (mut alice, mut bob) = (side(1), side(2));
    let [to_alice, to_bob] = [("alice", alice.key()), ("bob", bob.key())].map(|(name, key)| {
        let address = name.to_string();
        RemoteSide { address, key }
    });
    // Bob completes a handshake, and the relay delays his empty data message.
    let initiation = payload(bob.send(&to_alice, b"hello"));
    let response = payload(alice.arrive("bob", &initiation));
    let empty = payload(bob.arrive("alice", &response));
    // A second later alice completes another one, and bob sends a frame under
    // it that the relay delays too.
    time.store(1_000, Ordering::Relaxed);
    let initiation = payload(alice.send(&to_bob, b"hello"));
    let response = payload(bob.arrive("alice", &initiation));
    bob.arrive("alice", &payload(alice.arrive("bob", &response)));
    let late = payload(bob.send(&to_alice, b"late"));
    // The first session becomes the current one at alice, and the second one
    // previous. After two hours the first one is forgotten.
    alice.arrive("bob", &empty);
    time.store(7_200_001, Ordering::Relaxed);
    let (from, frame) = (to_bob, b"late".to_vec());
    assert_eq!(alice.arrive("bob", &late), [Output::Frame { from, frame }]);
}

/// A remote side is an address and a key together: the same key at another
/// address is another remote side, with its own handshake.
#[test]
fn the_same_key_at_another_address_is_another_remote_side() {
    let mut alice = Sessions::new(&[1; 32]).clock(|| 0);
    let mut bob = Sessions::new(&[2; 32]).clock(|| 0);
    let remote_side = |address: &str| RemoteSide {
        address: address.into(),
        key: bob.key(),
    };
    let (first, second) = (remote_side("bob"), remote_side("bob-2"));
    // Alice completes a handshake with the key at the first address.
    let initiation = payload(alice.send(&first, b"hello"));
    let response = payload(bob.arrive("alice", &initiation));
    assert_eq!(alice.arrive("bob", &response).len(), 2);
    // A frame to the second address is not encrypted under that session: it is
    // dropped, and an initiation is sent to the second address.
    let outputs = alice.send(&second, b"hello");
    let [Output::Payload { address, payload }] = &outputs[..] else {
        panic!("{outputs:?}");
    };
    assert_eq!((address.as_str(), payload[0]), ("bob-2", 1));
    assert_eq!(payload.len(), 97);
}

#[test]
fn by_default_each_handshake_uses_another_ephemeral_key() {
    // 30 seconds pass before each input of a side, so each frame of alice
    // starts another handshake.
    let side = |private: u8| {
        let mut time = 0;
        Sessions::new(&[private; 32]).clock(move || {
            time += 30_000;
            time
        })
    };
    let (mut alice, mut bob) = (side(1), side(2));
    let to_bob = RemoteSide {
        address: "bob".into(),
        key: bob.key(),
    };
    // Two handshakes between the same two sides, and one of another `Sessions`
    // with the private key of alice.
    let mut payloads = vec![payload(side(1).send(&to_bob, b"hello"))];
    for _ in 0..2 {
        let initiation = payload(alice.send(&to_bob, b"hello"));
        payloads.push(payload(bob.arrive("alice", &initiation)));
        payloads.push(initiation);
    }
    // The ephemeral public key follows the type byte of both messages.
    let keys: HashSet<&[u8]> = payloads.iter().map(|payload| &payload[1..33]).collect();
    assert_eq!(keys.len(), payloads.len());
}

#[test]
fn the_sessions_can_move_to_another_thread() {
    let mut alice = Sessions::new(&[1; 32]);
    let moved = thread::spawn(move || alice.arrive("bob", b""));
    assert_eq!(moved.join().unwrap(), []);
}
