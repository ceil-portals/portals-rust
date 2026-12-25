// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! Two cores in one process, a host and a visitor, with every frame carried
//! between them by hand.

use std::sync::{Arc, Mutex};

use portals::{
    Allow, Call, Cbor, Code, Core, Error, Event, Exposed, Limits, Packager, limits, pack, unpack,
};
use serde_json::{Value, json};

/// The single link that the two cores of a test share.
const LINK: u32 = 1;
/// The visitor's identity, as reported to the host.
const WHO: u32 = 501;
/// The host's identity, as reported to the visitor by an ether that identifies
/// it. In the other tests, the visitor's ether identifies nobody.
const HOST: u32 = 601;

/// What a closure returns for an action.
type Answer = Result<Vec<u8>, Error>;

/// Replies to every action with no value.
fn silent(_: Call) -> Answer {
    Ok(Vec::new())
}

/// What `system` exposes in a test: the actions `actions`, which everyone
/// may call.
fn system<'a>(actions: &'a [&'a str]) -> Exposed<'a> {
    Exposed {
        description: Some("this machine"),
        actions,
        allow: Allow::Everyone,
        ..Exposed::default()
    }
}

/// Carries every frame each core has for the other until neither has one,
/// and returns the events reported to the host and to the visitor. Two cores
/// that never fall silent fail the test instead of making it run forever.
fn carry(host: &mut Core, visitor: &mut Core) -> (Vec<Event>, Vec<Event>) {
    let (mut hosted, mut visited) = (Vec::new(), Vec::new());
    for _ in 0..100 {
        host.flush();
        visitor.flush();
        let (down, up) = (host.sent(), visitor.sent());
        if down.is_empty() && up.is_empty() {
            return (hosted, visited);
        }
        for (_, frame) in up {
            hosted.extend(host.arrive(LINK, WHO, &frame, false));
        }
        for (_, frame) in down {
            visited.extend(visitor.arrive(LINK, 0, &frame, false));
        }
    }
    panic!("the two cores never fell silent");
}

/// Returns a host exposing `exposed` under `system`, handled by `act`, a
/// visitor that has entered it, and the visitor's connection.
fn entered(
    exposed: Exposed,
    act: impl FnMut(Call) -> Answer + Send + 'static,
) -> (Core, Core, u32) {
    let (mut host, mut visitor) = (Core::new().unwrap(), Core::new().unwrap());
    assert!(host.expose("system", exposed, act));
    let connection = visitor.open("system", LINK).unwrap();
    carry(&mut host, &mut visitor);
    (host, visitor, connection)
}

/// Returns a host exposing `system`, with the action `fill`, a visitor that
/// has entered it and provides `act`, the host's connection to the visitor,
/// and the visit.
fn brought(act: impl FnMut(Call) -> Answer + Send + 'static) -> (Core, Core, u32, u32) {
    let (mut host, mut visitor) = (Core::new().unwrap(), Core::new().unwrap());
    assert!(host.expose("system", system(&["fill"]), silent));
    let visit = visitor.open_with("system", LINK, act).unwrap();
    let (hosted, _) = carry(&mut host, &mut visitor);
    let [Event::Open { connection, .. }] = hosted.as_slice() else {
        panic!("{hosted:?}");
    };
    (host, visitor, *connection, visit)
}

/// The result of the single call `index`, as reported to its caller.
fn reply(told: &[Event], index: u32) -> Result<Option<Value>, Error> {
    let [
        Event::Reply {
            index: of, answer, ..
        },
    ] = told
    else {
        panic!("{told:?}");
    };
    assert_eq!(*of, index);
    answer
        .clone()
        .map(|value| value.map(|packed| unpack(&packed).unwrap()))
}

/// Makes the single call `action`, and returns its result.
fn asked(
    host: &mut Core,
    visitor: &mut Core,
    connection: u32,
    action: &str,
    payload: Option<&Value>,
) -> Result<Option<Value>, Error> {
    let packed = payload.map(pack);
    let index = visitor.call(connection, action, packed.as_deref()).unwrap();
    let (_, visited) = carry(host, visitor);
    reply(&visited, index)
}

#[test]
fn a_visitor_enters_an_exposed_name_and_both_sides_are_told() {
    let (mut host, mut visitor) = (Core::new().unwrap(), Core::new().unwrap());
    let everyone = Exposed {
        allow: Allow::Everyone,
        ..Exposed::default()
    };
    assert!(host.expose("system", everyone, silent));
    let connection = visitor.open("system", LINK).unwrap();
    let (hosted, visited) = carry(&mut host, &mut visitor);
    let [Event::Open { name, who, .. }] = hosted.as_slice() else {
        panic!("{hosted:?}");
    };
    assert_eq!((name.as_str(), *who), ("system", WHO));
    assert_eq!(
        visited,
        [Event::Open {
            connection,
            name: "system".into(),
            who: 0
        }]
    );
}

#[test]
fn describe_is_answered_by_the_core_with_the_type() {
    let typed = Exposed {
        kind: Some("space"),
        ..system(&["schema", "get", "set", "call"])
    };
    let (mut host, mut visitor, connection) = entered(typed, silent);
    assert_eq!(
        asked(&mut host, &mut visitor, connection, "@describe", None),
        Ok(Some(json!({
            "id": "system",
            "description": "this machine",
            "type": "space",
            "actions": {},
        })))
    );
    let bare = Exposed {
        allow: Allow::Everyone,
        ..Exposed::default()
    };
    assert!(host.expose("bare", bare, silent));
    let bare = visitor.open("bare", LINK).unwrap();
    carry(&mut host, &mut visitor);
    let described = asked(&mut host, &mut visitor, bare, "@describe", None);
    assert_eq!(described.unwrap().unwrap()["description"], json!(""));
}

#[test]
fn an_action_is_handed_who_asks_and_the_payload_and_its_answer_is_the_reply() {
    /// A call as its closure received it.
    type Asked = (String, u32, Vec<u8>);
    let seen: Arc<Mutex<Vec<Asked>>> = Arc::default();
    let act = {
        let seen = seen.clone();
        move |call: Call| {
            let asked = (call.action.to_string(), call.who, call.payload.to_vec());
            seen.lock().unwrap().push(asked);
            match call.action {
                "read" => Ok(pack(&json!({ "type": "object" }))),
                "reset" => Ok(Vec::new()),
                "rename" => Err(Code::Denied.into()),
                _ => Err(Code::Unknown.into()),
            }
        }
    };
    let actions = ["read", "reset", "rename", "ring"];
    let (mut host, mut visitor, connection) = entered(system(&actions), act);
    let mut ask = |action: &str, payload: Option<&Value>| {
        asked(&mut host, &mut visitor, connection, action, payload)
    };
    assert_eq!(ask("read", None), Ok(Some(json!({ "type": "object" }))));
    assert_eq!(ask("reset", Some(&json!([]))), Ok(None));
    assert_eq!(
        ask("rename", Some(&json!([["a"], 1]))),
        Err(Code::Denied.into())
    );
    assert_eq!(ask("ring", None), Err(Code::Unknown.into()));
    // A name that is not listed never reaches the closure.
    assert_eq!(ask("write", None), Err(Code::Unknown.into()));
    assert_eq!(
        *seen.lock().unwrap(),
        [
            ("read".to_string(), WHO, vec![]),
            ("reset".to_string(), WHO, vec![0x80]),
            ("rename".to_string(), WHO, pack(&json!([["a"], 1]))),
            ("ring".to_string(), WHO, vec![]),
        ]
    );
}

#[test]
fn an_answer_no_frame_carries_is_failed_and_an_answering_panic_too() {
    let act = |call: Call| match call.action {
        "short" => Ok(pack(&json!("a".repeat(60_000)))),
        "long" => Ok(pack(&json!("a".repeat(70_000)))),
        _ => panic!("no answer"),
    };
    let (mut host, mut visitor, connection) = entered(system(&["short", "long", "panics"]), act);
    let mut ask = |action: &str| asked(&mut host, &mut visitor, connection, action, None);
    assert_eq!(ask("short"), Ok(Some(json!("a".repeat(60_000)))));
    assert_eq!(ask("long"), Err(Code::Failed.into()));
    assert_eq!(
        ask("panics").unwrap_err().to_string(),
        "failed: the action panicked"
    );
    assert_eq!(ask("short").map(|value| value.is_some()), Ok(true));
}

#[test]
fn a_name_taken_back_ends_its_visitors_and_only_they_are_told() {
    let (mut host, mut visitor, connection) = entered(system(&[]), silent);
    host.unexpose("system");
    let (hosted, visited) = carry(&mut host, &mut visitor);
    assert_eq!(hosted, []);
    assert_eq!(
        visited,
        [Event::Close {
            connection,
            name: "system".into(),
            who: 0,
            error: Error {
                code: Code::Gone,
                message: "closed".into(),
            },
        }]
    );
    assert_eq!(visitor.call(connection, "read", None), None);
}

#[test]
fn unexposing_a_name_leaves_the_visitors_of_another_name_and_this_side_s_visit_to_the_same_name() {
    /// Returns the connection of the visitor that entered `name`. `visits` are
    /// the visits of the side that these events were reported to.
    fn visitor_of(name: &str, told: &[Event], visits: &[u32]) -> u32 {
        let opened = |event: &Event| match event {
            Event::Open {
                connection,
                name: entered,
                ..
            } if entered == name && !visits.contains(connection) => Some(*connection),
            _ => None,
        };
        told.iter().find_map(opened).unwrap()
    }
    let here = |_: Call| Ok(pack(&json!("here")));
    let (mut one, mut two) = (Core::new().unwrap(), Core::new().unwrap());
    assert!(one.expose("system", system(&[]), silent));
    assert!(one.expose("lamp", system(&[]), silent));
    assert!(two.expose("system", system(&[]), silent));
    let from_two = ["system", "lamp"].map(|name| two.open_with(name, LINK, here).unwrap());
    let from_one = one.open_with("system", LINK, here).unwrap();
    let (told_one, told_two) = carry(&mut one, &mut two);
    let at_lamp = visitor_of("lamp", &told_one, &[from_one]);
    let at_system = visitor_of("system", &told_two, &from_two);
    one.unexpose("system");
    carry(&mut one, &mut two);
    // On both connections that are left, a call reaches the visitor, and its
    // reply is reported.
    let index = one.call(at_lamp, "where", None).unwrap();
    let (told, _) = carry(&mut one, &mut two);
    assert_eq!(reply(&told, index), Ok(Some(json!("here"))));
    let index = two.call(at_system, "where", None).unwrap();
    let (_, told) = carry(&mut one, &mut two);
    assert_eq!(reply(&told, index), Ok(Some(json!("here"))));
}

#[test]
fn a_visitor_that_leaves_is_told_to_the_host_alone() {
    let (mut host, mut visitor, connection) = entered(system(&[]), silent);
    visitor.close(connection);
    let (hosted, visited) = carry(&mut host, &mut visitor);
    assert_eq!(visited, []);
    let [
        Event::Close {
            name, who, error, ..
        },
    ] = hosted.as_slice()
    else {
        panic!("{hosted:?}");
    };
    assert_eq!((name.as_str(), *who), ("system", WHO));
    assert_eq!(error.to_string(), "gone: left");
}

#[test]
fn a_link_that_ended_ends_its_visitors_and_its_visits_with_the_reason_and_sends_nothing() {
    let (mut host, mut visitor, _) = entered(system(&[]), silent);
    // The host visits a name the other side exposes too, over the same link.
    assert!(visitor.expose("back", system(&[]), silent));
    let visit = host.open("back", LINK).unwrap();
    carry(&mut host, &mut visitor);
    let ended = host.link_ended(LINK, "the stream closed");
    let gone = Error {
        code: Code::Gone,
        message: "the stream closed".into(),
    };
    let [
        Event::Close {
            name, who, error, ..
        },
        Event::Close {
            connection,
            name: back,
            who: visited,
            error: too,
        },
    ] = ended.as_slice()
    else {
        panic!("{ended:?}");
    };
    assert_eq!((name.as_str(), *who, error), ("system", WHO, &gone));
    // The other side is `WHO` as a visitor, and as the host of this visit too.
    assert_eq!(
        (*connection, back.as_str(), *visited, too),
        (visit, "back", WHO, &gone)
    );
    host.flush();
    assert_eq!(host.sent(), []);
    assert_eq!(host.link_ended(LINK, "the stream closed"), []);

    // An empty reason means no message.
    let (mut host, _visitor, _) = entered(system(&[]), silent);
    let ended = host.link_ended(LINK, "");
    let [Event::Close { error, .. }] = ended.as_slice() else {
        panic!("{ended:?}");
    };
    assert_eq!(error, &Error::from(Code::Gone));
}

#[test]
fn entering_a_name_nobody_exposes_ends_with_gone() {
    let (mut host, mut visitor) = (Core::new().unwrap(), Core::new().unwrap());
    let connection = visitor.open("nothing", LINK).unwrap();
    let (hosted, visited) = carry(&mut host, &mut visitor);
    assert_eq!(hosted, []);
    assert_eq!(
        visited,
        [Event::Close {
            connection,
            name: "nothing".into(),
            who: 0,
            error: Code::Gone.into(),
        }]
    );
}

#[test]
fn an_id_is_1_to_36_visible_characters() {
    let (mut host, mut visitor) = (Core::new().unwrap(), Core::new().unwrap());
    let (longest, longer) = ("a".repeat(36), "a".repeat(37));
    for not_an_id in ["", longer.as_str(), "a name"] {
        assert!(
            !host.expose(not_an_id, system(&[]), silent),
            "{not_an_id:?}"
        );
        assert_eq!(visitor.open(not_an_id, LINK), None, "{not_an_id:?}");
    }
    assert!(host.expose(&longest, system(&[]), silent));
    let connection = visitor.open(&longest, LINK).unwrap();
    let (_, visited) = carry(&mut host, &mut visitor);
    assert_eq!(
        visited,
        [Event::Open {
            connection,
            name: longest,
            who: 0
        }]
    );
}

#[test]
fn an_action_name_that_is_empty_or_starts_with_an_at_sign_is_not_exposed() {
    let mut host = Core::new().unwrap();
    for name in ["", "@", "@secret", "@describe"] {
        let exposed = host.expose("system", system(&["read", name]), silent);
        assert!(!exposed, "{name:?}");
    }
    assert!(host.expose("system", system(&["read", "a@b"]), silent));
}

#[test]
fn a_call_with_an_empty_name_is_not_queued_on_either_side_and_nothing_is_sent() {
    let (mut host, mut visitor, connection, visit) = brought(silent);
    assert_eq!(visitor.call(visit, "", None), None);
    assert_eq!(host.call(connection, "", None), None);
    for core in [&mut host, &mut visitor] {
        core.flush();
        assert_eq!(core.sent(), []);
    }
}

#[test]
fn a_core_has_so_many_places_for_names_and_a_name_stands_once() {
    let fixed = Limits {
        names: 32,
        connections: 64,
        frame: 65_510,
        queue: 65_535,
    };
    assert_eq!(limits(), fixed);
    let mut host = Core::new().unwrap();
    for at in 0..fixed.names {
        let name = format!("portal-{at}");
        assert!(host.expose(&name, system(&[]), silent), "{at}");
    }
    assert!(!host.expose("one-more", system(&[]), silent));
    assert!(!host.expose("portal-0", system(&[]), silent));
    host.unexpose("portal-0");
    assert!(host.expose("one-more", system(&[]), silent));
}

#[test]
fn the_largest_frame_of_a_core_is_65_510_bytes_long() {
    let (_host, mut visitor, visit) = entered(system(&["fill"]), silent);
    // The queue holds more than one frame can carry: large calls, and then the
    // smallest ones, which fill the frame up to its last few bytes.
    let large = pack(&json!("a".repeat(1_000)));
    for payload in [Some(large.as_slice()), None] {
        while visitor.call(visit, "fill", payload).is_some() {}
    }
    visitor.flush();
    let length = visitor.sent()[0].1.len();
    assert!((65_496..=65_510).contains(&length), "{length}");
}

#[test]
fn open_without_act_replies_to_describe_with_no_actions_and_to_any_other_call_with_unknown() {
    let (mut host, mut visitor) = (Core::new().unwrap(), Core::new().unwrap());
    assert!(host.expose("system", system(&[]), silent));
    visitor.open("system", LINK).unwrap();
    let (hosted, _) = carry(&mut host, &mut visitor);
    let [Event::Open { connection, .. }] = hosted.as_slice() else {
        panic!("{hosted:?}");
    };
    let connection = *connection;
    let mut back = |action: &str| {
        let index = host.call(connection, action, None).unwrap();
        let (hosted, visited) = carry(&mut host, &mut visitor);
        assert_eq!(visited, []);
        reply(&hosted, index)
    };
    assert_eq!(back("name"), Err(Code::Unknown.into()));
    assert_eq!(
        back("@describe"),
        Ok(Some(json!({ "description": "", "actions": {} })))
    );
}

#[test]
fn open_with_passes_describe_to_act_like_any_other_call_and_the_host_gets_its_reply() {
    let lamp = json!({ "description": "a lamp", "actions": { "toggle": {} } });
    let reached: Arc<Mutex<Vec<String>>> = Arc::default();
    let act = {
        let (reached, packed) = (reached.clone(), pack(&lamp));
        move |call: Call| {
            reached.lock().unwrap().push(call.action.to_string());
            Ok(packed.clone())
        }
    };
    let (mut host, mut visitor, connection, _) = brought(act);
    let index = host.call(connection, "@describe", None).unwrap();
    let (hosted, _) = carry(&mut host, &mut visitor);
    assert_eq!(reply(&hosted, index), Ok(Some(lamp)));
    // A host calls no other reserved name on its visitor.
    assert_eq!(host.call(connection, "@enter", None), None);
    assert_eq!(*reached.lock().unwrap(), ["@describe"]);
}

#[test]
fn act_is_handed_the_connection_the_call_came_on_on_either_side() {
    /// Each call as a closure received it: the name, who, the connection.
    type Seen = Arc<Mutex<Vec<(String, u32, u32)>>>;
    fn noting(seen: &Seen) -> impl FnMut(Call) -> Answer + Send + 'static {
        let seen = seen.clone();
        move |call: Call| {
            let asked = (call.name.to_string(), call.who, call.connection);
            seen.lock().unwrap().push(asked);
            Ok(Vec::new())
        }
    }
    let seen: Seen = Arc::default();
    let (mut host, mut visitor) = (Core::new().unwrap(), Core::new().unwrap());
    assert!(host.expose("system", system(&["read"]), noting(&seen)));
    // A visit first, so that the two sides' connection numbers differ.
    visitor.open("nothing", LINK).unwrap();
    let visit = visitor.open_with("system", LINK, noting(&seen)).unwrap();
    let (hosted, _) = carry(&mut host, &mut visitor);
    let [Event::Open { connection, .. }] = hosted.as_slice() else {
        panic!("{hosted:?}");
    };
    assert_ne!(*connection, visit);
    assert_eq!(
        asked(&mut host, &mut visitor, visit, "read", None),
        Ok(None)
    );
    host.call(*connection, "back", None).unwrap();
    carry(&mut host, &mut visitor);
    assert_eq!(
        *seen.lock().unwrap(),
        [
            ("system".to_string(), WHO, *connection),
            ("system".to_string(), 0, visit),
        ]
    );
}

