// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! Values in the form a payload carries them: JSON to CBOR bytes and back.
//!
//! A payload and a result are each exactly one value: null, true, false, a
//! number, a string, a list, or a map with string keys. The core never looks
//! inside a value; it travels as bytes, and the other side reads them the
//! same way.
//!
//! Every length is definite. A number with no fractional part is written as
//! an integer, up to 64 bits and negative numbers too, in its shortest form;
//! any other number is written as a 64-bit float. The members of a map are
//! written in the map's own order.
//!
//! Reading also accepts a 32-bit float, and a byte string as a list of its
//! bytes as numbers. A float that is NaN or infinite reads as null. Anything
//! else, bytes left over after the value, and lists and maps nested deeper
//! than the limit are not read. The limit is [`DEPTH`] unless the application
//! sets another one. The other libraries have the same default.

use serde_json::{Map, Number, Value};

/// How deep lists and maps can be nested in a payload or a result, unless the
/// application sets another limit.
pub(crate) const DEPTH: usize = 64;

/// The highest limit that [`Portal::max_depth`](crate::Portal::max_depth) and
/// [`unpack_within`] accept for how deep lists and maps are nested, and the
/// limit of the packagers.
///
/// `serde_json` calls itself for each level when it parses, copies, compares or
/// drops a value. In a build without optimisation, each level uses up to about
/// 3 KB of the stack, and a thread has 2 MB by default.
// `PORTAL_JSON_DEPTH` in `portals-sys/build.rs` must be the same number.
pub const MAX_DEPTH: usize = 256;

/// Two to the power of 64: the smallest integer that a `u64` cannot hold.
const PAST_U64: f64 = 18_446_744_073_709_551_616.0;

/// Returns the CBOR bytes of `value`.
///
/// The members of a map are written in the map's own order.
pub fn pack(value: &Value) -> Vec<u8> {
    // One allocation holds the bytes of most values.
    let mut out = Vec::with_capacity(64);
    write(value, &mut out);
    out
}

/// Writes the head of an item: its major type in the top three bits, then
/// `number` in as few bytes as can hold it.
fn head(major: u8, number: u64, out: &mut Vec<u8>) {
    let (kind, bytes) = (major << 5, number.to_be_bytes());
    match number {
        0..24 => out.push(kind | bytes[7]),
        24..0x100 => out.extend([kind | 24, bytes[7]]),
        0x100..0x1_0000 => {
            out.push(kind | 25);
            out.extend(&bytes[6..]);
        }
        0x1_0000..0x1_0000_0000 => {
            out.push(kind | 26);
            out.extend(&bytes[4..]);
        }
        _ => {
            out.push(kind | 27);
            out.extend(bytes);
        }
    }
}

/// Writes a value. The items and members that are left to write are kept in a
/// list and not on the stack, so a value can be nested to any depth.
fn write(value: &Value, out: &mut Vec<u8>) {
    let (mut left, mut next) = (Vec::new(), Some((None, value)));
    while let Some((key, value)) = next {
        if let Some(key) = key {
            write_text(key, out);
        }
        match value {
            Value::Null => out.push(0xf6),
            Value::Bool(truth) => out.push(if *truth { 0xf5 } else { 0xf4 }),
            Value::Number(number) => write_number(number, out),
            Value::String(text) => write_text(text, out),
            Value::Array(items) => {
                head(4, items.len() as u64, out);
                left.extend(items.iter().rev().map(|item| (None, item)));
            }
            Value::Object(members) => {
                head(5, members.len() as u64, out);
                let members = members.iter().rev();
                left.extend(members.map(|(key, member)| (Some(key.as_str()), member)));
            }
        }
        next = left.pop();
    }
}

/// Writes a string, or the key of a member.
fn write_text(text: &str, out: &mut Vec<u8>) {
    head(3, text.len() as u64, out);
    out.extend(text.as_bytes());
}

/// Writes a number with no fractional part as an integer, however JSON stored
/// it, and any other number as a 64-bit float.
fn write_number(number: &Number, out: &mut Vec<u8>) {
    if let Some(whole) = number.as_u64() {
        head(0, whole, out);
    } else if let Some(whole) = number.as_i64() {
        head(1, whole.unsigned_abs() - 1, out);
    } else if let Some(float) = number.as_f64() {
        let whole = float.fract() == 0.0;
        if whole && (0.0..PAST_U64).contains(&float) {
            head(0, float as u64, out);
        } else if whole && (-PAST_U64 / 2.0..0.0).contains(&float) {
            head(1, (float as i64).unsigned_abs() - 1, out);
        } else {
            out.push(0xfb);
            out.extend(float.to_bits().to_be_bytes());
        }
    }
}

