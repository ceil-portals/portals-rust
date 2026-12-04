// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! **The portals core in C, built into the crate, and the plain functions
//! over it.**
//!
//! The build compiles the core from `portals-c/core/src`, a git submodule in
//! this crate's folder, with the limits it fixes: 32 names, 64 connections,
//! and frames and queues of 65,535 bytes. A program that uses the crate
//! cannot change them.
//! `src/shim.c` makes one core on the heap with its table of members, and
//! plain functions over it, and says what each does. This crate declares them
//! for Rust and nothing more: the crate `portals` is them made safe.
//!
//! One caller at a time: nothing here may be called from two threads at once,
//! and nothing the core calls back may call into it again.

use std::ffi::{c_char, c_void};

/// A core, which only C looks inside.
#[repr(C)]
pub struct Core {
    _inside: [u8; 0],
}

/// The limits the core was built with: the names it exposes at once, its
/// connections at once, the largest frame it sends, and the bytes of a
/// connection's entries not confirmed yet.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub names: u32,
    pub connections: u32,
    pub frame: u32,
    pub queue: u32,
}

/// How a frame leaves: `(context, link, frame, length)`.
pub type Sends = unsafe extern "C" fn(*mut c_void, u32, *const u8, usize);
/// Who may call: `(context, name, name_length, who, action, action_length)`.
pub type Allows =
    unsafe extern "C" fn(*mut c_void, *const u8, usize, u32, *const u8, usize) -> bool;
/// What answers an action: `(context, name, name_length, action,
/// action_length, who, connection, payload, payload_length, room, capacity,
/// length)`, answering the code.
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
/// What happened: `(context, type, connection, index, name, name_length, who,
/// action, action_length, code, body, body_length)`.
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

// The functions of `src/shim.c`, which says what each does.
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
    );
    pub fn portals_sys_link_ended(core: *mut Core, link: u32, why: *const c_char);
    pub fn portals_sys_flush(core: *mut Core);
    pub fn portals_sys_tick(core: *mut Core);
    pub fn portals_sys_enter(core: *mut Core, name: *const c_char, link: u32) -> u32;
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
    pub fn portals_sys_leave(core: *mut Core, connection: u32);
}
