// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! What Rust does for a map written in Logos: it hashes a key, and searches the block of entries
//! the map owns (›An identity whose work is still done in Rust is written in Logos and calls Rust
//! over the C ABI‹ [[R410]]). An entry starts with its key's hash, a `u64` that is 0 where the slot
//! is empty, and its key stands right behind it.

use super::{gate, meta, string};
use crate::dyad::DyadPtr;
use crate::run::{RunError, Runtime};
use crate::Core;

/// Where an entry's key stands.
const KEY_AT: usize = std::mem::size_of::<u64>();

/// What a hash starts from.
const SEED: u64 = 0x9e37_79b9_7f4a_7c15;

/// Two words never mix to one.
fn mix(word: u64) -> u64 {
    let word = (word ^ (word >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let word = (word ^ (word >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    word ^ (word >> 31)
}

/// How the keys of one type are told apart: texts by what they say, any other keys by their bits.
#[derive(Clone, Copy)]
struct KeyType {
    text: bool,
    bytes: usize,
}

impl KeyType {
    /// # Safety
    /// `t` must be a type node.
    unsafe fn of(core: &Core, t: DyadPtr) -> Self {
        let t = gate::under(t);
        let bytes = meta::size_bytes_of(t) as usize;
        assert!(matches!(bytes, 1 | 2 | 4 | 8), "a key is one word, not {bytes} bytes");
        KeyType { text: t == core.string_, bytes }
    }

    /// The bytes of `key` its type keeps: what stands above them in a word is the caller's.
    fn bits(self, key: i64) -> u64 {
        key as u64 & (u64::MAX >> (64 - 8 * self.bytes))
    }

    /// Never 0, which marks an empty slot.
    ///
    /// # Safety
    /// `key` must be a key of this type.
    unsafe fn hash(self, key: i64) -> u64 {
        let hash = if self.text {
            let text = string::text(key as DyadPtr);
            text.chunks(8).fold(mix(SEED ^ text.len() as u64), |hash, part| {
                let mut word = [0; 8];
                word[..part.len()].copy_from_slice(part);
                mix(hash ^ u64::from_le_bytes(word))
            })
        } else {
            mix(SEED ^ self.bits(key))
        };
        hash.max(1)
    }

    /// Whether the key at `held`, in an entry, is `key`.
    ///
    /// # Safety
    /// `key` must be a key of this type, and one must stand at `held`.
    unsafe fn is_at(self, held: *const u8, key: i64) -> bool {
        let mut word = [0; 8];
        std::ptr::copy_nonoverlapping(held, word.as_mut_ptr(), self.bytes);
        let held = u64::from_le_bytes(word);
        held == self.bits(key)
            || self.text && string::text(held as DyadPtr) == string::text(key as DyadPtr)
    }
}

/// `(t := type, key := K) -> u64`, `t` being `K`: the hash an entry of `key` starts with.
///
/// # Safety
/// The last two of `args` must be a type node and a key of that type.
pub(super) unsafe fn key_hash(rt: &mut Runtime, args: &[i64]) -> Result<i64, RunError> {
    let &[.., t, key] = args else { panic!("two words, got {}", args.len()) };
    Ok(KeyType::of(rt.types(), t as DyadPtr).hash(key) as i64)
}

/// `(entries := @entry, entry_size := u64, capacity := u64, t := type, hash := u64, key := K) ->
/// i64`: the slot of the block `entries` that holds `key`, whose hash is `hash`. Where none does,
/// `-1 - slot` for the empty slot `key` would go in, and `-1 - capacity` where no slot is empty, so
/// a block of no slots is never read.
///
/// # Safety
/// The last six of `args` must be the address of `capacity` entries of `entry_size` bytes each, as
/// the module says one is laid out, then those two numbers, a type node, a key of that type and its
/// [`key_hash`].
pub(super) unsafe fn key_slot(rt: &mut Runtime, args: &[i64]) -> Result<i64, RunError> {
    let &[.., entries, entry_size, capacity, t, hash, key] = args else {
        panic!("six words, got {}", args.len())
    };
    let keys = KeyType::of(rt.types(), t as DyadPtr);
    let (entry_size, capacity, hash) = (entry_size as u64, capacity as u64, hash as u64);
    let first = hash.checked_rem(capacity).unwrap_or(0);
    for slot in (first..capacity).chain(0..first) {
        let entry = (entries as *const u8).add((slot * entry_size) as usize);
        let held = std::ptr::read_unaligned(entry as *const u64);
        if held == 0 {
            return Ok(-1 - slot as i64);
        }
        if held == hash && keys.is_at(entry.add(KEY_AT), key) {
            return Ok(slot as i64);
        }
    }
    Ok(-1 - capacity as i64)
}
