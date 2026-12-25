// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! The key texts and the messages, tested against `vectors.json` and against
//! the published test vector of the handshake.
//!
//! The functions that read and write a message are not public, so these tests
//! compile their source files again.

mod cases;
#[path = "../src/key.rs"]
#[allow(dead_code)]
mod key;
#[path = "../src/message.rs"]
mod message;

use std::io::Write;

use cases::{list, unhex};
use message::{
    DATA, Handshake, INITIATION, Key, KeyPair, NO_SESSION, PROLOGUE, RESPONSE, Received, Receiver,
    write_data,
};
use portals_e2ee::{Output, RemoteSide, Sessions, read_key, write_key};
use serde_json::Value;

/// The initiator and the responder of the test cases, each with its static and
/// its ephemeral key.
struct Sides {
    cases: Value,
    alice: KeyPair,
    alice_ephemeral: KeyPair,
    bob: KeyPair,
    bob_ephemeral: KeyPair,
}

impl Sides {
    fn new() -> Sides {
        let cases = cases::read("vectors.json");
        let pair = |side: &str, key: &str| KeyPair::new(cases::key(&cases[side][key]));
        Sides {
            alice: pair("initiator", "staticPrivate"),
            alice_ephemeral: pair("initiator", "ephemeralPrivate"),
            bob: pair("responder", "staticPrivate"),
            bob_ephemeral: pair("responder", "ephemeralPrivate"),
            cases,
        }
    }

    /// Returns the state after an initiation from alice to bob, and the
    /// initiation with its type byte. `inside` is the payload of its message.
    fn initiation(&self, prologue: &[u8], inside: &[u8]) -> (Handshake, Vec<u8>) {
        let mut handshake = Handshake::new(prologue, &self.bob.public);
        let (own, ephemeral) = (&self.alice, &self.alice_ephemeral);
        let message = handshake.write_initiation(own, ephemeral, &self.bob.public, inside);
        (handshake, [&[INITIATION], &message.unwrap()[..]].concat())
    }

    /// Returns the state after bob's response to that initiation, and the
    /// response with its type byte.
    fn response(&self, inside: &[u8]) -> (Handshake, Vec<u8>) {
        let (_, initiation) = self.initiation(PROLOGUE, &[]);
        let mut handshake = Handshake::new(PROLOGUE, &self.bob.public);
        let read = handshake.read_initiation(&self.bob, &initiation[1..]);
        let (initiator, read) = read.unwrap();
        assert_eq!((initiator.key, read), (self.alice.public, Vec::new()));
        let message = handshake.write_response(&self.bob_ephemeral, &initiator, inside);
        (handshake, [&[RESPONSE], &message.unwrap()[..]].concat())
    }

    /// Returns the sessions of a side. A second passes before each input, so no
    /// limit of one second drops an output.
    fn sessions(&self, side: &str) -> Sessions {
        let ephemeral = cases::key(&self.cases[side]["ephemeralPrivate"]);
        let mut time = 0;
        Sessions::new(&cases::key(&self.cases[side]["staticPrivate"]))
            .ephemeral(move || ephemeral)
            .clock(move || {
                time += 1_000;
                time
            })
    }

    /// Returns the sessions of alice and bob after a handshake that alice
    /// started, and bob as alice's remote side.
    fn connected(&self) -> (Sessions, Sessions, RemoteSide) {
        let (mut alice, mut bob) = (self.sessions("initiator"), self.sessions("responder"));
        let to_bob = RemoteSide {
            address: "bob".into(),
            key: bob.key(),
        };
        let initiation = payloads(alice.send(&to_bob, b"dropped"));
        let response = payloads(bob.arrive("alice", &initiation[0]));
        let confirming = payloads(alice.arrive("bob", &response[0]));
        assert!(payloads(bob.arrive("alice", &confirming[0])).is_empty());
        (alice, bob, to_bob)
    }
}

/// Returns the payloads among the outputs.
fn payloads(outputs: Vec<Output>) -> Vec<Vec<u8>> {
    let payload = |output| match output {
        Output::Payload { payload, .. } => Some(payload),
        _ => None,
    };
    outputs.into_iter().filter_map(payload).collect()
}

