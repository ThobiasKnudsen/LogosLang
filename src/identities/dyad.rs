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

/// Whether the type nodes `a` and `b` are one type: the name a type is built for may hold a dyad
/// of its own over the record of the type, so the record is what is compared.
///
/// # Safety
/// `a` and `b` must be valid dyads from the store.
pub(crate) unsafe fn shares_record(a: DyadPtr, b: DyadPtr) -> bool {
    !head(a).is_null() && head(a) == head(b)
}

/// Whether `p` is `?`: the one dyad of it, or a type its `parse` left without building it, so what
/// kept that type meanwhile, as `type_mint` does under its contents, holds no type there.
///
/// # Safety
/// `p` must be null or a dyad from the store.
pub(crate) unsafe fn is_unknown(types: &Core, p: DyadPtr) -> bool {
    p == types.unknown
        || (!p.is_null() && ty(p) == types.type_ && !head(p).is_null() && meta::given_up(p))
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
/// node, its type: `x := mut i32 5`; the binding holds none‹ [[R381]]). Each side is the node
/// [`stands_for`] gives; a name laid out in a frame that stays one is read by its declared type
/// from the bytes `place` finds for it, and `place`'s error is the read's. Against `?`, each side
/// is what [`Core::through`] gives, so no frame is read (›`?` is one value, the unknown;
/// `key := T` declares without a value, and `key := T ?` is refused‹ [[R103]]).
///
/// # Safety
/// `l` and `r` must each be null or a dyad from the store, a node a `dyad` holds as much as a type;
/// `place` must give the address of the bytes of the name laid out in a frame it is given.
pub unsafe fn read_the_same<E>(
    types: &Core,
    l: DyadPtr,
    r: DyadPtr,
    place: impl Fn(DyadPtr) -> Result<*const u8, E>,
) -> Result<bool, E> {
    let (l, r) = (super::gate::under(l), super::gate::under(r));
    if l == r {
        return Ok(true);
    }
    if l.is_null() || r.is_null() {
        return Ok(false);
    }
    let as_it_stands = |p: DyadPtr| super::gate::under(types.through(p));
    let l_unknown = is_unknown(types, as_it_stands(l));
    let r_unknown = is_unknown(types, as_it_stands(r));
    if l_unknown || r_unknown {
        return Ok(l_unknown && r_unknown);
    }
    let (l, l_framed) = stands_for(types, l, &place)?;
    let (r, r_framed) = stands_for(types, r, &place)?;
    if l == r {
        return Ok(true);
    }
    if l.is_null() || r.is_null() {
        return Ok(false);
    }
    let t = read_type(l, l_framed);
    if t != read_type(r, r_framed) {
        return Ok(false);
    }
    let layout = match l_framed.or(r_framed) {
        Some((_, layout)) => layout,
        None => super::read::place_layout(types, t),
    };
    Ok(match value_read(l, l_framed.is_some(), t, layout, &place)? {
        Some(bytes) => value_read(r, r_framed.is_some(), t, layout, &place)? == Some(bytes),
        None => false,
    })
}

/// What [`read_the_same`] reads of the node `p` alone: the node `p` stands for, the type word its
/// value is read by, and that value's bytes, `None` where the node equals only itself. Two nodes
/// that read the same give one type word and the same bytes, or one node.
///
/// # Safety
/// As [`read_the_same`]; `p` must be a dyad from the store.
pub(super) unsafe fn what_is_read<'a, E>(
    types: &Core,
    p: DyadPtr,
    place: impl Fn(DyadPtr) -> Result<*const u8, E>,
) -> Result<(DyadPtr, DyadPtr, Option<&'a [u8]>), E> {
    let p = super::gate::under(p);
    if is_unknown(types, super::gate::under(types.through(p))) {
        return Ok((types.unknown, types.unknown, None));
    }
    let (p, framed) = stands_for(types, p, &place)?;
    if p.is_null() {
        return Ok((p, p, None));
    }
    let t = read_type(p, framed);
    let layout = match framed {
        Some((_, layout)) => layout,
        None => super::read::place_layout(types, t),
    };
    Ok((p, t, value_read(p, framed.is_some(), t, layout, &place)?))
}

