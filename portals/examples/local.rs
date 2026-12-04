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