/// Returns whether lists and maps nest at most `levels` deep in `value`.
pub(crate) fn nests_within(value: &Value, levels: usize) -> bool {
    let inner = |value| nests_within(value, levels - 1);
    match value {
        Value::Array(items) => levels > 0 && items.iter().all(inner),
        Value::Object(members) => levels > 0 && members.values().all(inner),
        _ => true,
    }
}

/// Returns the value in `bytes`, or `None` if they are not exactly one value
/// that this side can read, with nothing after it.
///
/// Lists and maps can be nested 64 levels deep in it: [`unpack_within`] accepts
/// another limit.
pub fn unpack(bytes: &[u8]) -> Option<Value> {
    unpack_within(bytes, DEPTH)
}

/// Returns the value in `bytes`, as [`unpack`] does, if lists and maps are
/// nested at most `levels` deep in it.
///
/// Returns `None` for every value if `levels` is 0 or above [`MAX_DEPTH`].
pub fn unpack_within(bytes: &[u8], levels: usize) -> Option<Value> {
    if !(1..=MAX_DEPTH).contains(&levels) {
        return None;
    }
    let mut rest = bytes;
    let value = read(&mut rest, levels)?;
    rest.is_empty().then_some(value)
}

/// Removes the next `count` bytes from `rest` and returns them.
fn take<'a>(rest: &mut &'a [u8], count: usize) -> Option<&'a [u8]> {
    let (taken, after) = rest.split_at_checked(count)?;
    *rest = after;
    Some(taken)
}

/// Converts a float to a JSON value: null if it is NaN or infinite.
fn float(float: f64) -> Value {
    Number::from_f64(float).map_or(Value::Null, Value::Number)
}

