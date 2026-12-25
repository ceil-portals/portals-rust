// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! Packagers end to end: two portals over a pair of connected sockets, with
//! `Json` and with a custom packager defined in this file; one core that
//! serves a link that carries text and a link that carries bytes through
//! `unpack_frame` and `pack_frame`; the paradigm's rules through a core, with
//! every frame as text; and payloads in text that cannot be converted, through
//! a portal. Every wait has a timeout, and a host's thread ends once the
//! visitor's portal is dropped.

use std::collections::VecDeque;
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::Duration;

use portals::{
    Allow, Arrived, Cbor, Code, Core, Error, Ether, Event, Exposed, Exposing, Json, LocalEther,
    MAX_DEPTH, Opening, Packager, Portal, StreamEther, pack, pack_frame, unpack_frame,
};
use serde_json::{Value, json};

/// The timeout of every wait in these tests.
const TIMEOUT: Duration = Duration::from_secs(5);

/// A packager written outside the crate: it prefixes the JSON text of a
/// frame with `portals:`.
#[derive(Clone, Copy)]
struct Prefixed;

impl Packager for Prefixed {
    fn pack(&self, frame: &Value) -> Option<Vec<u8>> {
        Some([b"portals:".as_slice(), &Json.pack(frame)?].concat())
    }

    fn unpack(&self, data: &[u8]) -> Option<Value> {
        Json.unpack(data.strip_prefix(b"portals:")?)
    }
}

/// A stream ether that also passes a copy of each frame it sends to `sent`.
struct Tapped {
    stream: StreamEther,
    sent: Sender<Vec<u8>>,
}

impl Ether for Tapped {
    fn send(&mut self, link: u32, frame: &[u8]) {
        let _ = self.sent.send(frame.to_vec());
        self.stream.send(link, frame);
    }

    fn poll(&mut self, wait: Duration) -> Arrived {
        self.stream.poll(wait)
    }
}

/// Runs a host that exposes `greeter` on one of a pair of connected sockets,
/// on a separate thread, and a visitor on the other, both with `packager`:
/// the visitor enters, gets a value and an error, and leaves, and the host's
/// `on_close` callback is called. Returns the packed frames that the visitor
/// sent on its socket.
fn run_exchange(packager: impl Packager + Send + Copy) -> Vec<Vec<u8>> {
    let (host_socket, visitor_socket) = UnixStream::pair().unwrap();
    let (closed_tx, closed_rx) = mpsc::channel();
    let greeter = Exposing::new("greeter")
        .allow(Allow::Everyone)
        .action("hello", |payload, _| Ok(Some(json!({ "hello": payload }))))
        .action("refuse", |_, _| {
            Err(Error {
                code: Code::Denied,
                message: "not today".into(),
            })
        })
        .on_close(move |_, error| {
            let _ = closed_tx.send(error.to_string());
        });
    let mut host = Portal::new(StreamEther::try_from(host_socket).unwrap()).packager(packager);
    host.expose(greeter).unwrap();
    let (done_tx, done_rx) = mpsc::channel();
    thread::spawn(move || {
        host.run();
        let _ = done_tx.send(());
    });
    let (sent_tx, sent_rx) = mpsc::channel();
    let stream = StreamEther::try_from(visitor_socket).unwrap();
    let mut alice = Portal::new(Tapped {
        stream,
        sent: sent_tx,
    })
    .packager(packager);
    let greeter = alice.open("greeter").unwrap();
    let payload = json!(["é", 1.5, null, { "b": 2, "a": 1 }]);
    assert_eq!(
        alice.call_within(greeter, "hello", Some(payload.clone()), TIMEOUT),
        Ok(Some(json!({ "hello": payload })))
    );
    let denied = alice.call_within(greeter, "refuse", None, TIMEOUT);
    assert_eq!(denied.unwrap_err().to_string(), "denied: not today");
    alice.close(greeter);
    assert_eq!(
        closed_rx.recv_timeout(TIMEOUT),
        Ok("gone: left".to_string())
    );
    // The visitor's socket is shut down with its portal: the host's stream
    // closes, and its loop ends.
    drop(alice);
    assert_eq!(done_rx.recv_timeout(TIMEOUT), Ok(()));
    let sent: Vec<Vec<u8>> = sent_rx.try_iter().collect();
    // The visitor's first frame enters, and its last one leaves.
    let frames: Vec<Value> = sent
        .iter()
        .map(|data| packager.unpack(data).unwrap())
        .collect();
    assert!(frames.iter().all(|frame| frame["to"] == "greeter"));
    let enter = json!([{ "index": 1, "call": "@enter" }]);
    assert_eq!(frames[0]["queue"], enter);
    let left = json!({ "code": "gone", "message": "left" });
    assert_eq!(frames.last().map(|frame| &frame["error"]), Some(&left));
    sent
}

