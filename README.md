# Portals in Rust

Portals lets one program call the actions of another by name, over a pipe, a socket, a serial line or a radio. A program exposes actions under a name, another enters that name and calls them, and each call ends with a value or an error. This is portals in Rust: the portals core in C, built into the crate and made safe, and the ethers that carry its frames. The core complies with CEIL Portals, version 1.

## Taking it

| Folder | What it is |
| --- | --- |
| [`portals`](portals) | The library: the portal, the ethers, the core made safe, values and errors |
| [`portals-sys`](portals-sys) | Builds the portals core in C into the crate, and declares the plain functions over it for Rust. `portals` stands on it; a program needs nothing of it |

A program takes it from crates.io:

```toml
[dependencies]
portals = "0.1"
serde_json = "1"
```

or by git:

```toml
[dependencies]
portals = { git = "https://github.com/ceil-portals/portals-rust" }
serde_json = "1"
```

or by path, from a clone of this repository:

```sh
git clone --recurse-submodules https://github.com/ceil-portals/portals-rust
```

```toml
[dependencies]
portals = { path = "../portals-rust/portals" }
serde_json = "1"
```

A value is a `serde_json::Value`, so a program takes `serde_json` too. The build compiles the portals core in C, which this repository holds as a git submodule in `portals-sys/portals-c`. From crates.io, the core's files come inside the crate `portals-sys`. For a dependency by git, cargo fetches the submodule by itself. A clone needs `--recurse-submodules`, or `git submodule update --init` afterwards. It needs Rust 1.95 or later, and a C compiler beside cargo. It needs no async runtime: one thread of the program's own turns a portal.

## The smallest programs

`portals/examples/expose.rs` exposes the action `hello` under the name `greeter`, lets everyone in, and speaks on its standard input and output:

```rust,no_run
// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! Exposes the action `hello` under the name `greeter`, and lets everyone in.
//! It speaks the frames on its standard input and output, and ends when its
//! input ends.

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

`portals/examples/enter.rs` starts the program named on its command line, enters `greeter` in it, calls `hello`, and prints what that call comes to:

```rust,no_run
// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! Starts the program named on its command line, enters `greeter` in it,
//! calls `hello`, prints what that call comes to, and leaves. What fails is
//! printed on its standard error.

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
    let greeter = portal.enter("greeter")?;
    let greeting = portal.call(greeter, "hello", None)?;
    println!("{}", greeting.unwrap_or_default());
    portal.leave(greeter);
    Ok(())
}
```

The second enters the first, or the `greeter` of [the C library's README](https://github.com/ceil-portals/portals-c#readme), built, and prints `"hello"`, the answer as JSON:

```sh
cargo build -p portals --examples
target/debug/examples/enter target/debug/examples/expose
target/debug/examples/enter ./greeter
```

`portals/examples/local.rs` holds both sides in one program, over a medium in memory, with the host on a thread of its own:

```rust
// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! Both sides in one program, over a medium in memory: a host on a thread of
//! its own exposes `greeter`, and this side enters it as 501, calls `hello`,
//! prints what that call comes to, and leaves.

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
    // The host turns until its medium is over: once its one peer is gone.
    let host = thread::spawn(move || home.run());

    let greeter = away.enter("greeter")?;
    let greeting = away.call(greeter, "hello", None)?;
    println!("{}", greeting.unwrap_or_default());
    away.leave(greeter);
    drop(away);
    host.join().expect("the host ended");
    Ok(())
}
```

`cargo run -p portals --example local` prints `"hello, 501"`.

## Who gets in

Nobody, unless the program says so. `allow` of `Exposing` says who may call the actions of a name:

- `Allow::Nobody`, unless `allow` says otherwise: a visitor that enters is turned away with `denied`.
- `Allow::Everyone`: everyone, named on purpose, as the programs above do.
- `Allow::If(closure)`: the closure is asked with who the medium vouches for and the action, each time a call into the name arrives, `@enter` first, and a call it refuses is answered `denied`. The other side says a call again until this side has taken it, so the closure may be asked more than once for a call that runs once: it decides, and does nothing else. One that panics lets nobody in. Here everyone gets in and calls every action but `reset`, which only 501 may call:

```rust
use portals::{Allow, Exposing};

let sensor = Exposing::new("sensor")
    .allow(Allow::If(Box::new(|who, action| action != "reset" || who == 501)));
