// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! `array`: where Rust lays out an array's words (›An array expression is a node of `array`, and
//! its run makes the value‹ [[R224]]). A static array is `[ptr | size]`; a growing one adds
//! `capacity`, so every reader here reads either form. The seed's own arrays of `dyad@` are the
//! growing form, each node holding the three words as its value, and only they grow.

use crate::dyad::DyadPtr;
use crate::store::Store;

use super::{meta, Cx};
use crate::dyad;

/// Byte offset of the pointer to the elements, in either form.
pub(crate) const PTR: usize = 0;
/// Byte offset of how many elements the array holds, in either form.
pub(crate) const SIZE: usize = 8;
/// Byte offset of how many elements the run has room for, in the growing form only.
pub(crate) const CAPACITY: usize = 16;
/// A static array's two words.
pub(crate) const STATIC_EXTENT: meta::Extent = meta::Extent { size_bytes: 16, align: 8 };
/// A growing array's three words.
const GROWING_EXTENT: meta::Extent = meta::Extent { size_bytes: 24, align: 8 };
/// The room a growing array's first run has.
const FIRST_ROOM: u64 = 4;

pub(super) fn register(cx: &mut Cx) -> DyadPtr {
    let record = meta::record(cx.store, meta::ARRAY_TAG, meta::prec::APPLY);
    cx.store.alloc_head(cx.type_, record)
}

/// A new array of `items` in the growing form, its room exactly theirs.
pub(crate) fn build(store: &mut Store, array_: DyadPtr, items: &[DyadPtr]) -> DyadPtr {
    let data = store.alloc_operands(items);
    let mut value = [0u8; GROWING_EXTENT.size_bytes as usize];
    let count = items.len() as u64;
    for (at, word) in [(PTR, data as u64), (SIZE, count), (CAPACITY, count)] {
        value[at..at + 8].copy_from_slice(&word.to_ne_bytes());
    }
    store.alloc_blob(array_, &value)
}

/// Appends `item` to the array node `node`, in place, so whoever holds it sees the new size.
/// When `size` has reached `capacity`, the elements move to a run of twice the room, or of
/// [`FIRST_ROOM`] from none; the store keeps the old run, as it keeps every node. Only a node of
/// the seed's array type is of the growing form, so any other node is refused.
///
/// # Safety
/// `node` must be a dyad from the store; `item` too.
pub(crate) unsafe fn push(store: &mut Store, node: DyadPtr, item: DyadPtr) {
    assert_eq!(
        meta::kind_of(dyad::ty(node)),
        Some(meta::ARRAY_TAG),
        "only a growing array is pushed onto"
    );
    let at = dyad::value(node);
    let (size, capacity) = (word(at, SIZE), word(at, CAPACITY));
    let data = if size == capacity {
        let room = if capacity == 0 { FIRST_ROOM } else { capacity * 2 };
        let mut grown = vec![std::ptr::null_mut(); room as usize];
        grown[..size as usize].copy_from_slice(items_at(at));
        let grown = store.alloc_operands(&grown) as *mut DyadPtr;
        set(at, PTR, grown as u64);
        set(at, CAPACITY, room);
        grown
    } else {
        word(at, PTR) as *mut DyadPtr
    };
    *data.add(size as usize) = item;
    set(at, SIZE, size + 1);
}

/// Keep the first `len` items, in place; the run keeps its room.
///
/// # Safety
/// `node` must be an array node as [`build`] lays it out.
pub(crate) unsafe fn truncate(node: DyadPtr, len: usize) {
    let at = dyad::value(node);
    if (len as u64) < word(at, SIZE) {
        set(at, SIZE, len as u64);
    }
}

/// The `(size, ptr)` of an array node.
///
/// # Safety
/// `node` must be an array node as [`build`] lays it out.
pub(crate) unsafe fn parts(node: DyadPtr) -> (usize, *const DyadPtr) {
    let at = dyad::value(node);
    (word(at, SIZE) as usize, word(at, PTR) as *const DyadPtr)
}

/// # Safety
/// As [`parts`]; the store must outlive the returned slice.
pub(crate) unsafe fn items<'a>(node: DyadPtr) -> &'a [DyadPtr] {
    items_at(dyad::value(node))
}

/// The elements of the array whose words start at `at`, in either form.
///
/// # Safety
/// `at` must hold an array's words, its run of `dyad@`s outliving the returned slice.
pub(crate) unsafe fn items_at<'a>(at: *const u8) -> &'a [DyadPtr] {
    let size = word(at, SIZE) as usize;
    if size == 0 {
        return &[];
    }
    std::slice::from_raw_parts(word(at, PTR) as *const DyadPtr, size)
}

