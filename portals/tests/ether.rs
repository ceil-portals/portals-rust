// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! The three built-in ethers driven by hand, with `send` and `poll`, and a
//! core on one in the tests that need a real host. Every wait has a time
//! limit.

use std::fs::{self, File};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use portals::{
    Arrived, Core, Ether, Event, LocalEther, ProgramEther, StreamEther, pack, read_frame,
    write_frame,
};
use serde_json::json;

/// The longest a test waits for anything.
const LIMIT: Duration = Duration::from_secs(5);
/// How long a test polls to check that nothing arrives.
const AWHILE: Duration = Duration::from_millis(50);
/// How long a program is given to exit once its input is closed.
const GRACE: Duration = Duration::from_millis(500);
/// How many frames that arrived on a stream can wait for `poll`.
const WAITING: usize = 256;
/// Set for the run of these tests that the standard error test starts as its
/// child process.
const CHILD: &str = "PORTALS_TEST_CHILD";

/// Returns a stream ether over one of two connected streams, and the other
/// stream, on which a read waits at most five seconds.
fn joined() -> (StreamEther, UnixStream) {
    let (near, far) = UnixStream::pair().unwrap();
    far.set_read_timeout(Some(LIMIT)).unwrap();
    (StreamEther::new(near.try_clone().unwrap(), near), far)
}

/// Carries a frame each way over an ether that owns a socket and reports 501
/// as the sender's identity, and drops it: `far`, the socket's other end,
/// then reads the end of the stream before its read times out.
fn both_ways_then_dropped(ether: StreamEther, mut far: impl Read + Write) {
    let mut ether = ether.who(501);
    write_frame(&mut far, b"in").unwrap();
    assert_eq!(
        ether.poll(LIMIT),
        Arrived::Frame {
            link: StreamEther::LINK,
            who: 501,
            frame: b"in".to_vec(),
        }
    );
    ether.send(StreamEther::LINK, b"out");
    assert_eq!(read_frame(&mut far).unwrap(), Some(b"out".to_vec()));
    drop(ether);
    assert_eq!(read_frame(&mut far).unwrap(), None);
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

/// Runs a core on an ether until the core reports an event, and returns the
/// events.
fn told(core: &mut Core, ether: &mut impl Ether) -> Vec<Event> {
    let until = Instant::now() + LIMIT;
    while Instant::now() < until {
        core.flush();
        for (link, frame) in core.sent() {
            ether.send(link, &frame);
        }
        match ether.poll(until.saturating_duration_since(Instant::now())) {
            Arrived::Frame { link, who, frame } => {
                let events = core.arrive(link, who, &frame, false);
                if !events.is_empty() {
                    return events;
                }
            }
            other => panic!("{other:?}"),
        }
    }
    panic!("the core was told nothing in {LIMIT:?}");
}

/// Returns whether the process `pid` exists.
fn runs(pid: u32) -> bool {
    let asked = Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status();
    asked.unwrap().success()
}

/// Kills the process it holds if its test fails, so that no program a test
/// started outlives it.
struct Ends(u32);

impl Drop for Ends {
    fn drop(&mut self) {
        if thread::panicking() {
            let _ = Command::new("kill")
                .args(["-9", &self.0.to_string()])
                .status();
        }
    }
}

#[test]
fn a_stream_carries_frames_both_ways() {
    let (ether, mut far) = joined();
    let mut ether = ether.who(501);
    write_frame(&mut far, b"in").unwrap();
    assert_eq!(
        ether.poll(LIMIT),
        Arrived::Frame {
            link: StreamEther::LINK,
            who: 501,
            frame: b"in".to_vec(),
        }
    );
    ether.send(StreamEther::LINK, b"out");
    assert_eq!(read_frame(&mut far).unwrap(), Some(b"out".to_vec()));
    // A frame too long for a 2-byte length is lost, and nothing of it is
    // written.
    ether.send(StreamEther::LINK, &[0; 0x1_0000]);
    ether.send(StreamEther::LINK, b"after");
    assert_eq!(read_frame(&mut far).unwrap(), Some(b"after".to_vec()));
    assert_eq!(ether.poll(AWHILE), Arrived::Nothing);
}

#[test]
fn a_frame_that_arrives_in_pieces_is_handed_over_whole() {
    let (mut ether, mut far) = joined();
    for piece in [&b"\x00"[..], b"\x05he"] {
        far.write_all(piece).unwrap();
        assert_eq!(ether.poll(AWHILE), Arrived::Nothing);
    }
    far.write_all(b"llo").unwrap();
    assert_eq!(
        ether.poll(LIMIT),
        Arrived::Frame {
            link: StreamEther::LINK,
            who: 0,
            frame: b"hello".to_vec(),
        }
    );
}

#[test]
fn a_frame_of_no_bytes_is_passed_over() {
    let (mut ether, mut far) = joined();
    write_frame(&mut far, b"").unwrap();
    write_frame(&mut far, b"next").unwrap();
    assert_eq!(
        ether.poll(LIMIT),
        Arrived::Frame {
            link: StreamEther::LINK,
            who: 0,
            frame: b"next".to_vec(),
        }
    );
}

#[test]
fn a_stream_that_closes_ends_its_link_once_and_then_is_over() {
    let (mut ether, mut far) = joined();
    // A partially read frame is dropped.
    far.write_all(b"\x00\x09half").unwrap();
    drop(far);
    assert_eq!(
        ether.poll(LIMIT),
        Arrived::Ended {
            link: StreamEther::LINK,
            why: "the stream closed".into(),
        }
    );
    assert_eq!(ether.poll(LIMIT), Arrived::Over);
    assert_eq!(ether.poll(LIMIT), Arrived::Over);
    ether.send(StreamEther::LINK, b"to nobody");
}

/// A stream whose other side writes frames without pause. Every byte is 1, so
/// each frame has a length of 0x0101. It counts the bytes that are read from
/// it, and it ends after ten times as many frames as can wait.
struct Endless(Arc<AtomicUsize>);

impl Endless {
    /// The size of a frame on the stream, with its length in front.
    const FRAME: usize = 2 + 0x0101;
}

impl Read for Endless {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.0.load(Ordering::Relaxed) >= 10 * WAITING * Endless::FRAME {
            return Ok(0);
        }
        buffer.fill(1);
        self.0.fetch_add(buffer.len(), Ordering::Relaxed);
        Ok(buffer.len())
    }
}

