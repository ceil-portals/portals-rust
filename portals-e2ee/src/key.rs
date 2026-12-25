// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! The text of a public key: base64url without padding, 43 characters.

/// The characters of base64url, in the order of their values.
const CHARACTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// 2^255 - 19, as a big-endian number.
const PRIME: [u8; 32] = {
    let mut prime = [0xff; 32];
    (prime[0], prime[31]) = (0x7f, 0xed);
    prime
};

/// Returns whether a public key is canonical: a little-endian number below
/// 2^255 - 19.
///
/// X25519 accepts any 32 bytes, and reads those that are not canonical as
/// a second form of a canonical key. A side is identified by the bytes of its
/// key, so only one form is accepted.
pub(crate) fn is_canonical(key: &[u8; 32]) -> bool {
    key.iter().rev().lt(&PRIME)
}

/// Returns the text of a public key: base64url without padding, 43 characters.
pub fn write_key(key: &[u8; 32]) -> String {
    let mut text = String::new();
    // Three bytes are four characters of 6 bits, and the last two bytes are
    // three characters.
    for group in key.chunks(3) {
        let mut bytes = [0; 4];
        bytes[1..=group.len()].copy_from_slice(group);
        let bits = u32::from_be_bytes(bytes);
        for at in 0..=group.len() {
            let value = bits >> (18 - 6 * at) & 63;
            text.push(char::from(CHARACTERS[value as usize]));
        }
    }
    text
}

/// Reads a public key from its text.
///
/// Each key has exactly one text, the one that [`write_key`] returns. Returns
/// `None` for any other text, and for the text of a key that is not canonical:
/// a little-endian number of 2^255 - 19 or above.
pub fn read_key(text: &str) -> Option<[u8; 32]> {
    let mut key = Vec::new();
    for group in text.as_bytes().chunks(4) {
        let mut bits = 0;
        for (at, character) in group.iter().enumerate() {
            let value = CHARACTERS.iter().position(|known| known == character)?;
            bits |= (value as u32) << (18 - 6 * at);
        }
        key.extend(&bits.to_be_bytes()[1..group.len()]);
    }
    let key = key.try_into().ok()?;
    (is_canonical(&key) && write_key(&key) == text).then_some(key)
}
