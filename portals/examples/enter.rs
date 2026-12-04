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