#[test]
fn the_host_calls_what_the_visitor_brought_and_gets_its_value_or_its_error() {
    let act = |call: Call| match call.action {
        "name" => Ok(pack(
            &json!({ "name": "kitchen", "asked": unpack(call.payload) }),
        )),
        "heat" => Err(Error {
            code: Code::Failed,
            message: "the target would be above limits.high".into(),
        }),
        "panics" => panic!("no answer"),
        _ => Err(Code::Unknown.into()),
    };
    let (mut host, mut visitor, connection, _) = brought(act);
    let mut back = |action: &str, payload: Option<&Value>| {
        let packed = payload.map(pack);
        let index = host.call(connection, action, packed.as_deref()).unwrap();
        let (hosted, _) = carry(&mut host, &mut visitor);
        reply(&hosted, index)
    };
    assert_eq!(
        back("name", Some(&json!(["a"]))),
        Ok(Some(json!({ "name": "kitchen", "asked": ["a"] })))
    );
    // An action that the visitor does not provide is unknown.
    assert_eq!(back("rename", None), Err(Code::Unknown.into()));
    assert_eq!(
        back("heat", None).unwrap_err().to_string(),
        "failed: the target would be above limits.high"
    );
    assert_eq!(
        back("panics", None).unwrap_err().to_string(),
        "failed: the action panicked"
    );
    assert_eq!(
        back("name", None),
        Ok(Some(json!({ "name": "kitchen", "asked": null })))
    );
}

