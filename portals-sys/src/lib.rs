// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! The portals core in C, compiled into the crate, and raw FFI bindings to it.
//!
//! The build compiles the core from `portals-c/core/src` and the JSON packager
//! from `portals-c/packager-json/src`, in a git submodule in this crate's
//! folder, with the limits that the crate sets: 32 names, 64 connections,
//! frames of 65,510 bytes, queues of 65,535 bytes, and 256 levels of lists and
//! maps in a value that the JSON packager converts. An application that uses
//! the crate cannot change them.
//! `src/shim.c` creates one core on the heap with its table of members,
//! defines C functions that wrap it, and documents each one. This crate only
//! declares them for Rust: the `portals` crate is the safe wrapper around
//! them.
//!
//! The core has one caller at a time: nothing here may be called from two
//! threads at the same time, and no callback from the core may call into it
//! again. The two functions that convert a frame between JSON text and the
//! bytes that the core reads use no core, and any thread may call them.

use std::ffi::{c_char, c_void};

/// A core, which is opaque: only C reads inside it.
#[repr(C)]
pub struct Core {
    _inside: [u8; 0],
}

/// The limits the core was built with: the number of names it can expose at
/// the same time, the number of connections at the same time, the largest
/// frame it sends, and the bytes that a connection's unacknowledged entries
/// may take.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub names: u32,
    pub connections: u32,
    pub frame: u32,
    pub queue: u32,
}

/// The callback that sends a frame: `(context, link, frame, length)`.
pub type Sends = unsafe extern "C" fn(*mut c_void, u32, *const u8, usize);
/// The callback that decides who may call: `(context, name, name_length,
/// who, action, action_length)`.
pub type Allows =
    unsafe extern "C" fn(*mut c_void, *const u8, usize, u32, *const u8, usize) -> bool;
/// The callback that handles an action: `(context, name, name_length, action,
/// action_length, who, connection, payload, payload_length, room, capacity,
/// length)`, which returns the code.
pub type Acts = unsafe extern "C" fn(
    *mut c_void,
    *const u8,
    usize,
    *const u8,
    usize,
    u32,
    u32,
    *const u8,
    usize,
    *mut u8,
    usize,
    *mut usize,
) -> u32;
/// The callback that reports an event: `(context, type, connection, index,
/// name, name_length, who, action, action_length, code, body, body_length)`.
pub type Tells = unsafe extern "C" fn(
    *mut c_void,
    u32,
    u32,
    u32,
    *const u8,
    usize,
    u32,
    *const u8,
    usize,
    u32,
    *const u8,
    usize,
);

// The functions of `src/shim.c`, where each one is documented.
unsafe extern "C" {
    pub fn portals_sys_new(
        context: *mut c_void,
        send: Sends,
        allow: Allows,
        act: Acts,
        told: Tells,
    ) -> *mut Core;
    pub fn portals_sys_free(core: *mut Core);
    pub safe fn portals_sys_limits() -> Limits;
    pub fn portals_sys_expose(
        core: *mut Core,
        name: *const c_char,
        description: *const c_char,
        kind: *const c_char,
        actions: *const *const c_char,
        count: usize,
    ) -> bool;
    pub fn portals_sys_unexpose(core: *mut Core, name: *const c_char);
    pub fn portals_sys_arrive(
        core: *mut Core,
        link: u32,
        who: u32,
        frame: *const u8,
        length: usize,
        only_responds: bool,
    );
    pub fn portals_sys_link_ended(core: *mut Core, link: u32, why: *const c_char);
    pub fn portals_sys_medium_closed(core: *mut Core, why: *const c_char);
    pub fn portals_sys_flush(core: *mut Core);
    pub fn portals_sys_tick(core: *mut Core);
    pub fn portals_sys_resend(core: *mut Core, link: u32);
    pub fn portals_sys_open(core: *mut Core, name: *const c_char, link: u32) -> u32;
    pub fn portals_sys_call(
        core: *mut Core,
        connection: u32,
        action: *const c_char,
        payload: *const u8,
        length: usize,
    ) -> u32;
    pub fn portals_sys_reply(
        core: *mut Core,
        connection: u32,
        index: u32,
        code: u32,
        answer: *const u8,
        length: usize,
    ) -> bool;
    pub fn portals_sys_close(core: *mut Core, connection: u32);
    pub fn portals_sys_json_to_frame(
        text: *const u8,
        text_length: usize,
        buffer: *mut u8,
        capacity: usize,
        length: *mut usize,
    ) -> bool;
    pub fn portals_sys_frame_to_json(
        frame: *const u8,
        frame_length: usize,
        buffer: *mut u8,
        capacity: usize,
        length: *mut usize,
    ) -> bool;
}
