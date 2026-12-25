// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! The messages: the two of a handshake, the data messages, and the
//! receiver's memory of the data messages that it decrypted.
//!
//! What travels is a type byte and a message. The handshake is
//! `Noise_IK_25519_AESGCM_SHA256` of the Noise Protocol Framework, revision
//! 34. Its functions read and write a message without the type byte, with any
//! prologue and any payload inside, as the published test vectors of Noise
//! require. The sessions use [`PROLOGUE`] and an empty payload.
//!
//! Key bytes are held on the heap, so that moving a value copies none of them,
//! and are overwritten when they are dropped. [`Key`] is the exception: `ring`
//! does not overwrite the memory of a key.

use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use ring::digest::{Context, SHA256};
use ring::hkdf::{HKDF_SHA256, KeyType, Salt};
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroizing;

use crate::key::is_canonical;

/// The type byte of an initiation, the first message of a handshake.
pub const INITIATION: u8 = 1;
/// The type byte of a response, the second message of a handshake.
pub const RESPONSE: u8 = 2;
/// The type byte of a data message, which carries a frame.
pub const DATA: u8 = 3;
/// The type byte of what is sent for a data message that could not be
/// decrypted under any session. Nothing follows it, and it is not
/// authenticated.
pub const NO_SESSION: u8 = 4;

/// The prologue of the handshakes of this crate.
pub const PROLOGUE: &[u8] = b"portals-relay-e2ee/1";

const NAME: &[u8] = b"Noise_IK_25519_AESGCM_SHA256";

/// An X25519 key pair.
pub struct KeyPair {
    private: Box<StaticSecret>,
    pub public: [u8; 32],
}

impl KeyPair {
    pub fn new(private: [u8; 32]) -> KeyPair {
        let private = Box::new(StaticSecret::from(private));
        let public = PublicKey::from(&*private).to_bytes();
        KeyPair { private, public }
    }
}

/// An AES-256-GCM key. Its nonce is the one of Noise: four zero bytes, then a
/// counter as 64 bits, big-endian.
pub struct Key(Box<LessSafeKey>);

impl Key {
    pub fn new(bytes: &[u8]) -> Key {
        let key = UnboundKey::new(&AES_256_GCM, bytes).expect("the key should be 32 bytes");
        Key(Box::new(LessSafeKey::new(key)))
    }

    /// Encrypts `plaintext`. A counter must be used only once under a key.
    pub fn encrypt(&self, counter: u64, associated: &[u8], plaintext: &[u8]) -> Vec<u8> {
        let mut encrypted = plaintext.to_vec();
        self.0
            .seal_in_place_append_tag(nonce(counter), Aad::from(associated), &mut encrypted)
            .expect("the plaintext should be shorter than 64 GB");
        encrypted
    }

    /// Decrypts what [`Key::encrypt`] returned for the same key, counter and
    /// associated data. Returns `None` for anything else.
    pub fn decrypt(&self, counter: u64, associated: &[u8], encrypted: &[u8]) -> Option<Vec<u8>> {
        let mut decrypted = encrypted.to_vec();
        let plaintext = self
            .0
            .open_in_place(nonce(counter), Aad::from(associated), &mut decrypted);
        let length = plaintext.ok()?.len();
        decrypted.truncate(length);
        Some(decrypted)
    }
}

fn nonce(counter: u64) -> Nonce {
    let mut bytes = [0; 12];
    bytes[4..].copy_from_slice(&counter.to_be_bytes());
    Nonce::assume_unique_for_key(bytes)
}

/// Returns the two outputs of the Noise HKDF, of 32 bytes each: HKDF over
/// HMAC-SHA-256 with an empty `info`.
fn hkdf(chaining_key: &[u8], input: &[u8]) -> Zeroizing<Vec<u8>> {
    struct Length;
    impl KeyType for Length {
        fn len(&self) -> usize {
            64
        }
    }
    let mut outputs = Zeroizing::new(vec![0; 64]);
    Salt::new(HKDF_SHA256, chaining_key)
        .extract(input)
        .expand(&[], Length)
        .and_then(|expanded| expanded.fill(&mut outputs))
        .expect("64 bytes should be within the limit of HKDF");
    outputs
}