#[test]
fn an_answer_that_finds_no_room_is_kept_and_arrives_once_the_host_has_confirmed() {
    let ran: Arc<Mutex<u32>> = Arc::default();
    let act = {
        let ran = ran.clone();
        move |_: Call| {
            *ran.lock().unwrap() += 1;
            Ok(pack(&json!("pong")))
        }
    };
    let (mut host, mut visitor, connection, visit) = brought(act);
    let index = host.call(connection, "ping", None).unwrap();
    // The visitor's own calls fill its queue, and none of them is
    // acknowledged.
    let mut calls = 0;
    for size in [30_000, 1_000, 30] {
        let payload = pack(&json!("a".repeat(size)));
        while visitor.call(visit, "fill", Some(&payload)).is_some() {
            calls += 1;
        }
    }
    while visitor.call(visit, "fill", None).is_some() {
        calls += 1;
    }
    // The visitor accepts the host's call as soon as it arrives, and its
    // reply does not fit in the queue.
    host.flush();
    for (_, frame) in host.sent() {
        assert_eq!(visitor.arrive(LINK, 0, &frame, false), []);
    }
    assert_eq!(*ran.lock().unwrap(), 1);
    // Nothing is lost: once the host has acknowledged the visitor's calls,
    // the reply arrives exactly once, and every call of the visitor gets a
    // reply.
    let (hosted, visited) = carry(&mut host, &mut visitor);
    assert_eq!(reply(&hosted, index), Ok(Some(json!("pong"))));
    assert_eq!(visited.len(), calls);
    let answered = |event: &Event| {
        matches!(
            event,
            Event::Reply {
                answer: Ok(None),
                ..
            }
        )
    };
    assert!(visited.iter().all(answered), "{visited:?}");
    assert_eq!(*ran.lock().unwrap(), 1);
}

