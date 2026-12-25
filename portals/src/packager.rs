// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! Packagers: each one packs the frames of a link in one form, and unpacks
//! what arrives on it.
//!
//! The core reads and writes every frame as bytes, the form that [`Cbor`]
//! packs. The library converts between a link's form and the core's bytes
//! in one way that works for every packager: through the frame's JSON text,
//! which is the unpacked frame written as JSON. For the two built-in
//! packagers it takes a shorter path: [`Cbor`] passes bytes through
//! unchanged, and for [`Json`] the two conversion functions of the C library
//! convert each frame directly.

use std::any::Any;

use serde_json::{Deserializer, Value};

use crate::value::{MAX_DEPTH, nests_within};
use crate::{converted, sys};

/// The largest size of a conversion's result per byte of input, as bounded
/// by the C library: the text of a frame is at most 15 times as long as the
/// frame, and the bytes converted from text are at most 3 times as long as
/// the text. `portals-sys` fails to build if the C library's bounds differ.
const TEXT_SIZE: usize = 15;
const FRAME_SIZE: usize = 3;

/// How deep the JSON text of a frame can be nested for `serde_json` to parse or
/// write it.
///
/// A frame has 3 levels around a payload. The other levels are for a payload
/// that is nested deeper than [`MAX_DEPTH`]: its frame is still read, so only
/// its call fails. The limit is not higher because `serde_json` calls itself for
/// each level: in a build without optimisation, this many levels use up to
/// half of the 2 MB of stack that a thread has by default.
const TEXT_DEPTH: usize = MAX_DEPTH + 64;

/// Packs the frames of a link, and unpacks what arrives on it.
///
/// The unpacked frame is a [`Value`] in the shape that the paradigm defines:
/// `{ from, to, sync, queue }` or `{ from, to, error }`, with the entries
/// `{ index, call, payload }`, `{ index, reply, payload }` or
/// `{ index, reply, error: { code, message } }`. A packager applies no rule
/// of the paradigm and decides nothing about the frame: it only changes its
/// form. Both ends of a link must use the same packager.
///
/// A frame of another version is unpacked as `{ v, from, to }`, where `v` has
/// any value. The core reads only its two ids, as
/// [`Core::arrive`](crate::Core::arrive) describes.
///
/// [`Cbor`] and [`Json`] are built in. A portal's packager is set with
/// [`Portal::packager`](crate::Portal::packager), and an application that
/// uses [`Core`](crate::Core) applies one to each frame with [`unpack_frame`]
/// and [`pack_frame`]. The library recognises the built-in packagers by their
/// type, which is why a packager is [`Any`].
pub trait Packager: Any {
    /// Packs an unpacked frame into the form that the link carries.
    ///
    /// Returns `None` if it cannot be packed.
    fn pack(&self, frame: &Value) -> Option<Vec<u8>>;
    /// Unpacks data that arrived.
    ///
    /// Returns `None` if it is not a frame. The core can respond to a frame of
    /// another version only if this method unpacks it.
    fn unpack(&self, data: &[u8]) -> Option<Value>;
}

/// The paradigm's bytes form: each frame as CBOR, the form that the core
/// reads and writes.
///
/// It is the default packager of a portal. The library passes its frames
/// between a link and the core untouched, and the core drops bytes that are
/// not a frame. Like [`Json`], it does not pack a frame with a payload nested
/// deeper than [`MAX_DEPTH`] levels. [`unpack`](Packager::unpack) returns
/// `None` for a frame of another version, so a custom packager that calls it
/// drops such a frame.
#[derive(Clone, Copy, Debug, Default)]
pub struct Cbor;

impl Packager for Cbor {
    fn pack(&self, frame: &Value) -> Option<Vec<u8>> {
        unpack_frame(&Json, &Json.pack(frame)?)
    }

    fn unpack(&self, data: &[u8]) -> Option<Value> {
        Json.unpack(&pack_frame(&Json, data)?)
    }
}