```

`who` is who the medium vouches for, as a number, or 0 where it vouches for nobody, as a pipe does. A host drops every frame of a connection that comes from anybody but the one who began it.

## Calls, values and errors

A payload, and what a call comes to, is one value, a `serde_json::Value`: null, true, false, a number, text, a list, or a map with text keys. `None` is no payload, or no value, and null is a value of its own: an action handed `None` was called with nothing, and one that gives `Ok(None)` answers with nothing. A value travels as CBOR. A number with no fraction goes as an integer, and any other as a 64-bit float, and the members of a map go in the map's own order.

`serde_json` keeps the members of a map by their keys, whatever order they were written or arrived in. A program that needs that order turns on its feature `preserve_order`:

```toml
serde_json = { version = "1", features = ["preserve_order"] }
```

`call(connection, action, payload)` waits for what the call comes to for as long as the connection lives: the core says the call again until the other side confirms it, and the other side runs it once. `call_within(connection, action, payload, timeout)` waits that long at most: then the error is `timeout`, and the call is not taken back: it may still arrive and run, and its answer is dropped. A call that waits when its connection ends is `gone`, with why, and a call on a connection that is over is `gone` at once.

A call that does not come to a value ends with an `Error`: one of the codes, and a message for people, empty where there is none. It prints as `gone: left`, or as the code's word alone.

| Code | In the frames | What it means |
| --- | --- | --- |
| `Ok` | 0 | A value: the call did not fail |
| `Denied` | 1 | The host does not allow this caller this call, or does not let the visitor in |
| `Unknown` | 2 | The side called has no such action |
| `Failed` | 3 | The action failed or panicked, something could not be read, an answer did not fit a frame, or there was no place for one more visitor |
| `Gone` | 4 | The connection is over: a side left, the name was taken back, the medium ended, or the other side does not know the connection |
| `Timeout` | 5 | The caller stopped waiting |

An action refuses a call with an `Error` of its own, whose message reaches the caller; one whose code is `Ok` reaches it as `failed`. An action that panics answers `failed: the action panicked`, and the portal goes on. When `expose`, `enter` or `call` cannot do what was asked, the error is `failed`, and its message names the one cause, such as `failed: "greeter" is exposed already`. Bytes that are not one whole value, as a payload or as an answer, are `failed` too. Here a call of `heat` with 35 comes to `failed: the target is a number of degrees, 30 at most`:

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

The host exposes actions under a name with `expose(Exposing)`. An action is handed the payload and the `Visitor` who called: `name`, the name it entered; `who`, who the medium vouches for; and `connection`, its connection. `on_open` is told when a visitor has come in, and `on_close` when one is gone, and why, by anything but this side's own `leave` or `unexpose`. `call(visitor.connection, ...)` calls an action the visitor brought, `leave(visitor.connection)` ends its visit, and `unexpose(name)` takes the name back: its visitors get the ended frame.

The visitor enters with `enter(Entering)`, or with a plain name. `enter` waits until the host lets the visitor in, and answers the connection. A visitor that is turned away gets the error of the answer: `denied` when it is not let in, and `gone` when nobody exposes the name there. `Entering::new(name)` takes, besides:

| Option | What it is |
| --- | --- |
| `.action(name, closure)` | An action this side brings for the host to call back. It is handed the payload, and what it gives is what the host's call comes to. A call to an action it did not bring is `unknown` |
| `.timeout(duration)` | How long to wait to be let in: 10 seconds unless said. When it runs out, the visitor leaves, so that nothing of it stays on the other side, and the error is `timeout` |
| `.link(n)` | The link of the ether to enter over: 1 unless said |
| `.on_close(closure)` | Told when the visit is over, and why, by anything but this side's own `leave` |

One thread turns a portal's loop. `run()` turns it until the ether is over, and `step(wait)` turns it once: it looks at the ether for at most `wait`, takes what arrived, sends what waits, and answers false once the ether is over. While `enter` and `call` wait, they turn the loop too, so what this side exposes keeps answering. The clock is the portal's own: once a second, whatever `wait` is, it ticks the core, so what the other side has not confirmed is said again and a quiet visitor is counted in seconds. A portal goes to another thread when its ether can, as all three ready ones can.

The actions and the `on_` closures run inside the loop and are handed plain data: nothing they are given reaches the portal. A program calls into the portal between two turns. This host hands each visitor that comes in to its loop, which tells it where its order stands, with an action the visitor brought:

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

and this visitor, which starts that host as `./shop`, brings that action:

```rust,no_run
use std::process::Command;
use std::time::Duration;