/// How many replies of `counting(10_000)` fit in the queue of a connection: six
/// large ones, and a small one after each.
const FIT: usize = 12;

/// Returns the number of times that `act` ran, and an `act` that replies with
/// that number. Its first reply, and every other one after it, is `size` bytes
/// larger.
fn counting(size: usize) -> (Arc<Mutex<usize>>, impl FnMut(Call) -> Answer + Send) {
    let ran: Arc<Mutex<usize>> = Arc::default();
    let act = {
        let ran = ran.clone();
        move |_: Call| {
            let mut ran = ran.lock().unwrap();
            *ran += 1;
            Ok(pack(&json!([*ran, "a".repeat(*ran % 2 * size)])))
        }
    };
    (ran, act)
}

/// Makes `count` calls to the visitor in one frame. The host gets none of the
/// visitor's frames, so it acknowledges nothing. Returns the visitor's events.
fn call_at_once(host: &mut Core, visitor: &mut Core, connection: u32, count: usize) -> Vec<Event> {
    for _ in 0..count {
        host.call(connection, "ping", None).unwrap();
    }
    host.flush();
    let sent = host.sent().into_iter();
    sent.flat_map(|(_, frame)| visitor.arrive(LINK, 0, &frame, false))
        .collect()
}

#[test]
fn the_256_replies_that_a_visit_can_keep_arrive_once_each_in_the_order_of_their_actions() {
    let (_, act) = counting(10_000);
    let (mut host, mut visitor, connection, _) = brought(act);
    let told = call_at_once(&mut host, &mut visitor, connection, FIT + 256);
    assert_eq!(told, []);
    let (hosted, visited) = carry(&mut host, &mut visitor);
    assert_eq!(visited, []);
    let number = |event: &Event| match event {
        Event::Reply {
            answer: Ok(Some(packed)),
            ..
        } => unpack(packed).unwrap()[0].as_u64().unwrap(),
        _ => panic!("{event:?}"),
    };
    let numbers: Vec<u64> = hosted.iter().map(number).collect();
    assert_eq!(numbers, (1..=FIT as u64 + 256).collect::<Vec<_>>());
}