#[test]
fn a_stream_is_read_256_frames_ahead_of_poll_and_no_further() {
    let read = Arc::new(AtomicUsize::new(0));
    let mut ether = StreamEther::new(Endless(read.clone()), io::sink());
    let bytes = |frames: usize| frames * Endless::FRAME;
    for polled in 0..3 {
        let until = Instant::now() + LIMIT;
        while read.load(Ordering::Relaxed) < bytes(WAITING + polled) && Instant::now() < until {
            thread::sleep(Duration::from_millis(1));
        }
        // The thread has stopped reading, and each poll lets it read one more
        // frame.
        thread::sleep(AWHILE);
        assert_eq!(read.load(Ordering::Relaxed), bytes(WAITING + polled));
        assert!(matches!(ether.poll(LIMIT), Arrived::Frame { .. }));
    }
    // During a `send` the thread may drop frames and read on, but not after it.
    ether.send(StreamEther::LINK, b"out");
    thread::sleep(AWHILE);
    assert!(read.load(Ordering::Relaxed) < bytes(2 * WAITING));
    // The thread exits once the ether is dropped, and drops its stream.
    drop(ether);
    let until = Instant::now() + LIMIT;
    while Arc::strong_count(&read) > 1 {
        assert!(Instant::now() < until, "the thread still runs");
        thread::sleep(Duration::from_millis(1));
    }
    assert!(read.load(Ordering::Relaxed) < bytes(2 * WAITING));
}

#[test]
fn two_sides_that_write_more_than_can_wait_at_the_same_time_do_not_block_each_other() {
    let (near, far) = UnixStream::pair().unwrap();
    let (wrote, done) = mpsc::channel();
    for socket in [near, far] {
        let (mut ether, wrote) = (StreamEther::try_from(socket).unwrap(), wrote.clone());
        thread::spawn(move || {
            for _ in 0..4 * WAITING {
                ether.send(StreamEther::LINK, &[7; 1_000]);
            }
            let _ = wrote.send(());
            // The other side may still be writing.
            while let Arrived::Frame { .. } = ether.poll(LIMIT) {}
        });
    }
    for _ in 0..2 {
        assert_eq!(done.recv_timeout(LIMIT), Ok(()));
    }
}

#[test]
fn a_unix_socket_taken_whole_carries_frames_both_ways_and_is_shut_down_when_its_ether_is_dropped() {
    let (near, far) = UnixStream::pair().unwrap();
    far.set_read_timeout(Some(LIMIT)).unwrap();
    both_ways_then_dropped(StreamEther::try_from(near).unwrap(), far);
}

#[test]
fn a_tcp_socket_taken_whole_carries_frames_both_ways_and_is_shut_down_when_its_ether_is_dropped() {
    // One connection, on this machine only.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let near = TcpStream::connect_timeout(&listener.local_addr().unwrap(), LIMIT).unwrap();
    // The connection is already made, so `accept` does not block.
    let (far, _) = listener.accept().unwrap();
    drop(listener);
    far.set_read_timeout(Some(LIMIT)).unwrap();
    both_ways_then_dropped(StreamEther::try_from(near).unwrap(), far);
}

