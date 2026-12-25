// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! Compiles the portals core and the JSON packager in C, which the crate
//! includes as a git submodule, and the crate's shim over them, with the limits
//! the crate sets.

/// The core's source files: the `portals-c` repository, a git submodule in
/// this crate's folder.
const CORE: &str = "portals-c/core/src";

/// The JSON packager's source files, in the same repository.
const JSON: &str = "portals-c/packager-json/src";

/// The limits of the core and of the JSON packager, the same for every program
/// that uses the crate. A frame of 65,510 bytes is the largest that the
/// end-to-end encryption for a relay accepts, and on a stream it fits behind its
/// 2-byte length. The core requires its queue to be smaller than 65,536 bytes.
/// `PORTAL_JSON_DEPTH` must be equal to `MAX_DEPTH` in the `portals` crate.
const LIMITS: [(&str, &str); 5] = [
    ("PORTAL_MAX_EXPOSED", "32"),
    ("PORTAL_MAX_CONNECTIONS", "64"),
    ("PORTAL_FRAME_SIZE", "65510"),
    ("PORTAL_QUEUE_SIZE", "65535"),
    ("PORTAL_JSON_DEPTH", "256"),
];

fn main() {
    // A clone made without its submodules has an empty folder here.
    assert!(
        std::path::Path::new(CORE).join("portals.h").exists(),
        "the portals core in C is not in portals-sys/{CORE}: it is a git submodule, so run `git submodule update --init` in the repository"
    );
    let mut c = cc::Build::new();
    c.include(CORE).include(JSON).std("c99");
    for (limit, value) in LIMITS {
        c.define(limit, value);
    }
    // The shim comes first: it calls the core, and a linker reads the
    // libraries in this order. Warnings are errors in the shim, and stay
    // warnings in the core's files.
    c.clone()
        .file("src/shim.c")
        .warnings_into_errors(true)
        .compile("portals_shim");
    c.file(format!("{CORE}/portals.c"))
        .file(format!("{CORE}/cbor.c"))
        .file(format!("{JSON}/portals_json.c"))
        .compile("portals");
    for file in ["portals.c", "cbor.c", "portals.h"] {
        println!("cargo::rerun-if-changed={CORE}/{file}");
    }
    for file in ["portals_json.c", "portals_json.h"] {
        println!("cargo::rerun-if-changed={JSON}/{file}");
    }
    println!("cargo::rerun-if-changed=src/shim.c");
    println!("cargo::rerun-if-changed=build.rs");
}
