# Portals in Rust

Portals lets one compute environment reach another: a browser page, a server, a phone app, a microcontroller. One side exposes actions under a name, and the other enters that name and calls them. It works over a pipe, a socket, a serial line or a radio, and each call returns a value or an error. This is portals in Rust: the portals core in C, compiled into the crate with a safe wrapper around it, and the ethers that carry its frames. The core complies with CEIL Portals, version 1.

## Crates

| Crate | Description |
| --- | --- |
| [`portals`](portals) | The library: the portal, the ethers, a safe wrapper around the core, values and errors |
| [`portals-sys`](portals-sys) | Compiles the portals core in C into the crate, and declares raw FFI bindings to it. `portals` is built on it; you never need to use it directly |
| [`portals-e2ee`](portals-e2ee) | End-to-end encryption for an ether whose frames pass through a relay |

## Installation

Add `portals` to your `Cargo.toml` from crates.io:

```toml
[dependencies]
portals = "0.2.0-beta.1"
serde_json = "1"
```

or as a git dependency:

```toml
[dependencies]
portals = { git = "https://github.com/ceil-portals/portals-rust", tag = "v0.2.0-beta.1" }
serde_json = "1"
```

or as a path dependency, from a clone of this repository:

```sh
git clone --recurse-submodules --branch v0.2.0-beta.1 https://github.com/ceil-portals/portals-rust
```

```toml
[dependencies]
portals = { path = "../portals-rust/portals" }
serde_json = "1"
```

A value is a `serde_json::Value`, so you also add `serde_json`. The build compiles the portals core in C, which this repository includes as a git submodule in `portals-sys/portals-c`. From crates.io, the core's source files are included in the `portals-sys` crate. For a git dependency, cargo fetches the submodule automatically. A clone needs `--recurse-submodules`, or `git submodule update --init` afterwards. It requires Rust 1.95 or later, and a C compiler alongside cargo. It does not need an async runtime: one thread of your program runs a portal.

## Examples

`portals/examples/expose.rs` exposes the action `hello` under the name `greeter`, accepts every visitor, and communicates over its standard input and output:

```rust,no_run
// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! Exposes the action `hello` under the name `greeter`, and accepts every
//! visitor. It exchanges frames over its standard input and output, and exits
//! when its input closes.

use portals::{Allow, Error, Exposing, Portal, StreamEther};
use serde_json::json;

fn main() -> Result<(), Error> {
    let mut portal = Portal::new(StreamEther::stdio());
    portal.expose(
        Exposing::new("greeter")
            .description("says hello")
            .allow(Allow::Everyone)
            .action("hello", |_payload, _visitor| Ok(Some(json!("hello")))),
    )?;
    portal.run();
    Ok(())
}
```

`portals/examples/open.rs` starts the program given on its command line, enters `greeter` in it, calls `hello`, and prints the result:

```rust,no_run
// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! Starts the program given on its command line, enters `greeter` in it,
//! calls `hello`, prints the result, and leaves. Any error is printed to its
//! standard error.

use std::error::Error;
use std::process::Command;

use portals::{Portal, ProgramEther};

fn main() {
    let program = std::env::args().nth(1).expect("name the program to enter");
    if let Err(error) = greet(&program) {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

fn greet(program: &str) -> Result<(), Box<dyn Error>> {
    let mut portal = Portal::new(ProgramEther::start(Command::new(program))?);
    let greeter = portal.open("greeter")?;
    let greeting = portal.call(greeter, "hello", None)?;
    println!("{}", greeting.unwrap_or_default());
    portal.close(greeter);
    Ok(())
}
```