/// # Safety
/// `at` must hold an array's words, of a form that has the one at `offset`.
unsafe fn word(at: *const u8, offset: usize) -> u64 {
    std::ptr::read_unaligned(at.add(offset) as *const u64)
}

/// # Safety
/// As [`word`].
unsafe fn set(at: *mut u8, offset: usize, value: u64) {
    std::ptr::write_unaligned(at.add(offset) as *mut u64, value);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::regex_trie::RegexTrie;
    use crate::Core;

    /// Nodes to stand as elements: the core's own types, each a distinct `dyad@`.
    fn elements(core: &Core) -> [DyadPtr; 6] {
        [core.type_, core.scope, core.void_, core.array_, core.string_, core.fn_type]
    }

    #[test]
    fn a_built_array_grows_when_it_is_full_and_keeps_its_elements_in_order() {
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::build(&mut store, &mut trie);
        let e = elements(&core);
        let node = build(&mut store, core.array_, &e[..3]);
        // SAFETY: `node` is an array node `build` made, its elements nodes of the store.
        unsafe {
            let at = dyad::value(node);
            assert_eq!((word(at, SIZE), word(at, CAPACITY)), (3, 3));
            push(&mut store, node, e[3]);
            assert_eq!((word(at, SIZE), word(at, CAPACITY)), (4, 6));
            let run = word(at, PTR);
            push(&mut store, node, e[4]);
            push(&mut store, node, e[5]);
            assert_eq!((word(at, SIZE), word(at, CAPACITY)), (6, 6));
            assert_eq!(word(at, PTR), run, "with room left the run stays where it is");
            assert_eq!(items(node), e);
        }
    }

    #[test]
    fn an_empty_array_grows_to_the_first_room_then_doubles() {
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::build(&mut store, &mut trie);
        let e = elements(&core);
        let node = build(&mut store, core.array_, &[]);
        // SAFETY: as above.
        unsafe {
            let at = dyad::value(node);
            assert_eq!((word(at, SIZE), word(at, CAPACITY)), (0, 0));
            assert!(items(node).is_empty());
            let mut rooms = Vec::new();
            for &item in &e {
                push(&mut store, node, item);
                rooms.push(word(at, CAPACITY));
            }
            assert_eq!(rooms, [4, 4, 4, 4, 8, 8]);
            assert_eq!(items(node), e);
        }
    }

    #[test]
    fn a_truncated_array_keeps_its_room() {
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::build(&mut store, &mut trie);
        let e = elements(&core);
        let node = build(&mut store, core.array_, &e[..4]);
        // SAFETY: as above.
        unsafe {
            let at = dyad::value(node);
            let run = word(at, PTR);
            truncate(node, 1);
            truncate(node, 3);
            assert_eq!((word(at, SIZE), word(at, CAPACITY)), (1, 4));
            push(&mut store, node, e[5]);
            assert_eq!(word(at, PTR), run);
            assert_eq!(items(node), [e[0], e[5]]);
        }
    }

    #[test]
    fn a_full_run_of_one_grows_to_two() {
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::build(&mut store, &mut trie);
        let e = elements(&core);
        let node = build(&mut store, core.array_, &e[..1]);
        // SAFETY: as above.
        unsafe {
            push(&mut store, node, e[1]);
            assert_eq!(word(dyad::value(node), CAPACITY), 2);
            assert_eq!(items(node), &e[..2]);
        }
    }

    #[test]
    fn the_readers_read_a_static_array_s_two_words() {
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::build(&mut store, &mut trie);
        let e = elements(&core);
        let mut words = [0u8; STATIC_EXTENT.size_bytes as usize];
        // SAFETY: `words` is a static array's two words, its run `e`, which outlives the read.
        unsafe {
            set(words.as_mut_ptr(), PTR, e.as_ptr() as u64);
            set(words.as_mut_ptr(), SIZE, e.len() as u64);
            assert_eq!(items_at(words.as_ptr()), e);
        }
    }

    #[test]
    #[should_panic(expected = "only a growing array is pushed onto")]
    fn a_node_of_no_growing_array_is_refused() {
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::build(&mut store, &mut trie);
        // SAFETY: both are nodes of the store, and `push` turns the first away before it writes.
        unsafe { push(&mut store, core.scope, core.void_) };
    }
}