#[test]
fn a_program_started_from_the_example_expose_is_entered_and_called_through_a_core() {
    let mut ether = ProgramEther::start(Command::new(example("expose"))).unwrap();
    let mut core = Core::new().unwrap();
    let greeter = core.open("greeter", StreamEther::LINK).unwrap();
    assert_eq!(
        told(&mut core, &mut ether),
        [Event::Open {
            connection: greeter,
            name: "greeter".into(),
            who: 0,
        }]
    );
    let index = core.call(greeter, "hello", None).unwrap();
    assert_eq!(
        told(&mut core, &mut ether),
        [Event::Reply {
            connection: greeter,
            index,
            answer: Ok(Some(pack(&json!("hello")))),
        }]
    );
    core.close(greeter);
    for (link, frame) in core.sent() {
        ether.send(link, &frame);
    }
    // Its standard input closes with the ether, and it exits when its input
    // closes.
    let dropped = Instant::now();
    drop(ether);
    assert!(dropped.elapsed() < GRACE, "{:?}", dropped.elapsed());
}

#[test]
fn a_program_that_ends_by_itself_ends_the_link_with_the_last_line_it_wrote_to_standard_error() {
    let mut says = Command::new("/bin/sh");
    says.args([
        "-c",
        "echo 'first words' >&2; echo ' no greeter here ' >&2; echo >&2",
    ]);
    let mut ether = ProgramEther::start(says).unwrap();
    assert_eq!(
        ether.poll(LIMIT),
        Arrived::Ended {
            link: StreamEther::LINK,
            why: "no greeter here".into(),
        }
    );
    assert_eq!(ether.poll(LIMIT), Arrived::Over);
    assert_eq!(ether.poll(LIMIT), Arrived::Over);

    let mut silent = Command::new("/bin/sh");
    silent.args(["-c", "exit 3"]);
    let mut ether = ProgramEther::start(silent).unwrap();
    assert_eq!(
        ether.poll(LIMIT),
        Arrived::Ended {
            link: StreamEther::LINK,
            why: "the program exited".into(),
        }
    );
    assert_eq!(ether.poll(LIMIT), Arrived::Over);
}

#[test]
fn each_line_a_started_program_writes_on_its_standard_error_reaches_this_programs_in_order() {
    if std::env::var_os(CHILD).is_some() {
        // A line, a blank line, and a line with spaces around it and no
        // newline: the link ends with the last one.
        let mut says = Command::new("/bin/sh");
        says.args(["-c", r"printf 'first words\n\n  last words  ' >&2"]);
        let mut ether = ProgramEther::start(says).unwrap();
        assert_eq!(
            ether.poll(LIMIT),
            Arrived::Ended {
                link: StreamEther::LINK,
                why: "last words".into(),
            }
        );
        assert_eq!(ether.poll(LIMIT), Arrived::Over);
        return;
    }
    // A test cannot read its own standard error, so this one runs again, on
    // its own, in a child process whose standard error, including any failure
    // output, goes to a file.
    let errors = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("ether-standard-error");
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "each_line_a_started_program_writes_on_its_standard_error_reaches_this_programs_in_order",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .stdout(Stdio::null())
        .stderr(File::create(&errors).unwrap())
        .spawn()
        .unwrap();
    let until = Instant::now() + LIMIT;
    while child.try_wait().unwrap().is_none() && Instant::now() < until {
        thread::sleep(Duration::from_millis(10));
    }
    // A child that has not exited by now is killed, and either way it is
    // reaped before anything is asserted.
    let _ = child.kill();
    let ended = child.wait().unwrap();
    let written = fs::read_to_string(&errors).unwrap();
    assert!(ended.success(), "{ended}: {written}");
    assert!(
        written.contains("first words\n\n  last words  \n"),
        "{written:?}"
    );
}

#[test]
fn a_program_that_cannot_be_started_is_the_error() {
    let Err(refused) = ProgramEther::start(Command::new("/no/such/program")) else {
        panic!("started");
    };
    assert_eq!(refused.kind(), ErrorKind::NotFound);
}

#[test]
fn a_program_that_does_not_end_when_its_input_ends_is_gone_half_a_second_after_the_ether_is_dropped()
 {
    // It writes its process id in a frame of ten digits, then sleeps, and
    // never reads its input.
    let mut sleeper = Command::new("/bin/sh");
    sleeper.args(["-c", r"printf '\000\012%010d' $$; exec sleep 10"]);
    let mut ether = ProgramEther::start(sleeper).unwrap();
    let Arrived::Frame { frame: digits, .. } = ether.poll(LIMIT) else {
        panic!("no process id");
    };
    let pid: u32 = String::from_utf8(digits).unwrap().parse().unwrap();
    let _ends = Ends(pid);
    assert!(runs(pid));
    let dropped = Instant::now();
    drop(ether);
    let took = dropped.elapsed();
    assert!(!runs(pid), "{pid} still runs");
    assert!((GRACE..GRACE * 3).contains(&took), "{took:?}");
}