/// The state of a handshake: the hash of everything that both sides know of
/// it, and the chaining key, from which the keys are derived.
///
/// The state holds no key and no counter: in this pattern, each key from a DH
/// result encrypts at most one part of a message, with the counter 0.
#[derive(Clone)]
pub struct Handshake {
    pub hash: [u8; 32],
    chaining_key: Zeroizing<Vec<u8>>,
}

/// The public keys of the initiator that an initiation carries.
pub struct Initiator {
    ephemeral: [u8; 32],
    /// The static key, which identifies the initiator.
    pub key: [u8; 32],
}

impl Handshake {
    /// Creates the state that both sides start from. The initiator knows the
    /// static key of the responder before the handshake.
    pub fn new(prologue: &[u8], responder: &[u8; 32]) -> Handshake {
        // A name that is shorter than a hash is padded with zero bytes.
        let mut name = [0; 32];
        name[..NAME.len()].copy_from_slice(NAME);
        let mut handshake = Handshake {
            hash: name,
            chaining_key: Zeroizing::new(name.to_vec()),
        };
        handshake.mix_hash(prologue);
        handshake.mix_hash(responder);
        handshake
    }

    fn mix_hash(&mut self, data: &[u8]) {
        let mut context = Context::new(&SHA256);
        context.update(&self.hash);
        context.update(data);
        self.hash.copy_from_slice(context.finish().as_ref());
    }

    /// Mixes the DH result of two keys into the chaining key, and returns the
    /// key for the next part of the message.
    ///
    /// Returns `None` if the DH result is 32 zero bytes. Some public keys produce
    /// that result with every private key, so anyone knows what it derives.
    fn mix_key(&mut self, own: &KeyPair, public: &[u8; 32]) -> Option<Key> {
        let shared = own.private.diffie_hellman(&PublicKey::from(*public));
        // Every byte is read, so the time does not depend on the result.
        if shared.as_bytes().iter().fold(0, |bits, byte| bits | byte) == 0 {
            return None;
        }
        let outputs = hkdf(&self.chaining_key, shared.as_bytes());
        let (chaining_key, key) = outputs.split_at(32);
        self.chaining_key.copy_from_slice(chaining_key);
        Some(Key::new(key))
    }

    fn encrypt(&mut self, key: &Key, plaintext: &[u8]) -> Vec<u8> {
        let encrypted = key.encrypt(0, &self.hash, plaintext);
        self.mix_hash(&encrypted);
        encrypted
    }

    fn decrypt(&mut self, key: &Key, encrypted: &[u8]) -> Option<Vec<u8>> {
        let decrypted = key.decrypt(0, &self.hash, encrypted)?;
        self.mix_hash(encrypted);
        Some(decrypted)
    }

    /// Writes the initiation: `-> e, es, s, ss`.
    ///
    /// Returns `None` if the responder's key produces a DH result of zero.
    pub fn write_initiation(
        &mut self,
        own: &KeyPair,
        ephemeral: &KeyPair,
        responder: &[u8; 32],
        payload: &[u8],
    ) -> Option<Vec<u8>> {
        self.mix_hash(&ephemeral.public);
        let key = self.mix_key(ephemeral, responder)?; // es
        let encrypted_key = self.encrypt(&key, &own.public);
        let key = self.mix_key(own, responder)?; // ss
        let encrypted_payload = self.encrypt(&key, payload);
        Some([&ephemeral.public[..], &encrypted_key, &encrypted_payload].concat())
    }

    /// Reads the initiation, and returns the initiator's keys and the payload.
    ///
    /// Returns `None` if the initiation cannot be decrypted, or if the static
    /// key in it is not canonical or is the responder's own.
    pub fn read_initiation(
        &mut self,
        own: &KeyPair,
        initiation: &[u8],
    ) -> Option<(Initiator, Vec<u8>)> {
        let (ephemeral, encrypted) = initiation.split_first_chunk::<32>()?;
        let (encrypted_key, encrypted_payload) = encrypted.split_at_checked(48)?;
        self.mix_hash(ephemeral);
        let key = self.mix_key(own, ephemeral)?; // es
        let static_key = self.decrypt(&key, encrypted_key)?.try_into().ok()?;
        let key = self.mix_key(own, &static_key)?; // ss
        let payload = self.decrypt(&key, encrypted_payload)?;
        if !is_canonical(&static_key) || static_key == own.public {
            return None;
        }
        let initiator = Initiator {
            ephemeral: *ephemeral,
            key: static_key,
        };
        Some((initiator, payload))
    }

