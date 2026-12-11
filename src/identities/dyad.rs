// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The node: one block, its type word first and its value bytes after it, its identity
//! its address. `dyad` is also the spelled type whose constructor builds a node,
//! `dyad (value)`. DESIGN ›A dyad is a type and a value: one block, the type word
//! first, and its identity is its address‹.

use super::{meta, Cx};
use crate::Core;

/// The block's first word; the value bytes follow it, laid out as the type says.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Dyad {
    pub(crate) ty: DyadPtr,
}

/// A node's handle; its address is its identity.
pub type DyadPtr = *mut Dyad;

/// Where a node's value bytes begin, for compiled code reading a node.
pub const PAYLOAD_OFFSET: i64 = std::mem::size_of::<Dyad>() as i64;

/// The readers of the block's layout; nothing outside this file spells it.
///
/// # Safety
/// `p` must be a valid dyad from the store.
pub unsafe fn ty(p: DyadPtr) -> DyadPtr {
    (*p).ty
}

/// The value bytes, right after the type word.
///
/// # Safety
/// As [`ty`].
pub unsafe fn value(p: DyadPtr) -> *mut u8 {
    (p as *mut u8).add(std::mem::size_of::<Dyad>())
}

/// The one address a head node holds: a type's record, another node, a table.
///
/// # Safety
/// As [`ty`]; `p` must be a node built by `Store::alloc_head` or `alloc_leaf`.
pub unsafe fn head(p: DyadPtr) -> *mut u8 {
    *(value(p) as *const *mut u8)
}

/// # Safety
/// As [`head`].
pub unsafe fn set_head(p: DyadPtr, v: *mut u8) {
    *(value(p) as *mut *mut u8) = v;
}

/// # Safety
/// As [`ty`].
pub unsafe fn set_ty(p: DyadPtr, t: DyadPtr) {
    (*p).ty = t;
}

/// Whether two nodes read the same, which is what `==` of two nodes asks, two types among them:
/// one dyad, or two dyads whose type word and value are the same, as two names of one mint are
/// (›Every type is minted by its contents through `type_mints`; the name that holds a
/// `type ( … )` gives it its identity‹ [[R383]], ›Reading a path runs nothing‹ [[R273]]), each
/// read through its top gate node only, `mut i32` as `i32` (›A type's attributes are one relation
/// node, its type: `x := mut i32 5`; the binding holds none‹ [[R381]]).
///
/// # Safety
/// `l` and `r` must each be null or a dyad from the store, a node a `dyad` holds as much as a type.
pub unsafe fn read_the_same(types: &Core, l: DyadPtr, r: DyadPtr) -> bool {
    let (l, r) = (super::gate::under(l), super::gate::under(r));
    l == r
        || (!l.is_null()
            && !r.is_null()
            && ty(l) == ty(r)
            && value_read(types, l).is_some_and(|bytes| Some(bytes) == value_read(types, r)))
}

/// The bytes of `p`'s value that `==` reads, as its type lays them out: an operation's or a
/// declaration's node its operand words, each node they hold by its address; a type's node the
/// record it holds, and a `dyad`'s the node it views; any other node the bytes a place of its type
/// takes. `None` where the value is the node's own address (a text, a `fn`), holds no node yet, or
/// its type lays out no place, so the node equals only itself.
///
/// # Safety
/// `p` must be a dyad from the store.
unsafe fn value_read<'a>(types: &Core, p: DyadPtr) -> Option<&'a [u8]> {
    use super::read::{place_layout, Read};
    let origin = super::mint::origin(ty(p));
    let len = if meta::kind_of(origin) == Some(meta::TUPLE_TAG) {
        meta::node_words_of(origin) * std::mem::size_of::<DyadPtr>()
    } else {
        match place_layout(types, ty(p))? {
            (Read::Container(t), len)
                if matches!(meta::kind_of(t), Some(meta::TYPEREC_TAG | meta::DYAD_TAG))
                    && !head(p).is_null() =>
            {
                len
            }
            (Read::Container(_), _) => return None,
            (_, len) => len,
        }
    };
    Some(std::slice::from_raw_parts(value(p), len))
}

/// In the one rank, as a type a program writes before a value, so `dyad mut i32 5` takes the
/// `mut i32 5` built before it, and `dyad` alone is the type.
pub(super) fn register(cx: &mut Cx) -> DyadPtr {
    let record = meta::value_type_record(cx.store, meta::DYAD_TAG);
    let id = cx.store.alloc_head(cx.type_, record);
    cx.declare("dyad", id);
    cx.metas.insert(id, |p, _id, tape| p.construct_dyad(tape));
    id
}