#[test]
fn a_visit_that_would_keep_one_more_reply_ends_with_gone_on_both_sides_and_runs_no_more_actions() {
    let (ran, act) = counting(10_000);
    let (mut host, mut visitor, connection, visit) = brought(act);
    let told = call_at_once(&mut host, &mut visitor, connection, 1_000);
    let gone = |connection, who| Event::Close {
        connection,
        name: "system".into(),
        who,
        error: Error {
            code: Code::Gone,
            message: "more than 256 replies wait for space in the queue".into(),
        },
    };
    assert_eq!(told, [gone(visit, 0)]);
    assert_eq!(*ran.lock().unwrap(), FIT + 256 + 1);
    // The ended frame is all that the visitor sends.
    let (hosted, visited) = carry(&mut host, &mut visitor);
    assert_eq!(hosted, [gone(connection, WHO)]);
    assert_eq!(visited, []);
    assert_eq!(visitor.call(visit, "fill", None), None);
}

#[test]
fn replies_that_fit_in_the_queue_are_not_limited_in_number() {
    let (ran, act) = counting(0);
    let (mut host, mut visitor, connection, _) = brought(act);
    let told = call_at_once(&mut host, &mut visitor, connection, 3_000);
    assert_eq!(told, []);
    let (hosted, _) = carry(&mut host, &mut visitor);
    assert_eq!((hosted.len(), *ran.lock().unwrap()), (3_000, 3_000));
}