/// Returns every message that differs from this one in one bit.
fn changes(message: &[u8]) -> impl Iterator<Item = Vec<u8>> {
    (0..message.len() * 8).map(|bit| {
        let mut changed = message.to_vec();
        changed[bit / 8] ^= 1 << (bit % 8);
        changed
    })
}

#[test]
fn the_messages_have_the_bytes_of_the_test_cases() {
    let sides = Sides::new();
    let cases = &sides.cases;
    assert_eq!(cases["name"], "Noise_IK_25519_AESGCM_SHA256");
    assert_eq!(PROLOGUE, unhex(&cases["prologue"]));
    for (side, own, ephemeral) in [
        ("initiator", &sides.alice, &sides.alice_ephemeral),
        ("responder", &sides.bob, &sides.bob_ephemeral),
    ] {
        assert_eq!(own.public, cases::key(&cases[side]["staticPublic"]));
        assert_eq!(write_key(&own.public), cases[side]["staticPublicInLink"]);
        assert_eq!(
            ephemeral.public,
            cases::key(&cases[side]["ephemeralPublic"])
        );
    }
    let (_, key) = cases["link"].as_str().unwrap().split_once('.').unwrap();
    assert_eq!(read_key(key), Some(sides.bob.public));

    let (initiated, initiation) = sides.initiation(PROLOGUE, &[]);
    assert_eq!(initiation, unhex(&cases["initiation"]));
    let (responded, response) = sides.response(&[]);
    assert_eq!(response, unhex(&cases["response"]));
    let completed = initiated.read_response(&sides.alice, &sides.alice_ephemeral, &response[1..]);
    let (completed, read) = completed.unwrap();
    assert!(read.is_empty());

    // The tag of an empty message shows whether two keys are the same.
    let tag = |key: &Key| key.encrypt(0, &[], &[]);
    let from_initiator = || Key::new(&unhex(&cases["keys"]["initiatorToResponder"]));
    let from_responder = || Key::new(&unhex(&cases["keys"]["responderToInitiator"]));
    for handshake in [completed, responded] {
        assert_eq!(handshake.hash, cases::key(&cases["handshakeHash"]));
        let (first, second) = handshake.split();
        assert_eq!(tag(&first), tag(&from_initiator()));
        assert_eq!(tag(&second), tag(&from_responder()));
    }
    for case in list(&cases["data"]) {
        let key = || match case["from"].as_str().unwrap() {
            "initiator" => from_initiator(),
            _ => from_responder(),
        };
        let (counter, frame) = (case["counter"].as_u64().unwrap(), unhex(&case["frame"]));
        let message = unhex(&case["message"]);
        assert_eq!(write_data(&key(), counter, &frame), message);
        // The receiver reads the counter from the message.
        let received = Receiver::new(key()).receive(&message[1..]);
        assert_eq!(received, Received::Accepted(frame), "{case}");
    }
}

/// A test that reads a section names it, so no test reads a section that this
/// file does not name.
#[test]
fn every_section_of_the_test_cases_is_read() {
    let tests = include_str!("messages.rs");
    for section in cases::read("vectors.json").as_object().unwrap().keys() {
        let name = format!("\"{section}\"");
        assert!(tests.contains(&name), "no test reads the section {name}");
    }
}

