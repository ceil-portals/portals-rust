// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! Reads the shared test cases: from the folder set in the environment
//! variable `E2EE_VECTORS`, or else from `e2ee-vectors` beside this repository.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// Returns the content of a file of test cases.
pub fn read(name: &str) -> Value {
    let folder = std::env::var_os("E2EE_VECTORS").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../e2ee-vectors"),
        PathBuf::from,
    );
    let file = folder.join(name);
    let text = fs::read_to_string(&file).unwrap_or_else(|error| {
        let at = file.display();
        panic!("{at}: {error}: the tests read the folder of the test cases from the environment variable E2EE_VECTORS")
    });
    serde_json::from_str(&text).unwrap()
}

/// Returns the test cases of a list, which must not be empty.
pub fn list(cases: &Value) -> &[Value] {
    let list = cases.as_array().expect("the test cases should be a list");
    assert!(!list.is_empty(), "there should be test cases in the list");
    list
}

/// Returns the bytes that a string of hex digits represents.
pub fn unhex(digits: &Value) -> Vec<u8> {
    let digits = digits.as_str().unwrap();
    (0..digits.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&digits[at..at + 2], 16).unwrap())
        .collect()
}

/// Returns the 32 bytes of a key.
pub fn key(digits: &Value) -> [u8; 32] {
    unhex(digits).try_into().unwrap()
}