#[test]
fn a_reply_that_refers_to_no_pending_call_is_ignored_on_either_side() {
    /// Lets `caller` make a call, and passes it the reply of `other` between a
    /// reply to a call that was never made and a second reply to the same call.
    /// Each core comes with the identity that the other one remembers for it:
    /// a frame from any other sender is dropped.
    fn check(caller: (&mut Core, u32), other: (&mut Core, u32), connection: u32) {
        let ((caller, caller_who), (other, other_who)) = (caller, other);
        let index = caller.call(connection, "fill", None).unwrap();
        caller.flush();
        for (_, frame) in caller.sent() {
            other.arrive(LINK, caller_who, &frame, false);
        }
        other.flush();
        let mut frame = Cbor.unpack(&other.sent()[0].1).unwrap();
        let first = frame["queue"][0]["index"].as_u64().unwrap();
        assert_eq!(frame["queue"][0]["reply"], index);
        frame["queue"] = json!([
            { "index": first, "reply": index + 1 },
            { "index": first + 1, "reply": index, "payload": "the reply" },
            { "index": first + 2, "reply": index, "payload": "the same again" },
        ]);
        let told = caller.arrive(LINK, other_who, &Cbor.pack(&frame).unwrap(), false);
        assert_eq!(reply(&told, index), Ok(Some(json!("the reply"))));
    }
    let (mut host, mut visitor, _, visit) = brought(silent);
    check((&mut visitor, WHO), (&mut host, 0), visit);
    let (mut host, mut visitor, connection, _) = brought(silent);
    check((&mut host, 0), (&mut visitor, WHO), connection);
}

#[test]
fn a_visit_ends_with_gone_if_the_sync_of_its_host_is_not_the_index_of_one_of_its_entries() {
    // The visitor's entries are `@enter`, 1, and a call, 2. Until the host has
    // accepted the visit, the call waits behind `@enter`, and only 1 is valid.
    for (accepted, sync, valid) in [
        (true, 0, false),
        (true, 1, true),
        (true, 2, true),
        (true, 3, false),
        (false, 0, false),
        (false, 1, true),
        (false, 2, false),
    ] {
        let (mut host, mut visitor) = (Core::new().unwrap(), Core::new().unwrap());
        assert!(host.expose("system", system(&["read"]), silent));
        let visit = visitor.open("system", LINK).unwrap();
        if accepted {
            carry(&mut host, &mut visitor);
        }
        assert_eq!(visitor.call(visit, "read", None), Some(2));
        visitor.flush();
        for (_, frame) in visitor.sent() {
            host.arrive(LINK, WHO, &frame, false);
        }
        host.flush();
        // The host's frame carries the reply to the call, or to `@enter`.
        let mut frame = Cbor.unpack(&host.sent()[0].1).unwrap();
        frame["sync"] = json!(sync);
        let told = visitor.arrive(LINK, 0, &Cbor.pack(&frame).unwrap(), false);
        visitor.flush();
        let sent = visitor.sent().into_iter();
        let sent: Vec<Value> = sent
            .map(|(_, frame)| Cbor.unpack(&frame).unwrap())
            .collect();
        let case = format!("accepted: {accepted}, sync: {sync}, {told:?}, {sent:?}");
        if valid {
            let accepts = matches!(told[..], [Event::Open { .. } | Event::Reply { .. }]);
            assert!(accepts, "{case}");
            // The visitor still sends the entries above the `sync`.
            let left = sent[0]["queue"].as_array().map(Vec::len);
            assert_eq!(left, Some(2 - sync), "{case}");
        } else {
            // Nothing of the frame is accepted, and the visitor sends the ended
            // frame and nothing else.
            let gone = Event::Close {
                connection: visit,
                name: "system".into(),
                who: 0,
                error: Code::Gone.into(),
            };
            let id = &frame["to"];
            let ended = json!({ "from": id, "to": "system", "error": { "code": "gone" } });
            assert_eq!((&told, &sent), (&vec![gone], &vec![ended]), "{case}");
            assert_eq!(visitor.call(visit, "read", None), None);
        }
    }
}

/// Carries the visitor's frames to the host, and then the host's frames to the
/// visitor, over an ether that identifies both. Returns the events reported to
/// the host and to the visitor.
fn exchange(host: &mut Core, visitor: &mut Core) -> (Vec<Event>, Vec<Event>) {
    visitor.flush();
    let up = visitor.sent().into_iter();
    let hosted = up.flat_map(|(_, frame)| host.arrive(LINK, WHO, &frame, false));
    let hosted = hosted.collect();
    host.flush();
    let down = host.sent().into_iter();
    let visited = down.flat_map(|(_, frame)| visitor.arrive(LINK, HOST, &frame, false));
    (hosted, visited.collect())
}

#[test]
fn the_events_of_a_visit_and_the_calls_into_it_report_the_identity_of_its_host() {
    /// Ends the visit. The `u32` is its connection at the host.
    type End = fn(&mut Core, u32);
    let ends: [End; 2] = [
        |host, _| host.unexpose("system"),
        // More calls than the visit can keep replies for.
        |host, connection| {
            (0..1_000).for_each(|_| assert!(host.call(connection, "ping", None).is_some()));
        },
    ];
    for end in ends {
        let callers: Arc<Mutex<Vec<u32>>> = Arc::default();
        let (_, mut count) = counting(10_000);
        let act = {
            let callers = callers.clone();
            move |call: Call| {
                callers.lock().unwrap().push(call.who);
                count(call)
            }
        };
        let (mut host, mut visitor) = (Core::new().unwrap(), Core::new().unwrap());
        assert!(host.expose("system", system(&[]), silent));
        visitor.open_with("system", LINK, act).unwrap();
        let (_, opened) = exchange(&mut host, &mut visitor);
        let (hosted, _) = exchange(&mut host, &mut visitor);
        let [Event::Open { connection, .. }] = hosted[..] else {
            panic!("{hosted:?}");
        };
        host.call(connection, "ping", None).unwrap();
        exchange(&mut host, &mut visitor);
        end(&mut host, connection);
        let (_, closed) = exchange(&mut host, &mut visitor);
        assert!(
            matches!(opened[..], [Event::Open { who: HOST, .. }]),
            "{opened:?}"
        );
        assert!(
            matches!(closed[..], [Event::Close { who: HOST, .. }]),
            "{closed:?}"
        );
        let callers = callers.lock().unwrap();
        assert!(!callers.is_empty() && callers.iter().all(|who| *who == HOST));
    }
    // A visit that the host rejects gets no reply to `@enter`, so it reports
    // nobody.
    let (mut host, mut visitor) = (Core::new().unwrap(), Core::new().unwrap());
    visitor.open("nothing", LINK).unwrap();
    let (_, closed) = exchange(&mut host, &mut visitor);
    assert!(
        matches!(closed[..], [Event::Close { who: 0, .. }]),
        "{closed:?}"
    );
}

