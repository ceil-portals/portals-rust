// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! Portals end to end: a host running on a separate thread and a visitor on
//! the test's thread, over a medium in memory, over two connected streams,
//! and over a child process. Every wait has a time limit, and every thread a
//! test starts exits on its own: a host runs until its ether closes, which
//! happens once the test's ends are gone, or for twenty seconds at most.

use std::fs;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use portals::{
    Allow, Arrived, Code, Entering, Error, Ether, Exposing, LocalEther, Portal, ProgramEther,
    StreamEther, Visitor, limits, unpack,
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
    let echo = alice.enter("echo").unwrap();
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
    let greeter = alice.enter("greeter").unwrap();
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
    assert_eq!(alice.enter("sensor"), Err(Code::Denied.into()));
    assert_eq!(alice.enter("nothing"), Err(Code::Gone.into()));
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
    let greeter = alice.enter("greeter").unwrap();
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
        assert_eq!(alice.enter(name).unwrap_err().to_string(), why);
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
fn enter_says_every_place_is_taken_once_its_core_holds_all_the_connections_it_can() {
    let (_host, [mut alice]) = hosted(greeter(), [ALICE]);
    for _ in 0..limits().connections {
        alice.enter("greeter").unwrap();
    }
    assert_eq!(
        alice.enter("greeter").unwrap_err().to_string(),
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
    let visit = alice.enter("greeter").unwrap();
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
                "failed: the payload and the action's name total {size} bytes, but a frame can hold at most 65535 bytes, including its ids and numbers"
            )
        );
    }
    let connection = heard(&mut alice, &came).connection;
    let reserved = host.on(&mut alice, move |portal| {
        portal.call_within(connection, "@describe", None, LIMIT)
    });
    assert_eq!(
        reserved.unwrap_err().to_string(),
        "failed: a host cannot call a name that starts with @ on a visitor"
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
    let greeter = alice.enter("greeter").unwrap();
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
    let visit = alice.enter("greeter").unwrap();
    let visitor = heard(&mut alice, &came);
    let expected = Visitor {
        name: "greeter".into(),
        who: ALICE,
        connection: visitor.connection,
    };
    assert_eq!(visitor, expected);
    alice.leave(visit);
    let (gone, why) = heard(&mut alice, &went);
    assert_eq!((gone, why.to_string()), (visitor, "gone: left".to_string()));

    // The host is not notified of a visitor that its own unexpose ended; the
    // visit's own on_close is called.
    let (ended, over) = mpsc::channel();
    let entering = Entering::new("greeter").on_close(move |error| {
        let _ = ended.send(error.clone());
    });
    bob.enter(entering).unwrap();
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
    let entering = Entering::new("greeter").on_close(move |error| {
        let _ = ended.send(error.clone());
    });
    let visit = bob.enter(entering).unwrap();
    bob.leave(visit);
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
    let (at_alice, at_bob) = (
        alice.enter("greeter").unwrap(),
        bob.enter("greeter").unwrap(),
    );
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
    alice.leave(at_alice);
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
    let entering = Entering::new("greeter").action("name", |asked| {
        Ok(Some(json!({ "name": "kitchen", "asked": asked })))
    });
    alice.enter(entering).unwrap();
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
fn a_call_past_its_timeout_is_timeout_its_late_answer_is_dropped_and_the_next_gets_its_own() {
    let greeter = greeter().action("slow", |_, _| {
        thread::sleep(Duration::from_millis(400));
        Ok(Some(json!("slow")))
    });
    let (_host, [mut alice]) = hosted(greeter, [ALICE]);
    let greeter = alice.enter("greeter").unwrap();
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
fn enter_gives_up_after_its_timeout_where_nobody_answers_and_leaves() {
    let mut nobody = LocalEther::new();
    let mut alice = Portal::new(nobody.peer(ALICE));
    let timeout = Duration::from_millis(300);
    let began = Instant::now();
    let entering = Entering::new("greeter").timeout(timeout);
    assert_eq!(alice.enter(entering), Err(Code::Timeout.into()));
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
    let greeter = alice.enter("greeter").unwrap();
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
    let greeter = alice
        .enter(Entering::new("greeter").timeout(LIMIT))
        .unwrap();
    assert_eq!(
        alice.call_within(greeter, "hello", None, LIMIT),
        Ok(Some(json!("hello")))
    );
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
    let greeter = alice.enter("greeter").unwrap();
    assert_eq!(
        alice.call_within(greeter, "who", None, LIMIT),
        Ok(Some(json!(ALICE)))
    );
    alice.leave(greeter);
    // The visitor's socket is shut down with its portal: the host's stream
    // closes, and its loop ends.
    drop(alice);
    assert_eq!(returned.recv_timeout(LIMIT), Ok(()));
}

#[test]
fn the_example_expose_over_a_program_is_entered_and_called_and_gone_once_the_portal_is_dropped() {
    let program = ProgramEther::start(Command::new(example("expose"))).unwrap();
    let mut portal = Portal::new(program);
    let greeter = portal.enter("greeter").unwrap();
    assert_eq!(
        portal.call_within(greeter, "hello", None, LIMIT),
        Ok(Some(json!("hello")))
    );
    portal.leave(greeter);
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
    for name in ["expose", "enter", "local"] {
        let file = folder.join("examples").join(format!("{name}.rs"));
        let example = fs::read_to_string(file).unwrap();
        assert!(readme.contains(&example), "{name}.rs");
    }
}