/// A name laid out in a frame, as `==` reads it: its [`Core::storage_type`] and the
/// [`place_layout`](super::read::place_layout) of that type.
type Framed = (DyadPtr, Option<(super::read::Read, usize)>);

/// The node `p` stands for under `==`: a name laid out in a frame whose place holds a node, a
/// type, a text or a `fn`, is the node it holds, read as that node is where no frame holds it, and
/// any other such name, an empty one included, is itself, with its [`Framed`]; any other node is
/// what [`Core::through`] gives, a name the node it names (›Reading a path runs nothing‹ [[R273]]).
///
/// # Safety
/// As [`read_the_same`]; `p` must be a dyad from the store.
unsafe fn stands_for<E>(
    types: &Core,
    p: DyadPtr,
    place: &impl Fn(DyadPtr) -> Result<*const u8, E>,
) -> Result<(DyadPtr, Option<Framed>), E> {
    use super::read::{place_layout, Read};
    let Some(declared) = types.storage_type(p) else {
        return Ok((super::gate::under(types.through(p)), None));
    };
    let layout = place_layout(types, declared);
    // A `dyad`'s place holds the node it views, compared by its address: stand-in for #696.
    if let Some((Read::Container(k), _)) = layout {
        if k != types.dyad_ {
            let held = place(p)?.cast::<DyadPtr>().read();
            if !held.is_null() {
                return Ok((super::gate::under(held), None));
            }
        }
    }
    Ok((p, Some((declared, layout))))
}

/// The type word `p`'s value is read by: a name laid out in a frame its declared type, read
/// through its top gate node; any other node its own type word.
///
/// # Safety
/// `p` must be a dyad from the store and `framed` what [`stands_for`] gave for it.
unsafe fn read_type(p: DyadPtr, framed: Option<Framed>) -> DyadPtr {
    framed.map_or_else(|| ty(p), |(t, _)| super::gate::under(t))
}

/// The bytes of `p`'s value that `==` reads, as its type `t` lays them out, where they lie: a name
/// laid out in a frame the bytes of its place, where `place` finds them, an empty place's zero
/// word included; any other node the bytes after its type word. An operation's or a declaration's
/// node its operand words, each node they hold by its address; a type's node the record it holds,
/// and a `dyad`'s the node it views; any other node the bytes a place of its type takes. `None`
/// where the value is the node's own address (a text, a `fn`), holds no node yet, or its type lays
/// out no place, so the node equals only itself.
///
/// # Safety
/// As [`read_the_same`]; `p` must be a dyad from the store, `framed` whether it is a name laid
/// out in a frame, `t` its [`read_type`], and `layout` the
/// [`place_layout`](super::read::place_layout) of `t`.
unsafe fn value_read<'a, E>(
    p: DyadPtr,
    framed: bool,
    t: DyadPtr,
    layout: Option<(super::read::Read, usize)>,
    place: &impl Fn(DyadPtr) -> Result<*const u8, E>,
) -> Result<Option<&'a [u8]>, E> {
    use super::read::Read;
    let at = if framed { place(p)? } else { value(p).cast_const() };
    let origin = super::mint::origin(t);
    let len = if meta::kind_of(origin) == Some(meta::TUPLE_TAG) {
        meta::node_words_of(origin) * std::mem::size_of::<DyadPtr>()
    } else {
        match layout {
            Some((Read::Container(k), len))
                if framed
                    || (matches!(meta::kind_of(k), Some(meta::TYPEREC_TAG | meta::DYAD_TAG))
                        && !at.cast::<*const u8>().read().is_null()) =>
            {
                len
            }
            Some((Read::Container(_), _)) | None => return Ok(None),
            Some((_, len)) => len,
        }
    };
    Ok(Some(std::slice::from_raw_parts(at, len)))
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