#[test]
fn the_handshake_reproduces_the_published_test_vector() {
    let Some(file) = std::env::var_os("NOISE_VECTORS") else {
        // Written directly, because the output of `println!` in a test that
        // passes is not shown.
        let skipped =
            "skipped: NOISE_VECTORS is not set, so the published test vector is not checked\n";
        std::io::stderr().write_all(skipped.as_bytes()).unwrap();
        return;
    };
    let published: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let vectors = list(&published["vectors"]).iter();
    let vectors = vectors.filter(|one| one["protocol_name"] == "Noise_IK_25519_AESGCM_SHA256");
    let mut checked = 0;
    for vector in vectors {
        let pair = |name: &str| KeyPair::new(cases::key(&vector[name]));
        let (alice, alice_ephemeral) = (pair("init_static"), pair("init_ephemeral"));
        let (bob, bob_ephemeral) = (pair("resp_static"), pair("resp_ephemeral"));
        assert_eq!(bob.public, cases::key(&vector["init_remote_static"]));
        assert_eq!(vector["init_prologue"], vector["resp_prologue"]);
        let prologue = unhex(&vector["init_prologue"]);
        let messages = list(&vector["messages"]).iter();
        let mut messages = messages.map(|one| (unhex(&one["payload"]), unhex(&one["ciphertext"])));

        let (payload, initiation) = messages.next().unwrap();
        let mut initiated = Handshake::new(&prologue, &bob.public);
        let written = initiated.write_initiation(&alice, &alice_ephemeral, &bob.public, &payload);
        assert_eq!(written.unwrap(), initiation);
        let mut responded = Handshake::new(&prologue, &bob.public);
        let (initiator, read) = responded.read_initiation(&bob, &initiation).unwrap();
        assert_eq!((initiator.key, read), (alice.public, payload));

        let (payload, response) = messages.next().unwrap();
        let written = responded.write_response(&bob_ephemeral, &initiator, &payload);
        assert_eq!(written.unwrap(), response);
        let completed = initiated.read_response(&alice, &alice_ephemeral, &response);
        let (completed, read) = completed.unwrap();
        assert_eq!(read, payload);

        let hash = cases::key(&vector["handshake_hash"]);
        assert_eq!((completed.hash, responded.hash), (hash, hash));

        // The initiator writes the next message, then the responder, and so on.
        let (alice_sends, alice_receives) = completed.split();
        let (bob_receives, bob_sends) = responded.split();
        for (at, (payload, message)) in messages.enumerate() {
            let (send, receive) = match at % 2 {
                0 => (&alice_sends, &bob_receives),
                _ => (&bob_sends, &alice_receives),
            };
            let counter = at as u64 / 2;
            assert_eq!(send.encrypt(counter, &[], &payload), message);
            assert_eq!(receive.decrypt(counter, &[], &message), Some(payload));
            checked += 1;
        }
    }
    assert!(
        checked > 0,
        "the file should have a vector for this handshake, with messages after it"
    );
}

#[test]
fn a_message_with_one_changed_bit_cannot_be_decrypted() {
    let sides = Sides::new();
    let (initiated, initiation) = sides.initiation(PROLOGUE, &[]);
    for changed in changes(&initiation[1..]) {
        let mut handshake = Handshake::new(PROLOGUE, &sides.bob.public);
        assert!(handshake.read_initiation(&sides.bob, &changed).is_none());
    }
    let (_, response) = sides.response(&[]);
    let read =
        |response: &[u8]| initiated.read_response(&sides.alice, &sides.alice_ephemeral, response);
    for changed in changes(&response[1..]) {
        assert!(read(&changed).is_none());
    }
    // A response that could not be decrypted changed nothing.
    let (completed, _) = read(&response[1..]).expect("the response should be decrypted");
    let (key, _) = completed.split();
    let message = write_data(&key, 7, b"hello");
    let mut receiver = Receiver::new(key);
    for changed in changes(&message[1..]) {
        assert_eq!(receiver.receive(&changed), Received::NotDecrypted);
    }
    let hello = Received::Accepted(b"hello".to_vec());
    assert_eq!(receiver.receive(&message[1..]), hello);
}

#[test]
fn an_initiation_with_another_prologue_is_refused() {
    let sides = Sides::new();
    let arrive = |prologue: &[u8]| {
        let (_, initiation) = sides.initiation(prologue, &[]);
        sides.sessions("responder").arrive("alice", &initiation)
    };
    assert_eq!(arrive(b"portals-relay-e2ee/2"), []);
    assert_eq!(arrive(b""), []);
    assert_eq!(payloads(arrive(PROLOGUE)).len(), 1);
}

#[test]
fn a_key_is_read_only_from_its_one_text() {
    let cases = cases::read("vectors.json");
    for case in list(&cases["refusedKeyTexts"]) {
        let text = case["text"].as_str().unwrap();
        assert_eq!(read_key(text), None, "{text}: {}", case["why"]);
    }
    for case in list(&cases["acceptedKeyTexts"]) {
        let (text, key) = (case["text"].as_str().unwrap(), cases::key(&case["key"]));
        assert_eq!(read_key(text), Some(key), "{text}: {}", case["note"]);
        assert_eq!(write_key(&key), text);
    }
}

