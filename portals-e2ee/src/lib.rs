// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! End-to-end encryption for an ether whose frames pass through a relay.
//!
//! Two sides that use this crate encrypt every frame between themselves: the
//! relay cannot read a frame, change one, or forge one. [`Sessions`] holds the
//! sessions of one side. The ether passes it every frame that the core sends
//! and every payload that arrives, and carries out each [`Output`] that it
//! returns. A [`RemoteSide`] is identified by its public key, whose text a link
//! carries ([`write_key`], [`read_key`]).
//!
//! The crate does no input or output, stores no key, and does not depend on
//! the `portals` crate.

#![forbid(unsafe_code)]

mod key;
mod message;
mod sessions;

pub use key::{read_key, write_key};
pub use sessions::{Output, RemoteSide, Sessions};

/// The crate's README, whose Rust code the doctests compile and run.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
