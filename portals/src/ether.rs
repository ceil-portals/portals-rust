// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! The ethers, which carry the frames of a portal over a medium.
//!
//! An ether sends a frame on a link and returns what arrived: see [`Ether`].
//! Three are built in: [`StreamEther`], over a byte stream such as a pipe, a
//! serial port or a socket; [`ProgramEther`], over a child process that this
//! side starts; and [`LocalEther`], a medium in memory. One thread drives an
//! ether, calling its `poll` and its `send`; anything else that an ether waits
//! on, it waits on in a separate thread.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::frame::{read_frame, write_frame};

/// An ether carries the frames of a portal over a medium.
///
/// An ether guarantees that a frame arrives whole or not at all, that
/// [`send`] has sent the frame, or copied it, before it returns, and that
/// [`poll`] returns within about `wait`. It reports the same `who` for every
/// frame of one sender, because each side of a connection drops the frames of
/// any other sender. A link that ended is reported once. After
/// [`Arrived::Over`], every `poll` returns `Over`.
///
/// [`send`]: Ether::send
/// [`poll`]: Ether::poll
pub trait Ether {
    /// Sends one frame on a link. A frame it cannot send is lost.
    fn send(&mut self, link: u32, frame: &[u8]);
    /// Checks the medium, waiting at most `wait`, and returns what arrived.
    fn poll(&mut self, wait: Duration) -> Arrived;
    /// Returns whether this side can send only in the response to a frame that
    /// arrives, as a server over HTTP. Default: false.
    ///
    /// [`send`](Ether::send) of such an ether drops each frame for which no
    /// request is open. While calls or replies of this side wait to be
    /// acknowledged, the core responds to every frame of their connection with
    /// them, because the frame that carried them may have been dropped, or its
    /// response lost.
    fn only_responds(&self) -> bool {
        false
    }
}

/// The result of polling the medium.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Arrived {
    /// Nothing arrived in that time.
    Nothing,
    /// A whole frame arrived on a link. `who` is the sender's identity, as
    /// reported by the ether, or 0 if it identifies nobody.
    Frame { link: u32, who: u32, frame: Vec<u8> },
    /// Frames sent on a link may have been lost, for example because a new
    /// session has begun on an encrypted link. The portal immediately resends
    /// what is not acknowledged there, instead of at its next resend interval.
    Resend { link: u32 },
    /// A link has ended, with a human-readable reason.
    Ended { link: u32, why: String },
    /// The medium has closed: nothing more arrives.
    Over,
}

/// An ether over a byte stream that carries frames for this end only, such
/// as a pipe, a serial port or a socket.
///
/// Each frame is prefixed with its length as a 2-byte big-endian integer, as
/// [`write_frame`] writes it. The stream is a single link,
/// [`StreamEther::LINK`], and every frame is sent on it.
///
/// An empty frame that arrives is skipped, and a frame of more than 65,535
/// bytes is not sent. When the stream closes, a partially read frame is
/// dropped, the link ends with `the stream closed`, and then the medium is
/// closed. A separate thread owned by the ether reads the frames, so that
/// `poll` can wait with a time limit, and the thread exits when the stream
/// ends.
///
/// At most 256 frames wait for `poll`. While that many wait, the thread does
/// not read, so the writes of the other side block once the stream's buffers
/// are full, and it cannot use up the memory of this side. In the same way,
/// `send` blocks while the other side does not read. During a `send`, the
/// thread continues to read even if 256 frames wait, and drops up to 16 MB of
/// frames: otherwise, two sides that write at the same time could block each
/// other for good.
///
/// `StreamEther::try_from(socket)` takes ownership of a socket, a
/// [`TcpStream`] or a [`UnixStream`], and returns the error if a handle to
/// the socket cannot be created. When that ether is dropped, the socket is
/// shut down in both directions: the other side sees the stream close
/// immediately, and the reading thread exits.
pub struct StreamEther {
    /// Where the outgoing frames are written.
    write: Box<dyn Write + Send>,
    /// What the reading thread passes on: each frame, then the reason the
    /// stream ended.
    heard: Receiver<Result<Vec<u8>, String>>,
    /// How many bytes the reading thread may drop while [`WAITING`] frames
    /// wait: 0, except during a `send`.
    may_drop: Arc<AtomicUsize>,
    /// The sender's identity that this ether reports for every frame, or 0.
    who: u32,
    /// Shuts the socket down in both directions, for an ether that owns a
    /// socket.
    shut: Option<Box<dyn FnOnce() + Send>>,
}

