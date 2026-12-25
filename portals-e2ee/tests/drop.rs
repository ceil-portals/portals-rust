// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! What remains in memory of the keys that the sessions no longer need. The
//! allocator of this test program reads each block that has the size of a key,
//! or of the two keys that an HKDF returns, at the moment it is freed. It does
//! not see a copy on the stack. The key objects of `ring` are larger blocks,
//! which are not read: `ring` does not overwrite them.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::slice;

use portals_e2ee::{Output, RemoteSide, Sessions};

thread_local! {
    /// While a test counts them: the freed blocks of 32 and of 64 bytes, and
    /// how many of them were not overwritten with zero bytes.
    static FREED: Cell<Option<(u32, u32)>> = const { Cell::new(None) };
}

struct Counting;

// SAFETY: the system's allocator handles every call.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: guaranteed by the caller.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        if let (32 | 64, Some((freed, readable))) = (layout.size(), FREED.get()) {
            // SAFETY: the block is not freed yet, and `alloc` wrote all its bytes.
            let bytes = unsafe { slice::from_raw_parts(block, layout.size()) };
            let is_readable = bytes.iter().any(|byte| *byte != 0);
            FREED.set(Some((freed + 1, readable + u32::from(is_readable))));
        }
        // SAFETY: guaranteed by the caller.
        unsafe { System.dealloc(block, layout) };
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Returns the result of `act`, and what [`FREED`] counted while it ran.
fn count<T>(act: impl FnOnce() -> T) -> (T, (u32, u32)) {
    FREED.set(Some((0, 0)));
    let result = act();
    (result, FREED.take().unwrap())
}

/// Returns bob as a remote side.
fn to_bob() -> RemoteSide {
    RemoteSide {
        address: "bob".into(),
        key: Sessions::new(&[2; 32]).key(),
    }
}

/// Returns the first output, which must be a payload.
fn payload(outputs: Vec<Output>) -> Vec<u8> {
    match outputs.into_iter().next() {
        Some(Output::Payload { payload, .. }) => payload,
        output => panic!("the first output should be a payload: {output:?}"),
    }
}

#[test]
fn dropping_the_sessions_overwrites_the_keys_that_wait_for_the_next_input() {
    let mut alice = Sessions::new(&[1; 32]);
    assert_eq!(alice.send(&to_bob(), b"hello").len(), 1);
    // They hold the private key, and the ephemeral private key and the chaining
    // key of a handshake that waits for its response.
    let ((), freed) = count(|| drop(alice));
    assert_eq!(freed, (3, 0));
}

#[test]
fn a_handshake_that_completes_overwrites_its_keys() {
    let mut alice = Sessions::new(&[1; 32]).clock(|| 0);
    let mut bob = Sessions::new(&[2; 32]).clock(|| 0);
    let initiation = payload(alice.send(&to_bob(), b"hello"));
    // The ephemeral private key and the chaining key of bob, and the outputs of
    // five HKDFs: one for each of the four DH results, and one for the session.
    let (response, freed) = count(|| bob.arrive("alice", &initiation));
    assert_eq!(freed, (7, 0));
    // The ephemeral private key and the chaining key of alice, a copy of the
    // chaining key that reads the response, and the outputs of three HKDFs.
    let response = payload(response);
    let (_, freed) = count(|| alice.arrive("bob", &response));
    assert_eq!(freed, (6, 0));
}

#[test]
fn an_empty_payload_overwrites_the_keys_of_a_handshake_that_is_past_its_time() {
    // 15 seconds pass before each input.
    let mut time = 0;
    let mut alice = Sessions::new(&[1; 32]).clock(move || {
        time += 15_000;
        time
    });
    assert_eq!(alice.send(&to_bob(), b"hello").len(), 1);
    assert_eq!(count(|| alice.arrive("", b"")), (vec![], (0, 0)));
    // The ephemeral private key and the chaining key.
    assert_eq!(count(|| alice.arrive("", b"")), (vec![], (2, 0)));
}
