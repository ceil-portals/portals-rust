// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! **What carries the frames of a portal over a medium.**
//!
//! An ether sends a frame on a link and answers what arrived: [`Ether`].
//! Three are ready: [`StreamEther`], over a stream of bytes such as a pipe, a
//! serial port or a socket; [`ProgramEther`], over a program this side
//! starts; and [`LocalEther`], a medium in memory. One thread drives an
//! ether, calling its `poll` and its `send`; what an ether waits on besides,
//! it waits on in a thread of its own.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use crate::frame::{read_frame, write_frame};

/// **An ether carries the frames of a portal over a medium.**
///
/// What an ether promises: a frame arrives whole or not at all; [`send`] has
/// sent the frame, or copied it, before it returns; [`poll`] answers within
/// about `wait`. A link that ended is said once. After [`Arrived::Over`]
/// every `poll` answers `Over`.
///
/// [`send`]: Ether::send
/// [`poll`]: Ether::poll
pub trait Ether {
    /// Carries one frame out on a link. A frame it cannot send is lost.
    fn send(&mut self, link: u32, frame: &[u8]);
    /// Looks at the medium, waiting at most `wait`, and answers what arrived.
    fn poll(&mut self, wait: Duration) -> Arrived;
}

/// What a look at the medium came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Arrived {
    /// Nothing arrived in that time.
    Nothing,
    /// A whole frame arrived on a link, from who the medium vouches for (0: nobody).
    Frame { link: u32, who: u32, frame: Vec<u8> },
    /// A link is over, and why, in plain words.
    Ended { link: u32, why: String },
    /// The medium is over: nothing arrives any more.
    Over,
}

/// **An ether over a stream of bytes** that carries frames for this end
/// alone, such as a pipe, a serial port or a socket. A frame goes behind its
/// length in two bytes, high byte first, as [`write_frame`] writes it. The
/// stream is one link, [`StreamEther::LINK`], and every frame is sent on it.
///
/// A frame of no bytes that arrives is passed over, and a frame of more than
/// 65,535 bytes is not sent. When the stream closes, what was half read is
/// dropped, the link ends with `the stream closed`, and then the medium is
/// over. A thread of the ether's own reads the frames, so that `poll` waits
/// with a time limit, and it ends when the stream does.
///
/// A socket, a [`TcpStream`] or a [`UnixStream`], is taken whole with
/// `StreamEther::try_from(socket)`, whose error is that of a handle of the
/// socket that could not be made. When that ether is dropped, the socket is
/// shut down both ways: the other side sees the stream close at once, and the
/// reading thread ends.
pub struct StreamEther {
    /// Where the frames leave.
    write: Box<dyn Write + Send>,
    /// What the reading thread hands over: each frame, then why the stream
    /// ended.
    heard: Receiver<Result<Vec<u8>, String>>,
    /// Who the stream vouches for, or 0.
    who: u32,
    /// Shuts the socket down both ways, for an ether that took one whole.
    shut: Option<Box<dyn FnOnce() + Send>>,
}

impl StreamEther {
    /// Its one link: 1.
    pub const LINK: u32 = 1;

    /// An ether that reads the frames off `read` and writes them to `write`.
    /// `who` is 0 unless [`StreamEther::who`] says otherwise.
    ///
    /// Made from two handles of one socket, it does not close the socket when
    /// it is dropped, because its reading thread holds a handle: a socket is
    /// taken whole with `try_from`.
    pub fn new(
        read: impl Read + Send + 'static,
        write: impl Write + Send + 'static,
    ) -> StreamEther {
        let heard = reading(read, || "the stream closed".to_string());
        StreamEther {
            write: Box::new(write),
            heard,
            who: 0,
            shut: None,
        }
    }

    /// The ether over this program's standard input and output, which then
    /// carries nothing else.
    pub fn stdio() -> StreamEther {
        StreamEther::new(io::stdin(), io::stdout())
    }

    /// The same ether, vouching for `who`: every frame that arrives is from
    /// it.
    pub fn who(mut self, who: u32) -> StreamEther {
        self.who = who;
        self
    }
}