    /// Writes the response: `<- e, ee, se`.
    pub fn write_response(
        &mut self,
        ephemeral: &KeyPair,
        initiator: &Initiator,
        payload: &[u8],
    ) -> Option<Vec<u8>> {
        self.mix_hash(&ephemeral.public);
        self.mix_key(ephemeral, &initiator.ephemeral)?; // ee
        let key = self.mix_key(ephemeral, &initiator.key)?; // se
        let encrypted_payload = self.encrypt(&key, payload);
        Some([&ephemeral.public[..], &encrypted_payload].concat())
    }

    /// Reads the response, and returns the state after it and the payload.
    ///
    /// Returns `None` if the response cannot be decrypted. This state does not
    /// change, so another response can still be decrypted.
    pub fn read_response(
        &self,
        own: &KeyPair,
        ephemeral: &KeyPair,
        response: &[u8],
    ) -> Option<(Handshake, Vec<u8>)> {
        let mut after = self.clone();
        let (responder_ephemeral, encrypted_payload) = response.split_first_chunk::<32>()?;
        after.mix_hash(responder_ephemeral);
        after.mix_key(ephemeral, responder_ephemeral)?; // ee
        let key = after.mix_key(own, responder_ephemeral)?; // se
        let payload = after.decrypt(&key, encrypted_payload)?;
        Some((after, payload))
    }

    /// Returns the keys of the session after the response: first the one for
    /// what the initiator sends, then the one for what the responder sends.
    pub fn split(&self) -> (Key, Key) {
        let outputs = hkdf(&self.chaining_key, &[]);
        let (from_initiator, from_responder) = outputs.split_at(32);
        (Key::new(from_initiator), Key::new(from_responder))
    }
}

/// Returns the payload of a data message: its type byte, the counter as 64
/// bits, big-endian, and the encrypted frame.
pub fn write_data(key: &Key, counter: u64, frame: &[u8]) -> Vec<u8> {
    let encrypted = key.encrypt(counter, &[], frame);
    [&[DATA], &counter.to_be_bytes()[..], &encrypted].concat()
}

/// The receiving direction of a session: its key, and the memory of the
/// counters of the messages that it decrypted.
pub struct Receiver {
    key: Key,
    /// The highest counter of a decrypted message, or 0.
    highest: u64,
    /// Bit `n` is set if the message with the counter `highest - n` was
    /// decrypted. No bit is set until the first message is decrypted.
    decrypted: u64,
}

/// What became of a data message under one key.
#[derive(Debug, PartialEq, Eq)]
pub enum Received {
    /// It was decrypted, and this is its frame.
    Accepted(Vec<u8>),
    /// It was decrypted, but so was an earlier message with the same counter,
    /// or the counter is 64 or more below the highest one.
    Dropped,
    /// It was not encrypted with this key.
    NotDecrypted,
}

impl Receiver {
    pub fn new(key: Key) -> Receiver {
        Receiver {
            key,
            highest: 0,
            decrypted: 0,
        }
    }

    /// Decrypts a data message, without its type byte.
    ///
    /// The memory is compared only once the message has been decrypted, and
    /// changes only if the message is accepted: anyone can write a counter, but
    /// only the other side can encrypt a frame with it.
    pub fn receive(&mut self, message: &[u8]) -> Received {
        let Some((counter, encrypted)) = message.split_first_chunk() else {
            return Received::NotDecrypted;
        };
        let counter = u64::from_be_bytes(*counter);
        let Some(frame) = self.key.decrypt(counter, &[], encrypted) else {
            return Received::NotDecrypted;
        };
        if self.accept(counter) {
            Received::Accepted(frame)
        } else {
            Received::Dropped
        }
    }

    /// Returns whether a counter is accepted, and remembers it if it is.
    fn accept(&mut self, counter: u64) -> bool {
        if counter > self.highest {
            // After a shift of 64, no older counter is remembered.
            let above = (counter - self.highest).min(64) as u32;
            self.decrypted = self.decrypted.unbounded_shl(above) | 1;
            self.highest = counter;
            return true;
        }
        let below = self.highest - counter;
        if below >= 64 || self.decrypted >> below & 1 == 1 {
            return false;
        }
        self.decrypted |= 1 << below;
        true
    }
}