#[test]
fn two_portals_with_json_on_a_stream_enter_call_get_a_value_and_an_error_and_leave() {
    let sent = run_exchange(Json);
    assert!(sent.iter().all(|data| data.starts_with(b"{\"from\":")));
}

#[test]
fn two_portals_with_a_custom_packager_on_a_stream_enter_call_get_a_value_and_an_error_and_leave() {
    let sent = run_exchange(Prefixed);
    assert!(sent.iter().all(|data| data.starts_with(b"portals:{")));
}

/// A visitor's core on a link of the host, and the packager of that link.
struct VisitorEnd {
    core: Core,
    link: u32,
    packager: &'static dyn Packager,
    /// The data that the link carried, in both directions.
    carried: Vec<Vec<u8>>,
}

/// Packs a frame for the link of `visitor` and unpacks it again, as both
/// ends of the link do, and keeps the data that the link carried.
fn carry_over_link(visitor: &mut VisitorEnd, frame: &[u8]) -> Vec<u8> {
    let data = pack_frame(visitor.packager, frame).unwrap();
    let frame = unpack_frame(visitor.packager, &data).unwrap();
    visitor.carried.push(data);
    frame
}

/// Carries every frame between the host and the visitors until none of them
/// sends another frame, and returns the events reported to the host and to
/// each visitor. A visitor's frame arrives at the host with `who` set to 500
/// plus the visitor's link.
fn exchange_frames(host: &mut Core, visitors: &mut [VisitorEnd]) -> (Vec<Event>, Vec<Vec<Event>>) {
    let (mut host_events, mut visitor_events) = (Vec::new(), vec![Vec::new(); visitors.len()]);
    for _ in 0..100 {
        host.flush();
        let host_frames = host.sent();
        let mut nothing_sent = host_frames.is_empty();
        for (link, frame) in host_frames {
            let at = visitors
                .iter()
                .position(|visitor| visitor.link == link)
                .unwrap();
            let frame = carry_over_link(&mut visitors[at], &frame);
            visitor_events[at].extend(visitors[at].core.arrive(1, 0, &frame, false));
        }
        for visitor in visitors.iter_mut() {
            visitor.core.flush();
            for (_, frame) in visitor.core.sent() {
                nothing_sent = false;
                let frame = carry_over_link(visitor, &frame);
                host_events.extend(host.arrive(visitor.link, 500 + visitor.link, &frame, false));
            }
        }
        if nothing_sent {
            return (host_events, visitor_events);
        }
    }
    panic!("the cores never stopped sending frames");
}