/// The paradigm's text form: each frame as the UTF-8 bytes of its JSON.
///
/// The library converts frames between this text and the core's bytes with
/// the two conversion functions of the C library. JSON is read strictly, as
/// RFC 8259 defines it. [`pack`](Packager::pack) returns `None` for a frame
/// with a payload nested deeper than [`MAX_DEPTH`] levels, and
/// [`unpack`](Packager::unpack) for text nested deeper than 320 levels.
#[derive(Clone, Copy, Debug, Default)]
pub struct Json;

impl Packager for Json {
    fn pack(&self, frame: &Value) -> Option<Vec<u8>> {
        // A payload is inside an entry, in the queue, in the frame.
        let around = if frame["queue"].is_array() { 3 } else { 0 };
        text(frame, around + MAX_DEPTH)
    }

    fn unpack(&self, data: &[u8]) -> Option<Value> {
        if !text_nests_within(data, TEXT_DEPTH) {
            return None;
        }
        let mut reader = Deserializer::from_slice(data);
        // Its own limit is 127 levels.
        reader.disable_recursion_limit();
        let mut values = reader.into_iter();
        let frame = values.next()?.ok()?;
        values.next().is_none().then_some(frame)
    }
}

/// Returns whether arrays and objects are nested at most `levels` deep in a
/// JSON text. In text that is not JSON, the levels are counted correctly up to
/// the first error, where a parser stops.
fn text_nests_within(text: &[u8], levels: usize) -> bool {
    let (mut depth, mut in_string, mut escaped) = (0_usize, false, false);
    text.iter().all(|byte| {
        match byte {
            _ if escaped => escaped = false,
            b'\\' => escaped = true,
            b'"' => in_string = !in_string,
            b'[' | b'{' if !in_string => depth += 1,
            b']' | b'}' if !in_string => depth = depth.saturating_sub(1),
            _ => {}
        }
        depth <= levels
    })
}

/// Returns the JSON text of a frame, or `None` if it nests deeper than
/// `levels`. Without the limit, a deep value would overflow the stack.
fn text(frame: &Value, levels: usize) -> Option<Vec<u8>> {
    let packed = nests_within(frame, levels).then(|| serde_json::to_vec(frame));
    packed?.ok()
}

/// Unpacks data that arrived on a link, with the link's packager, into the
/// frame that [`Core::arrive`](crate::Core::arrive) takes.
///
/// Returns `None` if the data is not a frame, and the caller drops the data.
/// A frame with a part that cannot be read is unpacked, and the core applies
/// the paradigm's rules to that part. With [`Json`], a payload that is nested
/// deeper than [`MAX_DEPTH`] levels, or that holds a number too large for a
/// 64-bit float, is not such a part: it becomes bytes that
/// [`unpack`](crate::unpack) does not read, so only its call fails, and the
/// connection stays open. Text nested deeper than 1,024 levels is not a frame.
/// The same applies to a frame that a custom packager unpacked, except that it
/// can be nested at most 320 levels deep. [`Cbor`] passes any data through, and
/// the core drops data that is not a frame.
///
/// A frame of another version is unpacked too, and
/// [`Core::arrive`](crate::Core::arrive) describes what the core does with it.
pub fn unpack_frame(packager: &dyn Packager, data: &[u8]) -> Option<Vec<u8>> {
    let any: &dyn Any = packager;
    if any.is::<Cbor>() {
        Some(data.to_vec())
    } else if any.is::<Json>() {
        converted(
            sys::portals_sys_json_to_frame,
            data,
            FRAME_SIZE * data.len(),
        )
    } else {
        // A payload that is nested too deep stays in the text, so it is
        // converted in the same way as one that arrives as text.
        unpack_frame(&Json, &text(&packager.unpack(data)?, TEXT_DEPTH)?)
    }
}