use portals::{Entering, Portal, ProgramEther};
use serde_json::json;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut portal = Portal::new(ProgramEther::start(Command::new("./shop"))?);
    let shop = portal.enter(
        Entering::new("shop")
            .action("progress", |step| {
                println!("the order is {}", step.unwrap_or_default());
                Ok(None)
            })
            .on_close(|error| eprintln!("the shop is gone: {error}"))
            .timeout(Duration::from_secs(5)),
    )?;
    let ordered = portal.call(shop, "checkout", Some(json!({ "card": "tok_81" })))?;
    println!("{}", ordered.unwrap_or_default());
    portal.leave(shop);
    Ok(())
}
```

## The ethers

An ether carries the frames of a portal over a medium. Three are ready:

| Ether | What it reaches |
| --- | --- |
| `StreamEther::new(read, write)` | The other end of a stream of bytes that carries frames for this end alone: a pipe or a serial port |
| `StreamEther::try_from(socket)` | The other end of a socket that carries frames for this end alone: a `TcpStream` or a `UnixStream` |
| `StreamEther::stdio()` | Whoever started this program, over its standard input and output |
| `ProgramEther::start(command)` | A program this side starts, over its standard input and output |
| `LocalEther::new()` and `peer(who)` | Portals in one program, over a medium in memory |

### A stream

A frame goes behind its length in two bytes, high byte first, as `write_frame` writes it and `read_frame` reads it, so a frame is 65,535 bytes at most. The stream is one link, `StreamEther::LINK`, which is 1. `who` is 0 unless the program says otherwise with `.who(n)`. A frame of no bytes is passed over. When the stream closes, what was half read is dropped, the link ends with `the stream closed`, and then the ether is over. A thread of the ether's own reads the frames, and ends when the stream does.

`send` writes on the thread that turns the loop. A far side that stops reading while its pipe is full holds `send` up there, and `call_within` cannot time out meanwhile.

A socket is taken whole, with `StreamEther::try_from(socket)`, and the error is the socket's own. The ether shuts the socket down when it is dropped, with its portal, so the other side sees the stream close. An ether made with `new` from two handles of one socket does not: its reading thread holds a handle, and the socket stays open.

```rust,no_run
use std::net::TcpStream;

use portals::{Portal, StreamEther};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let socket = TcpStream::connect("192.168.1.20:7000")?;
    let mut portal = Portal::new(StreamEther::try_from(socket)?);
    let greeter = portal.enter("greeter")?;
    let greeting = portal.call(greeter, "hello", None)?;
    println!("{}", greeting.unwrap_or_default());
    portal.leave(greeter);
    Ok(())
}
```

### A program this side starts

`ProgramEther::start(command)` starts the program of a `std::process::Command` and speaks to it over its standard input and output, with the frames of the stream. The program writes nothing else on its standard output. What it writes on its standard error is passed on to this program's standard error, line by line as it comes. A program that cannot be started is the `io::Error` that `start` answers. When the program ends by itself, the link ends with the last line it wrote to its standard error, or with `the program went away` when it wrote none, and then the ether is over. When the ether is dropped, with its portal, the program's input ends, and a program that has not ended half a second later is ended; either way it is reaped before the drop returns.

### A medium in memory

`LocalEther::new()` is the first end of a new medium, and `peer(who)` gives another end, joined to the end it is asked of by a link of its own. An end numbers its links 1, 2, 3 and so on, in the order they were made, so a peer's link to the end that made it is 1. A frame from a peer arrives on its link from the `who` it was made with, and a frame to a peer arrives from 0. It loses nothing. An end that is dropped ends its link at the other end with `the other end went away`. An end is over once it has had links and every one of them is gone: a peer once the end that made it is gone, and the first end once it has had peers and every one of them is gone. So a host on the first end turns until the last of its visitors' ends is dropped, as in `local.rs`.

## An ether of your own

An ether is a type that implements `Ether`, which is two functions:

| Function | What it does |
| --- | --- |
| `send(link, frame)` | Carries one frame out on a link. A frame it cannot send is lost |
| `poll(wait)` | Looks at the medium, waiting at most `wait`, and answers what arrived |

What `poll` answers, an `Arrived`:

| `Arrived` | What it means |
| --- | --- |
| `Nothing` | Nothing arrived in that time |
| `Frame { link, who, frame }` | A whole frame arrived on a link, from who the medium vouches for, or 0 |
| `Ended { link, why }` | A link is over, and why, in plain words: every connection on it is gone, with that reason |
| `Over` | The medium is over: nothing arrives any more, and every connection is gone |

What an ether promises:

- A frame arrives whole, or not at all.
- `send` has sent the frame, or copied it, before it returns.
- `poll` answers within about `wait`.
- A link that ended is said once. After `Over`, every `poll` answers `Over`.

A link carries the frames of this end alone: the core answers a frame of a connection it does not know with the ended frame. An ether whose medium can lose a frame needs nothing more for it: once a second the portal's clock says again what the other side has not confirmed. This one carries each frame as one datagram of a UDP socket joined to one other, so a frame larger than a datagram holds, a little under 64 KB, does not go:

```rust,no_run
use std::net::UdpSocket;
use std::time::Duration;

