// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! What Rust does for a map written in Logos: it hashes a key, and searches the block of entries
//! the map owns (›An identity whose work is still done in Rust is written in Logos and calls Rust
//! over the C ABI‹ [[R410]]). An entry starts with its key's hash, a `u64` that is 0 where the slot
//! is empty, and its key stands right behind it.

use super::drop_model::kept_parts;
use super::read::{place_layout, type_under, Read};
use super::{array, by_copy, copy, dyad, gate, instance, meta, mint, string};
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

/// `bytes` mixed into one word, which starts from `seed`.
fn mix_all(seed: u64, bytes: &[u8]) -> u64 {
    bytes.chunks(8).fold(mix(seed ^ bytes.len() as u64), |hash, part| {
        let mut word = [0; 8];
        word[..part.len()].copy_from_slice(part);
        mix(hash ^ u64::from_le_bytes(word))
    })
}

/// How the keys of one type are told apart.
#[derive(Clone, Copy, PartialEq)]
enum By {
    /// A text, by what it says.
    Text,
    /// A `dyad`, by the type and the value of its node, as [`Said`] writes them.
    Node,
    Bits,
}

/// What a `dyad` key says, written out (›A declared hashmap is the empty map‹ [[R17]]): two keys
/// are one where the same is written of both, so what is hashed is what is compared. A number is
/// its bits, so `0.0` and `-0.0` are two keys; a text is what it says; a record is its fields, and
/// no byte its layout leaves between them; a part that holds a node is what that node says.
struct Said<'a, 's> {
    rt: &'a Runtime<'s>,
    written: Vec<u8>,
    /// The nodes being written, each inside the one before it.
    open: Vec<DyadPtr>,
}

/// What stands before a node's own part, so no two kinds of part are written alike.
#[derive(Clone, Copy)]
enum Part {
    Null,
    /// A node inside itself, by how deep it stands.
    Again,
    Text,
    /// A node that equals only itself, by its address.
    Itself,
    Value,
}

impl Said<'_, '_> {
    /// # Errors
    /// As [`Self::node`].
    ///
    /// # Safety
    /// `key` must be null or a node a `dyad` holds.
    unsafe fn of(rt: &Runtime, key: DyadPtr) -> Result<Vec<u8>, RunError> {
        let mut said = Said { rt, written: Vec::new(), open: Vec::new() };
        said.node(key)?;
        Ok(said.written)
    }

    fn part(&mut self, part: Part, word: usize) {
        self.written.push(part as u8);
        self.written.extend_from_slice(&word.to_ne_bytes());
    }

    /// # Errors
    /// `KeyOwnsMemory` for a value that owns memory: the copy an entry keeps owns other memory.
    ///
    /// # Safety
    /// As [`Self::of`].
    unsafe fn node(&mut self, node: DyadPtr) -> Result<(), RunError> {
        if node.is_null() {
            self.part(Part::Null, 0);
            return Ok(());
        }
        let rt = self.rt;
        let types = rt.types();
        let at = |p| rt.place_addr(p).map(<*mut u8>::cast_const).ok_or(());
        let Ok((read, t, value)) = dyad::what_is_read(types, node, at) else {
            // A name no frame that runs holds has no value to read.
            self.part(Part::Itself, node as usize);
            return Ok(());
        };
        if let Some(depth) = self.open.iter().position(|&open| open == read) {
            self.part(Part::Again, depth);
            return Ok(());
        }
        if dyad::ty(read) == types.string_ {
            let text = string::text(read);
            self.part(Part::Text, text.len());
            self.written.extend_from_slice(text);
            return Ok(());
        }
        if !t.is_null() && copy::owns(types, t) {
            return Err(RunError::KeyOwnsMemory);
        }
        let Some(value) = value else {
            self.part(Part::Itself, read as usize);
            return Ok(());
        };
        self.part(Part::Value, t as usize);
        // A type is the record it holds, and an operation its operands, each by its address.
        if t == types.type_ || meta::kind_of(mint::origin(t)) == Some(meta::TUPLE_TAG) {
            self.written.extend_from_slice(value);
            return Ok(());
        }
        self.open.push(read);
        self.value(t, value.as_ptr())?;
        self.open.pop();
        Ok(())
    }