impl StreamEther {
    /// Its only link: 1.
    pub const LINK: u32 = 1;

    /// Creates an ether that reads frames from `read` and writes them to
    /// `write`.
    ///
    /// `who` is 0 unless set with [`StreamEther::who`].
    ///
    /// An ether created from two handles of the same socket does not close the
    /// socket when it is dropped, because its reading thread holds a handle:
    /// `try_from` takes ownership of the whole socket instead.
    pub fn new(
        read: impl Read + Send + 'static,
        write: impl Write + Send + 'static,
    ) -> StreamEther {
        let (heard, may_drop) = reading(read, || "the stream closed".to_string());
        StreamEther {
            write: Box::new(write),
            heard,
            may_drop,
            who: 0,
            shut: None,
        }
    }

    /// Creates the ether over this program's standard input and output, which
    /// must then carry nothing else.
    pub fn stdio() -> StreamEther {
        StreamEther::new(io::stdin(), io::stdout())
    }

    /// Returns the same ether, which reports `who` as the sender's identity
    /// for every frame that arrives.
    pub fn who(mut self, who: u32) -> StreamEther {
        self.who = who;
        self
    }
}

impl Ether for StreamEther {
    fn send(&mut self, _link: u32, frame: &[u8]) {
        // The other side may be writing too, and read nothing until its own
        // frame is written. So the reading thread must be able to continue
        // during the write.
        self.may_drop.store(DROPPED, Ordering::Relaxed);
        // A frame that cannot be written is lost.
        let _ = write_frame(&mut self.write, frame);
        self.may_drop.store(0, Ordering::Relaxed);
    }

    fn poll(&mut self, wait: Duration) -> Arrived {
        let link = StreamEther::LINK;
        match self.heard.recv_timeout(wait) {
            Ok(Ok(frame)) => Arrived::Frame {
                link,
                who: self.who,
                frame,
            },
            Ok(Err(why)) => Arrived::Ended { link, why },
            Err(RecvTimeoutError::Timeout) => Arrived::Nothing,
            Err(RecvTimeoutError::Disconnected) => Arrived::Over,
        }
    }
}

impl Drop for StreamEther {
    fn drop(&mut self) {
        if let Some(shut) = self.shut.take() {
            shut();
        }
    }
}

impl TryFrom<TcpStream> for StreamEther {
    type Error = io::Error;

    fn try_from(socket: TcpStream) -> io::Result<StreamEther> {
        taken_whole(socket, TcpStream::try_clone, TcpStream::shutdown)
    }
}

impl TryFrom<UnixStream> for StreamEther {
    type Error = io::Error;

    fn try_from(socket: UnixStream) -> io::Result<StreamEther> {
        taken_whole(socket, UnixStream::try_clone, UnixStream::shutdown)
    }
}

/// Creates the ether over a socket that it owns: it reads frames from one
/// handle of `socket`, writes them to another, and keeps a third, which
/// `shutdown` shuts down in both directions once the ether is dropped. Returns
/// the error if a handle cannot be created.
fn taken_whole<S: Read + Write + Send + 'static>(
    socket: S,
    clone: fn(&S) -> io::Result<S>,
    shutdown: fn(&S, Shutdown) -> io::Result<()>,
) -> io::Result<StreamEther> {
    let (read, kept) = (clone(&socket)?, clone(&socket)?);
    let mut ether = StreamEther::new(read, socket);
    ether.shut = Some(Box::new(move || {
        let _ = shutdown(&kept, Shutdown::Both);
    }));
    Ok(ether)
}

/// How many frames that a reading thread has read can wait for `poll`: four for
/// each connection that a core can hold.
const WAITING: usize = 256;

/// How many bytes a reading thread may drop during one `send`: the size of
/// [`WAITING`] of the largest frames, which is more than the buffers of a
/// stream hold by default.
const DROPPED: usize = WAITING * 0xffff;

