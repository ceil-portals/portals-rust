// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! Portals end to end: a host running on a separate thread and a visitor on
//! the test's thread, over a medium in memory, over two connected streams,
//! and over a child process. Every wait has a time limit, and every thread a
//! test starts exits on its own: a host runs until its ether closes, which
//! happens once the test's ends are gone, or for twenty seconds at most.

use std::collections::VecDeque;
use std::fs;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use portals::{
    Allow, Arrived, Cbor, Code, Core, Error, Ether, Event, Exposing, LocalEther, MAX_DEPTH,
    Opening, Packager, Portal, ProgramEther, StreamEther, Visitor, limits, pack, unpack,
    write_frame,
};
use serde_json::{Value, json};

/// The longest a test waits for anything.
const LIMIT: Duration = Duration::from_secs(5);
/// The longest a host runs.
const LIFE: Duration = Duration::from_secs(20);
/// The longest that one iteration of a loop run by a test waits.
const TURN: Duration = Duration::from_millis(20);
/// How long a test runs a loop to check that nothing is reported.
const AWHILE: Duration = Duration::from_millis(100);
/// How long a program is given to exit once its input is closed.
const GRACE: Duration = Duration::from_millis(500);
/// The senders' identities, as reported by the ether: the first visitor, and
/// the second.
const ALICE: u32 = 501;
const BOB: u32 = 502;

/// A job that runs on a host's portal, on the host's thread.
type Job<E> = Box<dyn FnOnce(&mut Portal<E>) + Send>;

/// A host's portal, running on a separate thread until its ether closes or
/// `LIFE` has passed.
struct Host<E> {
    jobs: Sender<Job<E>>,
}

impl<E: Ether + Send + 'static> Host<E> {
    fn turned(mut portal: Portal<E>) -> Host<E> {
        let (jobs, todo) = mpsc::channel::<Job<E>>();
        thread::spawn(move || {
            let until = Instant::now() + LIFE;
            while Instant::now() < until && portal.step(TURN) {
                todo.try_iter().for_each(|job| job(&mut portal));
            }
        });
        Host { jobs }
    }

    /// Runs `job` on the host's portal between two of its iterations, while
    /// `visitor` runs here, and returns the job's result.
    fn on<T: Send + 'static>(
        &self,
        visitor: &mut Portal<impl Ether>,
        job: impl FnOnce(&mut Portal<E>) -> T + Send + 'static,
    ) -> T {
        let (give, given) = mpsc::channel();
        let job = move |portal: &mut Portal<E>| {
            let _ = give.send(job(portal));
        };
        self.jobs.send(Box::new(job)).expect("the host turns");
        heard(visitor, &given)
    }
}

/// Returns a host that exposes `exposing` on the first end of a new medium,
/// running on a separate thread, and a visitor's portal on a peer of that end
/// for each of `whos`, which the ether reports as the sender's identity.
fn hosted<const N: usize>(
    exposing: Exposing,
    whos: [u32; N],
) -> (Host<LocalEther>, [Portal<LocalEther>; N]) {
    let mut medium = LocalEther::new();
    let visitors = whos.map(|who| Portal::new(medium.peer(who)));
    let mut host = Portal::new(medium);
    host.expose(exposing).unwrap();
    (Host::turned(host), visitors)
}

/// Runs `portal` until `told` receives something, and returns it.
fn heard<T>(portal: &mut Portal<impl Ether>, told: &Receiver<T>) -> T {
    let until = Instant::now() + LIMIT;
    loop {
        if let Ok(said) = told.try_recv() {
            return said;
        }
        assert!(Instant::now() < until, "nothing was told in {LIMIT:?}");
        portal.step(TURN);
    }
}

/// Runs `portal` for a while, and returns whether `told` stayed silent.
fn silent<T>(portal: &mut Portal<impl Ether>, told: &Receiver<T>) -> bool {
    let until = Instant::now() + AWHILE;
    while Instant::now() < until {
        portal.step(TURN);
    }
    told.try_recv().is_err()
}

/// `greeter`, whose action `hello` everyone may call.
fn greeter() -> Exposing {
    Exposing::new("greeter")
        .allow(Allow::Everyone)
        .action("hello", |_, _| Ok(Some(json!("hello"))))
}

/// The errors of `expose` and of `open` for an action name that is empty, and
/// for one that starts with `@`.
const EMPTY: &str = "failed: the name of an action is empty";
const RESERVED: &str = "failed: the name of an action starts with @, which is reserved";

/// Returns the path of the example `name`, which cargo builds into an
/// `examples` folder. Where that folder is relative to the tests depends on
/// cargo's version, so every folder above the tests is tried, nearest first.
fn example(name: &str) -> PathBuf {
    let tests = std::env::current_exe().unwrap();
    tests
        .ancestors()
        .skip(1)
        .map(|folder| folder.join("examples").join(name))
        .find(|example| example.is_file())
        .unwrap_or_else(|| panic!("{name}, above {}: build the examples", tests.display()))
}