/// Reads one value from `rest`, allowing `depth` more levels of lists and
/// maps inside it.
fn read(rest: &mut &[u8], depth: usize) -> Option<Value> {
    let first = take(rest, 1)?[0];
    let (major, info) = (first >> 5, first & 31);
    let number = match info {
        0..24 => u64::from(info),
        24..28 => take(rest, 1 << (info - 24))?
            .iter()
            .fold(0, |number, byte| (number << 8) | u64::from(*byte)),
        // An indefinite length, or a reserved head that no writer produces.
        _ => return None,
    };
    // A length or a count is never larger than the number of bytes left.
    let count = usize::try_from(number)
        .ok()
        .filter(|count| *count <= rest.len());
    match major {
        0 => Some(number.into()),
        1 => Some(match i64::try_from(number) {
            Ok(under) => (-1 - under).into(),
            Err(_) => float(-1.0 - number as f64),
        }),
        // It reads as a list, so it is one more level.
        2 if depth > 0 => Some(
            take(rest, count?)?
                .iter()
                .copied()
                .map(Value::from)
                .collect(),
        ),
        3 => Some(String::from_utf8_lossy(take(rest, count?)?).into()),
        // A loop, because in a build without optimisation, `collect` uses
        // about twice as much of the stack for each level.
        4 if depth > 0 => {
            let mut items = Vec::new();
            for _ in 0..count? {
                items.push(read(rest, depth - 1)?);
            }
            Some(Value::Array(items))
        }
        5 if depth > 0 => {
            let mut members = Map::new();
            for _ in 0..count? {
                let Value::String(key) = read(rest, depth - 1)? else {
                    return None;
                };
                members.insert(key, read(rest, depth - 1)?);
            }
            Some(Value::Object(members))
        }
        7 => match info {
            20 => Some(false.into()),
            21 => Some(true.into()),
            22 => Some(Value::Null),
            26 => Some(float(f64::from(f32::from_bits(number as u32)))),
            27 => Some(float(f64::from_bits(number))),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// Returns the bytes that a string of hex digits represents.
    fn hex(digits: &str) -> Vec<u8> {
        (0..digits.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&digits[at..at + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn every_kind_packs_to_its_bytes_and_reads_back() {
        for (value, bytes) in [
            (json!(null), "f6"),
            (json!(true), "f5"),
            (json!(false), "f4"),
            (json!(0), "00"),
            (json!(23), "17"),
            (json!(24), "1818"),
            (json!(255), "18ff"),
            (json!(256), "190100"),
            (json!(65_535), "19ffff"),
            (json!(65_536), "1a00010000"),
            (json!(4_294_967_295_u64), "1affffffff"),
            (json!(4_294_967_296_u64), "1b0000000100000000"),
            (json!(u64::MAX), "1bffffffffffffffff"),
            (json!(-1), "20"),
            (json!(-24), "37"),
            (json!(-25), "3818"),
            (json!(-70_000), "3a0001116f"),
            (json!(i64::MIN), "3b7fffffffffffffff"),
            (json!(1.5), "fb3ff8000000000000"),
            (json!(-0.1), "fbbfb999999999999a"),
            (json!(""), "60"),
            (json!("a"), "6161"),
            (json!("é ✓"), "66c3a920e29c93"),
            (json!([]), "80"),
            (json!([1, [2, 3]]), "8201820203"),
            (json!({}), "a0"),
            (json!({ "a": [null], "b": 1 }), "a2616181f6616201"),
        ] {
            assert_eq!(pack(&value), hex(bytes), "{value}");
            assert_eq!(unpack(&hex(bytes)), Some(value), "{bytes}");
        }
        let long = json!("a".repeat(300));
        assert_eq!(pack(&long)[..3], [0x79, 0x01, 0x2c]);
        assert_eq!(unpack(&pack(&long)), Some(long));
        // A map is written in its own order, whichever order the map keeps.
        let map = json!({ "b": 1, "a": 2 });
        let mut bytes = vec![0xa2];
        for (key, member) in map.as_object().unwrap() {
            bytes.extend(pack(&json!(key)));
            bytes.extend(pack(member));
        }
        assert_eq!(pack(&map), bytes);
    }

    #[test]
    fn a_number_with_no_fraction_is_an_integer_however_json_held_it() {
        assert_eq!(pack(&json!(40.0)), hex("1828"));
        assert_eq!(pack(&json!(-3.0)), hex("22"));
        assert_eq!(pack(&json!(-0.0)), hex("00"));
        assert_eq!(pack(&json!(2000.0)), pack(&json!(2000)));
        assert_eq!(
            pack(&json!(9_007_199_254_740_992.0)),
            hex("1b0020000000000000")
        );
        // Beyond 64 bits it stays a float.
        assert_eq!(pack(&json!(PAST_U64)), hex("fb43f0000000000000"));
        assert_eq!(pack(&json!(-PAST_U64)), hex("fbc3f0000000000000"));
        assert_eq!(pack(&json!(-PAST_U64 / 2.0)), hex("3b7fffffffffffffff"));
    }

    #[test]
    fn reading_takes_what_another_side_may_write() {
        // A 32-bit float, a byte string, and a negative number below 64 bits.
        assert_eq!(unpack(&hex("fa3fc00000")), Some(json!(1.5)));
        assert_eq!(unpack(&hex("4301ff10")), Some(json!([1, 255, 16])));
        assert_eq!(
            unpack(&hex("3bffffffffffffffff")),
            Some(json!(-18_446_744_073_709_551_616.0))
        );
        // A float that is NaN, and a string that is not valid UTF-8.
        assert_eq!(unpack(&hex("fb7ff8000000000000")), Some(json!(null)));
        assert_eq!(unpack(&hex("62c328")), Some(json!("\u{fffd}(")));
        // The later of two members with the same key.
        assert_eq!(unpack(&hex("a2616101616102")), Some(json!({ "a": 2 })));
    }

    #[test]
    fn what_is_not_one_whole_value_is_not_read() {
        for bytes in [
            "",           // nothing
            "0000",       // a second value
            "18",         // a head cut short
            "6261",       // text cut short
            "8201",       // a list cut short
            "a16161",     // a map cut short
            "a10102",     // a key that is not text
            "9f00ff",     // a list of indefinite length
            "bf616100ff", // a map of indefinite length
            "5f4100ff",   // bytes of indefinite length
            "7f6161ff",   // text of indefinite length
            "c000",       // a tag
            "f7",         // undefined
            "f93c00",     // a 16-bit float
            "1c",         // a reserved head
            "9affffffff", // more items than there are bytes
            "7affffffff", // more text than there are bytes
        ] {
            assert_eq!(unpack(&hex(bytes)), None, "{bytes}");
        }
    }

    #[test]
    fn lists_nest_only_so_deep() {
        let nested = |depth: usize| {
            let mut bytes = vec![0x81; depth];
            bytes.push(0x00);
            bytes
        };
        assert!(unpack(&nested(DEPTH)).is_some());
        assert_eq!(unpack(&nested(DEPTH + 1)), None);
        assert_eq!(unpack(&nested(60_000)), None);
    }
}