/// Reads frames from `read` in a separate thread, and passes on each one that
/// is not empty, then, once the stream ends, the reason that `why` returns.
///
/// While [`WAITING`] frames wait to be received, the thread does not read. The
/// number returned with the receiver is how many bytes the thread may drop
/// instead, so that it can continue to read. It is 0 at first. The thread exits
/// when the stream ends, or at the next frame once nobody receives them.
fn reading(
    mut read: impl Read + Send + 'static,
    why: impl FnOnce() -> String + Send + 'static,
) -> (Receiver<Result<Vec<u8>, String>>, Arc<AtomicUsize>) {
    // The thread itself holds the last of the frames that wait.
    let (hand, heard) = mpsc::sync_channel(WAITING - 1);
    let may_drop = Arc::new(AtomicUsize::new(0));
    let left = may_drop.clone();
    thread::spawn(move || {
        while let Ok(Some(frame)) = read_frame(&mut read) {
            if frame.is_empty() {
                continue;
            }
            let size = frame.len();
            let mut passed = hand.try_send(Ok(frame));
            // There is no space for the frame: it is dropped if it may be, and
            // otherwise the thread waits for space.
            while let Err(TrySendError::Full(frame)) = passed {
                let relaxed = Ordering::Relaxed;
                let dropped = left.try_update(relaxed, relaxed, |left| left.checked_sub(size));
                passed = if dropped.is_ok() {
                    Ok(())
                } else {
                    thread::sleep(Duration::from_millis(1));
                    hand.try_send(frame)
                };
            }
            if passed.is_err() {
                return;
            }
        }
        let _ = hand.send(Err(why()));
    });
    (heard, may_drop)
}

/// How long a program is given to exit once its input is closed, and to
/// finish writing its standard error once its output is closed.
const GRACE: Duration = Duration::from_millis(500);

/// Held while a program is started, so that programs are started one at a
/// time. On macOS, a pipe becomes close-on-exec in a second step: a program
/// started from another thread in between inherits the pipe's ends and keeps
/// them open, so the program they belong to never sees its input end.
static STARTING: Mutex<()> = Mutex::new(());

/// An ether to a child process that this side starts, over the program's
/// standard input and output, with the frames of [`StreamEther`] on its only
/// link.
///
/// The program must write nothing else to its standard output. Each line it
/// writes to its standard error is forwarded to this program's standard error
/// as it arrives.
///
/// When the program exits on its own, the link ends with the last line it
/// wrote to its standard error, or with `the program exited` if it wrote
/// none, and then the medium is closed. When the ether is dropped, the
/// program's standard input is closed, and a program that has not exited half
/// a second later is killed; either way it is reaped before the drop returns.
pub struct ProgramEther {
    /// The frames, over the program's standard output and input.
    stream: StreamEther,
    program: Child,
}

impl ProgramEther {
    /// Starts the program of `command`, whose standard input, output and
    /// error are taken over by the ether.
    ///
    /// Each line the program writes to its standard error is forwarded to this
    /// program's standard error as it arrives.
    ///
    /// # Errors
    ///
    /// Returns the [`io::Error`] if the program cannot be started.
    pub fn start(mut command: Command) -> io::Result<ProgramEther> {
        let starting = STARTING.lock();
        let started = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        drop(starting);
        let mut program = started?;
        let input = program.stdin.take().expect("stdin should be piped");
        let output = program.stdout.take().expect("stdout should be piped");
        let errors = program.stderr.take().expect("stderr should be piped");
        // Its standard error is read to the end, and each line is forwarded as
        // it arrives, so that a program that writes a lot there is never
        // blocked by it.
        let (said, last_words) = mpsc::channel();
        thread::spawn(move || {
            let _ = said.send(last_line(errors));
        });
        let why = move || {
            let said = last_words.recv_timeout(GRACE).ok().flatten();
            said.unwrap_or_else(|| "the program exited".to_string())
        };
        let (heard, may_drop) = reading(output, why);
        let stream = StreamEther {
            write: Box::new(input),
            heard,
            may_drop,
            who: 0,
            shut: None,
        };
        Ok(ProgramEther { stream, program })
    }
}

impl Ether for ProgramEther {
    fn send(&mut self, link: u32, frame: &[u8]) {
        self.stream.send(link, frame);
    }

    fn poll(&mut self, wait: Duration) -> Arrived {
        self.stream.poll(wait)
    }
}