#[test]
fn a_visitor_enters_and_calls_and_no_value_and_null_are_told_apart_both_ways() {
    let (handed, payloads) = mpsc::channel();
    let echo = Exposing::new("echo")
        .allow(Allow::Everyone)
        .action("echo", move |payload, _| {
            let _ = handed.send(payload.clone());
            Ok(payload)
        });
    let (_host, [mut alice]) = hosted(echo, [ALICE]);
    let echo = alice.open("echo").unwrap();
    let full = json!({ "a": [1, -2.5, "three", true, null], "b": {} });
    for payload in [None, Some(Value::Null), Some(full)] {
        assert_eq!(
            alice.call(echo, "echo", payload.clone()),
            Ok(payload.clone())
        );
        assert_eq!(payloads.recv_timeout(LIMIT), Ok(payload));
    }
}

#[test]
fn who_reaches_the_action_and_allow_if_is_asked_with_it_enter_first() {
    let asked: Arc<Mutex<Vec<(u32, String)>>> = Arc::default();
    let allow = {
        let asked = asked.clone();
        Allow::If(Box::new(move |who, action| {
            asked.lock().unwrap().push((who, action.to_string()));
            true
        }))
    };
    let whom = Exposing::new("greeter")
        .allow(allow)
        .action("who", |_, visitor| Ok(Some(json!(visitor.who))));
    let (_host, [mut alice]) = hosted(whom, [ALICE]);
    let greeter = alice.open("greeter").unwrap();
    assert_eq!(
        alice.call_within(greeter, "who", None, LIMIT),
        Ok(Some(json!(ALICE)))
    );
    let asked = asked.lock().unwrap();
    let said: Vec<(u32, &str)> = asked
        .iter()
        .map(|(who, action)| (*who, action.as_str()))
        .collect();
    assert_eq!(said, [(ALICE, "@enter"), (ALICE, "who")]);
}

#[test]
fn nobody_gets_in_where_nothing_says_who_does_and_a_name_nobody_exposes_is_gone() {
    let sensor = Exposing::new("sensor").action("read", |_, _| Ok(Some(json!(21))));
    let (_host, [mut alice]) = hosted(sensor, [ALICE]);
    assert_eq!(alice.open("sensor"), Err(Code::Denied.into()));
    assert_eq!(alice.open("nothing"), Err(Code::Gone.into()));
}

#[test]
fn an_action_not_exposed_is_unknown_an_error_brings_its_message_and_a_panic_answers_failed() {
    let greeter = greeter()
        .action("refuse", |_, _| {
            Err(Error {
                code: Code::Denied,
                message: "not today".into(),
            })
        })
        .action("panic", |_, _| panic!("no answer"));
    let (_host, [mut alice]) = hosted(greeter, [ALICE]);
    let greeter = alice.open("greeter").unwrap();
    let mut ask = |action| alice.call_within(greeter, action, None, LIMIT);
    assert_eq!(ask("nothing"), Err(Code::Unknown.into()));
    assert_eq!(ask("refuse").unwrap_err().to_string(), "denied: not today");
    assert_eq!(
        ask("panic").unwrap_err().to_string(),
        "failed: the action panicked"
    );
    assert_eq!(ask("hello"), Ok(Some(json!("hello"))));
}