impl Ether for StreamEther {
    fn send(&mut self, _link: u32, frame: &[u8]) {
        // A frame that cannot be written is lost.
        let _ = write_frame(&mut self.write, frame);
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

/// The ether over a socket taken whole: it reads the frames off one handle of
/// `socket` and writes them to another, and keeps a third, which `shutdown`
/// shuts down both ways once the ether is dropped. The error: a handle that
/// could not be made.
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

/// Reads the frames off `read` in a thread of their own, and hands over each
/// that has bytes, then, once the stream ends, why, as `why` says. The
/// thread ends with the stream, or at the next frame once nobody takes them.
fn reading(
    mut read: impl Read + Send + 'static,
    why: impl FnOnce() -> String + Send + 'static,
) -> Receiver<Result<Vec<u8>, String>> {
    let (hand, heard) = mpsc::channel();
    thread::spawn(move || {
        while let Ok(Some(frame)) = read_frame(&mut read) {
            if !frame.is_empty() && hand.send(Ok(frame)).is_err() {
                return;
            }
        }
        let _ = hand.send(Err(why()));
    });
    heard
}

/// How long a program is given: to end once its input is over, and to say
/// its last words once its output is over.
const GRACE: Duration = Duration::from_millis(500);

/// Held while a program is started, so that programs are started one at a
/// time. On macOS a pipe becomes close-on-exec in a second step: a program
/// started from another thread in that moment inherits the pipe's ends and
/// holds them open, and the program they belong to never sees its input end.
static STARTING: Mutex<()> = Mutex::new(());

/// **An ether to a program this side starts**, over the program's standard
/// input and output, with the frames of [`StreamEther`] on its one link. The
/// program writes nothing else on its standard output. Each line it writes on
/// its standard error is written on to this program's standard error as it
/// comes.
///
/// When the program ends by itself, the link ends with the last line it wrote
/// to its standard error, or with `the program went away` when it wrote none,
/// and then the medium is over. When the ether is dropped, the program's
/// input ends, and a program that has not ended half a second later is ended;
/// either way it is reaped before the drop returns.
pub struct ProgramEther {
    /// The frames, over the program's standard output and input.
    stream: StreamEther,
    program: Child,
}

impl ProgramEther {
    /// Starts the program of `command`, whose standard input, output and
    /// error become the ether's: each line the program writes on its standard
    /// error is written on to this program's own as it comes. The error: the
    /// program could not be started.
    pub fn start(mut command: Command) -> io::Result<ProgramEther> {
        let starting = STARTING.lock();
        let started = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        drop(starting);
        let mut program = started?;
        let input = program.stdin.take().expect("its input is piped");
        let output = program.stdout.take().expect("its output is piped");
        let errors = program.stderr.take().expect("its errors are piped");
        // Its standard error is read to the end, each line written on as it
        // comes, so that a program that says a lot there is never held up by
        // it.
        let (said, last_words) = mpsc::channel();
        thread::spawn(move || {
            let _ = said.send(last_line(errors));
        });
        let why = move || {
            let said = last_words.recv_timeout(GRACE).ok().flatten();
            said.unwrap_or_else(|| "the program went away".to_string())
        };
        let stream = StreamEther {
            write: Box::new(input),
            heard: reading(output, why),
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
        // The program's input ends with the writer.
        self.stream.write = Box::new(io::sink());
        let ending = Instant::now() + GRACE;
        while matches!(self.program.try_wait(), Ok(None)) && Instant::now() < ending {
            thread::sleep(Duration::from_millis(10));
        }
        // A program that has not ended by now is ended, and either way it is
        // reaped.
        let _ = self.program.kill();
        let _ = self.program.wait();
    }
}

/// The last line of all that `read` says that is not blank, trimmed. Each
/// line is written on to this program's standard error as it comes, its
/// bytes as they are and a newline, and one that cannot be written is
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

/// **A medium in memory**, for trying things out and for tests.
/// [`LocalEther::new`] is the first end of a new medium, and
/// [`LocalEther::peer`] gives another end, joined to the end it is asked of
/// by a link of its own. An end numbers its links 1, 2, 3 and so on, in the
/// order they were made, so a peer's link to the end that made it is 1. A
/// frame from a peer arrives on its link from the `who` it was made with, and
/// a frame to a peer arrives from 0.
///
/// It loses nothing. An end that is dropped ends its link at the other side
/// with `the other end went away`. An end is over once it has had links and
/// every one of them is gone: a peer once the end that made it is gone, and
/// the first end once it has had peers and every one of them is gone.
pub struct LocalEther {
    /// What arrives at this end.
    inbox: Receiver<Arrived>,
    /// Into this end's own inbox, for the ends it is joined to.
    me: Sender<Arrived>,
    /// The links that stand, by number.
    links: HashMap<u32, Link>,
    /// The number of the next link made: above 1 once there has been one.
    next: u32,
}

/// One end's side of a link.
struct Link {
    /// The inbox of the end on the other side.
    to: Sender<Arrived>,
    /// The link's number there.
    there: u32,
    /// Who a frame from this end comes from, there.
    who: u32,
}

impl LocalEther {
    /// The first end of a new medium, with no link yet.
    pub fn new() -> LocalEther {
        let (me, inbox) = mpsc::channel();
        LocalEther {
            inbox,
            me,
            links: HashMap::new(),
            next: 1,
        }
    }

    /// Another end of the medium, joined to this one by a link of its own: a
    /// frame from it arrives here from `who`.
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
        // An end holds a way into its own inbox, so the inbox never closes.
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
            let why = "the other end went away".to_string();
            let _ = to.send(Arrived::Ended { link: *there, why });
        }
    }
}