#[test]
fn one_core_serves_a_text_link_and_a_bytes_link_and_a_visitor_on_each_enters_and_calls() {
    let mut host = Core::new().unwrap();
    let greeter = Exposed {
        actions: &["hello"],
        allow: Allow::Everyone,
        ..Exposed::default()
    };
    let hello = |who: u32| pack(&json!(format!("hello, {who}")));
    assert!(host.expose("greeter", greeter, move |call| Ok(hello(call.who))));
    let packagers: [&'static dyn Packager; 2] = [&Json, &Cbor];
    let mut visitors = [1, 2].map(|link| VisitorEnd {
        core: Core::new().unwrap(),
        link,
        packager: packagers[link as usize - 1],
        carried: Vec::new(),
    });
    let visits = visitors
        .each_mut()
        .map(|visitor| visitor.core.open("greeter", 1).unwrap());
    let (host_events, visitor_events) = exchange_frames(&mut host, &mut visitors);
    let senders: Vec<u32> = host_events
        .iter()
        .map(|event| match event {
            Event::Open { name, who, .. } if name == "greeter" => *who,
            _ => panic!("{host_events:?}"),
        })
        .collect();
    assert_eq!(senders, [501, 502]);
    for (events, visit) in visitor_events.iter().zip(visits) {
        assert!(matches!(events[..], [Event::Open { connection, .. }] if connection == visit));
    }
    let calls = [0, 1].map(|at| visitors[at].core.call(visits[at], "hello", None).unwrap());
    let (_, visitor_events) = exchange_frames(&mut host, &mut visitors);
    for at in 0..2 {
        let reply = Event::Reply {
            connection: visits[at],
            index: calls[at],
            answer: Ok(Some(hello(501 + at as u32))),
        };
        assert_eq!(visitor_events[at], [reply]);
    }
    // The first link carried text, and the second bytes.
    let [text, bytes] = visitors.map(|visitor| visitor.carried);
    assert!(text.iter().all(|data| Json.unpack(data).is_some()));
    assert!(bytes.iter().all(|data| Json.unpack(data).is_none()));
    assert!(bytes.iter().all(|data| Cbor.unpack(data).is_some()));
}

/// Returns a host core that exposes `sensor`. Its action `read` replies with
/// `{ "celsius": 21 }`, and everyone may call it.
fn sensor() -> Core {
    let mut host = Core::new().unwrap();
    let sensor = Exposed {
        actions: &["read"],
        allow: Allow::Everyone,
        ..Exposed::default()
    };
    assert!(host.expose("sensor", sensor, |_| Ok(pack(&json!({ "celsius": 21 })))));
    host
}

/// Passes one frame from a visitor to `host`, as text, on a link that carries
/// text, and returns the events and the frames that the host sent, as text.
fn deliver(host: &mut Core, frame: Value) -> (Vec<Event>, Vec<Value>) {
    let text = Json.pack(&frame).unwrap();
    let events = host.arrive(1, 0, &unpack_frame(&Json, &text).unwrap(), false);
    host.flush();
    let sent = host.sent().into_iter();
    let frames = sent.map(|(_, frame)| Json.unpack(&pack_frame(&Json, &frame).unwrap()));
    (events, frames.map(Option::unwrap).collect())
}

/// Enters `sensor` as `id`, and opens the connection with a call to `read`,
/// the visitor's entry 2. Returns the index that the host counts from.
fn open_connection(host: &mut Core, id: &str) -> u64 {
    let enter = json!({ "from": id, "to": "sensor", "sync": 0, "queue": [{ "index": 1, "call": "@enter" }] });
    let (_, frames) = deliver(host, enter);
    let first = frames[0]["queue"][0]["index"].as_u64().unwrap();
    let read = json!({ "from": id, "to": "sensor", "sync": first, "queue": [{ "index": 2, "call": "read" }] });
    let (events, frames) = deliver(host, read);
    assert!(matches!(events[..], [Event::Open { .. }]), "{events:?}");
    let reply = json!({ "index": first + 1, "reply": 2, "payload": { "celsius": 21 } });
    let state = json!({ "from": "sensor", "to": id, "sync": 2, "queue": [reply] });
    assert_eq!(frames, [state]);
    first
}

/// Asserts that the host ended the connection `id` with failed: `events`
/// holds only the end of the connection, and `frames` only the ended frame.
fn assert_ended_with_failed(id: &str, (events, frames): (Vec<Event>, Vec<Value>)) {
    let [Event::Close { name, error, .. }] = &events[..] else {
        panic!("{events:?}");
    };
    assert_eq!(name, "sensor");
    assert_eq!(*error, Error::from(Code::Failed));
    let ended = json!({ "from": "sensor", "to": id, "error": { "code": "failed" } });
    assert_eq!(frames, [ended]);
}

#[test]
fn as_text_a_sync_that_cannot_be_read_ends_a_known_connection_with_failed() {
    let mut host = sensor();
    for (id, sync) in [
        ("b1", json!("3")),
        ("b2", json!(-1)),
        ("b3", json!(4_294_967_296_u64)),
    ] {
        open_connection(&mut host, id);
        let unreadable = json!({ "from": id, "to": "sensor", "sync": sync, "queue": [] });
        assert_ended_with_failed(id, deliver(&mut host, unreadable));
    }
}

#[test]
fn as_text_an_entry_that_cannot_be_read_ends_the_connection_if_it_is_the_next_one_and_is_skipped_if_it_is_a_duplicate()
 {
    let mut host = sensor();
    let first = open_connection(&mut host, "c1");
    // The call's name is empty.
    let unreadable = json!({ "index": 3, "call": "" });
    let next = json!({ "from": "c1", "to": "sensor", "sync": first + 1, "queue": [unreadable] });
    assert_ended_with_failed("c1", deliver(&mut host, next));

    let first = open_connection(&mut host, "c2");
    let unreadable = json!({ "index": 2, "call": "" });
    let after = json!({ "index": 3, "call": "read" });
    let both =
        json!({ "from": "c2", "to": "sensor", "sync": first + 1, "queue": [unreadable, after] });
    let (events, frames) = deliver(&mut host, both);
    assert_eq!(events, []);
    let reply = json!({ "index": first + 2, "reply": 3, "payload": { "celsius": 21 } });
    let state = json!({ "from": "sensor", "to": "c2", "sync": 3, "queue": [reply] });
    assert_eq!(frames, [state]);
}

/// The message of the error that a payload gets if it is not a value that can
/// be read.
const UNREADABLE: &str = "the received bytes are not exactly one readable value";

/// Returns the text of `levels` lists inside each other.
fn lists(levels: usize) -> String {
    "[".repeat(levels) + &"]".repeat(levels)
}

/// Passes a call that carries `payload` to the portal of a host, and then a
/// call that carries 64 levels on the same connection. Asserts that the first
/// one gets failed, and that only the second one runs its action.
fn assert_only_this_call_fails(payload: &str) {
    let mut medium = LocalEther::new();
    let mut end = medium.peer(501);
    let mut host = Portal::new(medium).packager(Json);
    let (told, events) = mpsc::channel();
    let ended = told.clone();
    let sensor = Exposing::new("sensor")
        .allow(Allow::Everyone)
        .action("echo", move |payload, _| {
            let _ = told.send("ran".to_string());
            Ok(payload)
        })
        .on_close(move |_, error| {
            let _ = ended.send(error.to_string());
        });
    host.expose(sensor).unwrap();
    // The test writes the visitor's frames, because no portal sends such a
    // payload. Returns the frame that the host sends in return.
    let mut send = |sync: u64, entry: &str| {
        let text = format!(r#"{{"from":"a1","to":"sensor","sync":{sync},"queue":[{entry}]}}"#);
        end.send(1, text.as_bytes());
        host.step(Duration::ZERO);
        let Arrived::Frame { frame, .. } = end.poll(Duration::ZERO) else {
            panic!("nothing in return for {text}");
        };
        Json.unpack(&frame).unwrap()
    };
    let accepted = send(0, r#"{"index":1,"call":"@enter"}"#);
    let first = accepted["queue"][0]["index"].as_u64().unwrap();
    let call = format!(r#"{{"index":2,"call":"echo","payload":{payload}}}"#);
    let error = json!({ "code": "failed", "message": UNREADABLE });
    let failed = json!({ "index": first + 1, "reply": 2, "error": error });
    let returned = send(first, &call);
    assert_eq!(returned["queue"], json!([failed]), "{payload}: {returned}");
    let deepest = lists(64);
    let call = format!(r#"{{"index":3,"call":"echo","payload":{deepest}}}"#);
    let value: Value = serde_json::from_str(&deepest).unwrap();
    let replied = json!({ "index": first + 2, "reply": 3, "payload": value });
    let returned = send(first + 1, &call);
    assert_eq!(returned["queue"], json!([replied]), "{payload}: {returned}");
    // The connection has not ended.
    assert_eq!(events.try_iter().collect::<Vec<_>>(), ["ran"], "{payload}");
}

#[test]
fn as_text_a_call_whose_payload_is_nested_65_levels_or_deeper_fails_and_the_next_one_runs() {
    for levels in [65, MAX_DEPTH + 1, 300, 1_000] {
        assert_only_this_call_fails(&lists(levels));
    }
}

#[test]
fn as_text_a_call_whose_payload_holds_a_number_too_large_for_a_64_bit_float_fails_and_the_next_one_runs()
 {
    for payload in ["1e999", r#"{"celsius":[21,-1e999]}"#] {
        assert_only_this_call_fails(payload);
    }
}

/// An ether whose other side is a host, `sensor`, which the test writes as
/// text. It replies to `@enter`, and then to each call, with the next one of
/// `payloads`.
struct TextHost {
    payloads: VecDeque<String>,
    replies: VecDeque<String>,
}

impl Ether for TextHost {
    fn send(&mut self, _link: u32, frame: &[u8]) {
        let frame = Json.unpack(frame).unwrap();
        // A frame that only acknowledges carries no entry.
        let Some(call) = frame["queue"][0]["index"].as_u64() else {
            return;
        };
        let (id, index) = (&frame["from"], 40960 + call);
        let payload = self.payloads.pop_front().unwrap();
        let reply = format!(r#"{{"index":{index},"reply":{call},"payload":{payload}}}"#);
        let text = format!(r#"{{"from":"sensor","to":{id},"sync":{call},"queue":[{reply}]}}"#);
        self.replies.push_back(text);
    }

    fn poll(&mut self, wait: Duration) -> Arrived {
        let Some(text) = self.replies.pop_front() else {
            thread::sleep(wait);
            return Arrived::Nothing;
        };
        Arrived::Frame {
            link: 1,
            who: 0,
            frame: text.into_bytes(),
        }
    }
}

/// Returns a visitor's portal on a [`TextHost`] with these payloads.
fn visitor_of(payloads: &[&str]) -> Portal<TextHost> {
    let ether = TextHost {
        payloads: payloads.iter().map(|text| text.to_string()).collect(),
        replies: VecDeque::new(),
    };
    Portal::new(ether).packager(Json)
}

#[test]
fn as_text_a_reply_whose_payload_cannot_be_read_fails_its_call_and_the_visit_stays_open() {
    let nested = [65, MAX_DEPTH + 1, 300, 1_000].map(lists);
    for payload in nested.iter().map(String::as_str).chain(["1e999"]) {
        let mut alice = visitor_of(&["null", payload, "21"]);
        let (closed, ends) = mpsc::channel();
        let entering = Opening::new("sensor").on_close(move |error| {
            let _ = closed.send(error.to_string());
        });
        let sensor = alice.open(entering).unwrap();
        let mut read = || alice.call_within(sensor, "read", None, TIMEOUT);
        let failed = Error {
            code: Code::Failed,
            message: UNREADABLE.into(),
        };
        assert_eq!(read(), Err(failed), "{payload}");
        assert_eq!(read(), Ok(Some(json!(21))), "{payload}");
        assert_eq!(ends.try_iter().count(), 0, "{payload}");
    }
}

#[test]
fn as_text_open_succeeds_even_if_the_reply_to_enter_carries_a_payload_that_cannot_be_converted() {
    for payload in [lists(MAX_DEPTH + 1).as_str(), "1e999"] {
        let mut alice = visitor_of(&[payload, "21"]);
        let sensor = alice.open("sensor").unwrap();
        let read = alice.call_within(sensor, "read", None, TIMEOUT);
        assert_eq!(read, Ok(Some(json!(21))), "{payload}");
    }
}