#[test]
fn a_name_that_is_not_an_id_is_refused_saying_so_and_the_edges_of_the_rule_are_ids() {
    let mut medium = LocalEther::new();
    let mut alice = Portal::new(medium.peer(ALICE));
    let mut host = Portal::new(medium);
    let longer = "a".repeat(37);
    let quoted = format!("\"{longer}\"");
    let not_ids = [
        ("", r#""""#),
        (longer.as_str(), quoted.as_str()),
        ("a name", r#""a name""#),
        ("café", r#""café""#),
        ("a\0b", r#""a\0b""#),
        ("a\u{7f}b", r#""a\u{7f}b""#),
    ];
    for (name, quoted) in not_ids {
        let why = format!(
            "failed: {quoted} is not a valid id: an id must be 1 to 36 visible ASCII characters (! to ~)"
        );
        let exposed = host.expose(Exposing::new(name)).unwrap_err();
        assert_eq!(exposed.to_string(), why);
        assert_eq!(alice.open(name).unwrap_err().to_string(), why);
    }
    assert_eq!(host.expose(Exposing::new("!")), Ok(()));
    assert_eq!(host.expose(Exposing::new("~".repeat(36))), Ok(()));
}

#[test]
fn expose_says_the_one_cause_it_fails_for() {
    let mut host = Portal::new(LocalEther::new());
    host.expose(greeter()).unwrap();
    let again = r#"failed: "greeter" is already exposed"#;
    assert_eq!(host.expose(greeter()).unwrap_err().to_string(), again);
    // A name that is already exposed is reported before a string that
    // contains a NUL.
    let described = greeter().description("a\0b");
    assert_eq!(host.expose(described).unwrap_err().to_string(), again);
    let texts = [
        (
            Exposing::new("a").description("a\0b"),
            "failed: the description contains a NUL",
        ),
        (
            Exposing::new("a").kind("a\0b"),
            "failed: the type contains a NUL",
        ),
        (
            Exposing::new("a").action("a\0b", |_, _| Ok(None)),
            "failed: the name of an action contains a NUL",
        ),
        (Exposing::new("a").action("", |_, _| Ok(None)), EMPTY),
        (
            Exposing::new("a").action("@secret", |_, _| Ok(None)),
            RESERVED,
        ),
    ];
    for (exposing, why) in texts {
        assert_eq!(host.expose(exposing).unwrap_err().to_string(), why);
    }

    let mut host = Portal::new(LocalEther::new());
    for at in 0..limits().names {
        host.expose(Exposing::new(format!("portal-{at}"))).unwrap();
    }
    assert_eq!(
        host.expose(Exposing::new("one-more"))
            .unwrap_err()
            .to_string(),
        "failed: limit reached: a core can expose at most 32 names"
    );
}

#[test]
fn open_rejects_an_action_name_that_is_empty_or_starts_with_an_at_sign() {
    let (_host, [mut alice]) = hosted(greeter(), [ALICE]);
    for (name, why) in [("", EMPTY), ("@secret", RESERVED)] {
        let entering = Opening::new("greeter").action(name, |_| Ok(None));
        assert_eq!(alice.open(entering).unwrap_err().to_string(), why);
    }
}

#[test]
fn open_says_every_place_is_taken_once_its_core_holds_all_the_connections_it_can() {
    let (_host, [mut alice]) = hosted(greeter(), [ALICE]);
    for _ in 0..limits().connections {
        alice.open("greeter").unwrap();
    }
    assert_eq!(
        alice.open("greeter").unwrap_err().to_string(),
        "failed: limit reached: a core can hold at most 64 connections"
    );
}

#[test]
fn a_call_that_cannot_be_made_says_why_and_the_connection_still_stands() {
    let (opened, came) = mpsc::channel();
    let greeter = greeter().on_open(move |visitor| {
        let _ = opened.send(visitor.clone());
    });
    let (host, [mut alice]) = hosted(greeter, [ALICE]);
    let visit = alice.open("greeter").unwrap();
    let nul = alice.call_within(visit, "a\0b", None, LIMIT).unwrap_err();
    assert_eq!(
        nul.to_string(),
        "failed: the name of the action contains a NUL"
    );
    // A payload longer than a frame; one a little shorter, for which the
    // frame's ids and numbers leave no space; and a name longer than a frame.
    // On a connection with nothing waiting to be acknowledged, each is
    // rejected for its size.
    let long_name = "a".repeat(70_000);
    let sizes = [
        ("hello", Some(json!("a".repeat(70_000))), 70_010),
        ("hello", Some(json!("a".repeat(65_500))), 65_508),
        (long_name.as_str(), None, 70_000),
    ];
    for (action, payload, size) in sizes {
        let large = alice
            .call_within(visit, action, payload, LIMIT)
            .unwrap_err();
        assert_eq!(
            large.to_string(),
            format!(
                "failed: the payload and the action's name total {size} bytes, but a frame can hold at most 65510 bytes, including its ids and numbers"
            )
        );
    }
    let connection = heard(&mut alice, &came).connection;
    let reserved = host.on(&mut alice, move |portal| {
        portal.call_within(connection, "@enter", None, LIMIT)
    });
    assert_eq!(
        reserved.unwrap_err().to_string(),
        "failed: a host cannot call a name that starts with @ on a visitor, except @describe"
    );
    assert_eq!(
        alice.call_within(visit, "hello", None, LIMIT),
        Ok(Some(json!("hello")))
    );
}

#[test]
fn a_call_that_finds_no_room_while_the_host_confirms_nothing_says_so() {
    let busy = greeter().action("slow", |_, _| {
        thread::sleep(Duration::from_secs(1));
        Ok(None)
    });
    let (_host, [mut alice]) = hosted(busy, [ALICE]);
    let greeter = alice.open("greeter").unwrap();
    let short = Duration::from_millis(50);
    // The host is inside `slow` for a second, and acknowledges nothing in the
    // meantime.
    assert_eq!(
        alice.call_within(greeter, "slow", None, short),
        Err(Code::Timeout.into())
    );
    // Two calls of 30,005 bytes fit in what a connection holds, and a third
    // does not.
    let large = Some(json!("a".repeat(30_000)));
    for _ in 0..2 {
        assert_eq!(
            alice.call_within(greeter, "hello", large.clone(), short),
            Err(Code::Timeout.into())
        );
    }
    assert_eq!(
        alice
            .call_within(greeter, "hello", large, short)
            .unwrap_err()
            .to_string(),
        "failed: not enough space in the queue for the call: a connection holds at most 65535 bytes of unacknowledged calls and replies"
    );
}

#[test]
fn on_open_and_on_close_are_told_what_the_other_side_did_and_not_what_this_side_did() {
    let (opened, came) = mpsc::channel();
    let (closed, went) = mpsc::channel();
    let watched = greeter()
        .on_open(move |visitor| {
            let _ = opened.send(visitor.clone());
        })
        .on_close(move |visitor, error| {
            let _ = closed.send((visitor.clone(), error.clone()));
        });
    let (host, [mut alice, mut bob]) = hosted(watched, [ALICE, BOB]);

    // The host is notified when a visitor leaves.
    let visit = alice.open("greeter").unwrap();
    let visitor = heard(&mut alice, &came);
    let expected = Visitor {
        name: "greeter".into(),
        who: ALICE,
        connection: visitor.connection,
    };
    assert_eq!(visitor, expected);
    alice.close(visit);
    let (gone, why) = heard(&mut alice, &went);
    assert_eq!((gone, why.to_string()), (visitor, "gone: left".to_string()));

    // The host is not notified of a visitor that its own unexpose ended; the
    // visit's own on_close is called.
    let (ended, over) = mpsc::channel();
    let entering = Opening::new("greeter").on_close(move |error| {
        let _ = ended.send(error.clone());
    });
    bob.open(entering).unwrap();
    heard(&mut bob, &came);
    host.on(&mut bob, |portal| portal.unexpose("greeter"));
    let closing = Error {
        code: Code::Gone,
        message: "closed".into(),
    };
    assert_eq!(heard(&mut bob, &over), closing);
    assert!(silent(&mut bob, &went));

    // A visit's on_close is not called for this side's own leave.
    let again = host.on(&mut bob, |portal| portal.expose(greeter()));
    assert_eq!(again, Ok(()));
    let (ended, over) = mpsc::channel();
    let entering = Opening::new("greeter").on_close(move |error| {
        let _ = ended.send(error.clone());
    });
    let visit = bob.open(entering).unwrap();
    bob.close(visit);
    assert!(silent(&mut bob, &over));
}

#[test]
fn two_visitors_at_once_each_on_a_link_of_its_own() {
    let whom = Exposing::new("greeter")
        .allow(Allow::Everyone)
        .action("whom", |_, visitor| {
            Ok(Some(json!([visitor.who, visitor.connection])))
        });
    let (_host, [mut alice, mut bob]) = hosted(whom, [ALICE, BOB]);
    let (at_alice, at_bob) = (alice.open("greeter").unwrap(), bob.open("greeter").unwrap());
    let to_bob = bob
        .call_within(at_bob, "whom", None, LIMIT)
        .unwrap()
        .unwrap();
    let to_alice = alice
        .call_within(at_alice, "whom", None, LIMIT)
        .unwrap()
        .unwrap();
    assert_eq!((&to_alice[0], &to_bob[0]), (&json!(ALICE), &json!(BOB)));
    assert_ne!(to_alice[1], to_bob[1]);
    // Each is independent: with one gone, the other still gets replies.
    alice.close(at_alice);
    assert_eq!(
        bob.call_within(at_bob, "whom", None, LIMIT),
        Ok(Some(to_bob))
    );
}

#[test]
fn the_host_calls_what_the_visitor_brought_and_gets_its_value() {
    let (opened, came) = mpsc::channel();
    let greeter = greeter().on_open(move |visitor| {
        let _ = opened.send(visitor.clone());
    });
    let (host, [mut alice]) = hosted(greeter, [ALICE]);
    let entering = Opening::new("greeter").action("name", |asked| {
        Ok(Some(json!({ "name": "kitchen", "asked": asked })))
    });
    alice.open(entering).unwrap();
    let visitor = heard(&mut alice, &came);
    let connection = visitor.connection;
    let named = host.on(&mut alice, move |portal| {
        portal.call_within(connection, "name", Some(json!(["a"])), LIMIT)
    });
    assert_eq!(
        named,
        Ok(Some(json!({ "name": "kitchen", "asked": ["a"] })))
    );
    let unknown = host.on(&mut alice, move |portal| {
        portal.call_within(connection, "rename", None, LIMIT)
    });
    assert_eq!(unknown, Err(Code::Unknown.into()));
}

#[test]
fn the_host_calls_describe_on_a_visitor_and_gets_what_it_provides_with_no_id() {
    let (opened, came) = mpsc::channel();
    let greeter = greeter().on_open(move |visitor| {
        let _ = opened.send(visitor.clone());
    });
    let (host, [mut alice]) = hosted(greeter, [ALICE]);
    let mut described = |entering: Opening| {
        alice.open(entering).unwrap();
        let connection = heard(&mut alice, &came).connection;
        host.on(&mut alice, move |portal| {
            portal.call_within(connection, "@describe", None, LIMIT)
        })
    };
    let kitchen = Opening::new("greeter")
        .description("a kitchen")
        .action("name", |_| Ok(None))
        .action("light", |_| Ok(None));
    assert_eq!(
        described(kitchen),
        Ok(Some(json!({
            "description": "a kitchen",
            "actions": { "name": {}, "light": {} },
        })))
    );
    // With a type, no actions are listed.
    let thermostat = Opening::new("greeter")
        .description("a thermostat")
        .kind("space")
        .action("get", |_| Ok(None));
    assert_eq!(
        described(thermostat),
        Ok(Some(json!({
            "description": "a thermostat",
            "type": "space",
            "actions": {},
        })))
    );
    // With nothing set, the description is an empty string.
    assert_eq!(
        described(Opening::new("greeter")),
        Ok(Some(json!({ "description": "", "actions": {} })))
    );
}

#[test]
fn a_call_past_its_timeout_is_timeout_its_late_answer_is_dropped_and_the_next_gets_its_own() {
    let greeter = greeter().action("slow", |_, _| {
        thread::sleep(Duration::from_millis(400));
        Ok(Some(json!("slow")))
    });
    let (_host, [mut alice]) = hosted(greeter, [ALICE]);
    let greeter = alice.open("greeter").unwrap();
    let timeout = Duration::from_millis(100);
    let asked = Instant::now();
    assert_eq!(
        alice.call_within(greeter, "slow", None, timeout),
        Err(Code::Timeout.into())
    );
    let took = asked.elapsed();
    assert!((timeout..timeout + LIMIT / 5).contains(&took), "{took:?}");
    assert_eq!(
        alice.call_within(greeter, "hello", None, LIMIT),
        Ok(Some(json!("hello")))
    );
}

#[test]
fn open_gives_up_after_its_timeout_where_nobody_answers_and_leaves() {
    let mut nobody = LocalEther::new();
    let mut alice = Portal::new(nobody.peer(ALICE));
    let timeout = Duration::from_millis(300);
    let began = Instant::now();
    let entering = Opening::new("greeter").timeout(timeout);
    assert_eq!(alice.open(entering), Err(Code::Timeout.into()));
    let took = began.elapsed();
    assert!((timeout..timeout + LIMIT / 5).contains(&took), "{took:?}");
    // The last frame it sent is the ended frame: [3, its id, "greeter", gone, "left"].
    let mut last = Value::Null;
    while let Arrived::Frame { frame, .. } = nobody.poll(AWHILE) {
        last = unpack(&frame).unwrap();
    }
    assert_eq!(
        (&last[0], &last[2], &last[3], &last[4]),
        (&json!(3), &json!("greeter"), &json!(4), &json!("left"))
    );
}

/// One end of a medium in memory that an action can cut off from anywhere:
/// its link then ends at the other end, and it is closed.
#[derive(Clone)]
struct Cut(Arc<Mutex<Option<LocalEther>>>);

impl Ether for Cut {
    fn send(&mut self, link: u32, frame: &[u8]) {
        if let Some(end) = self.0.lock().unwrap().as_mut() {
            end.send(link, frame);
        }
    }

    fn poll(&mut self, wait: Duration) -> Arrived {
        match self.0.lock().unwrap().as_mut() {
            Some(end) => end.poll(wait),
            None => Arrived::Over,
        }
    }
}

#[test]
fn the_ether_ending_while_a_call_waits_is_gone_with_its_reason_and_run_returns_once_it_is_over() {
    let mut medium = LocalEther::new();
    let mut alice = Portal::new(medium.peer(ALICE));
    let end = Cut(Arc::new(Mutex::new(Some(medium))));
    let mut host = Portal::new(end.clone());
    let cutting = greeter().action("cut", move |_, _| {
        end.0.lock().unwrap().take();
        Ok(Some(json!("never")))
    });
    host.expose(cutting).unwrap();
    let (ran, returned) = mpsc::channel();
    thread::spawn(move || {
        host.run();
        let _ = ran.send(());
    });
    let greeter = alice.open("greeter").unwrap();
    let went = Error {
        code: Code::Gone,
        message: "the other end closed".into(),
    };
    assert_eq!(alice.call_within(greeter, "cut", None, LIMIT), Err(went));
    assert_eq!(returned.recv_timeout(LIMIT), Ok(()));
    assert!(!alice.step(AWHILE));
    assert!(!alice.step(AWHILE));
    assert_eq!(
        alice.call_within(greeter, "hello", None, LIMIT),
        Err(Code::Gone.into())
    );
}

#[test]
fn every_connection_ends_with_gone_once_the_medium_closes_whatever_its_link_is() {
    let mut medium = LocalEther::new();
    let ends = [ALICE, BOB, 503].map(|who| Cut(Arc::new(Mutex::new(Some(medium.peer(who))))));
    let end = Cut(Arc::new(Mutex::new(Some(medium))));
    let (closed, went) = mpsc::channel();
    let mut host = Portal::new(end.clone());
    let watched = greeter().on_close(move |visitor, error| {
        let _ = closed.send((visitor.who, error.to_string()));
    });
    host.expose(watched).unwrap();
    let _host = Host::turned(host);
    let (ended, over) = mpsc::channel();
    let entering = Opening::new("greeter").on_close(move |error| {
        let _ = ended.send(error.to_string());
    });
    let [mut alice, mut bob, mut cleo] = ends.each_ref().map(|end| Portal::new(end.clone()));
    alice.open(entering).unwrap();
    bob.open("greeter").unwrap();
    cleo.open("greeter").unwrap();
    // The medium of a visit closes, and its link ends at the host.
    ends[0].0.lock().unwrap().take();
    assert!(!alice.step(AWHILE));
    assert_eq!(over.try_recv().as_deref(), Ok("gone: the medium closed"));
    let left = (ALICE, "gone: the other end closed".to_string());
    assert_eq!(went.recv_timeout(LIMIT), Ok(left));
    // The host's medium closes, while a visitor is on each of two links.
    end.0.lock().unwrap().take();
    let mut told = [(); 2].map(|()| went.recv_timeout(LIMIT).unwrap());
    told.sort();
    let gone = |who| (who, "gone: the medium closed".to_string());
    assert_eq!(told, [gone(BOB), gone(503)]);
}

/// The newest request to an ether that carries frames in requests and their
/// responses, as over HTTP.
#[derive(Default)]
struct Request {
    /// Each request has its own link.
    link: u32,
    /// Its frame, until the ether is polled.
    frame: Option<Vec<u8>>,
    /// Whether it waits for its response.
    open: bool,
    response: Option<Vec<u8>>,
}

/// An ether that drops every frame for which no request is open. It states that
/// it can only respond if `only_responds` is set.
struct Requests {
    newest: Arc<Mutex<Request>>,
    only_responds: bool,
}

impl Ether for Requests {
    fn send(&mut self, link: u32, frame: &[u8]) {
        let mut newest = self.newest.lock().unwrap();
        if newest.open && newest.link == link {
            newest.open = false;
            newest.response = Some(frame.to_vec());
        }
    }

    fn poll(&mut self, _wait: Duration) -> Arrived {
        let mut newest = self.newest.lock().unwrap();
        let link = newest.link;
        match newest.frame.take() {
            Some(frame) => Arrived::Frame {
                link,
                who: ALICE,
                frame,
            },
            None => Arrived::Nothing,
        }
    }

    fn only_responds(&self) -> bool {
        self.only_responds
    }
}

/// Returns the frame that `visitor` sends.
fn frame_of(visitor: &mut Core) -> Vec<u8> {
    visitor.flush();
    visitor.sent().remove(0).1
}

#[test]
fn a_reply_that_finds_no_open_request_is_in_the_response_to_the_next_frame_if_the_ether_only_responds()
 {
    for only_responds in [true, false] {
        for next in ["the same entries again", "a new call", "no entry"] {
            let newest: Arc<Mutex<Request>> = Arc::default();
            let closing = newest.clone();
            let sensor =
                Exposing::new("sensor")
                    .allow(Allow::Everyone)
                    .action("read", move |_, _| {
                        // The visitor stops waiting for the response while the
                        // action runs.
                        closing.lock().unwrap().open = false;
                        Ok(Some(json!(21)))
                    });
            let ether = Requests {
                newest: newest.clone(),
                only_responds,
            };
            // The timer resends nothing.
            let mut host = Portal::new(ether).resend_interval(Duration::MAX);
            host.expose(sensor).unwrap();
            let mut request = |frame: &[u8]| {
                let link = newest.lock().unwrap().link + 1;
                *newest.lock().unwrap() = Request {
                    link,
                    frame: Some(frame.to_vec()),
                    open: true,
                    response: None,
                };
                host.step(Duration::ZERO);
                newest.lock().unwrap().response.take()
            };
            let mut visitor = Core::new().unwrap();
            let visit = visitor.open("sensor", 1).unwrap();
            let accepted = request(&frame_of(&mut visitor)).unwrap();
            visitor.arrive(1, 0, &accepted, false);
            let index = visitor.call(visit, "read", None).unwrap();
            let mut frame = frame_of(&mut visitor);
            assert_eq!(request(&frame), None);
            if next == "a new call" {
                visitor.call(visit, "read", None).unwrap();
                frame = frame_of(&mut visitor);
            } else if next == "no entry" {
                let mut empty = Cbor.unpack(&frame).unwrap();
                empty["queue"] = json!([]);
                frame = Cbor.pack(&empty).unwrap();
            }
            // The first response is lost, and the same frame arrives again.
            let responses = [request(&frame), request(&frame)];
            if !only_responds {
                assert_eq!(responses, [None, None], "{next}");
                continue;
            }
            assert!(responses[0].is_some(), "{next}");
            let response = responses[1].as_ref().expect(next);
            let replied = Event::Reply {
                connection: visit,
                index,
                answer: Ok(Some(pack(&json!(21)))),
            };
            assert_eq!(visitor.arrive(1, 0, response, false), [replied], "{next}");
        }
    }
}

/// An ether whose other side is written by the test, for frames that no core
/// sends: `sensor`, which accepts its visitor, and whose reply to a call is
/// followed, in the same frame, by an entry that cannot be read.
struct Scripted {
    /// The frames that arrive next.
    replies: VecDeque<Value>,
    /// Receives a copy of each frame that the visitor sends.
    sent: Sender<Value>,
}

impl Ether for Scripted {
    fn send(&mut self, _link: u32, frame: &[u8]) {
        let frame = Cbor.unpack(frame).unwrap();
        let _ = self.sent.send(frame.clone());
        let Some(call) = frame["queue"].get(0) else {
            return;
        };
        let (id, index) = (&frame["from"], &call["index"]);
        let entries = match call["call"].as_str() {
            Some("@enter") => json!([{ "index": 40961, "reply": index }]),
            _ => json!([
                { "index": 40962, "reply": index, "payload": 21 },
                { "index": 40963, "call": "" },
            ]),
        };
        let reply = json!({ "from": "sensor", "to": id, "sync": index, "queue": entries });
        self.replies.push_back(reply);
    }

    fn poll(&mut self, wait: Duration) -> Arrived {
        let Some(frame) = self.replies.pop_front() else {
            thread::sleep(wait);
            return Arrived::Nothing;
        };
        Arrived::Frame {
            link: 1,
            who: 0,
            frame: Cbor.pack(&frame).unwrap(),
        }
    }
}

/// Returns a visitor's portal on a `Scripted` ether, and what receives a copy
/// of each frame that it sends.
fn scripted() -> (Portal<Scripted>, Receiver<Value>) {
    let (sent, frames) = mpsc::channel();
    let replies = VecDeque::new();
    (Portal::new(Scripted { replies, sent }), frames)
}

#[test]
fn a_call_returns_its_reply_even_if_the_same_frame_ends_the_connection() {
    let (mut alice, _frames) = scripted();
    let (ended, over) = mpsc::channel();
    let entering = Opening::new("sensor").on_close(move |error| {
        let _ = ended.send(error.clone());
    });
    let sensor = alice.open(entering).unwrap();
    assert_eq!(
        alice.call_within(sensor, "read", None, LIMIT),
        Ok(Some(json!(21)))
    );
    // The connection has ended, and its end is reported as usual.
    assert_eq!(over.try_iter().collect::<Vec<_>>(), [Code::Failed.into()]);
    assert_eq!(
        alice.call_within(sensor, "read", None, LIMIT),
        Err(Code::Gone.into())
    );
}

#[test]
fn a_call_with_an_empty_name_is_failed_and_nothing_is_sent() {
    let (mut alice, frames) = scripted();
    let sensor = alice.open("sensor").unwrap();
    // The frame with `@enter`, and the one that acknowledges its reply.
    assert_eq!(frames.try_iter().count(), 2);
    assert_eq!(
        alice
            .call_within(sensor, "", None, LIMIT)
            .unwrap_err()
            .to_string(),
        "failed: the name of the action is empty"
    );
    alice.step(TURN);
    assert_eq!(frames.try_iter().count(), 0);
}

/// One end of a medium in memory that loses the first frame it is given to
/// send: an ether written outside the crate.
struct Lossy {
    end: LocalEther,
    lost: bool,
}

impl Ether for Lossy {
    fn send(&mut self, link: u32, frame: &[u8]) {
        if self.lost {
            self.end.send(link, frame);
        }
        self.lost = true;
    }

    fn poll(&mut self, wait: Duration) -> Arrived {
        self.end.poll(wait)
    }
}

#[test]
fn a_frame_lost_on_the_way_is_said_again_by_the_clock() {
    let mut medium = LocalEther::new();
    let peer = medium.peer(ALICE);
    let mut host = Portal::new(Lossy {
        end: medium,
        lost: false,
    });
    host.expose(greeter()).unwrap();
    let _host = Host::turned(host);
    let mut alice = Portal::new(Lossy {
        end: peer,
        lost: false,
    });
    let greeter = alice.open(Opening::new("greeter").timeout(LIMIT)).unwrap();
    assert_eq!(
        alice.call_within(greeter, "hello", None, LIMIT),
        Ok(Some(json!("hello")))
    );
}

#[test]
fn a_portal_resends_at_its_resend_interval_and_not_before() {
    // An iteration that waits much longer than the interval ends at the next
    // tick.
    for (interval, times, wait) in [(50, 3, LIMIT), (1_500, 1, TURN)] {
        let interval = Duration::from_millis(interval);
        let mut medium = LocalEther::new();
        let mut end = medium.peer(ALICE);
        let began = Instant::now();
        let mut host = Portal::new(medium).resend_interval(interval);
        host.expose(greeter()).unwrap();
        let mut visitor = Core::new().unwrap();
        visitor.open("greeter", 1).unwrap();
        end.send(1, &frame_of(&mut visitor));
        host.step(Duration::ZERO);
        // The host's reply to `@enter` is lost: nothing acknowledges it.
        let mut resent = || matches!(end.poll(Duration::ZERO), Arrived::Frame { .. });
        assert!(resent());
        for time in 1..=times {
            while !resent() {
                assert!(began.elapsed() < LIMIT, "the host resends nothing");
                host.step(wait);
            }
            let (due, took) = (interval * time, began.elapsed());
            let late = Duration::from_millis(900);
            assert!((due..due + late).contains(&took), "{interval:?}, {took:?}");
        }
    }
}

/// What the ether [`Renewed`] does next, and how many frames were passed to its `send`.
#[derive(Default)]
struct Renewal {
    /// Loses the next frame.
    loses: bool,
    /// Requests a resend on this link, once no frame is to be lost.
    requests: Option<u32>,
    sent: usize,
}

/// One end of a medium in memory, as an ether on which a new session begins
/// after a frame was lost.
struct Renewed {
    end: LocalEther,
    next: Arc<Mutex<Renewal>>,
}

impl Ether for Renewed {
    fn send(&mut self, link: u32, frame: &[u8]) {
        let mut next = self.next.lock().unwrap();
        next.sent += 1;
        if !std::mem::take(&mut next.loses) {
            self.end.send(link, frame);
        }
    }

    fn poll(&mut self, wait: Duration) -> Arrived {
        let mut next = self.next.lock().unwrap();
        if !next.loses
            && let Some(link) = next.requests.take()
        {
            return Arrived::Resend { link };
        }
        self.end.poll(wait)
    }
}

#[test]
fn a_portal_resends_immediately_when_its_ether_requests_it_and_only_on_that_link() {
    // The visit is on link 1, and no connection is on link 2.
    for link in [1, 2] {
        let mut medium = LocalEther::new();
        let end = medium.peer(ALICE);
        let mut host = Portal::new(medium);
        host.expose(greeter()).unwrap();
        let _host = Host::turned(host);
        let next: Arc<Mutex<Renewal>> = Arc::default();
        let ether = Renewed {
            end,
            next: next.clone(),
        };
        // The timer resends nothing.
        let mut alice = Portal::new(ether).resend_interval(Duration::MAX);
        let greeter = alice.open("greeter").unwrap();
        // The frame with the call is lost, and then the ether requests a resend.
        next.lock().unwrap().loses = true;
        next.lock().unwrap().requests = Some(link);
        let greeting = alice.call_within(greeter, "hello", None, 4 * AWHILE);
        assert_eq!(next.lock().unwrap().requests, None);
        if link == 2 {
            assert_eq!(greeting, Err(Code::Timeout.into()));
            continue;
        }
        assert_eq!(greeting, Ok(Some(json!("hello"))));
        // Everything is acknowledged, so another request sends nothing.
        let sent = next.lock().unwrap().sent;
        next.lock().unwrap().requests = Some(link);
        alice.step(Duration::ZERO);
        let next = next.lock().unwrap();
        assert_eq!((next.requests, next.sent), (None, sent));
    }
}

#[test]
#[should_panic(expected = "the resend interval must be above zero")]
fn a_resend_interval_of_zero_panics() {
    let _ = Portal::new(LocalEther::new()).resend_interval(Duration::ZERO);
}

#[test]
#[should_panic(expected = "the maximum depth must be from 1 to")]
fn a_maximum_depth_of_0_panics() {
    let _ = Portal::new(LocalEther::new()).max_depth(0);
}

#[test]
#[should_panic(expected = "the maximum depth must be from 1 to")]
fn a_maximum_depth_above_the_highest_one_panics() {
    let _ = Portal::new(LocalEther::new()).max_depth(MAX_DEPTH + 1);
}

#[test]
#[should_panic(expected = "the maximum depth must be set before a name is exposed or entered")]
fn a_maximum_depth_that_is_set_after_expose_panics() {
    let mut host = Portal::new(LocalEther::new());
    host.expose(greeter()).unwrap();
    let _ = host.max_depth(MAX_DEPTH);
}

#[test]
#[should_panic(expected = "the maximum depth must be set before a name is exposed or entered")]
fn a_maximum_depth_that_is_set_after_open_panics() {
    let (_host, [mut alice]) = hosted(greeter(), [ALICE]);
    alice.open("greeter").unwrap();
    let _ = alice.max_depth(MAX_DEPTH);
}

#[test]
fn two_portals_over_two_joined_sockets_on_two_threads_and_the_host_ends_once_the_visitor_is_dropped()
 {
    let (near, far) = UnixStream::pair().unwrap();
    let mut host = Portal::new(StreamEther::try_from(near).unwrap().who(ALICE));
    let whom = greeter().action("who", |_, visitor| Ok(Some(json!(visitor.who))));
    host.expose(whom).unwrap();
    let (ran, returned) = mpsc::channel();
    thread::spawn(move || {
        host.run();
        let _ = ran.send(());
    });
    let mut alice = Portal::new(StreamEther::try_from(far).unwrap());
    let greeter = alice.open("greeter").unwrap();
    assert_eq!(
        alice.call_within(greeter, "who", None, LIMIT),
        Ok(Some(json!(ALICE)))
    );
    alice.close(greeter);
    // The visitor's socket is shut down with its portal: the host's stream
    // closes, and its loop ends.
    drop(alice);
    assert_eq!(returned.recv_timeout(LIMIT), Ok(()));
}

#[test]
fn a_host_whose_visitor_never_reads_stops_reading_and_continues_once_the_stream_closes() {
    let (near, mut far) = UnixStream::pair().unwrap();
    let mut host = Portal::new(StreamEther::try_from(near).unwrap());
    let (ran, returned) = mpsc::channel();
    thread::spawn(move || {
        host.run();
        let _ = ran.send(());
    });
    // [0, "a1", "greeter", 5, []]: a frame of a connection that the host does
    // not know. The host responds to each one with the ended frame, until the
    // socket is full and its `send` blocks.
    let unknown = b"\x85\x00\x62a1\x67greeter\x05\x80";
    far.set_write_timeout(Some(LIMIT)).unwrap();
    for _ in 0..20_000 {
        write_frame(&mut far, unknown).unwrap();
    }
    // During that `send`, 256 frames wait and 16 MB are dropped. Then the host
    // does not read, and the writes of the other side block.
    far.set_write_timeout(Some(AWHILE)).unwrap();
    let writes = (0..1_000).take_while(|_| write_frame(&mut far, &[0xff; 65_535]).is_ok());
    let written = writes.count();
    assert!(written < 1_000, "the host read all {written} frames");
    assert!(returned.recv_timeout(AWHILE).is_err());
    drop(far);
    assert_eq!(returned.recv_timeout(LIMIT), Ok(()));
}

#[test]
fn the_example_expose_over_a_program_is_entered_and_called_and_gone_once_the_portal_is_dropped() {
    let program = ProgramEther::start(Command::new(example("expose"))).unwrap();
    let mut portal = Portal::new(program);
    let greeter = portal.open("greeter").unwrap();
    assert_eq!(
        portal.call_within(greeter, "hello", None, LIMIT),
        Ok(Some(json!("hello")))
    );
    portal.close(greeter);
    // Its standard input closes with the portal, and it exits when its input
    // closes: the drop reaps it well before it would be killed.
    let dropped = Instant::now();
    drop(portal);
    assert!(dropped.elapsed() < GRACE, "{:?}", dropped.elapsed());
}

#[test]
fn the_readme_shows_each_example_as_it_is() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR"));
    let readme = fs::read_to_string(folder.join("../README.md")).unwrap();
    for name in ["expose", "open", "local"] {
        let file = folder.join("examples").join(format!("{name}.rs"));
        let example = fs::read_to_string(file).unwrap();
        assert!(readme.contains(&example), "{name}.rs");
    }
}

#[test]
fn the_commands_in_the_readme_start_examples_that_exist() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR"));
    let readme = fs::read_to_string(folder.join("../README.md")).unwrap();
    for command in readme.split("target/debug/examples/").skip(1) {
        let name = command.split_whitespace().next().unwrap();
        let example = folder.join("examples").join(format!("{name}.rs"));
        assert!(example.is_file(), "{name}.rs");
    }
}