#[test]
fn a_frame_from_another_sender_changes_nothing_on_a_visit_and_gets_no_frame_in_return() {
    let (ran, act) = counting(0);
    let (mut host, mut visitor) = (Core::new().unwrap(), Core::new().unwrap());
    assert!(host.expose("system", system(&["read"]), |_| Ok(pack(&json!(21)))));
    let visit = visitor.open_with("system", LINK, act).unwrap();
    exchange(&mut host, &mut visitor);
    let index = visitor.call(visit, "read", None).unwrap();
    visitor.flush();
    for (_, frame) in visitor.sent() {
        host.arrive(LINK, WHO, &frame, false);
    }
    host.flush();
    let genuine = host.sent().remove(0).1;
    let frame = Cbor.unpack(&genuine).unwrap();
    let (host_id, id, next) = (&frame["from"], &frame["to"], &frame["queue"][0]["index"]);
    // The reply that the visitor waits for, a call into the visit, an entry that
    // cannot be read, a `sync` that is no index of the visitor, and the ended
    // frame.
    let with = |sync: u32, entry: Value| json!({ "from": host_id, "to": id, "sync": sync, "queue": [entry] });
    for forged in [
        frame.clone(),
        with(index, json!({ "index": next, "call": "ping" })),
        with(index, json!({ "index": next, "call": "" })),
        with(index + 1, json!({ "index": next, "reply": index })),
        json!({ "from": host_id, "to": id, "error": { "code": "gone" } }),
    ] {
        let told = visitor.arrive(LINK, HOST + 1, &Cbor.pack(&forged).unwrap(), false);
        visitor.flush();
        assert_eq!((told, visitor.sent()), (vec![], vec![]), "{forged}");
    }
    assert_eq!(*ran.lock().unwrap(), 0);
    // The call is not acknowledged, so the visitor resends it, and the reply
    // from the host is still the next entry.
    visitor.tick();
    visitor.flush();
    let resent = Cbor.unpack(&visitor.sent()[0].1).unwrap();
    assert_eq!(resent["queue"], json!([{ "index": index, "call": "read" }]));
    let told = visitor.arrive(LINK, HOST, &genuine, false);
    assert_eq!(reply(&told, index), Ok(Some(json!(21))));
}

#[test]
fn over_a_link_that_only_responds_a_waiting_reply_is_in_the_response_to_every_frame() {
    for only_responds in [true, false] {
        for next in ["the same entries again", "a new call", "no entry"] {
            let act = |_: Call| Ok(pack(&json!(21)));
            let (mut host, mut visitor, visit) = entered(system(&["read"]), act);
            // Returns the entries of each frame that the host sends in return.
            let mut respond = |frame: &[u8]| -> Vec<Value> {
                host.arrive(LINK, WHO, frame, only_responds);
                host.flush();
                let sent = host.sent().into_iter();
                sent.map(|(_, frame)| Cbor.unpack(&frame).unwrap()["queue"].take())
                    .collect()
            };
            let index = visitor.call(visit, "read", None).unwrap();
            visitor.flush();
            let mut frame = visitor.sent().remove(0).1;
            // No request is open when the host replies, so its frame is dropped.
            let dropped = respond(&frame);
            assert_eq!(dropped[0][0]["reply"], index);
            assert_eq!(dropped[0][0]["payload"], 21);
            if next == "a new call" {
                visitor.call(visit, "read", None).unwrap();
                visitor.flush();
                frame = visitor.sent().remove(0).1;
            } else if next == "no entry" {
                let mut empty = Cbor.unpack(&frame).unwrap();
                empty["queue"] = json!([]);
                frame = Cbor.pack(&empty).unwrap();
            }
            // The first response is lost, and the same frame arrives again.
            for _ in 0..2 {
                let expected = if only_responds { &dropped[..] } else { &[] };
                let case = format!("{next}, only_responds: {only_responds}");
                assert_eq!(respond(&frame), expected, "{case}");
            }
        }
    }
}

#[test]
fn resend_sends_what_is_not_acknowledged_on_its_link_before_the_next_tick_and_nothing_else() {
    let (mut host, mut visitor, calling) = entered(system(&["read"]), silent);
    // On the same link, another visit whose entries are all acknowledged.
    visitor.open("system", LINK).unwrap();
    carry(&mut host, &mut visitor);
    // Returns the entries of each frame that a request sends.
    let resent = |visitor: &mut Core, link| -> Vec<Value> {
        visitor.resend(link);
        visitor.flush();
        let sent = visitor.sent().into_iter();
        sent.map(|(_, frame)| Cbor.unpack(&frame).unwrap()["queue"].take())
            .collect()
    };
    let nothing: [Value; 0] = [];
    assert_eq!(resent(&mut visitor, LINK), nothing);
    let index = visitor.call(calling, "read", None).unwrap();
    visitor.flush();
    assert_eq!(visitor.sent().len(), 1);
    // That frame is lost. Without a tick, nothing is sent.
    visitor.flush();
    assert_eq!(visitor.sent(), []);
    // One frame is sent for each request, and none for a link without
    // connections.
    let call = [json!([{ "index": index, "call": "read" }])];
    assert_eq!(resent(&mut visitor, LINK), call);
    assert_eq!(resent(&mut visitor, LINK), call);
    assert_eq!(resent(&mut visitor, LINK + 1), nothing);
}

