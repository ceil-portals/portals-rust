// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! Two cores in one process, a host and a visitor, with every frame carried
//! between them by hand.

use std::sync::{Arc, Mutex};

use portals::{Allow, Call, Code, Core, Error, Event, Exposed, Limits, limits, pack, unpack};
use serde_json::{Value, json};

/// The single link that the two cores of a test share.
const LINK: u32 = 1;
/// The sender's identity, as reported to the host.
const WHO: u32 = 501;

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
            hosted.extend(host.arrive(LINK, WHO, &frame));
        }
        for (_, frame) in down {
            visited.extend(visitor.arrive(LINK, 0, &frame));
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
    let connection = visitor.enter("system", LINK).unwrap();
    carry(&mut host, &mut visitor);
    (host, visitor, connection)
}

/// Returns a host exposing `system`, with the action `fill`, a visitor that
/// has entered it and provides `act`, the host's connection to the visitor,
/// and the visit.
fn brought(act: impl FnMut(Call) -> Answer + Send + 'static) -> (Core, Core, u32, u32) {
    let (mut host, mut visitor) = (Core::new().unwrap(), Core::new().unwrap());
    assert!(host.expose("system", system(&["fill"]), silent));
    let visit = visitor.enter_with("system", LINK, act).unwrap();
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
    let connection = visitor.enter("system", LINK).unwrap();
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
        kind: Some("env"),
        ..system(&["schema", "get", "set", "call"])
    };
    let (mut host, mut visitor, connection) = entered(typed, silent);
    assert_eq!(
        asked(&mut host, &mut visitor, connection, "@describe", None),
        Ok(Some(json!({
            "id": "system",
            "description": "this machine",
            "type": "env",
            "actions": {},
        })))
    );
    let bare = Exposed {
        allow: Allow::Everyone,
        ..Exposed::default()
    };
    assert!(host.expose("bare", bare, silent));
    let bare = visitor.enter("bare", LINK).unwrap();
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
fn a_visitor_that_leaves_is_told_to_the_host_alone() {
    let (mut host, mut visitor, connection) = entered(system(&[]), silent);
    visitor.leave(connection);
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
    let visit = host.enter("back", LINK).unwrap();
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
            who: nobody,
            error: too,
        },
    ] = ended.as_slice()
    else {
        panic!("{ended:?}");
    };
    assert_eq!((name.as_str(), *who, error), ("system", WHO, &gone));
    assert_eq!(
        (*connection, back.as_str(), *nobody, too),
        (visit, "back", 0, &gone)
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
    let connection = visitor.enter("nothing", LINK).unwrap();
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
        assert_eq!(visitor.enter(not_an_id, LINK), None, "{not_an_id:?}");
    }
    assert!(host.expose(&longest, system(&[]), silent));
    let connection = visitor.enter(&longest, LINK).unwrap();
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
fn a_core_has_so_many_places_for_names_and_a_name_stands_once() {
    let fixed = Limits {
        names: 32,
        connections: 64,
        frame: 65_535,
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
fn a_call_into_a_visit_is_answered_unknown() {
    let (mut host, mut visitor) = (Core::new().unwrap(), Core::new().unwrap());
    assert!(host.expose("system", system(&[]), silent));
    visitor.enter("system", LINK).unwrap();
    let (hosted, _) = carry(&mut host, &mut visitor);
    let [Event::Open { connection, .. }] = hosted.as_slice() else {
        panic!("{hosted:?}");
    };
    let index = host.call(*connection, "name", None).unwrap();
    let (hosted, visited) = carry(&mut host, &mut visitor);
    assert_eq!(visited, []);
    assert_eq!(
        hosted,
        [Event::Reply {
            connection: *connection,
            index,
            answer: Err(Code::Unknown.into()),
        }]
    );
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
    visitor.enter("nothing", LINK).unwrap();
    let visit = visitor.enter_with("system", LINK, noting(&seen)).unwrap();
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
        assert_eq!(visitor.arrive(LINK, 0, &frame), []);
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

#[test]
fn nobody_gets_in_where_nothing_says_who_does() {
    let (mut host, mut visitor) = (Core::new().unwrap(), Core::new().unwrap());
    let unsaid = Exposed {
        description: Some("a sensor"),
        actions: &["read"],
        ..Exposed::default()
    };
    assert!(host.expose("sensor", unsaid, silent));
    let connection = visitor.enter("sensor", LINK).unwrap();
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
    visitor.enter("sensor", LINK).unwrap();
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