    /// # Errors
    /// As [`Self::node`].
    ///
    /// # Safety
    /// A whole value of `t`, a type node from the store, must stand at `at`, as its places lay
    /// it out.
    unsafe fn value(&mut self, t: DyadPtr, at: *const u8) -> Result<(), RunError> {
        let types = self.rt.types();
        let t = type_under(types, t).unwrap_or(t);
        match place_layout(types, t) {
            Some((Read::Container(_), _)) => self.node(at.cast::<DyadPtr>().read_unaligned())?,
            Some((Read::Aggregate, _)) if !array::items(meta::record_fields_of(t)).is_empty() => {
                let fields =
                    kept_parts(types, t, Some(at)).unwrap_or_else(|| copy::fields(t).collect());
                for (binding, ty) in fields {
                    // Which member a union holds.
                    self.written.extend_from_slice(&(binding as usize).to_ne_bytes());
                    self.value(ty, at.add(instance::field_byte(binding)))?;
                }
            }
            _ => {
                let width = by_copy::place_width(types, t);
                self.written.extend_from_slice(std::slice::from_raw_parts(at, width));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct KeyType {
    by: By,
    bytes: usize,
}

impl KeyType {
    /// # Safety
    /// `t` must be a type node.
    unsafe fn of(core: &Core, t: DyadPtr) -> Self {
        let t = gate::under(t);
        let bytes = meta::size_bytes_of(t) as usize;
        assert!(matches!(bytes, 1 | 2 | 4 | 8), "a key is one word, not {bytes} bytes");
        let by = if t == core.string_ {
            By::Text
        } else if t == core.dyad_ {
            By::Node
        } else {
            By::Bits
        };
        KeyType { by, bytes }
    }

    /// The bytes of `key` its type keeps: what stands above them in a word is the caller's.
    fn bits(self, key: i64) -> u64 {
        key as u64 & (u64::MAX >> (64 - 8 * self.bytes))
    }

    /// Never 0, which marks an empty slot.
    ///
    /// # Errors
    /// As [`Said::of`].
    ///
    /// # Safety
    /// `key` must be a key of this type.
    unsafe fn hash(self, rt: &Runtime, key: i64) -> Result<u64, RunError> {
        let hash = match self.by {
            By::Text => mix_all(SEED, string::text(key as DyadPtr)),
            By::Node => mix_all(SEED, &Said::of(rt, key as DyadPtr)?),
            By::Bits => mix(SEED ^ self.bits(key)),
        };
        Ok(hash.max(1))
    }

    /// Whether the key at `held`, in an entry, is `key`.
    ///
    /// # Safety
    /// `key` must be a key of this type, and one must stand at `held`.
    unsafe fn is_at(self, rt: &Runtime, held: *const u8, key: i64) -> Result<bool, RunError> {
        let mut word = [0; 8];
        std::ptr::copy_nonoverlapping(held, word.as_mut_ptr(), self.bytes);
        let held = u64::from_le_bytes(word);
        if held == self.bits(key) {
            return Ok(true);
        }
        let (held, key) = (held as DyadPtr, key as DyadPtr);
        match self.by {
            By::Text => Ok(string::text(held) == string::text(key)),
            By::Node => Ok(Said::of(rt, held)? == Said::of(rt, key)?),
            By::Bits => Ok(false),
        }
    }
}

/// `(t := type, key := K) -> u64`, `t` being `K`: the hash an entry of `key` starts with.
///
/// # Safety
/// The last two of `args` must be a type node and a key of that type.
pub(super) unsafe fn key_hash(rt: &mut Runtime, args: &[i64]) -> Result<i64, RunError> {
    let &[.., t, key] = args else { panic!("two words, got {}", args.len()) };
    Ok(KeyType::of(rt.types(), t as DyadPtr).hash(rt, key)? as i64)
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
        if held == hash && keys.is_at(rt, entry.add(KEY_AT), key)? {
            return Ok(slot as i64);
        }
    }
    Ok(-1 - capacity as i64)
}