The second example enters the first one, or the `greeter` program from [the C library's README](https://github.com/ceil-portals/portals-c#readme) once it is built, and prints `"hello"`, the result as JSON:

```sh
cargo build -p portals --examples
target/debug/examples/open target/debug/examples/expose
target/debug/examples/open ./greeter
```

`portals/examples/local.rs` runs both sides in one program, over a medium in memory, with the host on a separate thread:

```rust
// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! Both sides in one program, over a medium in memory: a host on a separate
//! thread exposes `greeter`, and this side enters it as 501, calls `hello`,
//! prints the result, and leaves.

use std::thread;

use portals::{Allow, Error, Exposing, LocalEther, Portal};
use serde_json::json;

fn main() -> Result<(), Error> {
    let mut medium = LocalEther::new();
    let mut away = Portal::new(medium.peer(501));

    let mut home = Portal::new(medium);
    home.expose(
        Exposing::new("greeter")
            .allow(Allow::Everyone)
            .action("hello", |_payload, visitor| {
                Ok(Some(json!(format!("hello, {}", visitor.who))))
            }),
    )?;
    // The host runs until its medium closes, when its only peer is gone.
    let host = thread::spawn(move || home.run());

    let greeter = away.open("greeter")?;
    let greeting = away.call(greeter, "hello", None)?;
    println!("{}", greeting.unwrap_or_default());
    away.close(greeter);
    drop(away);
    host.join().expect("the host ended");
    Ok(())
}
```

`cargo run -p portals --example local` prints `"hello, 501"`.

## Access control

No visitor is accepted unless you allow it. The `allow` method of `Exposing` sets who may call the actions of a name:

- `Allow::Nobody`, the default: a visitor that enters is rejected with `denied`.
- `Allow::Everyone`: everyone. You must choose it explicitly, as the programs above do.
- `Allow::If(closure)`: the closure is called with the sender's identity, as reported by the ether, and the action, each time a call to the name arrives, starting with `@enter`, and a call it rejects gets `denied`. The other side resends a call until this side acknowledges it, so the closure may be called more than once for a call that runs only once: it must make the decision and do nothing else. If the closure panics, the call is denied. Here every visitor is accepted and may call every action except `reset`, which only 501 may call:

```rust
use portals::{Allow, Exposing};

let sensor = Exposing::new("sensor")
    .allow(Allow::If(Box::new(|who, action| action != "reset" || who == 501)));
```

`who` is the sender's identity, as reported by the ether: a `u32`, or 0 if the ether identifies nobody, as with a pipe. Each side of a connection remembers one sender, and drops every later frame of the connection that comes from anyone else: a host remembers who entered, and a visitor remembers who accepted it.

## Calls, values and errors

A payload and a call's result are each one value, a `serde_json::Value`: null, true, false, a number, a string, a list, or a map with string keys. `None` means no payload, or no value, and null is a separate value: an action that receives `None` was called with no payload, and an action that returns `Ok(None)` replies with no value. A value travels as CBOR, or as JSON with the `Json` packager (see [Packagers](#packagers)). A number with no fractional part is sent as an integer, and any other number as a 64-bit float, and the members of a map are sent in the map's own order.

`serde_json` keeps the members of a map sorted by key, whatever order they were written or received in. If you need the original order, enable its `preserve_order` feature:

```toml
serde_json = { version = "1", features = ["preserve_order"] }
```

`call(connection, action, payload)` waits for the result for as long as the connection is open: the core resends the call until the other side acknowledges it, and the other side runs it once. `call_within(connection, action, payload, timeout)` waits at most `timeout`, and then returns the error `timeout`. The call is not cancelled: it may still arrive and run, and its reply is dropped. A call that is still waiting when its connection ends returns `gone`, with the reason, and a call on a connection that has already ended returns `gone` immediately.

A call that does not end with a value returns an `Error`: one of the codes, and a human-readable message, which is empty if there is none. It displays as `gone: left`, or as the code's name alone.

| Code | Number in the frames | Description |
| --- | --- | --- |
| `Ok` | 0 | The call succeeded and returned its result |
| `Denied` | 1 | The host does not allow this caller to make this call, or rejected the visitor |
| `Unknown` | 2 | The called side has no such action |
| `Failed` | 3 | The action failed or panicked, something could not be read, a result did not fit in a frame, there was no free slot for another visitor, or the other side uses another version of the frames |
| `Gone` | 4 | The connection has ended: a side left, the host unexposed the name, the medium ended, or the other side does not recognise the connection |
| `Timeout` | 5 | The caller stopped waiting |

An action rejects a call by returning its own `Error`, whose message reaches the caller; an error whose code is `Ok` reaches the caller as `failed`. An action that panics replies `failed: the action panicked`, and the portal keeps running. When `expose`, `open` or `call` cannot do what was asked, the error is `failed`, and its message names the single cause, such as `failed: "greeter" is already exposed`. Bytes that are not exactly one complete value, as a payload or as a result, are also `failed`. Here, a call to `heat` with 35 returns `failed: the target is a number of degrees, 30 at most`:

```rust
use portals::{Code, Error, Exposing};
use serde_json::{Value, json};

let thermostat = Exposing::new("thermostat").action("heat", |payload, _visitor| {
    match payload.as_ref().and_then(Value::as_f64) {
        Some(target) if target <= 30.0 => Ok(Some(json!(target))),
        _ => Err(Error {
            code: Code::Failed,
            message: "the target is a number of degrees, 30 at most".into(),
        }),
    }
});
```

## The two sides

The host exposes actions under a name with `expose(Exposing)`. An action receives the payload and the `Visitor` that called: `name`, the name it entered; `who`, the sender's identity, as reported by the ether; and `connection`, its connection. `on_open` is called when a visitor's connection opens, and `on_close` when it ends, with the reason, unless this side ended it with `close` or `unexpose`. `call(visitor.connection, ...)` calls an action that the visitor provides, and `call(visitor.connection, "@describe", None)` returns the visitor's description, shown below. `close(visitor.connection)` ends its visit, and `unexpose(name)` removes the name: its visitors receive the ended frame.

The visitor enters with `open(Opening)`, or with just a name. `open` blocks until the host accepts the visitor, then returns the connection. A visitor that is rejected gets the error that the host sent: `denied` if the host does not accept it, and `gone` if nothing is exposed under that name on the other side. If the host uses another version of the frames, the error is `failed`, and its message may be empty (see [Frames of another version](#frames-of-another-version)). `Opening::new(name)` also accepts these options:

| Option | Description |
| --- | --- |
| `.action(name, closure)` | An action this side provides for the host to call back. The closure receives the payload, and its return value is the result of the host's call. A call to an action that this side does not provide gets the reply `unknown` |
| `.description(text)` | A human-readable description of what this side provides, which its reply to `@describe` reports. Default: none, reported as an empty string |
| `.kind(text)` | The type of what this side provides, such as `space`. Its reply to `@describe` then reports the type and lists no actions. Default: none |
| `.timeout(duration)` | How long to wait to be accepted. Default: 10 seconds. When it expires, the visitor leaves, so that nothing of the visit remains on the other side, and the error is `timeout` |
| `.link(n)` | The link of the ether to enter over. Default: 1 |
| `.on_close(closure)` | Called when the visit ends, with the reason, unless this side ended it with `close` |

The visitor replies to `@describe` from the host with its description, in the form of a host's reply (see [Names and ids](#names-and-ids)) with no `id`: the description, or an empty string if none is set; the type, if one is set; and an empty map for each action, or none if a type is set. A visitor that provides `progress`, with no description and no type, replies:

```json
{ "description": "", "actions": { "progress": {} } }
```

One thread runs a portal's loop. `run()` runs it until the ether closes, and `step(wait)` runs one iteration: it polls the ether for at most `wait`, processes what arrived, sends what is pending, and returns false once the ether has closed. While `open` and `call` wait, they run the loop too, so this side keeps replying to calls to the names it exposes. The portal has its own timer: once a second, whatever `wait` is, it ticks the core, so entries that the other side has not acknowledged are resent. To set another interval, create the portal with `Portal::new(ether).resend_interval(interval)`. The interval must be above zero, and longer than the round-trip time of your medium. A portal can move to another thread if its ether can, as all three built-in ethers can.

The actions and the `on_` closures run inside the loop and receive plain data: nothing they receive gives access to the portal. Your code calls into the portal between two iterations. This host passes each visitor whose connection opens to its loop, which reports the order's progress to the visitor through an action that the visitor provides:

```rust,no_run
use std::sync::mpsc;
use std::time::Duration;

use portals::{Allow, Error, Exposing, Portal, StreamEther};
use serde_json::json;

fn main() -> Result<(), Error> {
    let mut portal = Portal::new(StreamEther::stdio());
    let (opened, came) = mpsc::channel();
    portal.expose(
        Exposing::new("shop")
            .allow(Allow::Everyone)
            .action("checkout", |_order, _visitor| Ok(Some(json!("ordered"))))
            .on_open(move |visitor| {
                let _ = opened.send(visitor.clone());
            })
            .on_close(|visitor, error| eprintln!("{} is gone: {error}", visitor.who)),
    )?;
    while portal.step(Duration::from_secs(1)) {
        for visitor in came.try_iter() {
            let _ = portal.call(visitor.connection, "progress", Some(json!("packed")));
        }
    }
    Ok(())
}
```

and this visitor, which starts that host as `./shop`, provides that action:

```rust,no_run
use std::process::Command;
use std::time::Duration;

use portals::{Opening, Portal, ProgramEther};
use serde_json::json;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut portal = Portal::new(ProgramEther::start(Command::new("./shop"))?);
    let shop = portal.open(
        Opening::new("shop")
            .action("progress", |step| {
                println!("the order is {}", step.unwrap_or_default());
                Ok(None)
            })
            .on_close(|error| eprintln!("the shop is gone: {error}"))
            .timeout(Duration::from_secs(5)),
    )?;
    let ordered = portal.call(shop, "checkout", Some(json!({ "card": "tok_81" })))?;
    println!("{}", ordered.unwrap_or_default());
    portal.close(shop);
    Ok(())
}
```

## The ethers

An ether carries the frames of a portal over a medium. Three are built in:

| Ether | Connects to |
| --- | --- |
| `StreamEther::new(read, write)` | The other end of a byte stream that carries frames for this end only: a pipe or a serial port |
| `StreamEther::try_from(socket)` | The other end of a socket that carries frames for this end only: a `TcpStream` or a `UnixStream` |
| `StreamEther::stdio()` | The program that started this one, over its standard input and output |
| `ProgramEther::start(command)` | A child process that this side starts, over its standard input and output |
| `LocalEther::new()` and `peer(who)` | Portals in the same program, over a medium in memory |

### A stream

Each frame is prefixed with its length as a 2-byte big-endian integer, as `write_frame` writes it and `read_frame` reads it, so the maximum frame size is 65,535 bytes. The stream is a single link, `StreamEther::LINK`, which is 1. `who` is 0 unless you set it with `.who(n)`. An empty frame is skipped. When the stream closes, a partially read frame is dropped, the link ends with `the stream closed`, and then the ether is closed. A separate thread owned by the ether reads the frames, and exits when the stream ends.

At most 256 frames that have arrived wait for the loop. While that many wait, the thread does not read until `poll` returns one of them. So the other side cannot use up your memory by sending faster than your loop runs: once the stream's buffers are full, its writes block.

`send` writes on the thread that runs the loop. If the other side does not read, `send` blocks that thread once the stream's buffers are full: no action runs, `step` does not return, and `call_within` cannot time out, until the other side reads or the stream closes. A host whose visitor never reads stops in this way, and its memory does not grow in the meantime. If the other side uses this ether too, it also stops reading while its loop is 256 frames behind, for example during a long-running action.

Two sides that write at the same time do not block each other for good: during a `send`, the thread continues to read even if 256 frames wait, and drops the frames that find no space, up to 16 MB. The calls and replies in them are not lost, because the other side resends whatever is not acknowledged.

`StreamEther::try_from(socket)` takes ownership of a socket, and any error it returns comes from the socket. The ether shuts the socket down when it is dropped, together with its portal, so the other side sees the stream close. An ether created with `new` from two handles of the same socket does not: its reading thread holds a handle, and the socket stays open.

```rust,no_run
use std::net::TcpStream;

use portals::{Portal, StreamEther};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let socket = TcpStream::connect("192.168.1.20:7000")?;
    let mut portal = Portal::new(StreamEther::try_from(socket)?);
    let greeter = portal.open("greeter")?;
    let greeting = portal.call(greeter, "hello", None)?;
    println!("{}", greeting.unwrap_or_default());
    portal.close(greeter);
    Ok(())
}
```

### A child process

`ProgramEther::start(command)` starts the program of a `std::process::Command` and communicates with it over its standard input and output, with the same frames as a stream and the same limit on frames that wait. The program must not write anything else to its standard output. Whatever it writes to its standard error is forwarded to this program's standard error, line by line as it arrives. If the program cannot be started, `start` returns an `io::Error`. When the program exits on its own, the link ends with the last line it wrote to its standard error, or with `the program exited` if it wrote none, and then the ether is closed. When the ether is dropped, together with its portal, the program's standard input is closed, and a program that has not exited half a second later is killed; either way it is reaped before the drop returns.

### A medium in memory

`LocalEther::new()` creates the first end of a new medium, and `peer(who)` returns another end, connected to the end it is called on by a separate link. An end numbers its links 1, 2, 3 and so on, in the order they were created, so a peer's link to the end that created it is 1. A frame from a peer arrives on its link from the `who` the peer was created with, and a frame sent to a peer arrives from 0. It never loses a frame. An end that is dropped ends its link at the other end with `the other end closed`. An end is closed once it has had links and all of them have ended: a peer once the end that created it is gone, and the first end once it has had peers and all of them are gone. So a host on the first end runs until the last of its visitors' ends is dropped, as in `local.rs`.

## A custom ether

An ether is a type that implements the `Ether` trait, which has three methods. The last one is optional:

| Method | Description |
| --- | --- |
| `send(link, frame)` | Sends one frame on a link. A frame it cannot send is lost |
| `poll(wait)` | Checks the medium, waiting at most `wait`, and returns what arrived |
| `only_responds()` | Returns whether this side can send only in the response to a frame that arrives, as a server over HTTP. Default: false |

`poll` returns an `Arrived`:

| `Arrived` | Description |
| --- | --- |
| `Nothing` | Nothing arrived in that time |
| `Frame { link, who, frame }` | A whole frame arrived on a link. `who` is the sender's identity, as reported by the ether, or 0 if it identifies nobody |
| `Resend { link }` | Frames sent on a link may have been lost, for example because a new session has begun on an encrypted link. The portal immediately resends the calls and replies that are not acknowledged on that link, instead of at its next resend interval |
| `Ended { link, why }` | A link has ended, with a human-readable reason: every connection on it ends with `gone` and that reason |
| `Over` | The medium has closed: nothing more arrives, and every connection is gone |

An ether guarantees the following:

- A frame arrives whole, or not at all.
- `send` has sent the frame, or copied it, before it returns.
- `poll` returns within about `wait`.
- `who` is the same for every frame of one sender. Each side of a connection drops the frames of any other sender.
- A link that ended is reported once. After `Over`, every `poll` returns `Over`.

A link carries frames for this end only: the core responds with the ended frame to a frame of a connection it does not know ([Frames of another version](#frames-of-another-version) describes an exception). An ether whose medium can lose frames needs nothing extra for that: once a second, or at the interval that you set with `resend_interval`, the portal's timer resends whatever the other side has not acknowledged. The round-trip time of the medium must be well below that interval. Otherwise, the timer also resends what the other side has already received. This one sends each frame as one datagram on a UDP socket connected to one other socket, so a frame larger than a datagram can hold, a little under 64 KB, cannot be sent:

```rust,no_run
use std::net::UdpSocket;
use std::time::Duration;

use portals::{Allow, Arrived, Ether, Exposing, Portal};
use serde_json::json;

/// An ether over a UDP socket connected to one other socket: each frame is
/// one datagram, on link 1.
struct UdpEther(UdpSocket);

impl Ether for UdpEther {
    fn send(&mut self, _link: u32, frame: &[u8]) {
        let _ = self.0.send(frame);
    }

    fn poll(&mut self, wait: Duration) -> Arrived {
        // A socket does not accept a read timeout of zero.
        let _ = self.0.set_read_timeout(Some(wait.max(Duration::from_millis(1))));
        let mut frame = vec![0; 65_535];
        match self.0.recv(&mut frame) {
            Ok(length) => {
                frame.truncate(length);
                Arrived::Frame { link: 1, who: 0, frame }
            }
            Err(_) => Arrived::Nothing,
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let socket = UdpSocket::bind("0.0.0.0:7000")?;
    socket.connect("192.168.1.20:7000")?;
    let mut portal = Portal::new(UdpEther(socket));
    portal.expose(
        Exposing::new("greeter")
            .allow(Allow::Everyone)
            .action("hello", |_payload, _visitor| Ok(Some(json!("hello")))),
    )?;
    portal.run();
    Ok(())
}
```

Over some media, this side can send only in the response to a frame that arrives, as a server over HTTP. An ether for such a medium returns true from `only_responds`, and its `send` drops each frame for which no request is open. While calls or replies of this side wait to be acknowledged, the core responds to every frame of their connection with them, because the frame that carried them may have been dropped, or its response lost. The frames of a visitor's connection are sent on the link on which its latest frame arrived, so each request can have its own link.

## Packagers

A packager packs each frame into the form that its link carries, and unpacks what arrives on the link. Both ends of a link must use the same packager. Two packagers are built in, one for each form of a frame that the paradigm defines:

| Packager | Description |
| --- | --- |
| `Cbor` | Packs a frame as CBOR bytes, the form that the core reads and writes. It is the default |
| `Json` | Packs a frame as the UTF-8 bytes of its JSON text, such as `{"from":"sensor","to":"3a1aa6e23fe54021","sync":3,"queue":[{"index":40963,"reply":3,"payload":{"celsius":21}}]}` |

Set the packager when you create the portal. Every frame of its ether goes through it:

```rust,no_run
use portals::{Json, Portal, StreamEther};

let portal = Portal::new(StreamEther::stdio()).packager(Json);
```

Data that arrives and is not a frame is dropped. Payloads and results are the same whatever the packager: a `serde_json::Value` for your code, which travels inside the frame. A frame takes more bytes as text than as CBOR, and a stream carries at most 65,535 bytes in a frame: with `Json` on a stream, a frame whose text is longer than that cannot be sent, and the calls and replies in it never arrive.

A custom packager is a type that implements the `Packager` trait, which has two methods:

| Method | Description |
| --- | --- |
| `pack(frame)` | Packs an unpacked frame into the form that the link carries, or returns `None` if it cannot be packed |
| `unpack(data)` | Unpacks data that arrived, or returns `None` if it is not a frame |

The unpacked frame is a `serde_json::Value` in the shape that the paradigm defines: `{ from, to, sync, queue }` or `{ from, to, error }`, with the entries `{ index, call, payload }`, `{ index, reply, payload }` or `{ index, reply, error: { code, message } }`. A packager applies no rule of the paradigm and decides nothing about a frame: it only changes its form, and the core applies the rules. For a custom packager, the library converts each frame between that shape and the core's bytes, so the members of a map in a payload are in the order that a `serde_json::Value` keeps. This packager prefixes the JSON text of each frame:

```rust,no_run
use portals::{Json, Packager, Portal, StreamEther};
use serde_json::Value;

/// The JSON text of a frame, prefixed with `portals:`.
struct Prefixed;

impl Packager for Prefixed {
    fn pack(&self, frame: &Value) -> Option<Vec<u8>> {
        Some([b"portals:".as_slice(), &Json.pack(frame)?].concat())
    }

    fn unpack(&self, data: &[u8]) -> Option<Value> {
        Json.unpack(data.strip_prefix(b"portals:")?)
    }
}

let portal = Portal::new(StreamEther::stdio()).packager(Prefixed);
```

For a frame of another version, your `unpack` returns `{ v, from, to }`, where `v` has any value, and the core handles it as [Frames of another version](#frames-of-another-version) describes. The packager above does this, because `Json.unpack` returns the `v` of the text. `Cbor.unpack` returns `None` for such a frame, so a packager that calls it drops the frame.

If you use `Core` directly, as in [Using the core directly](#using-the-core-directly), you apply the packager of each link yourself, with two functions: `unpack_frame(packager, data)` unpacks data that arrived into the frame that `arrive` takes, or returns `None` for data that is not a frame, and `pack_frame(packager, frame)` packs a frame that `sent` returned into the form that its link carries. So one core can serve links with different packagers. This loop carries the frames of a core over standard input and output as JSON text:

```rust,no_run
use std::io;

use portals::{Core, Json, pack_frame, read_frame, unpack_frame, write_frame};

fn carry(core: &mut Core) -> io::Result<()> {
    let (mut input, mut output) = (io::stdin().lock(), io::stdout().lock());
    while let Some(data) = read_frame(&mut input)? {
        if let Some(frame) = unpack_frame(&Json, &data) {
            core.arrive(1, 0, &frame, false);
        }
        core.flush();
        for (_, frame) in core.sent() {
            if let Some(text) = pack_frame(&Json, &frame) {
                write_frame(&mut output, &text)?;
            }
        }
    }
    Ok(())
}
```

## Names and ids

A name that something is exposed under, or that is entered, must be an id: 1 to 36 visible ASCII characters, each from `!` to `~`, so letters, digits and punctuation, with no spaces. `expose` and `open` reject any other name with `failed`, and the message explains why. A human-readable name belongs in the description.

The name of an action must not be empty or start with `@`: `expose` and `open` reject an action with such a name with `failed`. `call` rejects an empty name with `failed` too, and sends nothing.

The core knows only the actions given to `Exposing`: it replies `unknown` to a call to any other name, and that call never reaches an action. Names that start with `@` are reserved: the core replies to `@describe` itself, with the name, its description and its actions in the order they were added. This is the reply of `greeter`:

```json
{ "id": "greeter", "description": "says hello", "actions": { "hello": {} } }
```

If you read this reply as a `serde_json::Value`, the actions are sorted by name instead, unless `preserve_order` is enabled. A host calls one reserved name on a visitor, `@describe` (see [The two sides](#the-two-sides)), and `call` rejects any other.

## The limits

All but the last one are fixed at build time, and are the same for every program that uses the crate. `limits()` returns the first four:

| Limit | Value |
| --- | --- |
| Names one core can expose at the same time | 32 |
| Connections at the same time, hosted and entered combined | 64 |
| The largest frame a core sends | 65,510 bytes |
| Unacknowledged calls and replies, per connection | 65,535 bytes |
| Replies that a visit keeps until there is space to send them | 256 |
| Frames that have arrived on a stream and wait for the loop | 256 |
| Lists and maps inside each other, in a payload or a result | 64 levels by default, 256 at most |

A value must fit in one frame: a result that does not fit is `failed`, and a call that does not fit cannot be made. One core uses about 4.3 MB of memory, nearly all of it the space its 64 connections reserve for unacknowledged calls and replies. A visitor not heard from for eight resend intervals, eight seconds by default, is quiet, and gives up its slot to a new visitor when no slot is free.

A visit accepts every call from its host, so its replies accumulate while the host acknowledges nothing. When a visit would have to keep a 257th reply, it ends with `gone` on both sides, and the message states the reason.

Lists and maps can be nested 64 levels deep in a payload and in a result. To set another limit, create the portal with `max_depth`:

```rust,no_run
use portals::{Portal, StreamEther};

let portal = Portal::new(StreamEther::stdio()).max_depth(128);
```

It accepts 1 to `MAX_DEPTH`, which is 256, and panics for any other number. It also panics if the portal exposes a name or has an open visit. The maximum is 256 because `serde_json` calls itself for each level when it parses, copies, compares or drops a value, and in a build without optimisation, each level uses up to about 3 KB of the 2 MB of stack that a thread has by default.

Each side applies its own limit, so for deeper values, set a higher one on both sides. For a value that is nested deeper than the limit of your portal:

- If you send it, `call` returns `failed` and sends nothing. If it is the result of your action, the caller gets `failed`.
- If it arrives, your action does not run and the reply is `failed`, or, for a result, `call` returns `failed`. The connection stays open. With the `Json` packager, the same applies to a number that is too large for a 64-bit float, such as `1e999`.

The functions and the packagers do not use the limit of a portal:

- `unpack(bytes)` returns `None` for a value that is nested deeper than 64 levels. `unpack_within(bytes, levels)` accepts another limit, from 1 to `MAX_DEPTH`, and returns `None` for any other number. `pack` has no limit.
- The packagers `Json` and `Cbor`, and the functions `pack_frame` and `unpack_frame`, convert frames with payloads that are nested up to `MAX_DEPTH` levels deep. `pack` of both packagers returns `None` for a frame with a deeper payload.
- With `Json`, a frame that arrives is dropped if its text is nested deeper than 1,024 levels. With a custom packager, it is dropped if the frame that `unpack` returns is nested deeper than 320 levels.

## Using the core directly

`Core` is the portals core on its own, for when your code carries the frames itself; a portal is built on one. It does no input or output and has no thread of its own.

- `arrive(link, who, frame, only_responds)` passes it a frame that arrived whole, and returns the resulting events. `who` is the sender's identity, or 0 if your medium identifies nobody, and must be the same for every frame of one sender. `only_responds` is true if you can send on that link only in the response to a frame that arrives, as a server over HTTP, and false for any other link.
- `flush()` builds a frame for each connection that has something to send, and `sent()` returns every frame built, each with its link. Your code writes them to their links.
- `tick()` is its only clock. Call it about once a second, and always with a period well above the round-trip time of your medium: entries that the other side has not acknowledged are resent at the next flush, and a visitor not heard from for eight ticks is quiet.
- `resend(link)` resends, at the next flush, what is not acknowledged on a link. Call it when frames on that link may have been lost, so that they are resent before the next `tick()`.
- `link_ended(link, why)` ends every connection on a link that has ended, with `gone` and `why`.
- Every method takes the core as `&mut`, so it has one caller at a time, from any thread, and no callback from the core calls into it again: an action is handled by a closure that does not receive the core.

This program exposes `greeter` like the `expose` example, with the core on its own and frames on its standard input and output:

```rust,no_run
use std::io;

use portals::{Allow, Core, Exposed, pack, read_frame, write_frame};
use serde_json::json;

fn main() -> io::Result<()> {
    let mut core = Core::new().expect("out of memory: could not allocate the portals core");
    let greeter = Exposed {
        description: Some("says hello"),
        actions: &["hello"],
        allow: Allow::Everyone,
        ..Exposed::default()
    };
    core.expose("greeter", greeter, |_call| Ok(pack(&json!("hello"))));
    let (mut input, mut output) = (io::stdin().lock(), io::stdout().lock());
    while let Some(frame) = read_frame(&mut input)? {
        core.arrive(1, 0, &frame, false);
        core.flush();
        for (_, frame) in core.sent() {
            write_frame(&mut output, &frame)?;
        }
    }
    Ok(())
}
```

| Method | Description |
| --- | --- |
| `Core::new()` | Creates a core with nothing exposed and nothing entered, or returns `None` if there is not enough memory for one |
| `expose(name, exposed, act)` | Exposes actions under a name: `act` handles each call to one of them, and returns the packed value or an `Error` |
| `unexpose(name)` | Removes the name: its visitors receive the ended frame |
| `open(name, link)` | Enters a name that another program exposes, and returns the connection. This side provides no actions: it replies to `@describe` from the host with `{ "description": "", "actions": {} }`, and to any other call from the host with `unknown` |
| `open_with(name, link, act)` | Enters, and provides actions: `act` handles each call from the host into the visit, including `@describe` |
| `call(connection, action, payload)` | Calls an action with a packed payload, and returns the call's index |
| `close(connection)` | Ends a connection from this side |
| `arrive(link, who, frame, only_responds)` | Handles a frame that arrived |
| `link_ended(link, why)` | Handles a link that has ended |
| `flush()`, `sent()`, `tick()`, `resend(link)` | As described above |

The events that `arrive` and `link_ended` return:

| Event | Description |
| --- | --- |
| `Event::Open` | A visitor entered a name this side exposes, or the host of a name this side entered accepted it |
| `Event::Close` | A connection has ended, with the error it ended with, or this side's attempt to enter was rejected |
| `Event::Reply` | A call made by this side has ended: the index that `call` returned, and the packed value or the error. A reply that refers to no pending call is ignored |

`who` in `Event::Open` and `Event::Close` is the identity of the other side, as reported by the ether: the visitor's, or, for a visit of this side, its host's. It is 0 if the ether identifies nobody, and in the `Event::Close` of a visit that ended before its host replied to `@enter`.

This side gets no event for an end that it caused itself with `close` or `unexpose`. Payloads and results are passed packed: `pack` turns a `serde_json::Value` into its CBOR bytes, and `unpack` reads them back, or returns `None` for bytes that are not exactly one complete value. A core does not read them, so it has no limit for how deep lists and maps are nested: `unpack` and `unpack_within` apply one (see [The limits](#the-limits)). A visitor accepts a call from the host as soon as it arrives, even while its own calls are waiting to be acknowledged, and then its reply may not fit in the queue: the core keeps the reply, and sends it as soon as the host's acknowledgements have freed enough space in the queue. [The limits](#the-limits) state how many replies it keeps.

With `open_with`, `act` receives the host's identity as the `who` of each call. It receives `@describe` like any other call into the visit, and must reply with the description of what this side provides, in the form that [The two sides](#the-two-sides) shows. The core replies to every other name that starts with `@` itself. This visit provides `toggle`:

```rust
use portals::{Code, Core, pack};
use serde_json::json;

let mut core = Core::new().expect("out of memory: could not allocate the portals core");
core.open_with("hub", 1, |call| match call.action {
    "@describe" => Ok(pack(&json!({ "description": "a desk lamp", "actions": { "toggle": {} } }))),
    "toggle" => Ok(Vec::new()),
    _ => Err(Code::Unknown.into()),
});
```

## A space

A space is the standard type for something exposed under a name: it holds properties by name, which are read with `get`, written with `set`, called with `call`, and described by `schema`. Its reply to `@describe` contains `"type": "space"` and lists no actions. A path is a list of names from the space downwards, and `[]` is the space itself.

| Action | Payload | Returns |
| --- | --- | --- |
| `schema` | nothing | The space's structure, as one node |
| `get` | a path | The value at that path |
| `set` | `[path, value]` | Nothing |
| `call` | `[path]` or `[path, payload]` | The function's result, or nothing |

The schema is one node, for the space itself. A node has:

| Key | Description |
| --- | --- |
| `key` | Its name among its siblings, in every node of a `children` list |
| `type` | `number`, `string`, `boolean`, `function`, or `object` for a node that has its own properties |
| `meta` | Additional information: a `description`, a `unit`, `writable` set to `true` if `set` accepts a value there, and for a function its `input` and `output`, each a node. Omitted if there is none |
| `children` | For `object`: its properties as a list, in order, each a node |

A thermostat with a temperature to read and a target to set has this schema:

```json
{ "type": "object", "children": [
  { "key": "celsius", "type": "number", "meta": { "description": "the temperature now", "unit": "°C" } },
  { "key": "target", "type": "number", "meta": { "unit": "°C", "writable": true } }
] }
```

The library has no helper for a space, and does not check one: `.kind("space")` only sets the type. To expose a space, use `.kind("space")` with the four actions and no others, and implement each one in its action. `@describe` lists no actions for a name that has a type, so no visitor would learn of an action other than the four. To use a space, call its four actions, such as `call(thermostat, "get", Some(json!(["target"])))`.

## Limitations

- No deferred replies: an action replies to each call before the loop continues.
- No support for a medium shared with other ends, such as a bus: each link carries frames for this end only.
- No built-in ethers for Bluetooth or HTTP.
- No async support: one thread runs a portal.
- No helper for spaces.
- No Windows support.

## Building and testing

In a clone with its submodule checked out, and with the paradigm's repository and the test vectors of the encryption beside it:

```sh
git clone https://github.com/ceil-portals/portals-paradigm ../portals-paradigm
git clone https://github.com/ceil-portals/e2ee-vectors ../e2ee-vectors
cargo build
cargo test
```

`cargo test` builds every crate and the examples, runs the tests, which start the examples as separate processes, and compiles the Rust code in this README. The packagers are tested against the paradigm's test cases, which the tests read from `../portals-paradigm`, or from the folder set in the environment variable `PARADIGM`. The tests of `portals-e2ee` read their test cases from `../e2ee-vectors`, or from the folder set in the environment variable `E2EE_VECTORS`.

`portals/tests/fuzz.rs` passes mutated copies of these test cases, and sequences of valid and mutated frames, to the code that reads what arrives. Each input is generated from its number alone, so every run is the same, and a test that fails prints the number of its input. By default, each test runs 5,000 to 20,000 inputs, and the environment variable `PORTALS_FUZZ_INPUTS` sets another number:

```sh
PORTALS_FUZZ_INPUTS=400000 cargo test --release -p portals --test fuzz
```

## Platforms

macOS and Linux. The core gets its random bits from the operating system, through `getentropy`.

## The frames

The portals core in C, compiled into the crate, complies with CEIL Portals, version 1. It reads and writes frames as CBOR, and the packager of a portal packs them into the form that its link carries, as CBOR or as JSON text: the other end of the link must pack them the same way.

### Frames of another version

Both sides of a connection must use version 1 of the frames. Of a frame of another version, the core reads only the two ids, the sender's and the receiver's:

- If it knows a connection between them, that connection ends with `failed`, and the other side receives the ended frame. This does not apply to a frame from another sender, which is dropped (see [Access control](#access-control)).
- If it knows no such connection, and the frame is addressed to a name that you expose, the core responds with the ended frame and `failed`. No connection opens, and the closure of `Allow::If` is not called.
- In any other case, the core drops the frame.

So a visitor that uses another version is rejected with `failed`, and `open` returns `failed` if the host uses another version.

## Licence

MIT, see [LICENSE](LICENSE). Every source file states this in its first two lines.

The licence does not grant the right to use the name CEIL Portals, a trademark of ceil.dev. [The paradigm's `TRADEMARK.md`](https://github.com/ceil-portals/portals-paradigm/blob/main/TRADEMARK.md) explains when a program may state that it complies with CEIL Portals.
