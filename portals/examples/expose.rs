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