#[test]
fn a_program_that_is_still_writing_when_the_ether_is_dropped_sees_its_input_close() {
    // `yes` repeats the bytes 79 0a, which arrive as frames with a length of
    // 0x790a. There are more of them than can wait, and `cat` exits when its
    // input closes.
    let bytes = 2 * WAITING * 0x790a;
    let mut writer = Command::new("/bin/sh");
    writer.args(["-c", &format!("yes | head -c {bytes}; exec cat")]);
    let mut ether = ProgramEther::start(writer).unwrap();
    assert!(matches!(ether.poll(LIMIT), Arrived::Frame { .. }));
    // A program that never sees its input close is killed after `GRACE`.
    let dropped = Instant::now();
    drop(ether);
    assert!(dropped.elapsed() < GRACE, "{:?}", dropped.elapsed());
}

#[test]
fn the_local_ether_carries_frames_both_ways_each_peer_on_a_link_of_its_own() {
    let mut first = LocalEther::new();
    let (mut alice, mut bob) = (first.peer(501), first.peer(502));
    bob.send(1, b"from bob");
    alice.send(1, b"from alice");
    assert_eq!(
        first.poll(LIMIT),
        Arrived::Frame {
            link: 2,
            who: 502,
            frame: b"from bob".to_vec(),
        }
    );
    assert_eq!(
        first.poll(LIMIT),
        Arrived::Frame {
            link: 1,
            who: 501,
            frame: b"from alice".to_vec(),
        }
    );
    first.send(2, b"to bob");
    first.send(3, b"to no link");
    assert_eq!(
        bob.poll(LIMIT),
        Arrived::Frame {
            link: 1,
            who: 0,
            frame: b"to bob".to_vec(),
        }
    );
    assert_eq!(alice.poll(AWHILE), Arrived::Nothing);
    assert_eq!(bob.poll(AWHILE), Arrived::Nothing);
    assert_eq!(first.poll(AWHILE), Arrived::Nothing);
    // A peer's own peer is on its second link.
    let mut cleo = alice.peer(503);
    cleo.send(1, b"from cleo");
    assert_eq!(
        alice.poll(LIMIT),
        Arrived::Frame {
            link: 2,
            who: 503,
            frame: b"from cleo".to_vec(),
        }
    );
}

#[test]
fn an_end_dropped_ends_its_link_once_and_the_first_end_is_over_once_every_peer_is_gone() {
    let mut first = LocalEther::new();
    // With no peers it is not closed: it waits.
    assert_eq!(first.poll(AWHILE), Arrived::Nothing);
    let (mut alice, bob) = (first.peer(501), first.peer(502));
    alice.send(1, b"last words");
    drop(alice);
    // Nothing is lost: what it sent arrives before its link ends.
    assert_eq!(
        first.poll(LIMIT),
        Arrived::Frame {
            link: 1,
            who: 501,
            frame: b"last words".to_vec(),
        }
    );
    let gone = |link| Arrived::Ended {
        link,
        why: "the other end closed".into(),
    };
    assert_eq!(first.poll(LIMIT), gone(1));
    assert_eq!(first.poll(AWHILE), Arrived::Nothing);
    first.send(1, b"to nobody");
    drop(bob);
    assert_eq!(first.poll(LIMIT), gone(2));
    assert_eq!(first.poll(LIMIT), Arrived::Over);
    assert_eq!(first.poll(LIMIT), Arrived::Over);
}

#[test]
fn a_peer_is_over_once_the_first_end_is_gone() {
    let mut first = LocalEther::new();
    let mut peer = first.peer(501);
    first.send(1, b"goodbye");
    drop(first);
    assert_eq!(
        peer.poll(LIMIT),
        Arrived::Frame {
            link: 1,
            who: 0,
            frame: b"goodbye".to_vec(),
        }
    );
    assert_eq!(
        peer.poll(LIMIT),
        Arrived::Ended {
            link: 1,
            why: "the other end closed".into(),
        }
    );
    assert_eq!(peer.poll(LIMIT), Arrived::Over);
    assert_eq!(peer.poll(LIMIT), Arrived::Over);
    peer.send(1, b"to nobody");
}

#[test]
fn an_ether_can_send_at_any_time_unless_it_states_that_it_only_responds() {
    assert!(!LocalEther::new().only_responds());
    assert!(!joined().0.only_responds());
}

#[test]
fn every_ready_ether_can_go_to_another_thread() {
    fn movable<E: Ether + Send>() {}
    movable::<StreamEther>();
    movable::<ProgramEther>();
    movable::<LocalEther>();
}