/// Packs a frame that [`Core::sent`](crate::Core::sent) returned, with the
/// packager of its link, into the form that the link carries.
///
/// Returns `None` if the frame cannot be packed. With [`Json`], that is a
/// frame with a call whose payload has no JSON form, such as one that is nested
/// deeper than [`MAX_DEPTH`] levels.
pub fn pack_frame(packager: &dyn Packager, frame: &[u8]) -> Option<Vec<u8>> {
    let any: &dyn Any = packager;
    if any.is::<Cbor>() {
        Some(frame.to_vec())
    } else if any.is::<Json>() {
        converted(
            sys::portals_sys_frame_to_json,
            frame,
            TEXT_SIZE * frame.len(),
        )
    } else {
        packager.pack(&Json.unpack(&pack_frame(&Json, frame)?)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Returns the bytes that a string of hex digits represents.
    fn hex(digits: &str) -> Vec<u8> {
        (0..digits.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&digits[at..at + 2], 16).unwrap())
            .collect()
    }

    /// The frame of the paradigm's README, the reply to `read`, as text and
    /// as bytes.
    const TEXT: &str = r#"{"from":"sensor","to":"3a1aa6e23fe54021","sync":3,"queue":[{"index":40963,"reply":3,"payload":{"celsius":21}}]}"#;
    const BYTES: &str = "85006673656e736f7270336131616136653233666535343032310381518419a00303004aa16763656c7369757315";

    #[test]
    fn the_paradigm_frame_packs_to_its_text_with_json_and_to_its_bytes_with_cbor() {
        let (text, bytes) = (TEXT.as_bytes(), hex(BYTES));
        let frame: Value = serde_json::from_str(TEXT).unwrap();
        assert_eq!(unpack_frame(&Json, text), Some(bytes.clone()));
        assert_eq!(pack_frame(&Json, &bytes).as_deref(), Some(text));
        assert_eq!(Cbor.unpack(&bytes), Some(frame.clone()));
        assert_eq!(Cbor.pack(&frame), Some(bytes.clone()));
        // Cbor passes any data through untouched: the core handles it.
        for data in [bytes.as_slice(), b"\xff", text, b""] {
            assert_eq!(unpack_frame(&Cbor, data).as_deref(), Some(data));
            assert_eq!(pack_frame(&Cbor, data).as_deref(), Some(data));
        }
    }

    #[test]
    fn text_that_is_not_a_frame_is_dropped_and_a_call_with_no_json_form_is_not_packed() {
        for text in [
            "",
            "{",
            r#"["to","hub"]"#,
            r#"{"from":"a1","to":"sensor"}"#,
            r#"{"from":"a 1","to":"sensor","sync":0,"queue":[]}"#,
        ] {
            assert_eq!(unpack_frame(&Json, text.as_bytes()), None, "{text}");
        }
        assert_eq!(unpack_frame(&Json, &hex(BYTES)), None);
        // [0, "a1", "sensor", 0, [<[1, "read", <a tag>]>]]: the payload is a
        // CBOR value with no JSON form.
        let call = hex("85006261316673656e736f7200814a8301647265616442c000");
        assert_eq!(pack_frame(&Json, &call), None);
        assert_eq!(Cbor.unpack(&call), None);
        assert_eq!(pack_frame(&Cbor, &call), Some(call));
    }

    #[test]
    fn the_buffer_for_a_conversion_holds_the_largest_results() {
        // Text to bytes: a 3-character number, such as 1.5, becomes a 64-bit
        // float of 9 bytes, so the frame is more than twice as long as the
        // text.
        let numbers = vec!["1.5"; 2000].join(",");
        let text = format!(
            r#"{{"from":"a1","to":"s","sync":0,"queue":[{{"index":1,"call":"c","payload":[{numbers}]}}]}}"#
        );
        let frame = unpack_frame(&Json, text.as_bytes()).expect("the frame should convert");
        assert!(frame.len() > 2 * text.len());

        // Bytes to text: a 6-byte reply whose payload has no JSON form becomes
        // an error reply of 88 characters and a comma, so the text is more
        // than 14 times as long as the frame.
        // [0, "a1", "s", 0, [255 such entries]].
        let mut bytes = hex("850062613161730098ff");
        for _ in 0..255 {
            bytes.extend(hex("458417170040"));
        }
        let text = pack_frame(&Json, &bytes).expect("the frame should convert to text");
        assert!(text.len() > 14 * bytes.len());
    }
}