impl Drop for ProgramEther {
    fn drop(&mut self) {
        // Dropping the writer closes the program's standard input. A program
        // that is still writing sees that only once its output is read, so
        // everything it writes from now on is read and dropped.
        self.stream.write = Box::new(io::sink());
        self.stream.may_drop.store(usize::MAX, Ordering::Relaxed);
        let ending = Instant::now() + GRACE;
        while matches!(self.program.try_wait(), Ok(None)) && Instant::now() < ending {
            thread::sleep(Duration::from_millis(10));
        }
        // A program that has not exited by now is killed, and either way it is
        // reaped.
        let _ = self.program.kill();
        let _ = self.program.wait();
    }
}

/// Returns the last line from `read` that is not blank, trimmed. Each line is
/// forwarded to this program's standard error as it arrives, with its bytes
/// unchanged and a newline after it, and a line that cannot be written is
/// dropped.
fn last_line(read: impl Read) -> Option<String> {
    BufReader::new(read)
        .split(b'\n')
        .map_while(Result::ok)
        .inspect(|line| {
            let _ = io::stderr().write_all(&[&line[..], b"\n"].concat());
        })
        .map(|line| String::from_utf8_lossy(&line).trim().to_string())
        .filter(|line| !line.is_empty())
        .last()
}

/// A medium in memory, for experiments and tests.
///
/// [`LocalEther::new`] creates the first end of a new medium, and
/// [`LocalEther::peer`] returns another end, connected to the end it is
/// called on by a separate link. An end numbers its links 1, 2, 3 and so on,
/// in the order they were created, so a peer's link to the end that created
/// it is 1. A frame from a peer arrives on its link from the `who` the peer
/// was created with, and a frame sent to a peer arrives from 0.
///
/// It never loses a frame. An end that is dropped ends its link at the other
/// side with `the other end closed`. An end is closed once it has had
/// links and all of them have ended: a peer once the end that created it is
/// gone, and the first end once it has had peers and all of them are gone.
pub struct LocalEther {
    /// What arrives at this end.
    inbox: Receiver<Arrived>,
    /// A sender into this end's own inbox, for the ends it is connected to.
    me: Sender<Arrived>,
    /// The open links, keyed by number.
    links: HashMap<u32, Link>,
    /// The number of the next link to be created: above 1 once there has
    /// been one.
    next: u32,
}

/// One end's side of a link.
struct Link {
    /// The inbox of the end on the other side.
    to: Sender<Arrived>,
    /// The link's number at the other end.
    there: u32,
    /// The `who` that a frame from this end arrives with at the other end.
    who: u32,
}

impl LocalEther {
    /// Creates the first end of a new medium, with no links.
    pub fn new() -> LocalEther {
        let (me, inbox) = mpsc::channel();
        LocalEther {
            inbox,
            me,
            links: HashMap::new(),
            next: 1,
        }
    }

    /// Creates another end of the medium, connected to this one by a separate
    /// link: a frame from it arrives here from `who`.
    pub fn peer(&mut self, who: u32) -> LocalEther {
        let (me, inbox) = mpsc::channel();
        let here = self.next;
        self.next += 1;
        let onward = Link {
            to: me.clone(),
            there: 1,
            who: 0,
        };
        self.links.insert(here, onward);
        let back = Link {
            to: self.me.clone(),
            there: here,
            who,
        };
        LocalEther {
            inbox,
            me,
            links: HashMap::from([(1, back)]),
            next: 2,
        }
    }
}

impl Default for LocalEther {
    fn default() -> LocalEther {
        LocalEther::new()
    }
}

impl Ether for LocalEther {
    fn send(&mut self, link: u32, frame: &[u8]) {
        if let Some(Link { to, there, who }) = self.links.get(&link) {
            let frame = frame.to_vec();
            let _ = to.send(Arrived::Frame {
                link: *there,
                who: *who,
                frame,
            });
        }
    }

    fn poll(&mut self, wait: Duration) -> Arrived {
        if self.next > 1 && self.links.is_empty() {
            return Arrived::Over;
        }
        // An end holds a sender into its own inbox, so the inbox never closes.
        let arrived = self.inbox.recv_timeout(wait).unwrap_or(Arrived::Nothing);
        if let Arrived::Ended { link, .. } = &arrived {
            self.links.remove(link);
        }
        arrived
    }
}

impl Drop for LocalEther {
    fn drop(&mut self) {
        for Link { to, there, .. } in self.links.values() {
            let why = "the other end closed".to_string();
            let _ = to.send(Arrived::Ended { link: *there, why });
        }
    }
}