#[test]
fn every_byte_of_a_key_is_compared() {
    // 2^255 - 19 is not canonical. With any of these bytes lower, it is.
    for at in 1..=30 {
        let mut key = [0xff; 32];
        (key[0], key[at], key[31]) = (0xed, 0xfe, 0x7f);
        assert_eq!(read_key(&write_key(&key)), Some(key), "byte {at}");
    }
    // Two keys that differ in one byte are two remote sides: each one gets an
    // initiation. A key that differs from the own key in one byte is another.
    for at in 0..32 {
        let mut alice = Sessions::new(&[1; 32]).clock(|| 0);
        let (mut other, mut almost_own) = ([7; 32], alice.key());
        other[at] = 8;
        almost_own[at] ^= 1;
        for key in [[7; 32], other, almost_own] {
            let address = "bob".into();
            let outputs = alice.send(&RemoteSide { address, key }, b"hello");
            assert_eq!(outputs.len(), 1, "byte {at}");
        }
    }
}

/// Tests one of the two messages of a handshake against its test cases.
///
/// `accepts` returns whether the function of the handshake accepts a message,
/// and whether the sessions do. The sessions check the size, so the function
/// also accepts a message that is refused only for its size. Each of `checks`
/// must refuse at least one test case.
fn test_cases(
    [refused, accepted]: [&Value; 2],
    checks: &[&str],
    accepts: impl Fn(&[u8]) -> [bool; 2],
) {
    let (refused, accepted) = (list(refused), list(accepted));
    for check in checks {
        let is_named = refused.iter().any(|case| case["check"] == *check);
        assert!(is_named, "no test case names the check {check}");
    }
    let mut wrong = Vec::new();
    let refused = refused.iter().map(|case| (case, false));
    for (case, is_accepted) in refused.chain(accepted.iter().map(|case| (case, true))) {
        let result = accepts(&unhex(&case["message"]));
        if result != [is_accepted || case["check"] == "size", is_accepted] {
            wrong.push(format!("{result:?} {case}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "wrong, with whether the handshake and the sessions accepted it:\n{}",
        wrong.join("\n")
    );
}

#[test]
fn an_initiation_that_one_check_refuses_gets_no_response() {
    let sides = Sides::new();
    // This function shows whether the DH result `ss` is compared. The outputs
    // of the sessions do not: without it, they refuse the initiation at `se`.
    let read = |initiation: &[u8]| {
        let mut handshake = Handshake::new(PROLOGUE, &sides.bob.public);
        let (initiator, _) = handshake.read_initiation(&sides.bob, &initiation[1..])?;
        Some(initiator.key)
    };
    test_cases(
        ["refusedInitiations", "acceptedInitiations"].map(|section| &sides.cases[section]),
        &["zero", "canonical", "own", "authentication", "size"],
        |initiation| {
            let outputs = sides.sessions("responder").arrive("alice", initiation);
            [read(initiation).is_some(), !outputs.is_empty()]
        },
    );
    for case in list(&sides.cases["acceptedInitiations"]) {
        let key = cases::key(&case["initiatorStatic"]);
        assert_eq!(read(&unhex(&case["message"])), Some(key));
    }
}

#[test]
fn a_response_that_one_check_refuses_is_dropped_and_the_right_one_is_still_accepted() {
    let sides = Sides::new();
    let (initiated, initiation) = sides.initiation(PROLOGUE, &[]);
    let right = unhex(&sides.cases["response"]);
    let to_bob = RemoteSide {
        address: "bob".into(),
        key: sides.bob.public,
    };
    test_cases(
        ["refusedResponses", "acceptedResponses"].map(|section| &sides.cases[section]),
        &["zero", "authentication", "size"],
        |response| {
            let (own, ephemeral) = (&sides.alice, &sides.alice_ephemeral);
            let read = initiated.read_response(own, ephemeral, &response[1..]);
            let mut alice = sides.sessions("initiator");
            assert_eq!(payloads(alice.send(&to_bob, b"")), [&initiation[..]]);
            let is_accepted = !alice.arrive("bob", response).is_empty();
            // The initiation waits for its response until one is accepted.
            assert_eq!(alice.arrive("bob", &right).is_empty(), is_accepted);
            [read.is_some(), is_accepted]
        },
    );
}

#[test]
fn every_byte_of_the_key_in_an_initiation_is_compared_with_the_own_key() {
    let sides = Sides::new();
    let mut bob = sides.sessions("responder");
    // Whoever has bob's private key can write an initiation that carries any
    // key. This one carries `key` twice, as the ephemeral and as the static
    // key, so both DH results are those of `key` and bob's private key.
    let mut forger = KeyPair::new(cases::key(&sides.cases["responder"]["staticPrivate"]));
    let mut is_accepted = |key: [u8; 32]| {
        forger.public = key;
        let mut handshake = Handshake::new(PROLOGUE, &sides.bob.public);
        let message = handshake.write_initiation(&forger, &forger, &key, &[]);
        let initiation = [&[INITIATION], &message.unwrap()[..]].concat();
        !bob.arrive("alice", &initiation).is_empty()
    };
    assert!(!is_accepted(sides.bob.public));
    for at in 0..32 {
        let mut almost_own = sides.bob.public;
        almost_own[at] ^= 1;
        assert!(is_accepted(almost_own), "byte {at}");
    }
}

#[test]
fn a_payload_with_another_type_byte_or_another_size_is_dropped() {
    let sides = Sides::new();
    let (_, initiation) = sides.initiation(PROLOGUE, &[]);
    let (_, response) = sides.response(&[]);
    // A handshake with a payload inside its messages is valid in Noise, so only
    // the size refuses these two.
    let (_, longer_initiation) = sides.initiation(PROLOGUE, b"x");
    let (_, longer_response) = sides.response(b"x");

    let mut bob = sides.sessions("responder");
    for payload in [&longer_initiation[..], &initiation[..96]] {
        assert_eq!(bob.arrive("alice", payload), []);
    }
    let mut alice = sides.sessions("initiator");
    let to_bob = RemoteSide {
        address: "bob".into(),
        key: bob.key(),
    };
    assert_eq!(payloads(alice.send(&to_bob, b"")), [&initiation[..]]);
    for payload in [&longer_response[..], &response[..48]] {
        assert_eq!(alice.arrive("bob", payload), []);
    }

    let (mut alice, mut bob, to_bob) = sides.connected();
    let [data] = &payloads(alice.send(&to_bob, b"hello"))[..] else {
        panic!("the session should not be doubted");
    };
    assert_eq!(bob.arrive("alice", &data[..24]), []);
    for byte in (0..=255).filter(|byte| ![INITIATION, RESPONSE, DATA, NO_SESSION].contains(byte)) {
        for message in [&initiation[1..], &response[1..], &data[1..], &[]] {
            assert_eq!(bob.arrive("alice", &[&[byte], message].concat()), []);
        }
    }
    assert_eq!(bob.arrive("alice", &[]), []);
    assert_eq!(bob.arrive("alice", data).len(), 1);

    // A "no session" payload of two bytes does not make alice doubt the session.
    assert_eq!(alice.arrive("bob", &[NO_SESSION, 0]), []);
    assert_eq!(payloads(alice.send(&to_bob, b"hello")).len(), 1);
    assert_eq!(alice.arrive("bob", &[NO_SESSION]), []);
    assert_eq!(payloads(alice.send(&to_bob, b"hello")).len(), 2);
}

#[test]
fn a_data_message_that_is_refused_returns_no_frame() {
    let sides = Sides::new();
    let (mut alice, mut bob, _) = sides.connected();
    for case in list(&sides.cases["refusedData"]) {
        let message = unhex(&case["message"]);
        let (outputs, address) = match case["from"].as_str().unwrap() {
            "initiator" => (bob.arrive("alice", &message), "alice"),
            _ => (alice.arrive("bob", &message), "bob"),
        };
        // A message that cannot be decrypted gets a "no session" payload. One
        // that names no check is dropped before it is decrypted, and gets
        // nothing.
        let expected = if case["check"] == "authentication" {
            let (address, payload) = (address.into(), vec![NO_SESSION]);
            vec![Output::Payload { address, payload }]
        } else {
            vec![]
        };
        assert_eq!(outputs, expected, "{case}");
    }
}

#[test]
fn a_data_message_with_the_counter_before_the_last_is_decrypted() {
    let sides = Sides::new();
    let (_, mut bob, _) = sides.connected();
    let (from_alice, _) = sides.response(&[]).0.split();
    let message = write_data(&from_alice, u64::MAX - 1, b"hello");
    let from = RemoteSide {
        address: "alice".into(),
        key: sides.alice.public,
    };
    let frame = b"hello".to_vec();
    assert_eq!(
        bob.arrive("alice", &message),
        [Output::Frame { from, frame }]
    );
}

#[test]
fn a_frame_of_one_byte_reaches_the_core() {
    let (mut alice, mut bob, to_bob) = Sides::new().connected();
    let data = payloads(alice.send(&to_bob, b"x"));
    let from = RemoteSide {
        address: "alice".into(),
        key: alice.key(),
    };
    let frame = b"x".to_vec();
    assert_eq!(
        bob.arrive("alice", &data[0]),
        [Output::Frame { from, frame }]
    );
}

#[test]
fn a_frame_of_zero_bytes_is_sent_and_not_returned_at_the_other_side() {
    let (mut alice, mut bob, to_bob) = Sides::new().connected();
    let data = payloads(alice.send(&to_bob, b""));
    assert_eq!(data[0].len(), 25);
    assert_eq!(bob.arrive("alice", &data[0]), []);
}

#[test]
fn a_counter_is_accepted_once_and_only_while_it_is_remembered() {
    let memory = &cases::read("vectors.json")["memory"];
    let key = || Key::new(&unhex(&memory["key"]));
    let frame = unhex(&memory["frame"]);
    for sequence in list(&memory["sequences"]) {
        let mut receiver = Receiver::new(key());
        for step in list(&sequence["steps"]) {
            let message = unhex(&step["message"]);
            let expected = match step["result"].as_str().unwrap() {
                "accepted" => Received::Accepted(frame.clone()),
                "dropped" => Received::Dropped,
                "not opened" => Received::NotDecrypted,
                result => panic!("{result}"),
            };
            let counter = &step["counter"];
            assert_eq!(receiver.receive(&message[1..]), expected, "{counter}");
            let written = write_data(&key(), counter.as_u64().unwrap(), &frame);
            assert_eq!(written == message, expected != Received::NotDecrypted);
        }
    }
}

#[test]
fn a_counter_2_to_the_32_away_is_not_confused_with_a_near_one() {
    let key = || Key::new(&[7; 32]);
    let mut receiver = Receiver::new(key());
    let mut is_accepted = |counter| {
        let message = write_data(&key(), counter, b"hello");
        receiver.receive(&message[1..]) == Received::Accepted(b"hello".to_vec())
    };
    let highest = 7 + (1 << 32);
    assert!(is_accepted(5));
    assert!(is_accepted(7));
    assert!(is_accepted(highest));
    assert!(!is_accepted(highest));
    assert!(!is_accepted(7));
    // The counter 6 was not accepted before. It is 2^32 + 1 below the highest.
    assert!(!is_accepted(6));
    // The counter 5 was accepted before, and this one was not.
    assert!(is_accepted(highest - 2));
    assert!(is_accepted(highest - 63));
    assert!(!is_accepted(highest - 64));
}

#[test]
fn a_message_that_cannot_be_decrypted_does_not_change_the_memory() {
    let key = || Key::new(&[7; 32]);
    let mut receiver = Receiver::new(key());
    let mut receive = |counter, change| {
        let mut message = write_data(&key(), counter, b"hello");
        *message.last_mut().unwrap() ^= change;
        receiver.receive(&message[1..])
    };
    let hello = Received::Accepted(b"hello".to_vec());
    assert_eq!(receive(1_000, 1), Received::NotDecrypted);
    assert_eq!(receive(5, 0), hello);
    assert_eq!(receive(1_000, 1), Received::NotDecrypted);
    assert_eq!(receive(4, 1), Received::NotDecrypted);
    assert_eq!(receive(5, 0), Received::Dropped);
    assert_eq!(receive(4, 0), hello);
}