#[test]
fn nobody_gets_in_where_nothing_says_who_does() {
    let (mut host, mut visitor) = (Core::new().unwrap(), Core::new().unwrap());
    let unsaid = Exposed {
        description: Some("a sensor"),
        actions: &["read"],
        ..Exposed::default()
    };
    assert!(host.expose("sensor", unsaid, silent));
    let connection = visitor.open("sensor", LINK).unwrap();
    let (hosted, visited) = carry(&mut host, &mut visitor);
    assert_eq!(hosted, []);
    assert_eq!(
        visited,
        [Event::Close {
            connection,
            name: "sensor".into(),
            who: 0,
            error: Code::Denied.into(),
        }]
    );
}

#[test]
fn allow_if_is_asked_for_every_call_enter_first_with_who_and_the_action() {
    let asked_of: Arc<Mutex<Vec<(u32, String)>>> = Arc::default();
    let allow = {
        let asked_of = asked_of.clone();
        Allow::If(Box::new(move |who, action| {
            asked_of.lock().unwrap().push((who, action.to_string()));
            action != "write"
        }))
    };
    let exposed = Exposed {
        actions: &["read", "write"],
        allow,
        ..Exposed::default()
    };
    let (mut host, mut visitor, connection) = entered(exposed, |_| Ok(pack(&json!(21))));
    let mut ask = |action: &str| asked(&mut host, &mut visitor, connection, action, None);
    assert_eq!(ask("read"), Ok(Some(json!(21))));
    assert_eq!(ask("write"), Err(Code::Denied.into()));
    assert!(ask("@describe").is_ok());
    let asked_of = asked_of.lock().unwrap();
    let said: Vec<(u32, &str)> = asked_of
        .iter()
        .map(|(who, action)| (*who, action.as_str()))
        .collect();
    assert_eq!(
        said,
        [
            (WHO, "@enter"),
            (WHO, "read"),
            (WHO, "write"),
            (WHO, "@describe")
        ]
    );

    // A visitor that it rejects receives the ended frame with denied.
    let (mut host, mut visitor) = (Core::new().unwrap(), Core::new().unwrap());
    let shut = Exposed {
        allow: Allow::If(Box::new(|who, _| who != WHO)),
        ..Exposed::default()
    };
    assert!(host.expose("sensor", shut, silent));
    visitor.open("sensor", LINK).unwrap();
    let (_, visited) = carry(&mut host, &mut visitor);
    let [Event::Close { error, .. }] = visited.as_slice() else {
        panic!("{visited:?}");
    };
    assert_eq!(error.code, Code::Denied);
}

#[test]
fn describe_lists_the_actions_where_there_is_no_type() {
    let exposed = Exposed {
        description: Some("a sensor"),
        ..system(&["read", "write"])
    };
    let (mut host, mut visitor, connection) = entered(exposed, silent);
    assert_eq!(
        asked(&mut host, &mut visitor, connection, "@describe", None),
        Ok(Some(json!({
            "id": "system",
            "description": "a sensor",
            "actions": { "read": {}, "write": {} },
        })))
    );
}

#[test]
fn a_call_to_an_action_not_listed_never_reaches_act() {
    let reached: Arc<Mutex<Vec<String>>> = Arc::default();
    let act = {
        let reached = reached.clone();
        move |call: Call| {
            reached.lock().unwrap().push(call.action.to_string());
            Ok(pack(&json!(21)))
        }
    };
    let (mut host, mut visitor, connection) = entered(system(&["read"]), act);
    let mut ask = |action: &str| asked(&mut host, &mut visitor, connection, action, None);
    assert_eq!(ask("write"), Err(Code::Unknown.into()));
    assert_eq!(ask("@read"), Err(Code::Unknown.into()));
    assert_eq!(ask("read"), Ok(Some(json!(21))));
    assert_eq!(*reached.lock().unwrap(), ["read"]);
}

#[test]
fn an_action_s_error_message_reaches_the_caller() {
    let act = |call: Call| match call.action {
        "heat" => Err(Error {
            code: Code::Failed,
            message: "the target would be above limits.high".into(),
        }),
        "cool" => Err(Error {
            code: Code::Ok,
            message: "not a value".into(),
        }),
        _ => Err(Code::Denied.into()),
    };
    let (mut host, mut visitor, connection) = entered(system(&["heat", "cool", "lock"]), act);
    let mut ask = |action: &str| asked(&mut host, &mut visitor, connection, action, None);
    let refused = ask("heat").unwrap_err();
    assert_eq!(
        refused.to_string(),
        "failed: the target would be above limits.high"
    );
    // An error whose code is ok becomes failed, and keeps its message.
    let refused = ask("cool").unwrap_err();
    assert_eq!(refused.to_string(), "failed: not a value");
    assert_eq!(ask("lock"), Err(Code::Denied.into()));
}
