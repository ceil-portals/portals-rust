// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! Compiles the portals core in C, which the crate holds as a git submodule,
//! and the crate's shim over it, with the limits the crate fixes.

/// The core's own files: the repository `portals-c`, a git submodule in this
/// crate's folder.
const CORE: &str = "portals-c/core/src";

/// The core's limits, the same for every program that uses the crate. A frame
/// goes behind a length in two bytes, which carries 65,535 at most, and the
/// core wants its queue below 65,536.
const LIMITS: [(&str, &str); 4] = [
    ("PORTAL_MAX_EXPOSED", "32"),
    ("PORTAL_MAX_CONNECTIONS", "64"),
    ("PORTAL_FRAME_SIZE", "65535"),
    ("PORTAL_QUEUE_SIZE", "65535"),
];

fn main() {
    // A clone that was made without its submodules has an empty folder here.
    assert!(
        std::path::Path::new(CORE).join("portals.h").exists(),
        "the portals core in C is not in portals-sys/{CORE}: it is a git submodule, so run `git submodule update --init` in the repository"
    );
    let mut c = cc::Build::new();
    c.include(CORE).std("c99");
    for (limit, value) in LIMITS {
        c.define(limit, value);
    }
    // The shim first: it calls the core, and a linker reads the libraries in
    // this order. A warning is an error in the shim, and stays a warning in
    // the core's files.
    c.clone()
        .file("src/shim.c")
        .warnings_into_errors(true)
        .compile("portals_shim");
    c.file(format!("{CORE}/portals.c"))
        .file(format!("{CORE}/cbor.c"))
        .compile("portals");
    for file in ["portals.c", "cbor.c", "portals.h"] {
        println!("cargo::rerun-if-changed={CORE}/{file}");
    }
    println!("cargo::rerun-if-changed=src/shim.c");
    println!("cargo::rerun-if-changed=build.rs");
}