use portals::{Allow, Arrived, Ether, Exposing, Portal};
use serde_json::json;

/// An ether over a UDP socket joined to one other: each frame is one
/// datagram, on link 1.
struct UdpEther(UdpSocket);

impl Ether for UdpEther {
    fn send(&mut self, _link: u32, frame: &[u8]) {
        let _ = self.0.send(frame);
    }

    fn poll(&mut self, wait: Duration) -> Arrived {
        // A socket cannot be asked to wait no time at all.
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

## Names and ids

A name something is exposed under, or entered, is an id: 1 to 36 visible ASCII characters, each from `!` to `~`, so letters, digits and punctuation, with no space. `expose` and `enter` refuse any other name with `failed`, and the message says why. A name for people belongs in the description.

The actions given to `Exposing` are the ones the core knows: a call to any other name is answered `unknown` by the core and never reaches an action. Names that start with `@` are reserved: the core answers `@describe` itself, with the name, its description and its actions in the order they were given, as `greeter` answers it:

```json
{ "id": "greeter", "description": "says hello", "actions": { "hello": {} } }
```

A program that reads this answer as a `serde_json::Value` finds the actions by their names instead, unless `preserve_order` is on. A host does not call a reserved name on a visitor: `call` refuses it.

## The limits

They are fixed in the build, the same for every program that takes the crate, and `limits()` answers them:

| Limit | Value |
| --- | --- |
| Names one core exposes at once | 32 |
| Connections at once, hosted and entered together | 64 |
| The largest frame a core sends | 65,535 bytes |
| A connection's calls and replies not confirmed yet | 65,535 bytes |

A value has to fit one frame: an answer that does not is `failed`, and a call that does not cannot be made. One core takes about 4.3 MB of memory, nearly all of it the room its 64 connections keep for calls and replies not confirmed yet. A visitor not heard for eight seconds is quiet, and gives its place to a new visitor when every place is taken.

## The core alone

`Core` is the portals core alone, for a program that carries its frames itself: a portal stands on one. It does no input or output and has no thread of its own.

- `arrive(link, who, frame)` hands it a frame that arrived whole, and answers what the frame came to, as events.
- `flush()` makes a frame for each connection that has something to say, and `sent()` hands out every frame made, each with its link. The program writes them to their links.
- `tick()` is its only clock. A program calls it about once a second: what the other side has not confirmed is said again at the next flush, and a visitor not heard for eight ticks is quiet.
- `link_ended(link, why)` ends every connection on a link that is over, with `gone` and `why`.
- Every call takes the core `&mut`, so it has one caller at a time, from any thread, and nothing the core calls back calls into it again: an action is answered by a closure that is handed no core.

This program exposes `greeter` as the example `expose` does, with a core alone and frames on its standard input and output:

```rust,no_run
use std::io;

use portals::{Allow, Core, Exposed, pack, read_frame, write_frame};
use serde_json::json;

fn main() -> io::Result<()> {
    let mut core = Core::new().expect("no memory for a core");
    let greeter = Exposed {
        description: Some("says hello"),
        actions: &["hello"],
        allow: Allow::Everyone,
        ..Exposed::default()
    };
    core.expose("greeter", greeter, |_call| Ok(pack(&json!("hello"))));
    let (mut input, mut output) = (io::stdin().lock(), io::stdout().lock());
    while let Some(frame) = read_frame(&mut input)? {
        core.arrive(1, 0, &frame);
        core.flush();
        for (_, frame) in core.sent() {
            write_frame(&mut output, &frame)?;
        }
    }
    Ok(())
}
```

| Call | What it does |
| --- | --- |
| `Core::new()` | A core with nothing exposed and nothing entered, or `None` where there is no memory for one |
| `expose(name, exposed, act)` | Exposes actions under a name: `act` answers each call to one of them, with the packed value or an `Error` |
| `unexpose(name)` | Takes the name back: its visitors get the ended frame |
| `enter(name, link)` | Enters a name another program exposes, and answers the connection. A call of the host into this visit is answered `unknown` |
| `enter_with(name, link, act)` | Enters, and brings actions: `act` answers each call of the host into the visit |
| `call(connection, action, payload)` | Calls an action with a packed payload, and answers the call's index |
| `leave(connection)` | Ends a connection from this side |
| `arrive(link, who, frame)` | A frame arrived |
| `link_ended(link, why)` | A link is over |
| `flush()`, `sent()`, `tick()` | As above |

What `arrive` and `link_ended` answer:

| Event | What it means |
| --- | --- |
| `Event::Open` | A visitor came into a name this side exposes, or a name this side entered let it in |
| `Event::Close` | A connection is over, with the error it ended with, or this side's entering was turned away |
| `Event::Reply` | A call of this side ended: the index `call` answered, and the packed value or the error |

This side is not told of an end it made itself, with `leave` or `unexpose`. A payload and an answer go packed: `pack` turns a `serde_json::Value` into its CBOR bytes, and `unpack` reads them back, or answers `None` for bytes that are not one whole value. A visitor takes a call of the host as it comes, also while calls of its own wait to be confirmed, and then its answer may find no room: the core keeps it, and says it after the host has confirmed, once.

## An env

An env is the standard type of what is exposed: it holds properties by name, read with `get`, written with `set`, called with `call`, and described by `schema`. It says `"type": "env"` in what it answers to `@describe`, and lists no actions there. A path is a list of names from the env down, and `[]` is the env itself.

| Action | It takes | It answers |
| --- | --- | --- |
| `schema` | nothing | What the env holds, as one node |
| `get` | a path | The value there |
| `set` | `[path, value]` | Nothing |
| `call` | `[path]` or `[path, payload]` | What the function gives, or nothing |

The schema is one node, for the env itself. A node has:

| Key | What it is |
| --- | --- |
| `key` | Its name among its siblings, in every node of a `children` list |
| `type` | `number`, `string`, `boolean`, `function`, or `object` for what has properties of its own |
| `meta` | What else is said of it: a `description`, a `unit`, `writable` as `true` when `set` takes a value there, and for a function its `input` and `output`, each a node. Left out when nothing is |
| `children` | With `object`: its properties as a list, in order, each a node |

A thermostat with a temperature to read and a target to set has this schema:

```json
{ "type": "object", "children": [
  { "key": "celsius", "type": "number", "meta": { "description": "the temperature now", "unit": "°C" } },
  { "key": "target", "type": "number", "meta": { "unit": "°C", "writable": true } }
] }
```

The library has no helper for an env yet, and checks nothing of one: `.kind("env")` only says the type. A program exposes an env with `.kind("env")` and the four actions and no other, and answers each in its action. `@describe` lists no actions of a type, so an action beside the four would be one that no visitor is told of. A program calls an env with the four actions, such as `call(thermostat, "get", Some(json!(["target"])))`.

## What it does not do yet

- Answering a call later: an action answers each call before the loop goes on.
- A medium shared with other ends, such as a bus: each link carries the frames of this end alone.
- Ready ethers for Bluetooth or HTTP.
- An async runtime: one thread turns a portal.
- A helper for the env.
- Windows.

## Building and testing

In a clone with its submodule:

```sh
cargo build
cargo test
```

`cargo test` builds both crates and the examples, runs the tests, which start the examples as programs, and compiles the Rust of this README.

## Platforms

macOS and Linux. The core takes its random bits from the system, with `getentropy`.

## The frames

The portals core in C, built into the crate, complies with CEIL Portals, version 1. Its packager writes frames as CBOR, so the other side of a connection packs them the same way.

## Licence

MIT, in [LICENSE](LICENSE). Every source file says so in its first two lines.

The licence does not give the name CEIL Portals, a trademark of ceil.dev. [The paradigm's `TRADEMARK.md`](https://github.com/ceil-portals/portals-paradigm/blob/main/TRADEMARK.md) says when a program may say it complies with CEIL Portals.
