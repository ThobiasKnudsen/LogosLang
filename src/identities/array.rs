// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! `array`: where Rust lays out an array's words (›An array expression is a node of `array`, and
//! its run makes the value‹ [[R224]]). A static array is `[ptr | size]`; a growing one adds
//! `capacity`, so every reader here reads either form. The seed's own arrays of `dyad@` are the
//! growing form, each node holding the three words as its value, and only they grow.

use cranelift_codegen::ir::Value;

use crate::compile::{CompileError, Lowerer};
use crate::dyad::DyadPtr;
use crate::run::{RunError, Runtime};
use crate::store::Store;

use super::callable::{self, Callables};
use super::place::{At, Placed};
use super::{meta, Core, Cx, Operand};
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

/// The read of an element of an array of nodes, `[array, index, op, output_type]`: what `a[k]`
/// builds where the parse cannot give the element itself, run where it stands.
#[derive(Debug, Clone, Copy)]
pub struct ElementIds {
    pub read: DyadPtr,
    pub read_leaf: DyadPtr,
}

/// Never spelled: `[` builds it after an array of nodes.
pub(super) fn register_element(cx: &mut Cx, cs: &Callables) -> ElementIds {
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        crate::parse::Assoc::Left,
        &["array", "index", "op", "output_type"],
        &["array", "index"],
    );
    let read = cx.store.alloc_head(cx.type_, record);
    cx.lower.insert(read, lower_element);
    cx.placings.insert(read, place_element);
    let read_leaf = callable::mint_native(cx.store, cs.callable, run_element, cs.seed_native);
    ElementIds { read, read_leaf }
}

/// `array[index]`, `array` giving the address of an array node and `index` an integer, read
/// when it runs and giving the element's address (›`a[k]` is an application, exactly as
/// `a(k)`‹ [[R227]]).
pub(crate) fn build_element(
    store: &mut Store,
    types: &Core,
    array: DyadPtr,
    index: DyadPtr,
) -> Result<DyadPtr, RunError> {
    let output = super::pointer::at_dyad(store, types)?;
    Ok(store.alloc_words(types.element.read, &[array, index, types.element.read_leaf, output]))
}

/// Whether `node` is an element read [`build_element`] made.
///
/// # Safety
/// `node` must be a dyad from the store.
pub(crate) unsafe fn is_element_read(types: &Core, node: DyadPtr) -> bool {
    dyad::ty(node) == types.element.read
}

/// The element of the array node `node` at `index`, the word an index gives, `signed` where its
/// type is a signed integer: the read's bounds check, an index at or past the size, or a negative
/// one, raising `error.index_out_of_range` as `at` and `at_signed` do.
///
/// # Safety
/// `node` must be an array node as [`build`] lays it out.
pub(crate) unsafe fn element(node: DyadPtr, index: i64, signed: bool) -> Result<DyadPtr, RunError> {
    let at = (!signed || index >= 0).then(|| usize::try_from(index as u64).ok()).flatten();
    if let Some(&item) = at.and_then(|k| items(node).get(k)) {
        return Ok(item);
    }
    let message = if signed {
        "the index is negative or at or past the array's size"
    } else {
        "the index is at or past the array's size"
    };
    Err(RunError::Raised(Box::new(("error.index_out_of_range".into(), message.into()))))
}

/// What `index` is as the index of an element read: `Some(signed)` for a value of an integer
/// type, `None` for any other.
///
/// # Safety
/// `index` must be a reduced dyad from the store.
pub(crate) unsafe fn index_sign(types: &Core, index: DyadPtr) -> Option<bool> {
    match super::operand_of(types, index) {
        Operand::Concrete(t) => {
            let nt = super::numtype::of_type_node(t);
            (!nt.is_float()).then_some(nt.is_signed_int())
        }
        _ => None,
    }
}

fn run_element(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is an element read `build_element` made, its array giving an array node's
    // address.
    unsafe {
        let ops = dyad::value(node) as *const DyadPtr;
        let array = rt.run(*ops)? as DyadPtr;
        let index = rt.run(*ops.add(1))?;
        if array.is_null() {
            return Err(RunError::NullPointer);
        }
        let signed = index_sign(rt.types(), *ops.add(1)) == Some(true);
        element(array, index, signed).map(|item| item as i64)
    }
}

/// Placed whole, an element read is the node it reaches (›Reading a path runs nothing‹ [[R273]]);
/// an operand of any other node reads the element when that node runs.
///
/// # Safety
/// `node` must be a node from [`build_element`].
unsafe fn place_element(rt: &mut Runtime, node: DyadPtr, at: At) -> Result<Placed, RunError> {
    if !at.is_whole() {
        return super::place::by_operands(rt, node, at);
    }
    Ok(Placed::new(move |rt| {
        let element = rt.run(node)? as usize as DyadPtr;
        Ok(super::dyad_place::as_reached(rt, super::gate::value_under(element)))
    }))
}

fn lower_element(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: as `run_element`.
    unsafe {
        let ops = dyad::value(node) as *const DyadPtr;
        let (array, index) = (*ops, *ops.add(1));
        let lowered = lw.lower(array)?;
        let array_word = lw.container(array, lowered);
        let lowered = lw.lower(index)?;
        let index_word = lw.container(index, lowered);
        let signed = lw.const_i64(i64::from(index_sign(lw.types(), index) == Some(true)));
        let entry = compiled_element as *const () as usize;
        lw.call_seed(entry, &[array_word, index_word, signed])
    }
}

/// # Safety
/// Called only by compiled code, with its context, `array` an array node's address or null, and
/// `signed` 0 or 1.
unsafe extern "C" fn compiled_element(
    ctx: *mut crate::run::Context,
    array: DyadPtr,
    index: i64,
    signed: i64,
) -> i64 {
    crate::run::interpret_step(ctx, |_| {
        if array.is_null() {
            return Err(RunError::NullPointer);
        }
        // SAFETY: the caller's contract.
        unsafe { element(array, index, signed != 0) }.map(|item| item as i64)
    })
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
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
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
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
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
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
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
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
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
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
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
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
        // SAFETY: both are nodes of the store, and `push` turns the first away before it writes.
        unsafe { push(&mut store, core.scope, core.void_) };
    }
}
