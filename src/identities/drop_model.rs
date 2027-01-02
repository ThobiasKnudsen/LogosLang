// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The drop model: `alloc`, `own`, `move`, `free`, `defer`, and what a scope's end runs,
//! one mechanism in one file. `alloc n of T v` yields `@T!`: an owning `@T` to the first of n
//! cells (a pointer type with a non-null destructor), or the error `error.out_of_memory`;
//! `alloc n` gives an `@u8` over n bytes the same way. A
//! name bound to a value with a teardown is held by its scope, whose end runs the teardown
//! read off the place's type (DESIGN ›A value's teardown runs where its life ends‹).
//! `alloc` and the end of a block a place holds keep a function interpreted.

use crate::Core;
use cranelift_codegen::ir::{types, Value};

use super::callable::{self, Callables};
use super::numtype;
use super::{meta, Cx};
use crate::compile::{CompileError, Lowerer};
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::parse::{Assoc, ParseError, Taken};
use crate::run::{RunError, Runtime};
use crate::store::Store;
use std::ops::RangeInclusive;

/// `alloc` is `[count, init]` under its mint for `[count's type, pointee]`; `init` is null in
/// the byte form and for `T ?`.
const ALLOC_COUNT: usize = 0;
const ALLOC_INIT: usize = 1;
/// `move` is `[place]`, `free` `[place, pointee, op]`.
const TEARDOWN_PLACE: usize = 0;
const TEARDOWN_POINTEE: usize = 1;
/// `defer` is `[inner, op, held]`, `held` as [`super::scope::plans_at`] keeps it.
const DEFER_INNER: usize = 0;
const DEFER_HELD: usize = 2;

pub(super) struct DropModel {
    pub alloc_: DyadPtr,
    pub own_: DyadPtr,
    pub move_: DyadPtr,
    pub free_: DyadPtr,
    pub defer_: DyadPtr,
    /// The type of a scope's exit items; never spelled.
    pub exit_item: DyadPtr,
    /// The type of an `=`'s right side over a place that holds; never spelled.
    pub displace_: DyadPtr,
    pub displace_leaf: DyadPtr,
    /// The type of a call's argument the call holds; never spelled.
    pub hold_: DyadPtr,
    pub hold_leaf: DyadPtr,
    /// The word between `alloc`'s count and its value; constructs nothing itself.
    pub of_: DyadPtr,
    /// The owning pointer's stored destructor.
    pub teardown_leaf: DyadPtr,
    pub move_leaf: DyadPtr,
    pub free_leaf: DyadPtr,
    pub alloc_leaf: DyadPtr,
    pub defer_leaf: DyadPtr,
    pub held_free_leaf: DyadPtr,
    pub instance_free_leaf: DyadPtr,
    pub field_free_leaf: DyadPtr,
    pub value_release_leaf: DyadPtr,
}

pub(super) fn register(cx: &mut Cx, cs: &Callables) -> DropModel {
    // The owning pointer's destructor slot points at it; `free` reaches it through the slot.
    let teardown_leaf = callable::mint_native(cx.store, cs.callable, run_teardown, cs.seed_native);

    let sides = &["lhs", "rhs"];
    let record = meta::token_record(cx, meta::prec::INERT, crate::parse::Assoc::Left, sides);
    let of_ = cx.store.alloc_head(cx.type_, record);
    cx.declare("of", of_);

    let roles = &["count", "init"];
    let alloc_ = keyword(cx, "alloc", meta::prec::ONE_RANK, roles, roles, |p, _id, tape| {
        let of_ = p.types().of_;
        if p.marker_right(tape, of_) {
            return Err(ParseError::MissingOperand);
        }
        let at = tape.at(0).map_or(0, |word| word.start);
        let count = p.take_right(tape)?;
        let types = p.types();
        let (gates, init) = if p.marker_right(tape, of_) {
            tape.remove(1);
            p.build_right_side(tape)?;
            let init = p.take_right(tape)?;
            // The gates a gate word wrote on the value gate the type the pointer points at.
            // SAFETY: `init` is a reduced dyad just parsed.
            match unsafe { super::gate::value_parts(init) } {
                Some((init, gates)) => (gates, Some(init)),
                None => (super::gate::Gates::NONE, Some(init)),
            }
        } else {
            (super::gate::Gates::NONE, None)
        };
        let node = build_alloc(p.store(), types, count, init, gates)?;
        p.note_effect();
        // `alloc` gives `@T!` (›There is no bare `error «…»`; `abort «…»` stops the program;
        // `alloc` returns `@T!`‹ [[R145]]).
        // SAFETY: `node` is the `alloc` node just built.
        let fallible = p.fallible_of(unsafe { super::read::output_type(types, node) }, at)?;
        // SAFETY: `fallible` is a `T!`, a union of two member holes.
        let node = unsafe {
            let (value, err) = super::union::fallible_members(types, fallible)
                .expect("a `T!` has a `value` and an `err`");
            super::error::build_refusable(p.store(), types, node, [fallible, value, err])
        };
        tape.place(node);
        Ok(crate::parse::Constructed::Placed)
    });
    cx.choosers.insert(alloc_, choose_alloc);
    let alloc_leaf = callable::mint_native(cx.store, cs.callable, run_alloc, cs.seed_native);

    // `own` stands only in a type position, `own @T ?`, `-> own @T` or `@ own @T`: the word makes
    // the hole, the function's result or what the `@` points at an owning one.
    let own_ = super::gate::word(cx, "own");
    // SAFETY: `own_` carries the record `gate::word` built.
    unsafe { super::meta::mark_copy_keeps(own_) };
    cx.metas.insert(own_, |p, _id, tape| {
        if !p.finds_right_side(tape) {
            return Ok(crate::parse::Constructed::Decline);
        }
        let Some(&hole) = tape.at(1) else {
            return Err(ParseError::MissingOperand);
        };
        if !hole.hole {
            if !p.in_type_position() {
                return Err(ParseError::OwnOutsideType);
            }
            tape.remove(1);
            let types = p.types();
            // SAFETY: the cell's value is the type just read after `own`, from the store.
            let owned = unsafe { own_type(p.store(), types, hole.value(types)) }?;
            tape.place(owned);
            return Ok(crate::parse::Constructed::Placed);
        }
        tape.remove(1);
        let value = hole.value(p.types());
        own_hole(p, value)?;
        tape.place(value);
        tape.at_mut(0).expect("placed above").hole = true;
        Ok(crate::parse::Constructed::Placed)
    });

    let move_ = keyword(cx, "move", meta::prec::ENDS, &["place"], &["place"], |p, _id, tape| {
        let at = tape.at(1).map(|cell| cell.start);
        let (place, ended) = match p.place_operand_cell(tape, 1, true)? {
            Taken::Place(place, ended) => (place, ended),
            Taken::Value(_, at) | Taken::Hole(at) => {
                return Err(p.fail_at(at, ParseError::MoveOfValue))
            }
        };
        let types = p.types();
        // A field or cell moves only what it owns: stand-in for #66.
        let name = ended.as_ref().filter(|e| e.is_name());
        let block = p.own_block_field(place);
        // SAFETY: `place` is a resolved dyad from the store, and `name` holds the binding the
        // resolver returned for it.
        let (owner, borrows) = unsafe { ownership(p, place, name, block.is_some()) };
        if borrows {
            return Err(ParseError::MoveOfBorrow);
        }
        if !owner && name.is_none() {
            return Err(ParseError::MoveOfUnownedPath);
        }
        if let (Some(field), Some(at)) = (block, at) {
            p.note_block_move(field, at);
        }
        // SAFETY: as above.
        let node = unsafe {
            p.note_memory_left(place);
            build_move(p.store(), types, place)
        }
        .map_err(ParseError::Run)?;
        tape.place(node);
        if let Some(ended) = ended {
            p.mark_dead(ended, node);
        }
        Ok(crate::parse::Constructed::Placed)
    });
    cx.lower.insert(move_, lower_move);
    cx.choosers.insert(move_, choose_move);
    cx.placings.insert(move_, super::place::place_move);
    let move_leaf = callable::mint_native(cx.store, cs.callable, run_move, cs.seed_native);
    // SAFETY: both carry the records `keyword` built, which name each.
    unsafe {
        meta::mark_own(alloc_);
        meta::install_takes(alloc_, &["init"]);
        meta::mark_own(move_);
        meta::install_place_slot(move_, "place");
    }

    let free_ = keyword(
        cx,
        "free",
        meta::prec::ONE_RANK,
        &["place", "pointee", "op"],
        &["place"],
        |p, _id, tape| {
            let node = free_operand(p, tape, FreeSpelling::Word)?;
            tape.place(node);
            Ok(crate::parse::Constructed::Placed)
        },
    );
    cx.lower.insert(free_, lower_free);
    // SAFETY: `free_` carries the record `keyword` built, which names `place`.
    unsafe {
        meta::install_place_slot(free_, "place");
        meta::install_takes(free_, &["place"]);
    }
    let free_leaf = callable::mint_native(cx.store, cs.callable, run_free, cs.seed_native);

    // Its run native is a no-op: a scope's end runs the inner, never the defer node.
    let defer_ = keyword(
        cx,
        "defer",
        meta::prec::READER,
        &["inner", "op", "held"],
        &["inner"],
        |p, _, tape| {
            if !p.finds_right_side(tape) {
                return Ok(crate::parse::Constructed::Decline);
            }
            let inner = p.parse_deferred()?;
            let types = p.types();
            let node = build_defer(p.store(), types, inner);
            tape.place(node);
            Ok(crate::parse::Constructed::Placed)
        },
    );
    let defer_leaf = callable::mint_native(cx.store, cs.callable, run_defer_noop, cs.seed_native);

    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        Assoc::Left,
        &["what", "from", "end", "op"],
        &["what"],
    );
    let exit_item = cx.store.alloc_head(cx.type_, record);
    // SAFETY: `exit_item` carries the record just built, whose roles name `what`.
    unsafe { meta::install_place_slot(exit_item, "what") };

    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        Assoc::Left,
        &["value", "free", "op", "output_type"],
        &["value"],
    );
    let displace_ = cx.store.alloc_head(cx.type_, record);
    // SAFETY: `displace_` carries the record just built, whose roles name `value`.
    unsafe { meta::install_hands_on(displace_, &["value"], &[]) };
    cx.lower.insert(displace_, lower_displace);
    let displace_leaf = callable::mint_native(cx.store, cs.callable, run_displace, cs.seed_native);

    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        Assoc::Left,
        &["value", "op", "output_type"],
        &["value"],
    );
    let hold_ = cx.store.alloc_head(cx.type_, record);
    // SAFETY: as above.
    unsafe { meta::install_takes(hold_, &["value"]) };
    cx.lower.insert(hold_, lower_hold);
    cx.placings.insert(hold_, place_hold);
    let hold_leaf = callable::mint_native(cx.store, cs.callable, run_hold, cs.seed_native);

    let held_free_leaf =
        callable::mint_native(cx.store, cs.callable, run_held_free, cs.seed_native);
    let instance_free_leaf =
        callable::mint_native(cx.store, cs.callable, run_instance_free, cs.seed_native);
    let field_free_leaf =
        callable::mint_native(cx.store, cs.callable, run_field_free, cs.seed_native);
    let value_release_leaf =
        callable::mint_native(cx.store, cs.callable, run_value_release, cs.seed_native);

    DropModel {
        alloc_,
        own_,
        move_,
        free_,
        defer_,
        exit_item,
        displace_,
        displace_leaf,
        hold_,
        hold_leaf,
        of_,
        teardown_leaf,
        move_leaf,
        free_leaf,
        alloc_leaf,
        defer_leaf,
        held_free_leaf,
        instance_free_leaf,
        field_free_leaf,
        value_release_leaf,
    }
}

pub(super) fn keyword(
    cx: &mut Cx,
    spelling: &str,
    parse_rank: f64,
    roles: &[&str],
    fields: &[&str],
    construct: crate::parse::ConstructFn,
) -> DyadPtr {
    let record = meta::operand_record(cx, meta::TUPLE_TAG, parse_rank, Assoc::Right, roles, fields);
    let id = cx.store.alloc_head(cx.type_, record);
    cx.declare(spelling, id);
    cx.metas.insert(id, construct);
    id
}

/// A block is `[byte count as u64, pad][cells…]`, the header `HEADER` bytes and the
/// block aligned to it, which is at or above every scalar width: the span's size lives
/// before its first cell, where `free` reads it back.
const HEADER: usize = 16;

fn block_layout(total: usize) -> Option<std::alloc::Layout> {
    std::alloc::Layout::from_size_align(HEADER.checked_add(total)?, HEADER).ok()
}

/// Null when the allocator refuses; the cells start zeroed.
///
/// # Safety
/// The block is freed exactly once by `heap_free` with the returned address.
pub(crate) unsafe fn heap_alloc(total: usize) -> *mut u8 {
    let Some(layout) = block_layout(total) else {
        return std::ptr::null_mut();
    };
    let base = std::alloc::alloc_zeroed(layout);
    if base.is_null() {
        return base;
    }
    (base as *mut u64).write(total as u64);
    base.add(HEADER)
}

/// The byte count of the block at `ptr`, as `heap_alloc` was given it.
///
/// # Safety
/// `ptr` must be a live address from `heap_alloc`.
pub(crate) unsafe fn block_size(ptr: *mut u8) -> usize {
    (ptr.sub(HEADER) as *const u64).read() as usize
}

/// # Safety
/// `ptr` must be a live address from `heap_alloc`.
pub(crate) unsafe fn heap_free(ptr: *mut u8) {
    let layout = block_layout(block_size(ptr)).expect("a live block was laid out once already");
    std::alloc::dealloc(ptr.sub(HEADER), layout);
}

/// The pointee is the value's own type (`alloc 2 of i32 5` allocates two `i32`), `u8` with
/// no value; the count must be an integer, a plain number landing in `u64` (›Explicit heap:
/// `alloc n` and `alloc n of T v`‹ [[R56]]). Each cell is the place the value is copied into, as
/// a declaration's is; a value no place holds whole is rejected. `gates`, the gate words written
/// after `of`, gate the type the pointer points at: `alloc 1 of mut i32 5` is a `@ mut i32`
/// (›A pointer points at a gated type: `&a` of a `mut i32` is `@ mut i32`, and `mut` before a
/// pointer gates the pointer itself‹ [[R382]]).
pub(super) fn build_alloc(
    store: &mut Store,
    types: &Core,
    count: DyadPtr,
    init: Option<DyadPtr>,
    gates: super::gate::Gates,
) -> Result<DyadPtr, ParseError> {
    use crate::identities::Operand;
    // SAFETY: `count` and `init` are reduced dyads just parsed.
    let count = unsafe {
        let count = crate::identities::land_rational(
            store,
            types,
            count,
            types.numtypes[numtype::NumType::U64 as usize],
        )?;
        match crate::identities::operand_of(types, count) {
            Operand::Concrete(nt) if !nt.is_float() => count,
            _ => return Err(ParseError::UnsupportedOperands),
        }
    };
    let pointee = match init {
        None => types.numtypes[numtype::NumType::U8 as usize],
        // SAFETY: as above.
        Some(init) if unsafe { types.is_hole(init) } => unsafe { super::hole::type_in(init) },
        Some(init) => {
            // SAFETY: as above.
            unsafe { crate::identities::copy_place(store, types, init) }
                .map_err(ParseError::Run)?
                .ok_or(ParseError::UnsupportedOperands)?
                .0
        }
    };
    // `T ?`, the valueless marker, names the cells' type and fills them with nothing.
    // SAFETY: `init` is a reduced dyad just parsed.
    let init = init.filter(|&i| unsafe { !types.is_hole(i) }).unwrap_or(std::ptr::null_mut());
    // The first cell takes a copy of a named owner, as a name's place does.
    // SAFETY: `init` is null or a reduced dyad of `pointee`'s type; `pointee` a type node.
    let init = unsafe {
        if init.is_null() {
            init
        } else if super::read::type_under(types, pointee) == Some(types.dyad_) {
            super::dyad_place::land(store, types, init, super::dyad_place::Holder::Owner)?
        } else {
            super::copy::taken(store, types, init).map_err(ParseError::Run)?
        }
    };
    // SAFETY: `count` is a reduced dyad and `pointee` a type node, both from the store.
    unsafe {
        let pointee = super::gate::gated(store, types, gates, pointee).map_err(ParseError::Run)?;
        let key = [super::read::output_type(types, count), pointee];
        super::mint::node(store, types, types.alloc_, &key, &[count, init])
    }
}

/// What `alloc`'s mint over the field types `key`, the count's and the pointee, gives back and
/// runs: the owning pointer to the places of `pointee` it makes; stand-in for #462.
///
/// # Safety
/// `key` must hold type nodes from the store.
unsafe fn choose_alloc(
    store: &mut Store,
    types: &Core,
    key: &[DyadPtr],
) -> Result<Option<super::mint::Made>, RunError> {
    let &[_, pointee] = key else {
        return Ok(None);
    };
    let cell = super::pointer::place_type(store, types, pointee)?;
    let output_type = super::pointer::make_owning_pointer_type(store, types, cell)?;
    Ok(Some(super::mint::Made { output_type, op: types.ops.alloc_ }))
}

/// What `move`'s mint over the field type `key` gives back, that type, and runs;
/// stand-in for #462.
///
/// # Safety
/// `key` must hold a type node from the store.
unsafe fn choose_move(
    _: &mut Store,
    types: &Core,
    key: &[DyadPtr],
) -> Result<Option<super::mint::Made>, RunError> {
    let &[t] = key else {
        return Ok(None);
    };
    Ok(Some(super::mint::Made { output_type: t, op: types.ops.move_ }))
}

/// A `free` gives nothing a program reads; the word it runs to is 1 where a `free` body ran, else 0,
/// which [`store_over`] reads.
fn free_node(store: &mut Store, types: &Core, slots: [DyadPtr; 3]) -> DyadPtr {
    store.alloc_words(types.free_, &slots)
}

/// `free` over an owning pointer reached through a field or cell: `[place, pointee, op]`.
///
/// # Safety
/// `place` must be a reduced dyad from the store whose type is an owning pointer type.
unsafe fn build_block_free(store: &mut Store, types: &Core, place: DyadPtr) -> DyadPtr {
    let pointee = numtype::pointee_of(super::read::output_type(types, place));
    free_node(store, types, [place, pointee, types.ops.free_])
}

/// A pointer type whose `destructor` slot is set, as opposed to a borrow or a plain
/// value. `place` must be a reduced dyad from the store.
pub(crate) fn is_owning_place(types: &Core, place: DyadPtr) -> bool {
    // SAFETY: `place` is a reduced dyad; its output type is null or a type node.
    unsafe {
        let ty = super::read::output_type(types, place);
        numtype::is_pointer_type(ty) && !meta::destructor_of(ty).is_null()
    }
}

/// Whether `holder`, a name, field or pointer a place is reached through, only borrows what it
/// reaches: a pointer that owns nothing, as one `&` made and a parameter without `own` hold, a
/// name holding a node without `own`, or a field holding a node it does not own
/// (`copy::field_needs_owner`). A plain record is its holder's own. DESIGN ›`move` is the act,
/// `own` the gate word, `free` the end‹.
///
/// # Safety
/// `holder` must be a reduced dyad from the store.
pub(crate) unsafe fn only_borrows(types: &Core, holder: DyadPtr) -> bool {
    use crate::binding::Binding;
    let named = dyad::ty(holder) == types.binding_;
    let ty = if named { types.type_of(holder) } else { super::read::output_type(types, holder) };
    if numtype::is_pointer_type(ty) {
        return meta::destructor_of(ty).is_null();
    }
    if !named || !meta::is_node_valued(ty) {
        return false;
    }
    if Binding::read(holder).is_field() {
        !super::copy::field_needs_owner(types, holder)
    } else {
        !Binding::read(holder).holds
    }
}

/// What a field path reaches its last field through: its name, then each field before the last.
fn path_holders(name: DyadPtr, path: &[DyadPtr]) -> impl Iterator<Item = DyadPtr> + '_ {
    let through = path.split_last().map_or(&[][..], |(_, through)| through);
    std::iter::once(name).chain(through.iter().copied())
}

/// Whether a field path's name, or a field on it before the last, [`only_borrows`] what it
/// reaches.
///
/// # Safety
/// `name` and `path` must be binding dyads from the store.
pub(crate) unsafe fn path_borrows(types: &Core, name: DyadPtr, path: &[DyadPtr]) -> bool {
    path_holders(name, path).any(|h| only_borrows(types, h))
}

/// The first holder on a field path whose type fills its own `free`, as the number of the
/// path's fields that lead to it, 0 for the name; `None` where none does. DESIGN ›`move` and
/// `free` take a field path too‹.
///
/// # Safety
/// As `path_borrows`.
pub(crate) unsafe fn freeing_holder(
    types: &Core,
    name: DyadPtr,
    path: &[DyadPtr],
) -> Option<usize> {
    path_holders(name, path).position(|h| {
        let ty = types.type_of(h);
        meta::is_record_type(ty) && !meta::instances_free_of(ty).is_null()
    })
}

/// `own @T ?`: the hole `?` built for a pointer type becomes a place of an owning pointer
/// type, what a field or name declared with it holds (›`move` is the act, `own` the gate word,
/// `free` the end‹ [[R58]]).
fn own_hole(p: &mut crate::parse::Parser, hole: DyadPtr) -> Result<(), ParseError> {
    let types = p.types();
    // SAFETY: `hole` is the place `?` just built; its type is a type node.
    unsafe {
        let ty = super::hole::declared_type(types.unknown, hole);
        let owning = own_type(p.store(), types, ty)?;
        // An `@dyad` hole points at places that each hold a dyad, as the cells of a `vec dyad`
        // are: stand-in for #1231.
        let cell = super::pointer::place_type(p.store(), types, numtype::gated_pointee_of(owning))
            .map_err(ParseError::Run)?;
        let owning = super::pointer::make_owning_pointer_type(p.store(), types, cell)
            .map_err(ParseError::Run)?;
        super::hole::set_type(hole, owning);
    }
    Ok(())
}

/// The owning `@T` that `own` makes of a plain pointer type, in a function's result (›Three
/// fail-closed ownership rules, and `-> own @T`‹ [[R62]]), after an `@` or before a hole;
/// `OwnNeedsPointer` for anything else: a type that is no pointer, one that fills `free`
/// included, an owning pointer type, or a value that is no type at all (`-> own 5`).
///
/// # Safety
/// `written` must be a reduced dyad from `store`.
pub(crate) unsafe fn own_type(
    store: &mut Store,
    types: &Core,
    written: DyadPtr,
) -> Result<DyadPtr, ParseError> {
    let ty = types.through(written);
    if meta::kind_of(ty) != Some(numtype::ADDR_TAG) || !meta::destructor_of(ty).is_null() {
        return Err(ParseError::OwnNeedsPointer);
    }
    super::pointer::make_owning_pointer_type(store, types, numtype::gated_pointee_of(ty))
        .map_err(ParseError::Run)
}

/// `move` of a place: `[place]` under `move`'s mint for the moved value's type, which it gives,
/// so the name that takes it learns whether it holds it. A `{ … }` value kept in its bytes moves
/// as their address, which the taker copies, or where its type has an end as a copy of them, its
/// place zeroed; any other value as the word its place holds, NULL there from then on.
///
/// # Safety
/// `place` must be a reduced dyad from the store.
pub(crate) unsafe fn build_move(
    store: &mut Store,
    types: &Core,
    place: DyadPtr,
) -> Result<DyadPtr, RunError> {
    let ty = super::read::output_type(types, place);
    let moved = super::mint::node_of_any(store, types, types.move_, &[ty], &[place])?;
    Ok(if super::this::in_bytes(types, ty) {
        super::by_copy::build_out(store, types, moved)
    } else {
        moved
    })
}

/// Whether ending `place` ends what it owns, and whether `name`, the name it is, only borrows a
/// value with an end, which only that value's owner ends, a parameter's included (›Holding is
/// decided at the binding site, parameters included‹ [[R61]]). `block`: `place` is a field the
/// `{ … }` being built owns.
///
/// # Safety
/// `place` must be a resolved dyad from the store, and `name` hold the binding the resolver
/// returned for it.
unsafe fn ownership(
    p: &crate::parse::Parser,
    place: DyadPtr,
    name: Option<&crate::parse::Ended>,
    block: bool,
) -> (bool, bool) {
    let types = p.types();
    let ends = teardown_of_type(types, super::read::output_type(types, place)) != Teardown::Nothing;
    let owner = name.is_some_and(|e| p.name_holds(e.binding))
        || p.is_owning_read(place)
        || is_owning_place(types, place)
        || is_held_entry(types, place)
        || block;
    (owner, !owner && ends && name.is_some())
}

/// How the end of a value is written.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum FreeSpelling {
    /// `x.free()`, its operand left of `.`.
    Member,
    /// The prefix `free x`, kept for a type name: stand-in for #384.
    Word,
}

/// `x.free()` and `free x`: ends the operand of `tape` and takes it off, and gives what runs its
/// teardown. A place gets [`build_place_free`]; a value no name holds runs, then ends as the
/// line's end would end it. `.free()` cannot end a name that only borrows a value with an end
/// (›`free` is a slot; `x.free()` runs it and ends `x`‹ [[R221]]), nor a name in a bare arm
/// (›Every identity has a `parse_rank`, and `(` works in two steps‹ [[R259]]). `free = …` never
/// reaches here: `=` constructs first and refuses the lone `free`.
pub(crate) fn free_operand(
    p: &mut crate::parse::Parser,
    tape: &mut crate::parse::ParsingTape,
    spelling: FreeSpelling,
) -> Result<DyadPtr, ParseError> {
    let member = spelling == FreeSpelling::Member;
    let k = if member { -1 } else { 1 };
    let Some(at) = tape.at(k).map(|cell| cell.start) else {
        return Err(ParseError::MissingOperand);
    };
    let (place, ended) = match p.place_operand_cell(tape, k, false)? {
        Taken::Place(place, ended) => (place, ended),
        Taken::Hole(at) => return Err(p.fail_at(at, ParseError::FreeOfHole)),
        Taken::Value(value, at) => {
            let types = p.types();
            // SAFETY: `value` is a reduced dyad from the store.
            unsafe { super::read::value_type(types, value) }.map_err(|e| p.fail_at(at, e))?;
            // SAFETY: as above.
            if unsafe { super::flow::dropped(types, value) }.is_err() {
                return Err(p.fail_at(at, ParseError::FreeOfFallible));
            }
            // SAFETY: as above.
            let ends = unsafe { teardown_of(types, value) } != Teardown::Nothing;
            // SAFETY: as above.
            return Ok(unsafe { build_value_free(p.store(), types, value, ends) });
        }
    };
    if member && ended.is_some() && p.in_bare_branch() {
        return Err(p.fail_at(at, ParseError::BareArmEnd));
    }
    let name = ended.as_ref().filter(|e| e.is_name());
    // The `T!` a name holds that `free` alone reads is thrown away unread.
    if name.is_some_and(|e| p.only_read_at(e.binding, at)) {
        return Err(p.fail_at(at, ParseError::FreeOfFallible));
    }
    // SAFETY: `place` is a resolved dyad from the store, and `name` holds the binding the resolver
    // returned for it.
    if member && unsafe { ownership(p, place, name, false) }.1 {
        return Err(p.fail_at(at, ParseError::FreeOfBorrow));
    }
    // SAFETY: as above.
    let holder = name.is_some_and(|e| unsafe { p.name_holds(e.binding) });
    // SAFETY: as above.
    let node = unsafe { build_place_free(p, place, holder) }?;
    if let Some(ended) = ended {
        p.mark_dead(ended, node);
    }
    Ok(node)
}

/// What `free` of the place runs: a name that holds its value (`holder`) or an entry of a
/// `{ … }` value its teardown, a field or a cell the teardown of what it holds, emptying a slot
/// that holds an address, and anything else the inert `free`.
///
/// # Safety
/// `place` must be a reduced dyad from the store.
pub(crate) unsafe fn build_place_free(
    p: &mut crate::parse::Parser,
    place: DyadPtr,
    holder: bool,
) -> Result<DyadPtr, ParseError> {
    let types = p.types();
    let node = if is_held_entry(types, place) {
        build_held_free(p.store(), types, place)
    } else if let Some(pointee) = owning_field_pointee(types, place) {
        build_field_free(p.store(), types, place, pointee)
    } else if holder {
        build_held_free(p.store(), types, place)
    } else if is_owning_place(types, place) {
        build_block_free(p.store(), types, place)
    } else if super::this::field_step(types, place).is_some() {
        // The run and the lowering ask what the field owns: the body of a type's own `free` is
        // parsed before that type has one.
        build_instance_free(p.store(), types, place)
    } else if let Some(teardown) = cell_teardown(types, place) {
        match teardown {
            Teardown::Node(_) | Teardown::Behind(_) | Teardown::Dyad => {
                build_instance_free(p.store(), types, place)
            }
            _ => build_value_free(p.store(), types, place, true),
        }
    } else {
        return Ok(build_inert_free(p.store(), types, place));
    };
    p.note_memory_ended(place);
    Ok(node)
}

/// What a place holds, the one fact `=` over it asks: whether it takes a copy of a value it would
/// only borrow, and whether it frees the value it displaces (›`=` sits beside `:=`, and returns
/// nothing‹ [[R277]], ›`:=` decides nothing about copy or reference; the type's reading rule does‹
/// [[R107]]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Holding {
    /// The operand's node, written as it stands (›A field is filled at run, per evaluation; its
    /// type decides how the operand is used‹ [[R193]], ›Reading a path runs nothing‹ [[R273]]).
    Node,
    /// A value the place ends: it takes a copy of its own and frees the value displaced.
    Owned,
    /// A value the place never ends: one with no end, or one of a `mut` parameter or of a record's
    /// `dyad` field, which should end it: stand-in for #256.
    Unended,
}

/// What a place of one kind holds, kept on the kind's record.
pub(crate) type HoldFn = unsafe fn(&Core, DyadPtr) -> Holding;

impl Holding {
    fn owned(owns: bool) -> Holding {
        if owns {
            Holding::Owned
        } else {
            Holding::Unended
        }
    }
}

/// What `place`, found, holds: a call that gives a place is found first
/// ([`super::read::on_path`]).
///
/// # Safety
/// `place` must be a reduced dyad from the store.
pub(crate) unsafe fn holding(types: &Core, place: DyadPtr) -> Holding {
    match meta::holding_of(dyad::ty(place)) {
        Some(holding) => holding(types, place),
        None => Holding::Unended,
    }
}

/// A tape's cell or a line's stamp.
pub(super) unsafe fn node_holding(_: &Core, _: DyadPtr) -> Holding {
    Holding::Node
}

/// # Safety
/// `place` must be a binding dyad from the store.
pub(super) unsafe fn name_holding(types: &Core, place: DyadPtr) -> Holding {
    Holding::owned(name_holds(types, place))
}

/// A field of a record's storage, or an entry of a `{ … }` value.
///
/// # Safety
/// `place` must be a `field` place from the store.
pub(super) unsafe fn field_holding(types: &Core, place: DyadPtr) -> Holding {
    let owns = super::copy::is_owning_read(types, place) || is_owning_place(types, place);
    Holding::owned(owns || is_held_entry(types, place))
}

/// A field read through its value, or a line's side.
///
/// # Safety
/// `place` must be a node `this::is_field_read` accepts.
pub(super) unsafe fn read_holding(types: &Core, place: DyadPtr) -> Holding {
    if super::this::is_line_side(types, place) {
        return Holding::Node;
    }
    Holding::owned(super::copy::is_owning_read(types, place) || is_owning_place(types, place))
}

/// What a pointer points at, an element of a list among them.
///
/// # Safety
/// `place` must be a `deref_` node from the store.
pub(super) unsafe fn cell_holding(types: &Core, place: DyadPtr) -> Holding {
    Holding::owned(cell_teardown(types, place).is_some() || is_owning_place(types, place))
}

/// `=` over a place that ends its value ([`Holding::Owned`]): the free of the value it displaces.
///
/// # Safety
/// `target` must be the reduced dyad `=` writes, a place that ends its value.
pub(crate) unsafe fn displaced_free(
    p: &mut crate::parse::Parser,
    target: DyadPtr,
) -> Result<DyadPtr, ParseError> {
    let named = dyad::ty(target) == p.types().binding_;
    build_place_free(p, target, named)
}

/// The right side of an `=` over a place that holds: `[value, free, op, output_type]` builds
/// the value, runs the free of the value it displaces, and yields the value for the write.
///
/// # Safety
/// `value` must be a reduced dyad from the store.
pub(crate) unsafe fn build_displace(
    store: &mut Store,
    types: &Core,
    value: DyadPtr,
    free: DyadPtr,
) -> DyadPtr {
    let output = super::read::output_type(types, value);
    store.alloc_words(types.displace_, &[value, free, types.ops.displace_, output])
}

fn run_displace(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a node from `build_displace`, whose value is a word.
    unsafe { store_over(rt, super::read::Carry::Word(numtype::NumType::U64), node, |_, v| Ok(v)) }
}

fn lower_displace(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: as `run_displace`.
    unsafe {
        let carry = super::read::Carry::Word(numtype::NumType::U64);
        lower_store_over(lw, carry, node, |_, v| Ok(v))
    }
}

/// The one order of a write: its right side `value` is taken, what the place holds ends where
/// `value` is a displace node, and `store` finds the place and writes what was taken. A `free` that
/// ran may have written the place, or moved or ended what it lies in, so the place is found again
/// after each, until one end runs none. The path to it runs once, and a value no place took ends
/// (›`=` sits beside `:=`, and returns nothing‹ [[R277]]).
///
/// # Safety
/// `value` must be the right side of a write, a reduced dyad from the store whose type moves as
/// `carry`, and `store` must find the place the write was built over.
pub(crate) unsafe fn store_over<T>(
    rt: &mut Runtime,
    carry: super::read::Carry,
    value: DyadPtr,
    store: impl FnOnce(&mut Runtime, i64) -> Result<T, RunError>,
) -> Result<T, RunError> {
    if dyad::ty(value) != rt.types().displace_ {
        let taken = super::assign::take(rt, carry, value)?;
        return store(rt, taken);
    }
    let slots = dyad::value(value) as *const DyadPtr;
    let (value, free) = (*slots, *slots.add(1));
    let taken = super::assign::take(rt, carry, value)?;
    let stored = end_displaced(rt, free, |rt| store(rt, taken));
    if stored.is_err() {
        let _ = end_value(rt, value, taken);
    }
    stored
}

/// # Safety
/// `free` must be the free node of a displace node, and `store` as [`store_over`] takes it.
unsafe fn end_displaced<T>(
    rt: &mut Runtime,
    free: DyadPtr,
    store: impl FnOnce(&mut Runtime) -> Result<T, RunError>,
) -> Result<T, RunError> {
    let place = *(dyad::value(free) as *const DyadPtr).add(TEARDOWN_PLACE);
    let path = rt.run_path(place)?;
    let path = rt.run_once(path)?;
    // SAFETY: the caller's contract.
    while rt.with_ahead(path.clone(), |rt| unsafe { rt.run(free) })? != 0 {}
    rt.with_ahead(path, store)
}

/// [`store_over`]'s compiled half.
///
/// # Safety
/// As [`store_over`].
pub(crate) unsafe fn lower_store_over(
    lw: &mut Lowerer,
    carry: super::read::Carry,
    value: DyadPtr,
    store: impl FnOnce(&mut Lowerer, Value) -> Result<Value, CompileError>,
) -> Result<Value, CompileError> {
    if dyad::ty(value) != lw.types().displace_ {
        let taken = super::assign::lower_take(lw, carry, value)?;
        return store(lw, taken);
    }
    let slots = dyad::value(value) as *const DyadPtr;
    let (value, free) = (*slots, *slots.add(1));
    let taken = super::assign::lower_take(lw, carry, value)?;
    let place = *(dyad::value(free) as *const DyadPtr).add(TEARDOWN_PLACE);
    // SAFETY: the caller's contract; `taken` is what `value` gave.
    lw.holding(value, taken, |lw| unsafe {
        let path = lw.lower_path(place)?;
        let path = lw.lower_once(path)?;
        lw.repeat(|lw| lw.with_ahead(&path, |lw| lw.lower(free)))?;
        lw.with_ahead(&path, |lw| store(lw, taken))
    })
}

/// Whether parameter `i` of `callee` holds the value a call passes it straight: a `fn`'s
/// parameter nothing writes over. A record's field, a conversion's operand, a `mut` parameter
/// and a callee with no signature hold nothing yet: stand-in for #256.
///
/// # Safety
/// `callee` must be a reduced dyad from the store.
pub(crate) unsafe fn param_holds(types: &Core, callee: DyadPtr, i: usize) -> bool {
    let Some((input, _)) = super::fn_mod::call_parts(types, callee) else {
        return false;
    };
    let bindings = super::array::items(meta::record_field_bindings_of(input));
    bindings.get(i).is_some_and(|&b| !b.is_null() && !super::gate::name_has(types, b, types.mut_))
}

/// An argument whose value the call holds, made or moved there: `[value, op, output_type]`.
/// The call ends it once the callee's frame is gone, by its type's `free` slot.
///
/// # Safety
/// `value` must be a reduced dyad from the store.
pub(crate) unsafe fn build_hold(store: &mut Store, types: &Core, value: DyadPtr) -> DyadPtr {
    let output = super::read::output_type(types, value);
    store.alloc_words(types.hold_, &[value, types.ops.hold_, output])
}

/// What the hold node `node` holds; `node` itself where it is none.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn held_value(types: &Core, node: DyadPtr) -> DyadPtr {
    if dyad::ty(node) == types.hold_ {
        *(dyad::value(node) as *const DyadPtr)
    } else {
        node
    }
}

/// What a call takes over from the line it runs in once its argument `value` has run: the makers
/// of the value, through a new node that holds it as its own too, so the call alone ends it.
///
/// # Safety
/// `value` must be a reduced dyad from the store.
unsafe fn taken_by_hold(types: &Core, value: DyadPtr) -> Vec<DyadPtr> {
    let mut path = held_through(types, value);
    if let Some(inner) = super::dyad_place::held_in(types, value) {
        path.extend(held_through(types, inner));
    }
    path
}

/// # Safety
/// As [`super::place::place`], `node` a hold node from [`build_hold`].
unsafe fn place_hold(
    rt: &mut Runtime,
    node: DyadPtr,
    at: super::place::At,
) -> Result<super::place::Placed, RunError> {
    let value = *(dyad::value(node) as *const DyadPtr);
    match super::dyad_place::place_held_line(rt.types(), value) {
        Some(line) => Ok(line),
        None => super::place::by_operands(rt, node, at),
    }
}

fn run_hold(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a hold node from `build_hold`.
    unsafe {
        let value = *(dyad::value(node) as *const DyadPtr);
        let mark = rt.line_mark();
        let given = rt.run(value)?;
        if rt.line_mark() > mark {
            let path = taken_by_hold(rt.types(), value);
            rt.take_made(mark, &path);
        }
        Ok(given)
    }
}

fn lower_hold(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: as `run_hold`.
    unsafe {
        let value = *(dyad::value(node) as *const DyadPtr);
        let path = taken_by_hold(lw.types(), value);
        lw.lower_taken(value, &path)
    }
}

/// Ends the values `call`'s hold arguments passed, last first: each one's word in `values`, or
/// its bytes there for a record, run through the `free` slot of its type. The first `hidden`
/// parameters of `f` took no argument of `call`.
///
/// # Safety
/// `call` must be a call of the `fn` `f` and `values` the argument block it ran with, its
/// first `filled` arguments filled.
pub(crate) unsafe fn end_held_args(
    rt: &mut Runtime,
    f: DyadPtr,
    hidden: usize,
    call: DyadPtr,
    values: &mut [i64],
    filled: usize,
) -> Result<(), RunError> {
    let args = crate::parse::null_terminated(dyad::value(call) as *const DyadPtr);
    let hold = rt.types().hold_;
    if !args[..filled].iter().any(|&a| dyad::ty(a) == hold) {
        return Ok(());
    }
    let slots: Vec<_> = super::by_copy::slots(rt.types(), f).skip(hidden).collect();
    for (&arg, slot) in args.iter().zip(slots).take(filled).rev() {
        if dyad::ty(arg) != hold {
            continue;
        }
        let this = match slot.width {
            Some(_) => values.as_mut_ptr().add(slot.word) as i64,
            None => values[slot.word],
        };
        end_value(rt, arg, this)?;
    }
    Ok(())
}

/// The type of the value `node` gave its holder. An `if` with no `else` and a loop give none where
/// they are used as a value, so there it is the type of the node inside that gave it.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
unsafe fn held_type(types: &Core, node: DyadPtr) -> DyadPtr {
    let ty = super::read::output_type(types, node);
    if ty == types.void_ {
        if let Handed::Moved(by) = moved_out_via(types, node, Reach::Kept, &mut |_, _| {}) {
            return super::read::output_type(types, by);
        }
    }
    ty
}

/// Ends the value `node` gave, which its holder lets go: `this` is its word, or its bytes'
/// address for a record kept in them; an owning pointer's block is freed, a `dyad` the node it
/// made, with the value it holds unless it borrows that value, anything else runs its type's
/// `free` over it, and NULL ends nothing. Gives what [`end_of_type`] gives.
///
/// # Safety
/// `node` must be a node from the store whose value `this` is.
unsafe fn end_value(rt: &mut Runtime, node: DyadPtr, this: i64) -> Result<bool, RunError> {
    let types = rt.types();
    let ty = held_type(types, node);
    if ty == types.dyad_ && super::dyad_place::borrows(types, node) {
        super::dyad_place::release(rt, this);
        return Ok(false);
    }
    end_of_type(rt, ty, this)
}

/// Ends a value of `ty` given as `this`, as [`end_value`] does for the value a node gave: takes
/// each step [`walk_end`] gives for what [`teardown_of_type`] says ends it. Whether a `free` body
/// ran, which may have written any place.
///
/// # Safety
/// `this` must be a live value of `ty`, or 0.
pub(crate) unsafe fn end_of_type(
    rt: &mut Runtime,
    ty: DyadPtr,
    this: i64,
) -> Result<bool, RunError> {
    let teardown = teardown_of_type(rt.types(), ty);
    end_as(rt, teardown, this)
}

/// [`end_of_type`] of a value `teardown` ends.
///
/// # Safety
/// `this` must be a live value of the type `teardown` was read off, or 0.
unsafe fn end_as(rt: &mut Runtime, teardown: Teardown, this: i64) -> Result<bool, RunError> {
    let types = rt.types();
    let mut ran = false;
    walk_end(types, teardown, this, &mut |step, this| match step {
        EndStep::Free(free) => {
            ran = true;
            rt.apply_values(free, &[this]).map(|_| ())
        }
        EndStep::Block => {
            heap_free(this as u64 as *mut u8);
            rt.note_free();
            Ok(())
        }
        EndStep::Dyad => super::dyad_place::end(rt, this).map(|held| ran |= held),
    })?;
    Ok(ran)
}

/// A new block for a record of `t` kept behind its pointer, its bytes zeroed: the value `t (…)`
/// makes, a copy, what `v := t` starts with, or a field write into a place that held none.
///
/// # Safety
/// `t` must be a record type [`teardown_of_type`] answers [`Teardown::Behind`]; the block is freed
/// once, by [`end_of_type`].
pub(crate) unsafe fn new_behind(rt: &mut Runtime, t: DyadPtr) -> Result<*mut u8, RunError> {
    let block = heap_alloc((meta::block_bytes_of(t) as usize).max(1));
    if block.is_null() {
        return Err(RunError::OutOfMemory);
    }
    rt.note_alloc();
    Ok(block)
}

/// # Safety
/// Called only by compiled code, with its context and a live value `this` of `ty`, a type
/// [`teardown_of_type`] answers.
unsafe extern "C" fn compiled_end_of_type(
    ctx: *mut crate::run::Context,
    this: i64,
    ty: DyadPtr,
) -> i64 {
    // SAFETY: the caller's contract.
    crate::run::interpret_step(ctx, |rt| unsafe { end_of_type(rt, ty, this) }.map(i64::from))
}

/// The end of what the place at `slot` holds, NULL there from then on, as [`take_held`] takes it;
/// `slot` 0, a field of a record that is not there, holds nothing.
///
/// # Safety
/// Called only by compiled code, with its context, 0 or the address of a place holding 0 or a live
/// value of `ty`, a type [`teardown_of_type`] answers.
unsafe extern "C" fn compiled_end_at(
    ctx: *mut crate::run::Context,
    slot: *mut i64,
    ty: DyadPtr,
) -> i64 {
    if slot.is_null() {
        return 0;
    }
    let held = slot.read_unaligned();
    slot.write_unaligned(0);
    // SAFETY: the caller's contract.
    crate::run::interpret_step(ctx, |rt| unsafe { end_of_type(rt, ty, held) }.map(i64::from))
}

/// A line's end once `value`, what the line gave, is known: each value the line made that
/// nothing took, kept by `rt` above `mark`, ends there, last made first, after the line's own
/// reads (›A value's teardown runs where its life ends; the ending identity reads the type's
/// `free` slot‹ [[R57]]). A fault stays the error shown, and one in an end skips the rest.
///
/// # Safety
/// The values `rt` keeps above `mark` must be ones its run gave, still live.
pub(crate) unsafe fn end_line<T>(
    rt: &mut Runtime,
    mark: usize,
    value: Result<T, RunError>,
) -> Result<T, RunError> {
    let ended = end_line_values(rt, mark, &[]);
    match (value, ended) {
        (Err(fault), _) if !matches!(fault, RunError::Return(_)) => Err(fault),
        (_, Err(e)) => Err(e),
        (value, Ok(())) => value,
    }
}

/// [`end_line`] for a line that gave its scope a value: the values of the nodes on `given`, the
/// way that value passed out, are the scope's to hand on, and end with it.
///
/// # Safety
/// As [`end_line`].
pub(crate) unsafe fn end_line_giving(
    rt: &mut Runtime,
    mark: usize,
    given: &[DyadPtr],
) -> Result<(), RunError> {
    end_line_values(rt, mark, given)
}

/// # Safety
/// As [`end_line`].
unsafe fn end_line_values(rt: &mut Runtime, mark: usize, kept: &[DyadPtr]) -> Result<(), RunError> {
    let values = rt.take_line_values(mark);
    values.into_iter().rev().filter(|(node, _)| !kept.contains(node)).try_for_each(
        |(node, this)| {
            // SAFETY: the caller's contract.
            unsafe { end_value(rt, node, this) }.map(|_| ())
        },
    )
}

/// The values the pass ran early that `nodes` stand for and nothing took end, last first: a
/// line that never ran them, or never ran to its end, lets them go here. One that faults skips
/// the rest.
///
/// # Safety
/// `nodes` must be nodes from `ran::build` whose values are still live where nothing took them.
pub(crate) unsafe fn end_stood(rt: &mut Runtime, nodes: &[DyadPtr]) -> Result<(), RunError> {
    for &node in nodes.iter().rev() {
        if rt.take_stood(node) {
            end_value(rt, node, super::ran::word(node))?;
        }
    }
    Ok(())
}

/// [`end_value`] compiled, for a value given as `this`: a call's held argument, or one a line
/// holds to its end.
///
/// # Safety
/// `node` must be a node from the store whose value `this` is.
pub(crate) unsafe fn lower_end_value(
    lw: &mut Lowerer,
    node: DyadPtr,
    this: Value,
) -> Result<Value, CompileError> {
    let node = lw.node_addr(node);
    lw.call_seed(compiled_end_value as *const () as usize, &[this, node])
}

/// # Safety
/// Called only by compiled code, with its context and `node` the node whose value `this` is.
unsafe extern "C" fn compiled_end_value(
    ctx: *mut crate::run::Context,
    this: i64,
    node: DyadPtr,
) -> i64 {
    // SAFETY: the caller's contract.
    crate::run::interpret_step(ctx, |rt| unsafe { end_value(rt, node, this) }.map(i64::from))
}

/// `a.free()` where the name `a` holds its value: `[place, null, op]`, the teardown the scope's
/// end would have run.
fn build_held_free(store: &mut Store, types: &Core, place: DyadPtr) -> DyadPtr {
    free_node(store, types, [place, std::ptr::null_mut(), types.ops.held_free_])
}

/// `free` of a field, or of a cell holding a node, a `dyad` or a record: `[place, null, op]`, the slot
/// emptied, then what it held ended by its type, or the inert `free` where [`place_teardown`]
/// finds nothing to end.
fn build_instance_free(store: &mut Store, types: &Core, place: DyadPtr) -> DyadPtr {
    free_node(store, types, [place, std::ptr::null_mut(), types.ops.instance_free_])
}

/// What ends what a dereference `p@` reads, a union's member included, as [`teardown_of_type`]
/// reads its type: a node's or a record's `free`, whose address the cell holds, the parts a record
/// kept in the cell's bytes ends, or the node a `dyad` cell holds (›A value owns what its elements
/// hold and frees it‹ [[R226]]). A record's `dyad` field read through a pointer ends nothing:
/// stand-in for #256.
///
/// # Safety
/// `place` must be a reduced dyad from the store.
pub(crate) unsafe fn cell_teardown(types: &Core, place: DyadPtr) -> Option<Teardown> {
    if dyad::ty(place) != types.deref_ {
        return None;
    }
    let teardown = teardown_of_type(types, super::read::output_type(types, place));
    let ends = match teardown {
        Teardown::Dyad => super::pointer::is_cell(types, place),
        _ => teardown.of_record(),
    };
    ends.then_some(teardown)
}

/// What ends the value of type `ty` that `place` holds, a field or a cell, once `ty` is built:
/// [`Teardown::Nothing`] where the place does not own it, as a record's `dyad` field.
///
/// # Safety
/// `place` must be a reduced dyad from the store and `ty` its output type.
unsafe fn place_teardown(types: &Core, place: DyadPtr, ty: DyadPtr) -> Teardown {
    match teardown_of_type(types, ty) {
        Teardown::Dyad
            if !super::pointer::is_cell(types, place)
                && !super::copy::is_owning_read(types, place) =>
        {
            Teardown::Nothing
        }
        teardown => teardown,
    }
}

/// Whether `place` is an entry of a `{ … }` value whose value has an end: the value holds it as
/// the name it was holds it (›`{ … }` outside text is a scope kept as a value, read with `.`‹
/// [[R374]]).
///
/// # Safety
/// `place` must be a reduced dyad from the store.
pub(crate) unsafe fn is_held_entry(types: &Core, place: DyadPtr) -> bool {
    if dyad::ty(place) != types.field_ {
        return false;
    }
    let (record, field) = super::instance::field_parts(place);
    ends_entry(types, record, field)
}

/// Whether `place` holds a `{ … }` value whose end ends its entry `field`: one whose value has an
/// end.
///
/// # Safety
/// `place` must be a reduced dyad and `field` a field's binding dyad, from the store.
pub(crate) unsafe fn ends_entry(types: &Core, place: DyadPtr, field: DyadPtr) -> bool {
    let entry = super::hole::type_in(crate::binding::Binding::read(field).dyad);
    kept_entries(types, place).is_some() && teardown_of_type(types, entry) != Teardown::Nothing
}

/// The record type of the `{ … }` value `place` holds, where its entries have ends: each is a
/// place of its own, which a name's end, a `move` and a `free` reach.
///
/// # Safety
/// `place` must be a reduced dyad from the store.
unsafe fn kept_entries(types: &Core, place: DyadPtr) -> Option<DyadPtr> {
    match teardown_of_type(types, types.type_of(place)) {
        Teardown::Parts(t) if super::instance::keeps_scope(types, t) => Some(t),
        _ => None,
    }
}

/// The entries with an end of the `{ … }` value at `place`, each a `field` place over it, in
/// written order; `None` where `place` holds no `{ … }` value whose entries have ends.
///
/// # Safety
/// `place` must be a binding dyad or a `field` place from the store.
pub(crate) unsafe fn held_entries(
    store: &mut Store,
    types: &Core,
    place: DyadPtr,
) -> Option<Vec<DyadPtr>> {
    let t = kept_entries(types, place)?;
    let fields = super::array::items(meta::record_fields_of(t));
    let bindings = super::array::items(meta::record_field_bindings_of(t));
    let ends = |&(&field, _): &(&DyadPtr, &DyadPtr)| {
        teardown_of_type(types, super::hole::type_in(field)) != Teardown::Nothing
    };
    let entries = fields.iter().zip(bindings).filter(ends);
    Some(entries.map(|(_, &b)| super::instance::build_field(store, types, place, b)).collect())
}

/// The pointee of a field read where the field is declared `own @T ?`; `None` for any
/// other operand.
///
/// # Safety
/// `place` must be a reduced dyad from the store.
unsafe fn owning_field_pointee(types: &Core, place: DyadPtr) -> Option<DyadPtr> {
    let ty = super::this::load_type(types, place)?;
    (numtype::is_pointer_type(ty) && !meta::destructor_of(ty).is_null())
        .then(|| numtype::pointee_of(ty))
}

/// `free` of an owning field: `[field read, pointee, op]`.
fn build_field_free(store: &mut Store, types: &Core, read: DyadPtr, pointee: DyadPtr) -> DyadPtr {
    free_node(store, types, [read, pointee, types.ops.field_free_])
}

/// `free` of a value no name holds: `[value, t, op]` runs the value, then ends it as [`end_value`]
/// ends what a line made, `t` its type. A value that does not end there (`ends` false), as one it
/// only borrows, has a null `t`, and nothing more runs.
///
/// # Safety
/// `value` must be a reduced dyad from the store.
unsafe fn build_value_free(store: &mut Store, types: &Core, value: DyadPtr, ends: bool) -> DyadPtr {
    let t = if ends { super::read::output_type(types, value) } else { std::ptr::null_mut() };
    free_node(store, types, [value, t, types.ops.value_release_])
}

/// `[place, null, op]`: the null pointee marks nothing to free; the run still reaches the
/// place, the code that finds a cell included. A name's end was done at parse, where it
/// became dead.
fn build_inert_free(store: &mut Store, types: &Core, place: DyadPtr) -> DyadPtr {
    free_node(store, types, [place, std::ptr::null_mut(), types.ops.free_])
}

/// A value no name holds ends through the same [`end_value`] a line's end calls, a name that holds
/// its value as [`lower_end_held`] compiles its end, and a node, a record behind its pointer or a
/// `dyad` in a cell or an owning field in the seed. Any other free that empties a slot no frame holds keeps the
/// function interpreted: stand-in for #164.
fn lower_free(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: `node` is a `free` node `[place, pointee, op]`, `[place, null, op]` or
    // `[value, t, op]`.
    let (place, pointee, op) = unsafe {
        let slots = dyad::value(node) as *const DyadPtr;
        (*slots, *slots.add(TEARDOWN_POINTEE), *slots.add(2))
    };
    let core = lw.types();
    if op == core.ops.value_release_ {
        // SAFETY: the value is a reduced dyad from the store, whose value `this` is.
        unsafe {
            let this = lw.lower(place)?;
            return if pointee.is_null() {
                Ok(lw.const_i64(0))
            } else {
                lower_end_value(lw, place, this)
            };
        }
    }
    if op == core.ops.held_free_ {
        // SAFETY: `place` is a name the binding site made an owner.
        return unsafe { lower_end_held(lw, place) };
    }
    // SAFETY: `place` is a reduced dyad; its output type is null or a type node.
    let ty = unsafe { super::read::output_type(core, place) };
    // SAFETY: as above.
    let teardown = unsafe { place_teardown(core, place, ty) };
    if op == core.ops.instance_free_ && teardown != Teardown::Nothing {
        if !matches!(teardown, Teardown::Node(_) | Teardown::Behind(_) | Teardown::Dyad) {
            return Err(CompileError::NotLowerable(node));
        }
        let t = lw.node_addr(ty);
        let end = |lw: &mut Lowerer, slot: Value| {
            lw.call_seed(compiled_end_at as *const () as usize, &[slot, t])
        };
        // SAFETY: `place` is a cell or an owning field's slot holding a record's or a node's
        // address or 0.
        return unsafe {
            if dyad::ty(place) == lw.types().deref_ {
                super::pointer::lower_at_place(lw, place, types::I64, end)
            } else {
                let slot = super::this::lower_held_slot(lw, place)?;
                end(lw, slot)
            }
        };
    }
    if !pointee.is_null() {
        return Err(CompileError::NotLowerable(node));
    }
    // A frame's place needs no code to reach, and taking its address would keep it out of a
    // register.
    // SAFETY: `place` is a node `read::place_node` gave.
    unsafe {
        if lw.types().is_storage(place) {
            return Ok(lw.const_i32(0));
        }
        super::pointer::lower_at_place(lw, place, types::I32, |s, _| Ok(s.const_i32(0)))
    }
}

/// A place with no frame, a cell or a field's slot, would be read as its own bytes, so the
/// function declines to compile: stand-in for #164.
///
/// # Safety
/// `place` must be a reduced dyad from the store.
unsafe fn require_frame_place(
    lw: &Lowerer,
    node: DyadPtr,
    place: DyadPtr,
) -> Result<(), CompileError> {
    if lw.types().is_storage(place) {
        Ok(())
    } else {
        Err(CompileError::NotLowerable(node))
    }
}

/// The move reads the place, NULL from here when it holds an address.
fn lower_move(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: `node` is a `move` node `[place]`.
    let place = unsafe { *(dyad::value(node) as *const DyadPtr).add(TEARDOWN_PLACE) };
    // SAFETY: `place` is a reduced dyad from the store.
    unsafe { require_frame_place(lw, node, place) }?;
    // SAFETY: `place` is a frame place, read by its type; one holding an address is 8 bytes.
    unsafe {
        let value = lw.lower(place)?;
        if holds_by_address(lw.types(), lw.types().type_of(place)) {
            let null = lw.const_i64(0);
            lw.write_place(place, types::I64, null)?;
        }
        Ok(value)
    }
}

pub(crate) fn build_defer(store: &mut Store, types: &Core, inner: DyadPtr) -> DyadPtr {
    let null = std::ptr::null_mut();
    store.alloc_words(types.defer_, &[inner, types.ops.defer_, null])
}

/// # Safety
/// `node` must be a `defer` node from `build_defer`.
pub(crate) unsafe fn deferred_inner_of(node: DyadPtr) -> DyadPtr {
    *(dyad::value(node) as *const DyadPtr).add(DEFER_INNER)
}

/// One thing a scope's end runs: an authored `defer`, or a name the scope holds, whose
/// value's teardown runs. It is held once `from` of the scope's lines completed and until
/// line `end`, the one that moved or freed the name, when there is one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ExitItem {
    pub what: DyadPtr,
    pub from: usize,
    pub end: Option<usize>,
}

/// An exit item node is `[what, from, end, op]`, `from` and `end` `u64` leaves, `end` null while
/// nothing ended the name, `op` null: nothing runs the node itself.
const ITEM_FROM: usize = 1;
const ITEM_END: usize = 2;

impl ExitItem {
    /// Whether the scope's end, reached after `reached` of its lines completed, runs it.
    pub(crate) fn held_at(&self, reached: usize) -> bool {
        self.from <= reached && self.end.is_none_or(|end| end > reached)
    }

    /// Whether the scope's end or a `return` runs it after some line; else only a line that
    /// fails can.
    pub(crate) fn held_somewhere(&self) -> bool {
        self.end.is_none_or(|end| end > self.from)
    }

    /// The lines whose fault runs it at the scope's end, `None` for none: those it is held at,
    /// and for a value held by address also the line that made it and the one that ended it,
    /// which may have stopped before or after the `&`, `free` or `move`; the place says which,
    /// NULL until the value lands and once one ran (›`free` and `move` end a name; no drop
    /// flag‹ [[R60]]). A range open at its end reaches `usize::MAX`.
    ///
    /// # Safety
    /// `what` must be a `defer` node or a place from the store; a place made by a line that
    /// faulted holds 0 until it is written, as a frame starts zeroed and an end leaves 0.
    pub(crate) unsafe fn failing_lines(&self, types: &Core) -> Option<RangeInclusive<usize>> {
        if dyad::ty(self.what) != types.defer_ && holds_by_address(types, types.type_of(self.what))
        {
            let first = self.from.saturating_sub(1);
            return Some(first..=self.end.map_or(usize::MAX, |end| end.max(first)));
        }
        match self.end {
            None => Some(self.from..=usize::MAX),
            Some(end) => (end > self.from).then(|| self.from..=end - 1),
        }
    }

    /// Whether the end of a scope whose line `failed` faulted runs it.
    ///
    /// # Safety
    /// As [`Self::failing_lines`].
    pub(crate) unsafe fn held_at_fault(&self, types: &Core, failed: usize) -> bool {
        self.failing_lines(types).is_some_and(|lines| lines.contains(&failed))
    }

    /// The item run at a scope's end.
    ///
    /// # Safety
    /// `what` must be a `defer` node or a place laid out in the frame `rt` runs.
    pub(crate) unsafe fn run(&self, rt: &mut Runtime) -> Result<(), RunError> {
        if dyad::ty(self.what) == rt.types().defer_ {
            // A `defer` line runs here, and ends what it made here.
            let inner = deferred_inner_of(self.what);
            let held = (dyad::value(self.what) as *mut DyadPtr).add(DEFER_HELD);
            let types = rt.types();
            let read = || vec![makes(types, inner, false)];
            let made = super::scope::plans_at(rt.store(), types, held, read).at(0);
            let mark = rt.line_mark();
            rt.push_plan(made);
            let ran = rt.run(inner);
            rt.pop_plan();
            end_line(rt, mark, ran).map(|_| ())
        } else {
            end_held(rt, self.what).map(|_| ())
        }
    }

    /// [`Self::run`] compiled.
    ///
    /// # Safety
    /// As [`Self::run`].
    pub(crate) unsafe fn lower(&self, lw: &mut Lowerer) -> Result<(), CompileError> {
        if dyad::ty(self.what) == lw.types().defer_ {
            let inner = deferred_inner_of(self.what);
            let made = makes(lw.types(), inner, false);
            // SAFETY: a `defer`'s inner is a valid dyad from the store.
            lw.with_plan(made, |lw| unsafe { lw.lower_line(inner) }.map(|_| ()))
        } else {
            lower_end_held(lw, self.what).map(|_| ())
        }
    }

    pub(crate) fn build(&self, store: &mut Store, types: &Core) -> DyadPtr {
        let u64_ty = types.numtypes[numtype::NumType::U64 as usize];
        let mut leaf = |n: usize| store.alloc_blob(u64_ty, &(n as u64).to_ne_bytes());
        let from = leaf(self.from);
        let end = self.end.map_or(std::ptr::null_mut(), &mut leaf);
        store.alloc_words(types.exit_item, &[self.what, from, end, std::ptr::null_mut()])
    }
}

/// Whether a scope's end or a `return` runs any of the exit item nodes `items`; a scope whose
/// items only a failing line runs ends with nothing to run.
///
/// # Safety
/// `items` must be exit item nodes [`ExitItem::build`] made.
pub(crate) unsafe fn any_held_somewhere(items: &[DyadPtr]) -> bool {
    items.iter().any(|&item| exit_item_of(item).held_somewhere())
}

/// The place `&x` lends when `value` is one; a scope's end that holds it frees the value
/// under the address.
///
/// # Safety
/// `value` must be a reduced dyad from the store.
pub(crate) unsafe fn lent_place(types: &Core, value: DyadPtr) -> Option<DyadPtr> {
    super::pointer::address_place(types, value)
}

/// The place a `move` empties when `value` is one.
///
/// # Safety
/// `value` must be a reduced dyad from the store.
pub(crate) unsafe fn moved_place(types: &Core, value: DyadPtr) -> Option<DyadPtr> {
    (super::mint::origin(dyad::ty(value)) == types.move_)
        .then(|| *(dyad::value(value) as *const DyadPtr).add(TEARDOWN_PLACE))
}

/// What `node` ends when it is a `free` or writes over what a place holds: the operand it takes that
/// place by, and the type of the value there, which is that of the one it takes.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn memory_ended(types: &Core, node: DyadPtr) -> Option<(DyadPtr, DyadPtr)> {
    let ty = dyad::ty(node);
    let place = meta::place_slot_of(ty)?;
    let taken = meta::takes_of(ty).always;
    let operands = dyad::value(node) as *const DyadPtr;
    (taken != 0).then(|| {
        let value = *operands.add(taken.trailing_zeros() as usize);
        (*operands.add(place), super::read::output_type(types, value))
    })
}

/// A later REPL line moved or freed the name the item holds: the session's end frees it no
/// more.
///
/// # Safety
/// `node` must be an exit item node [`ExitItem::build`] made.
pub(crate) unsafe fn end_exit_item(store: &mut Store, types: &Core, node: DyadPtr) {
    let u64_ty = types.numtypes[numtype::NumType::U64 as usize];
    let end = store.alloc_blob(u64_ty, &0u64.to_ne_bytes());
    *(dyad::value(node) as *mut DyadPtr).add(ITEM_END) = end;
}

/// # Safety
/// `node` must be an exit item node [`ExitItem::build`] made.
pub(crate) unsafe fn exit_item_of(node: DyadPtr) -> ExitItem {
    let slots = dyad::value(node) as *const DyadPtr;
    let leaf = |at: usize| {
        let leaf = *slots.add(at);
        (!leaf.is_null())
            .then(|| std::ptr::read_unaligned(dyad::value(leaf) as *const u64) as usize)
    };
    ExitItem {
        what: *slots,
        from: leaf(ITEM_FROM).expect("an exit item holds from where"),
        end: leaf(ITEM_END),
    }
}

/// Whether a place of type `ty` holds its value by address, an owning pointer, a node or a
/// record behind its pointer, so that 0 is its NULL.
///
/// # Safety
/// `ty` must be null or a type node from the store.
pub(crate) unsafe fn holds_by_address(types: &Core, ty: DyadPtr) -> bool {
    !ty.is_null()
        && (ty == types.dyad_
            || numtype::is_pointer_type(ty) && !meta::destructor_of(ty).is_null()
            || meta::is_record_type(ty) && !super::this::in_bytes(types, ty))
}

/// Whether the binding site made the name an owner: of a block, its place an owning
/// pointer's, of a node, or of what its `dyad ?` place holds.
///
/// # Safety
/// `binding` must be a binding dyad from the store.
pub(crate) unsafe fn name_holds(types: &Core, binding: DyadPtr) -> bool {
    is_owning_place(types, binding)
        || crate::binding::Binding::read(binding).holds
        || holds_dyad(types, binding)
}

/// Whether the name holds the node its `dyad ?` place holds: every `dyad` name but a
/// parameter, which the call holds (›Holding is decided at the binding site, parameters
/// included‹ [[R61]]).
///
/// # Safety
/// `binding` must be a binding dyad from the store.
pub(crate) unsafe fn holds_dyad(types: &Core, binding: DyadPtr) -> bool {
    types.type_of(binding) == types.dyad_ && !is_parameter(types, binding)
}

/// Whether `binding` names a parameter of the function whose call frame holds it.
///
/// # Safety
/// `binding` must be a binding dyad from the store.
pub(crate) unsafe fn is_parameter(types: &Core, binding: DyadPtr) -> bool {
    let b = crate::binding::Binding::read(binding);
    match b.storage(types) {
        Some(crate::binding::Frame::Call(f)) => {
            let input = *(dyad::value(f) as *const DyadPtr).add(crate::parse::FN_INPUT);
            !input.is_null() && b.scope == meta::record_scope_of(input)
        }
        _ => false,
    }
}

/// Whether a held place has gone NULL: a `free` or `move` of it ran. One that cannot say, a
/// record kept in its own bytes ([`holds_by_address`]), counts as ended.
///
/// # Safety
/// `place` must be a held place from the store, laid out in the frame `rt` runs.
pub(crate) unsafe fn ended_at_run(rt: &Runtime, place: DyadPtr) -> bool {
    let types = rt.types();
    !holds_by_address(types, types.type_of(place))
        || rt
            .place_addr(place)
            .is_none_or(|slot| slot.is_null() || std::ptr::read_unaligned(slot as *const i64) == 0)
}

/// The one teardown of the value a held place holds, the `free` slot of the place's type run
/// over it: an owning pointer's destructor frees its block, a type that fills `free` runs it
/// over the value by its address, as a `static` function takes its receiver, and a `{ … }` value
/// ends its entries. A place holding an address is NULL from here; one already NULL frees
/// nothing. Gives what [`end_of_type`] gives.
///
/// # Safety
/// `place` must be a name the binding site made an owner, laid out in the frame `rt` runs.
pub(crate) unsafe fn end_held(rt: &mut Runtime, place: DyadPtr) -> Result<bool, RunError> {
    let ty = rt.types().type_of(place);
    let dtor = meta::destructor_of(ty);
    if !dtor.is_null() {
        let entry = std::mem::transmute::<usize, crate::run::RunFn>(callable::entry_of(dtor));
        return entry(rt, place).map(|_| false);
    }
    let held = take_held(rt, place, ty)?;
    end_of_type(rt, ty, held)
}

/// What a place of type `ty` hands that type's teardown: a `{ … }` value kept in its bytes their
/// address, any other the address it holds, the place NULL from here, and 0 once a `free` or
/// `move` emptied it or where it is a field of a record that is not there.
///
/// # Safety
/// `place` must be a name laid out in the frame `rt` runs, a cell, or an owning field's slot.
unsafe fn take_held(rt: &mut Runtime, place: DyadPtr, ty: DyadPtr) -> Result<i64, RunError> {
    let Some(slot) = super::pointer::held_place_addr(rt, place)? else {
        return Ok(0);
    };
    if slot.is_null() {
        return Err(RunError::Uninitialized);
    }
    if super::this::in_bytes(rt.types(), ty) {
        return Ok(slot as i64);
    }
    let held = std::ptr::read_unaligned(slot as *const i64);
    std::ptr::write_unaligned(slot as *mut i64, 0);
    Ok(held)
}

/// [`end_held`] compiled: the value the place holds ends by its type, as [`end_of_type`] ends it;
/// an owning pointer name's block keeps the function interpreted: stand-in for #164.
///
/// # Safety
/// As `end_held`.
pub(crate) unsafe fn lower_end_held(
    lw: &mut Lowerer,
    place: DyadPtr,
) -> Result<Value, CompileError> {
    if !lw.types().is_storage(place) {
        return Err(CompileError::NotLowerable(place));
    }
    let ty = lw.types().type_of(place);
    let teardown = teardown_of_type(lw.types(), ty);
    if matches!(teardown, Teardown::Block(_)) {
        return Err(CompileError::NotLowerable(place));
    }
    let this = if super::this::in_bytes(lw.types(), ty) {
        lw.place_addr(place)?
    } else {
        let held = lw.read_place(place, types::I64)?;
        let null = lw.const_i64(0);
        lw.write_place(place, types::I64, null)?;
        held
    };
    if teardown == Teardown::Nothing {
        return Ok(lw.const_i64(0));
    }
    let ty = lw.node_addr(ty);
    lw.call_seed(compiled_end_of_type as *const () as usize, &[this, ty])
}

/// The pointee of an owning `@pointee` type, one whose record carries a destructor.
///
/// # Safety
/// `ty` must be null or a type node from the store.
pub(super) unsafe fn owning_pointee(ty: DyadPtr) -> Option<DyadPtr> {
    (!ty.is_null() && numtype::is_pointer_type(ty) && !meta::destructor_of(ty).is_null())
        .then(|| numtype::pointee_of(ty))
}

/// Whether binding `node` makes the binder an owner: a value just constructed (`alloc`, a
/// type's own `parse` placing a call on its fresh node), a move (`move a`), a call through
/// `-> own`, or a block whose last value is one of these. A name is a borrow. DESIGN ›A last
/// value moves out‹.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn moves_out(types: &Core, node: DyadPtr) -> bool {
    matches!(moved_out_via(types, node, Reach::Kept, &mut |_, _| {}), Handed::Moved(_))
}

/// What a node hands on when it runs.
#[derive(Clone, Copy)]
enum Handed {
    /// No value: a statement, or a node that leaves, a `return`'s operand being its caller's.
    Nothing,
    /// A value something else owns.
    Lent,
    /// A value just made or moved, by this node, which gives it as itself.
    Moved(DyadPtr),
}

/// The nodes `value`'s own value passes through on its way out, `value` first.
///
/// # Safety
/// As `moves_out`.
pub(crate) unsafe fn handed_through(types: &Core, value: DyadPtr) -> Vec<DyadPtr> {
    let mut path = Vec::new();
    moved_out_via(types, value, Reach::Every, &mut |_, node| path.push(node));
    path
}

/// The maker of each of [`handed_through`]'s nodes: the ones a taker of the value takes (›Holding
/// is decided at the binding site, parameters included‹ [[R61]]).
///
/// # Safety
/// As `moves_out`.
pub(crate) unsafe fn made_through(types: &Core, value: DyadPtr) -> Vec<DyadPtr> {
    let mut path = Vec::new();
    moved_out_via(types, value, Reach::Every, &mut |maker, _| path.push(maker));
    path
}

/// [`made_through`] as far as a line's values may still be held: a closed block that keeps
/// where its value moves out ends it, since what its lines made is held through it alone or
/// freed at its lines' ends.
///
/// # Safety
/// As `moves_out`.
pub(crate) unsafe fn held_through(types: &Core, value: DyadPtr) -> Vec<DyadPtr> {
    let mut path = Vec::new();
    moved_out_via(types, value, Reach::Kept, &mut |maker, _| path.push(maker));
    path
}

/// The nodes by which a line that runs `node` holds what it makes and nothing in it takes, each
/// a maker ([`crate::binding::maker`]), in no order (›Holding is decided at the binding site,
/// parameters included‹ [[R61]]): `node`'s own value where it moves out, unless `taken`, and the
/// same of every operand its run runs, but for what its record says it takes or hands on. A
/// maker one operand takes and another leaves is its taker's to end.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn makes(types: &Core, node: DyadPtr, taken: bool) -> Vec<DyadPtr> {
    makes_past(types, node, taken, &mut Past::default())
}

/// The line being run holds to its end what `node` [`makes`], which its own plan does not name.
///
/// # Safety
/// As [`makes`].
pub(crate) unsafe fn hold_made(rt: &mut Runtime, node: DyadPtr, taken: bool) {
    let made = makes(rt.types(), node, taken);
    rt.add_to_plan(made);
}

/// What a walk of [`makes`] is told, and what it says besides the makers.
#[derive(Default)]
struct Past<'n> {
    /// Nodes that make nothing.
    none: Option<&'n std::collections::HashSet<DyadPtr>>,
    /// A node it met may make more than it can name: a `dyad` read
    /// ([`super::dyad_place::read_at_run`]), or a line parsed only when it runs.
    more: bool,
}

/// [`makes`], but for what is run by a node `past` says makes nothing.
///
/// # Safety
/// As [`makes`].
unsafe fn makes_past(
    types: &Core,
    node: DyadPtr,
    taken: bool,
    past: &mut Past<'_>,
) -> Vec<DyadPtr> {
    let known = Known::default();
    let taken = if taken { Fate::Moved } else { Fate::Not };
    let (mut made, mut moved) = (Vec::new(), std::collections::HashSet::new());
    let mut seen = std::collections::HashSet::new();
    let mut reached = vec![Ran { node, taken }];
    while let Some(ran) = reached.pop() {
        let nothing = past.none.is_some_and(|none| none.contains(&ran.node));
        if ran.node.is_null() || nothing || !seen.insert(ran) {
            continue;
        }
        #[cfg(test)]
        MAKES_VISITS.with(|n| n.set(n.get() + 1));
        let at = super::scope::whole_line(types, ran.node);
        let read = types.through(at);
        past.more |= super::dyad_place::read_at_run(types, read);
        past.more |= dyad::ty(read) == types.waiting.line;
        let handed = moved_out_via(types, at, Reach::Once(&known), &mut |_, _| {});
        if let Handed::Moved(_) = handed {
            let maker = crate::binding::maker(types, at);
            if ran.taken == Fate::Moved {
                moved.insert(maker);
            } else if ran.taken == Fate::Not
                && teardown_of_type(types, held_type(types, at)) != Teardown::Nothing
            {
                made.push(maker);
            }
        }
        let moves = matches!(handed, Handed::Moved(_));
        operands_run(types, types.through(at), moves, ran.taken, &mut reached);
    }
    made.retain(|maker| !moved.contains(maker));
    made
}

/// What each line of the closed `scope` holds to its end ([`makes`]), by the line's number: all
/// it makes that nothing takes, but for the value it gives the scope where the scope's moves out.
///
/// # Safety
/// `scope` must be a closed scope node from the store, its lines reduced dyads.
pub(crate) unsafe fn made_by_line(types: &Core, scope: DyadPtr) -> Vec<Vec<DyadPtr>> {
    made_by_line_past(types, scope, &mut Past::default())
}

/// Whether the end of no line of the closed `scope` ends a value ([`made_by_line`]), where a node
/// of `none` makes nothing.
///
/// # Safety
/// As [`made_by_line`].
pub(crate) unsafe fn ends_nothing(
    types: &Core,
    scope: DyadPtr,
    none: &std::collections::HashSet<DyadPtr>,
) -> bool {
    let mut past = Past { none: Some(none), more: false };
    let made = made_by_line_past(types, scope, &mut past);
    !past.more && made.iter().all(Vec::is_empty)
}

/// [`made_by_line`], each line walked as [`makes_past`] walks it.
///
/// # Safety
/// As [`made_by_line`].
unsafe fn made_by_line_past(
    types: &Core,
    scope: DyadPtr,
    past: &mut Past<'_>,
) -> Vec<Vec<DyadPtr>> {
    let mut given = vec![false; super::scope::lines_run(scope).count()];
    if moves_out(types, scope) {
        for (line, _) in super::flow::giving_lines(types, scope) {
            given[line] = true;
        }
    }
    let lines = super::scope::lines_run(scope).zip(given);
    lines.map(|(line, given)| makes_past(types, line, given, past)).collect()
}

/// What becomes of a value a line made.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Fate {
    /// The line ends it.
    Not,
    /// A call holds it for its parameter, and says so once it ran ([`taken_by_hold`]).
    Held,
    /// Something else ends it.
    Moved,
}

/// A node a line runs, and what becomes of its value.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Ran {
    node: DyadPtr,
    taken: Fate,
}

/// Adds to `operands` those a run of `node` runs in its own line, where `moves` says whether
/// `node`'s value moves out and `given` what becomes of it. A scope and a `defer` run theirs in
/// lines of their own, and a name bound to a node runs nothing.
///
/// # Safety
/// As [`makes`], `node` read through.
unsafe fn operands_run(
    types: &Core,
    node: DyadPtr,
    moves: bool,
    given: Fate,
    operands: &mut Vec<Ran>,
) {
    use crate::reflect::Shape;
    let ty = dyad::ty(node);
    let runs = matches!(super::read::read_kind(types, node), super::read::Read::Executable(_));
    if !runs
        || ty == types.scope
        || ty == types.defer_
        || ty == types.declare_ && super::declare::bound_node(types, node).is_some()
    {
        return;
    }
    if let Some(copied) = super::dyad_place::copied_made(types, node) {
        operands.push(Ran { node: copied, taken: Fate::Not });
        return;
    }
    let takes = meta::takes_of(ty);
    // As [`taken_by_hold`] says it once it ran, through a new node too.
    let holds = ty == types.hold_ || ty == types.dyad_place.new_node && given == Fate::Held;
    let taker = if holds { Fate::Held } else { Fate::Moved };
    let slots = match crate::reflect::describe(types, node) {
        Shape::Call { args, .. } => {
            operands.extend(args.into_iter().map(|node| Ran { node, taken: Fate::Not }));
            return;
        }
        Shape::Tuple { slots } => slots,
        Shape::List { head, tail } => {
            let taken = if takes.items { taker } else { Fate::Not };
            operands.extend(tail.into_iter().map(|node| Ran { node, taken }));
            head
        }
        _ => return,
    };
    let (hands_on, _) = meta::hands_on_of(ty);
    let hands_on = if moves || given != Fate::Not { hands_on } else { 0 };
    // One that lends what it gives leaves its operand's value to the line.
    let lends = given == Fate::Not
        && matches!(meta::own_mark_of(ty), meta::OwnMark::Slot(_))
        && teardown_of(types, node) == Teardown::Nothing;
    let always = if lends { 0 } else { takes.always };
    let takes_now = always | if given == Fate::Not { 0 } else { takes.when_taken };
    let record = matches!(meta::kind_of(ty), Some(meta::TUPLE_TAG | meta::LIST_TAG));
    for (k, slot) in slots.iter().enumerate() {
        if slot.node.is_null() {
            continue;
        }
        let says = |bits: u8| bits.checked_shr(k as u32).is_some_and(|b| b & 1 != 0);
        let taken = if says(takes_now) {
            taker
        } else if says(hands_on) {
            // The value is the node's own, which holds it where nothing takes it.
            if given == Fate::Held {
                Fate::Held
            } else {
                Fate::Moved
            }
        } else if record && !meta::field_slots(ty).any(|field| field == k) {
            // A record's own slots are its types and leaves, which run nothing.
            continue;
        } else {
            Fate::Not
        };
        if dyad::ty(slot.node) == types.array_ {
            let items = super::array::items(slot.node);
            operands.extend(items.iter().map(|&node| Ran { node, taken }));
        } else if ty == types.tape.bracket_arg {
            bracket_lines(types, slot.node, true, operands);
        } else {
            operands.push(Ran { node: slot.node, taken });
        }
    }
}

/// Adds to `operands` what a call that reads `bracket` off its tape runs of it: every line, in
/// the call's own line, through the brackets among them. The value a line gives is the call's
/// from the start (›A value owns what its elements hold and frees it‹ [[R226]]); `alone`, in a
/// `( )` of one line, the line around ends it: stand-in for #1125.
///
/// # Safety
/// `bracket` must be a scope or `square_brackets` node from the store.
unsafe fn bracket_lines(types: &Core, bracket: DyadPtr, alone: bool, operands: &mut Vec<Ran>) {
    let bracket = types.through(bracket);
    let lines = super::scope::exprs_of(bracket).unwrap_or(&[]);
    let alone = alone && dyad::ty(bracket) == types.scope && lines.len() == 1;
    for &node in lines {
        let read = types.through(node);
        if dyad::ty(read) == types.scope || dyad::ty(read) == types.square_brackets {
            bracket_lines(types, read, alone, operands);
        } else {
            operands.push(Ran { node, taken: if alone { Fate::Not } else { Fate::Moved } });
        }
    }
}

/// The closed block `block`, of its own lines, keeps the node its value moves out at, read
/// through what each block among its lines keeps (›Reading a program takes time in step with
/// its size; no walk runs once per path‹ [[R170]]).
///
/// # Safety
/// `block` must be a closed scope node from the store whose lines are reduced dyads.
pub(crate) unsafe fn keep_moved(types: &Core, block: DyadPtr) {
    let moved = match moved_out_at(types, block, Reach::Kept, &mut |_, _| {}) {
        Handed::Moved(by) => Some(by),
        Handed::Nothing | Handed::Lent => None,
    };
    super::scope::keep_moved(block, moved);
}

/// How far a walk of what a value passes through reads.
#[derive(Clone, Copy)]
enum Reach<'k> {
    /// Into every closed block's lines.
    Every,
    /// Up to a closed block that keeps where its value moves out.
    Kept,
    /// As `Kept`, and up to each node read before, whose answer is here.
    Once(&'k Known),
}

/// What each node read so far hands on, by its address.
#[derive(Default)]
pub(crate) struct Known(std::cell::RefCell<std::collections::HashMap<DyadPtr, Handed>>);

#[cfg(test)]
thread_local! {
    /// How many nodes [`moved_out_via`] read on this thread.
    pub(crate) static MOVED_OUT_VISITS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
    /// How many nodes [`makes`] read on this thread.
    pub(crate) static MAKES_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How many times this thread asked what ends a value of a type ([`teardown_of_type`]).
    pub(crate) static TEARDOWNS_ASKED: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

/// What `node` hands on when it runs, `visit` given each node it reads on the way, as far as
/// `reach`, after its maker ([`crate::binding::maker`]). A call is answered by its callee's
/// written result, never its body.
///
/// # Safety
/// As `moves_out`.
unsafe fn moved_out_via(
    types: &Core,
    node: DyadPtr,
    reach: Reach<'_>,
    visit: &mut dyn FnMut(DyadPtr, DyadPtr),
) -> Handed {
    #[cfg(test)]
    MOVED_OUT_VISITS.with(|n| n.set(n.get() + 1));
    let maker = crate::binding::maker(types, node);
    let node = types.through(node);
    visit(maker, node);
    if !matches!(reach, Reach::Every) && dyad::ty(node) == types.scope {
        if let Some(moved) = super::scope::kept_moved(node) {
            return moved.map_or_else(|| not_moved(types, node), Handed::Moved);
        }
    }
    let Reach::Once(Known(known)) = reach else {
        return moved_out_at(types, node, reach, visit);
    };
    let found = known.borrow().get(&node).copied();
    found.unwrap_or_else(|| {
        let moved = moved_out_at(types, node, reach, visit);
        known.borrow_mut().insert(node, moved);
        moved
    })
}

/// [`moved_out_via`] at `node`, read through, its lines read even where it keeps the answer.
///
/// # Safety
/// As `moves_out`.
unsafe fn moved_out_at(
    types: &Core,
    node: DyadPtr,
    reach: Reach<'_>,
    visit: &mut dyn FnMut(DyadPtr, DyadPtr),
) -> Handed {
    if marked_own(node) {
        return Handed::Moved(node);
    }
    if let Some(operands) = handed_operands(types, node) {
        // Every path that gives a value ends it alike (`handed_ends`), so the first one's is it.
        // Each is walked, so `visit` sees what each hands on.
        let mut handed = Handed::Nothing;
        for operand in operands {
            handed = match (handed, moved_out_via(types, operand, reach, visit)) {
                (Handed::Nothing, operand) => operand,
                (Handed::Lent, _) | (_, Handed::Lent) => Handed::Lent,
                (Handed::Moved(first), _) => Handed::Moved(first),
            };
        }
        return match handed {
            Handed::Moved(_) if !super::flow::passes_value(types, node) => Handed::Moved(node),
            handed => handed,
        };
    }
    if let super::read::Read::Executable(super::read::Dispatch::Call(f)) =
        super::read::read_kind(types, node)
    {
        if let Some((_, result)) = super::fn_mod::call_parts(types, f) {
            // A call a type's own `parse` placed on its fresh node, yielding that node.
            let args = dyad::value(node) as *const DyadPtr;
            if !(*args).is_null() && dyad::ty(*args) == types.this.copy {
                let template = *(dyad::value(*args) as *const DyadPtr);
                if result == dyad::ty(template) {
                    return Handed::Moved(node);
                }
            } else if made_for_taker(types, result) {
                return Handed::Moved(node);
            }
        }
    }
    not_moved(types, node)
}

/// Whether a value handed out in `result`, a call's result type or the type a line held for the
/// run lands in, is made or copied for whoever takes it, whatever made it: that type alone says
/// it, one whose values own memory, or a `dyad` (›A last value moves out‹ [[R66]]).
///
/// # Safety
/// `result` must be null or a type node from the store.
pub(crate) unsafe fn made_for_taker(types: &Core, result: DyadPtr) -> bool {
    teardown_of_type(types, result) != Teardown::Nothing
        || super::copy::owns(types, super::gate::under(result))
}

/// What `node`, whose value does not move out, hands on.
///
/// # Safety
/// As `moves_out`.
unsafe fn not_moved(types: &Core, node: DyadPtr) -> Handed {
    if super::flow::of(types, node).gives {
        Handed::Lent
    } else {
        Handed::Nothing
    }
}

/// Whether what `node` gives is made for whoever takes it: it carries the `own` mark, on its
/// type's record or in its own slot (›Three fail-closed ownership rules, and `-> own @T`‹ [[R62]]).
///
/// # Safety
/// `node` must be a reduced dyad from the store.
unsafe fn marked_own(node: DyadPtr) -> bool {
    match meta::own_mark_of(dyad::ty(node)) {
        meta::OwnMark::Nowhere => false,
        meta::OwnMark::Every => true,
        meta::OwnMark::Slot(k) => !(*(dyad::value(node) as *const DyadPtr).add(k)).is_null(),
    }
}

/// The operands `node` hands on as its value, every one alike, as its type's record names them,
/// of a slot of lines those that give it; `None` where it gives its own value. A missing one,
/// as an `else` an `if` does not have, hands on nothing.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn handed_operands(types: &Core, node: DyadPtr) -> Option<Vec<DyadPtr>> {
    let (nodes, lines) = meta::hands_on_of(dyad::ty(node));
    if nodes | lines == 0 {
        return None;
    }
    let mut operands: Vec<DyadPtr> = (0..u8::BITS as usize)
        .filter(|&k| nodes & 1 << k != 0)
        .map(|k| *(dyad::value(node) as *const DyadPtr).add(k))
        .filter(|operand| !operand.is_null())
        .collect();
    if lines != 0 {
        operands.extend(super::flow::giving_lines(types, node).into_iter().map(|(_, line)| line));
    }
    Some(operands)
}

/// What ends a value beyond its bytes: a type's answer, [`teardown_of_type`], and a value's, which
/// is its type's where it is made or moved there, [`teardown_of`] (›Holding is decided at the
/// binding site, parameters included‹ [[R61]]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Teardown {
    /// A borrow, or a value whose type fills no `free`.
    Nothing,
    /// The `free` its type fills, run over a node by its address.
    Node(DyadPtr),
    /// A record of this type, whose body fills `free`, kept behind a pointer of its own (›`free`
    /// and `move` end a name; no drop flag‹ [[R60]]): the `free` runs over its block, then the
    /// block is freed.
    Behind(DyadPtr),
    /// An owning pointer to this pointee type: its block is freed.
    Block(DyadPtr),
    /// A `dyad`: the node it holds is freed where a `dyad ?` place made it.
    Dyad,
    /// A value of this record type kept in its bytes, which ends the parts [`kept_parts`] gives:
    /// each with an end is ended by its own type's answer, last first, as a scope's end ends its
    /// names.
    Parts(DyadPtr),
}

impl Teardown {
    /// Whether it ends a record: a node, a record behind its pointer, or one kept in its bytes
    /// that ends its parts, whose owner the binding site marks with `own`.
    pub(crate) fn of_record(self) -> bool {
        matches!(self, Teardown::Node(_) | Teardown::Behind(_) | Teardown::Parts(_))
    }
}

/// The parts a value of the record `t` keeps in its own bytes and ends itself, each a field's
/// binding and declared type in written order: every entry of a `{ … }`'s value (›`{ … }` outside
/// text is a scope kept as a value, read with `.`‹ [[R374]]), and of a union the member it holds
/// at `at`, none while it holds none, or with no `at` every member it may hold (›A union holds
/// one of its members at a time: `union ( a := T, b := U )`‹ [[R379]]). `None` for any other
/// type, whose own `free` ends what its fields hold (›A type whose fields carry teardowns must
/// write its own destructor‹ [[R59]]).
///
/// # Safety
/// `t` must be null or a type node from the store; `at`, where given, the address of a live
/// value of `t`.
pub(crate) unsafe fn kept_parts(
    types: &Core,
    t: DyadPtr,
    at: Option<*const u8>,
) -> Option<Vec<(DyadPtr, DyadPtr)>> {
    if !keeps_parts(types, t) {
        return None;
    }
    let parts: Vec<_> = super::copy::fields(t).collect();
    Some(match at {
        Some(at) if super::union::is_union(types, t) => {
            super::union::held(at).and_then(|k| parts.get(k).copied()).into_iter().collect()
        }
        _ => parts,
    })
}

/// Whether a value of `t` ends itself what the parts [`kept_parts`] gives own.
///
/// # Safety
/// `t` must be null or a type node from the store.
pub(crate) unsafe fn keeps_parts(types: &Core, t: DyadPtr) -> bool {
    super::instance::keeps_scope(types, t) || super::union::is_union(types, t)
}

/// # Safety
/// `value` must be a reduced dyad from the store.
pub(crate) unsafe fn teardown_of(types: &Core, value: DyadPtr) -> Teardown {
    if !moves_out(types, value) {
        return Teardown::Nothing;
    }
    teardown_of_type(types, super::read::output_type(types, value))
}

/// What ends the value `value` itself makes: nothing for what a bracket gives, which its lines
/// made, and a name they read may have ended with it.
///
/// # Safety
/// `value` must be a reduced dyad from the store.
pub(crate) unsafe fn made_end(types: &Core, value: DyadPtr) -> Teardown {
    made_end_via(types, value, Reach::Kept)
}

/// [`made_end`] asked of the nodes of one value, each read once (›Reading a program takes time in
/// step with its size; no walk runs once per path‹ [[R170]]).
///
/// # Safety
/// As [`made_end`]; `known` must hold only what this gave it of nodes nothing wrote since.
pub(crate) unsafe fn made_end_once(types: &Core, value: DyadPtr, known: &Known) -> Teardown {
    made_end_via(types, value, Reach::Once(known))
}

/// # Safety
/// As [`made_end`].
unsafe fn made_end_via(types: &Core, value: DyadPtr, reach: Reach<'_>) -> Teardown {
    if dyad::ty(crate::binding::maker(types, value)) == types.scope {
        return Teardown::Nothing;
    }
    match moved_out_via(types, value, reach, &mut |_, _| {}) {
        // Its maker is of its type, which an `if` would read off its arms.
        Handed::Moved(by) => teardown_of_type(types, super::read::output_type(types, by)),
        Handed::Nothing | Handed::Lent => Teardown::Nothing,
    }
}

/// What ends a value of type `t`, read off the type alone: the one answer every identity that
/// ends a value, holds one or moves one asks (›A value's teardown runs where its life ends; the
/// ending identity reads the type's `free` slot‹ [[R57]]).
///
/// # Safety
/// `t` must be null or a valid dyad from the store.
pub(crate) unsafe fn teardown_of_type(types: &Core, t: DyadPtr) -> Teardown {
    #[cfg(test)]
    TEARDOWNS_ASKED.with(|n| n.set(n.get() + 1));
    if t.is_null() {
        return Teardown::Nothing;
    }
    let t = super::read::type_under(types, t).unwrap_or(t);
    if t == types.dyad_ || super::pointer::is_dyad_place_type(types, t) {
        return Teardown::Dyad;
    }
    if let Some(pointee) = owning_pointee(t) {
        return Teardown::Block(pointee);
    }
    // SAFETY: a part's type is a type node from the store.
    let ends = |(_, part)| unsafe { teardown_of_type(types, part) } != Teardown::Nothing;
    if keeps_parts(types, t) && super::copy::fields(t).any(ends) {
        return Teardown::Parts(t);
    }
    // A record whose node runs is a call, which leaves no value of its own to end.
    if !meta::is_record_type(t) || meta::instances_free_of(t).is_null() {
        Teardown::Nothing
    } else if meta::is_node_valued(t) {
        Teardown::Node(meta::instances_free_of(t))
    } else if super::this::is_plain(t) {
        Teardown::Behind(t)
    } else {
        Teardown::Nothing
    }
}

/// One step an end takes over a value, as [`walk_end`] gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EndStep {
    /// This `free` body runs over the value.
    Free(DyadPtr),
    /// The block the value's word points to is freed.
    Block,
    /// The node a `dyad ?` place made ends: the value it holds by that value's type, known only
    /// at run, then the node itself.
    Dyad,
}

/// What an end is walked over: at the run the value, its word or its bytes' address; at the
/// parse nothing ([`AtParse`]), so a union counts every member it may hold.
pub(crate) trait EndAt: Copy {
    /// Whether it is NULL, which ends nothing.
    fn is_null(self) -> bool;
    /// Its bytes' address, where a union's tag is read.
    fn bytes(self) -> Option<*const u8>;
    /// Takes its part kept at `binding`, a value of `ty`: its bytes' address where it is kept in
    /// them, else the word it holds, the place NULL from here, so one a `move` or `free` emptied
    /// ends nothing.
    ///
    /// # Safety
    /// `self` must be the address of a live value of a record type whose field `binding` is.
    unsafe fn take_part(self, types: &Core, binding: DyadPtr, ty: DyadPtr) -> Self;
}

impl EndAt for i64 {
    fn is_null(self) -> bool {
        self == 0
    }

    fn bytes(self) -> Option<*const u8> {
        Some(self as *const u8)
    }

    unsafe fn take_part(self, types: &Core, binding: DyadPtr, ty: DyadPtr) -> Self {
        let at = (self as *mut u8).add(super::instance::field_byte(binding));
        if super::this::in_bytes(types, ty) {
            return at as i64;
        }
        let held = std::ptr::read_unaligned(at as *const i64);
        std::ptr::write_unaligned(at as *mut i64, 0);
        held
    }
}

/// The parse's [`EndAt`]: a value it knows only by its type.
#[derive(Clone, Copy)]
pub(crate) struct AtParse;

impl EndAt for AtParse {
    fn is_null(self) -> bool {
        false
    }

    fn bytes(self) -> Option<*const u8> {
        None
    }

    unsafe fn take_part(self, _: &Core, _: DyadPtr, _: DyadPtr) -> Self {
        AtParse
    }
}

/// The steps an end by `teardown` takes over `this`, in order: the one walk that both the run's
/// end ([`end_of_type`]) and the parse's check of what a made value's end runs read. A record's
/// block is freed even where its `free` faulted; any other step that faults skips the rest.
///
/// # Safety
/// `teardown` must be an answer of [`teardown_of_type`] or [`teardown_of`], and `this` NULL or a
/// live value of a type with that answer.
pub(crate) unsafe fn walk_end<A: EndAt, E>(
    types: &Core,
    teardown: Teardown,
    this: A,
    step: &mut impl FnMut(EndStep, A) -> Result<(), E>,
) -> Result<(), E> {
    if this.is_null() {
        return Ok(());
    }
    match teardown {
        Teardown::Nothing => Ok(()),
        Teardown::Node(free) => step(EndStep::Free(free), this),
        Teardown::Behind(t) => {
            let ran = step(EndStep::Free(meta::instances_free_of(t)), this);
            let freed = step(EndStep::Block, this);
            ran.and(freed)
        }
        Teardown::Block(_) => step(EndStep::Block, this),
        Teardown::Dyad => step(EndStep::Dyad, this),
        Teardown::Parts(t) => {
            let parts = kept_parts(types, t, this.bytes()).unwrap_or_default();
            for (binding, ty) in parts.into_iter().rev() {
                let teardown = teardown_of_type(types, ty);
                if teardown != Teardown::Nothing {
                    walk_end(types, teardown, this.take_part(types, binding, ty), step)?;
                }
            }
            Ok(())
        }
    }
}

/// Whether the value `node` hands on is made there (`Some(true)`) or borrowed (`Some(false)`),
/// the same on every path that hands one on: an `if` whose arms make a value in one and borrow
/// one in another is refused, since who owns it would show only when it runs. `None` where no
/// path hands on a value with an end, as a copied number; a `return` hands on its operand. It
/// compares paths as they are written, so a copy [`settle`] put on one that borrows is that borrow,
/// and a line held for the run, whose copy or own value its taker gets, is neither; who owns the
/// value is [`moves_out`]'s to say. ›`move` and `free` are static: the parse marks the name dead‹
/// [[R70]].
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn handed_ends(types: &Core, node: DyadPtr) -> Result<Option<bool>, ParseError> {
    let d = types.through(node);
    // A `return` hands its operand to the caller, not to its line, so no record says it.
    if dyad::ty(d) == types.return_ {
        return handed_ends(types, *(dyad::value(d) as *const DyadPtr));
    }
    // A `dyad` has no copy to hand on, so a line that lands in one makes it.
    if dyad::ty(d) == types.waiting.line
        && marked_own(d)
        && super::gate::under(super::read::output_type(types, d)) != types.dyad_
    {
        return Ok(None);
    }
    if let Some(copied) = super::copy::copied(types, d) {
        return handed_ends(types, copied);
    }
    if let Some(operands) = handed_operands(types, d) {
        let mut ends = None;
        for operand in operands {
            ends = arms_end_alike(ends, handed_ends(types, operand)?)?;
        }
        return Ok(ends);
    }
    let t = super::read::output_type(types, node);
    // An error is no value of the result's: a `T!` hands on its `value`, made or borrowed as a
    // `T` is.
    if t == types.void_ || super::error::is_value(types, t) {
        return Ok(None);
    }
    let t = super::union::fallible_members(types, t)
        .map_or(t, |(value, _)| super::hole::type_in(value));
    Ok(has_end(types, t)
        .then(|| moves_out(types, node) && teardown_of_type(types, t) != Teardown::Nothing))
}

/// Where a path of the value the node in `slot` gives makes it for whoever takes it, every path
/// does: one that lends hands on its copy, as a function's last value is handed back (›A last value
/// moves out‹ [[R66]]). Written paths that differ are refused ([`handed_ends`]), so the ones that
/// make it here are lines held for the run.
///
/// # Safety
/// `slot` must hold a reduced dyad from the store that nothing has run.
pub(crate) unsafe fn settle(
    store: &mut Store,
    types: &Core,
    slot: &mut DyadPtr,
) -> Result<(), ParseError> {
    let (mut makes, mut lends) = (false, false);
    super::flow::walk(types, slot, &mut |given: *mut DyadPtr| {
        let moves = moves_out(types, *given);
        makes |= moves;
        lends |= !moves;
        Ok(())
    })?;
    if makes && lends {
        super::flow::rewrite_given(types, slot, &mut |given| {
            super::copy::taken(store, types, given).map_err(ParseError::Run)
        })?;
    }
    Ok(())
}

/// Whether a path that hands on the value `node` gives, as [`handed_ends`] follows it, ends in a
/// function a parameter received, directly or through a name bound to one, or a place `received`
/// says one was written into: such a function is a borrow of the call it was handed to and cannot
/// leave it (›A function written inside another takes each outer name it reads at the line where
/// it is written‹ [[R395]]).
///
/// # Safety
/// `node` must be null or a reduced dyad from the store.
pub(crate) unsafe fn hands_on_received(
    types: &Core,
    node: DyadPtr,
    received: &dyn Fn(DyadPtr) -> bool,
) -> bool {
    if node.is_null() {
        return false;
    }
    let d = types.through(node);
    if dyad::ty(d) == types.return_ {
        return hands_on_received(types, *(dyad::value(d) as *const DyadPtr), received);
    }
    if let Some(ops) = handed_operands(types, d) {
        return ops.into_iter().any(|o| hands_on_received(types, o, received));
    }
    if dyad::ty(d) != types.binding_ || super::fn_mod::place_signature(types, d).is_none() {
        return false;
    }
    is_parameter(types, d)
        || received(d)
        || super::binding::declaring_line(types, d)
            .is_some_and(|line| hands_on_received(types, super::declare::rhs_of(line), received))
}

/// The values a path that hands on the value `node` gives ends in, as [`handed_ends`] follows
/// it, each pushed onto `leaves` as written there: a name as its binding.
///
/// # Safety
/// `node` must be null or a reduced dyad from the store.
pub(crate) unsafe fn handed_leaves(types: &Core, node: DyadPtr, leaves: &mut Vec<DyadPtr>) {
    if node.is_null() {
        return;
    }
    let d = types.through(node);
    if dyad::ty(d) == types.return_ {
        return handed_leaves(types, *(dyad::value(d) as *const DyadPtr), leaves);
    }
    match handed_operands(types, d) {
        Some(ops) => ops.into_iter().for_each(|o| handed_leaves(types, o, leaves)),
        None => leaves.push(node),
    }
}

/// Each value `value` may hand on, a function where the parse knows it.
///
/// # Safety
/// `value` must be a reduced dyad from the store.
pub(crate) unsafe fn functions_in(types: &Core, value: DyadPtr) -> Vec<DyadPtr> {
    let (mut todo, mut leaves) = (vec![value], Vec::new());
    while let Some(value) = todo.pop() {
        match super::group::members(types, value) {
            Some((_, a, b)) => todo.extend([b, a]),
            None => handed_leaves(types, value, &mut leaves),
        }
    }
    leaves.into_iter().map(|leaf| types.through(leaf)).collect()
}

/// Whether a path that hands on the value `node` gives, as [`handed_ends`] follows it, ends in a
/// part of its line held for the run: its parse there gives that part's type, so what needs it
/// waits for the run (›A type known only when the program runs still works; what needs it is
/// parsed when its line runs‹ [[R377]]).
///
/// # Safety
/// `node` must be null or a reduced dyad from the store.
pub(crate) unsafe fn hands_on_held(types: &Core, node: DyadPtr) -> bool {
    if node.is_null() {
        return false;
    }
    let d = types.through(node);
    if dyad::ty(d) == types.waiting.line {
        return true;
    }
    if dyad::ty(d) == types.return_ {
        return hands_on_held(types, *(dyad::value(d) as *const DyadPtr));
    }
    handed_operands(types, d).is_some_and(|ops| ops.into_iter().any(|o| hands_on_held(types, o)))
}

/// Whether the paths that hand on the value `node` gives, one making its value and another
/// borrowing one, disagree only over a value of a type known only when the program runs: a part
/// of its line held for the run, which makes the node it gives where a reader lands it in a
/// `dyad`, or a `dyad` that stands for a node of such a type. Whether they agree is then known
/// only when that type is (›A type known only when the program runs still works; what needs it is
/// parsed when its line runs‹ [[R377]]). An arm that leaves gives no value there.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn ends_differ_at_run(types: &Core, node: DyadPtr) -> bool {
    /// `node`'s ends as [`handed_ends`] reads them, but a value of a type known only at run ends
    /// nothing where `known_now`, and a held part is made where not.
    unsafe fn ends(
        types: &Core,
        node: DyadPtr,
        known_now: bool,
    ) -> Result<Option<bool>, ParseError> {
        let d = types.through(node);
        if dyad::ty(d) == types.return_ {
            return Ok(None);
        }
        if let Some(mut operands) = handed_operands(types, d) {
            // A block's last line held for the run gives no value until a reader lands it.
            if dyad::ty(d) == types.scope {
                let landed = super::waiting::last_line(types, d).filter(|l| {
                    dyad::ty(types.through(*l)) == types.waiting.line && !operands.contains(l)
                });
                operands.extend(landed);
            }
            let mut ends_alike = None;
            for operand in operands {
                ends_alike = arms_end_alike(ends_alike, ends(types, operand, known_now)?)?;
            }
            return Ok(ends_alike);
        }
        let held = dyad::ty(d) == types.waiting.line;
        if known_now && (held || super::dyad_place::known_only_at_run(types, node)) {
            return Ok(None);
        }
        if held {
            return Ok(Some(true));
        }
        handed_ends(types, node)
    }
    ends(types, node, true).is_ok() && ends(types, node, false).is_err()
}

/// Whether a value of type `t` has an end beyond its bytes, as [`teardown_of_type`] reads the
/// type: a `dyad`'s node included, and a pointer that owns nothing, which borrows what an owning
/// one of its pointee would end.
///
/// # Safety
/// `t` must be null or a valid dyad from the store.
pub(crate) unsafe fn has_end(types: &Core, t: DyadPtr) -> bool {
    numtype::is_pointer_type(t) || teardown_of_type(types, t) != Teardown::Nothing
}

/// What two arms hand on together, each as [`handed_ends`] reads it: refused where one makes
/// its value and the other borrows one.
pub(crate) fn arms_end_alike(
    then: Option<bool>,
    els: Option<bool>,
) -> Result<Option<bool>, ParseError> {
    match (then, els) {
        (Some(a), Some(b)) if a != b => Err(ParseError::ArmsMakeAndBorrow),
        (a, b) => Ok(a.or(b)),
    }
}

/// The runtime notes the live allocation so leaks and double frees are observable.
fn run_alloc(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is an `alloc` node `[count, init]` from the store, under its mint.
    unsafe {
        let slots = dyad::value(node) as *const DyadPtr;
        let Some(&[count_type, pointee]) = super::mint::key_of(dyad::ty(node)) else {
            unreachable!("an `alloc` is typed by its mint for its count's type and pointee");
        };
        let pointee = super::gate::under(pointee);
        let count = rt.run(*slots.add(ALLOC_COUNT))?;
        // A `u64` count past `i64::MAX` comes back as a negative word.
        if count < 0 && numtype::of_type_node(count_type).is_signed_int() {
            return Err(RunError::BadCount(count));
        }
        let init = *slots.add(ALLOC_INIT);
        let carry = super::read::carry_of(rt.types(), pointee).ok_or(RunError::NotDerefable)?;
        let width = super::by_copy::place_width(rt.types(), pointee);
        let Ok(count) = usize::try_from(count as u64) else {
            return Err(RunError::OutOfMemory);
        };
        let Some(total) = count.checked_mul(width) else {
            return Err(RunError::OutOfMemory);
        };
        let taken = if init.is_null() { None } else { Some(super::assign::take(rt, carry, init)?) };
        let mem = heap_alloc(total);
        if mem.is_null() {
            // No cell holds the value taken for them, so it ends here.
            if let Some(taken) = taken {
                end_of_type(rt, pointee, taken)?;
            }
            return Err(RunError::OutOfMemory);
        }
        rt.note_alloc();
        if let Some(taken) = taken {
            if count == 0 {
                end_of_type(rt, pointee, taken)?;
            }
            // The first cell takes the value; every other cell owns a copy of its own.
            let owns = super::copy::cell_owns(rt.types(), pointee);
            for k in 0..count {
                let cell = mem.add(k * width);
                super::assign::put(carry, cell, taken);
                if owns && k > 0 {
                    super::copy::deepen_cell(rt, pointee, cell)?;
                }
            }
        }
        Ok(mem as i64)
    }
}

/// The owning pointer's destructor, run over the place that holds the pointer: frees the
/// block once and leaves the place NULL, a NULL pointer freeing nothing.
fn run_teardown(rt: &mut Runtime, place: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `place` is a place of an owning pointer type.
    unsafe {
        let slot = super::pointer::place_addr(rt, place)?;
        if slot.is_null() {
            return Err(RunError::Uninitialized);
        }
        let ptr = std::ptr::read_unaligned(slot as *const i64) as u64 as *mut u8;
        if ptr.is_null() {
            return Ok(0);
        }
        // Tests observe teardown order (LIFO) by the value each freed block held, a word wide.
        #[cfg(test)]
        {
            use super::read::{carry_of, output_type, Carry};
            let pointee = numtype::pointee_of(output_type(rt.types(), place));
            if let Some(Carry::Word(nt)) = carry_of(rt.types(), pointee) {
                let held = numtype::read_scalar_nt(nt, ptr);
                FREE_LOG.with(|log| log.borrow_mut().push(held));
            }
        }
        heap_free(ptr);
        rt.note_free();
        std::ptr::write_unaligned(slot as *mut i64, 0);
        Ok(0)
    }
}

/// The teardown flows through the reserved `destructor` slot. A null destructor here is a
/// malformed node: `build_teardown` demanded an owning place at parse. The inert form reaches
/// its place and frees nothing (DESIGN ›A value owns what its elements hold and frees it‹).
fn run_free(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a `free` node; in the owning form its place's type carries a
    // destructor whose entry is a `RunFn` over the place.
    unsafe {
        let slots = dyad::value(node) as *const DyadPtr;
        let place = *slots.add(TEARDOWN_PLACE);
        if (*slots.add(TEARDOWN_POINTEE)).is_null() {
            super::pointer::place_addr(rt, place)?;
            return Ok(0);
        }
        let dtor = meta::destructor_of(super::read::output_type(rt.types(), place));
        if dtor.is_null() || !callable::is_callable(dtor) {
            return Err(RunError::NoDestructor(place));
        }
        let entry = std::mem::transmute::<usize, crate::run::RunFn>(callable::entry_of(dtor));
        entry(rt, place)
    }
}

/// `a.free()` where the name holds its value: the teardown its scope's end would have run.
fn run_held_free(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a `[place, null, op]` node from `build_held_free`.
    unsafe { end_held(rt, *(dyad::value(node) as *const DyadPtr).add(TEARDOWN_PLACE)) }
        .map(i64::from)
}

/// A slot holding a node or a record's address is emptied before the body runs, so the free of
/// what holds it finds nothing.
fn run_instance_free(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a `[place, null, op]` node from `build_instance_free`, over a cell or a
    // field's slot; where the place owns nothing, the null marks the inert form.
    unsafe {
        let place = *(dyad::value(node) as *const DyadPtr).add(TEARDOWN_PLACE);
        let ty = super::read::output_type(rt.types(), place);
        let teardown = place_teardown(rt.types(), place, ty);
        if teardown == Teardown::Nothing {
            return run_free(rt, node);
        }
        let this = take_held(rt, place, ty)?;
        end_as(rt, teardown, this).map(i64::from)
    }
}

fn run_field_free(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a `[field read, pointee, op]` node from `build_field_free`, over an
    // owning pointer field.
    unsafe { free_field_block(rt, *(dyad::value(node) as *const DyadPtr).add(TEARDOWN_PLACE)) }?;
    Ok(0)
}

/// The block an owning pointer field holds is freed and the field holds null; an unwritten
/// field or an emptied one frees nothing.
///
/// # Safety
/// `read` must be a field read of an owning pointer field.
unsafe fn free_field_block(rt: &mut Runtime, read: DyadPtr) -> Result<(), RunError> {
    let Some(bytes) = super::this::held_field_addr(rt, read)? else {
        return Ok(());
    };
    let bytes = bytes as *mut i64;
    let ptr = std::ptr::read_unaligned(bytes) as u64 as *mut u8;
    if ptr.is_null() {
        return Ok(());
    }
    heap_free(ptr);
    rt.note_free();
    std::ptr::write_unaligned(bytes, 0);
    Ok(())
}

/// A value no name holds: it runs, then ends as a line's end would end it.
fn run_value_release(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a `[value, t, op]` node from `build_value_free`, `t` null where the value
    // does not end there.
    unsafe {
        let slots = dyad::value(node) as *const DyadPtr;
        let value = *slots.add(TEARDOWN_PLACE);
        let this = rt.run(value)?;
        if (*slots.add(TEARDOWN_POINTEE)).is_null() {
            return Ok(0);
        }
        end_value(rt, value, this).map(i64::from)
    }
}

/// A move reads the value; the parse ended a moved name or field, whose place is NULL from
/// here when it holds an address, so a line that fails later finds nothing there (DESIGN
/// ›`move` and `free` take a field path too‹).
fn run_move(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a `move` node `[place]` from the store; a place of a type held by
    // address is eight bytes wide. A name that stands for a constant is no place and holds
    // nothing to empty.
    unsafe {
        let place = *(dyad::value(node) as *const DyadPtr).add(TEARDOWN_PLACE);
        let value = rt.run(place)?;
        let types = rt.types();
        let emptied = holds_by_address(types, super::read::output_type(types, place));
        if emptied && super::read::place_of(types, place).is_some() {
            let slot = super::pointer::place_addr(rt, place)?;
            std::ptr::write_unaligned(slot as *mut i64, 0);
        }
        Ok(value)
    }
}

/// A scope's end runs the inner, never this node; reaching it directly means a defer stood
/// outside any scope.
fn run_defer_noop(_rt: &mut Runtime, _node: DyadPtr) -> Result<i64, RunError> {
    Ok(0)
}

// Test-only log of the value each freed block held, in teardown order.
#[cfg(test)]
thread_local! {
    static FREE_LOG: std::cell::RefCell<Vec<i64>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identities::Core;
    use crate::parse::{Parser, ResolveError, ScopeStack};
    use crate::regex_trie::RegexTrie;

    /// Parse and run `src`; returns the tail value and the count of still-live heap blocks.
    fn run(src: &str) -> (i64, usize) {
        try_run(src).expect("run")
    }

    /// [`run`] with the parser running the pass, as the program's driver runs it: what a line
    /// that waits for the run needs to be parsed then.
    fn run_hosted(src: &str) -> (i64, usize) {
        FREE_LOG.with(|l| l.borrow_mut().clear());
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
        let mut scopes = ScopeStack::new();
        scopes.push(core.root_scope);
        let mut p = Parser::new(src, &mut store, &mut trie, &core, scopes).with_lower(&core.lower);
        let root = p.parse_sequence().expect("parse");
        // SAFETY: `root` is the scope just parsed into the parser's store.
        let bits = unsafe { p.value_of(root) }.expect("run");
        // SAFETY: as above; `bits` is what it ran to.
        let v = unsafe { crate::identities::rational::as_number(&core, root, bits) };
        (v, p.into_runtime().live_allocs())
    }

    fn try_run(src: &str) -> Result<(i64, usize), RunError> {
        FREE_LOG.with(|l| l.borrow_mut().clear());
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
        let mut scopes = ScopeStack::new();
        scopes.push(core.root_scope);
        let types = &core;
        let mut p = Parser::new(src, &mut store, &mut trie, types, scopes).with_lower(&core.lower);
        let root = p.parse_sequence().expect("parse");
        let mut rt = p.into_runtime();
        // SAFETY: `root` is the scope just parsed into `store`, which outlives `rt`.
        let bits = unsafe { rt.run(root) }?;
        // SAFETY: as above; `bits` is what it ran to.
        let v = unsafe { crate::identities::rational::as_number(types, root, bits) };
        Ok((v, rt.live_allocs()))
    }

    /// [`run`] as the file driver runs it, each line where it is read, to the program's end or a
    /// fault's, which alone ends what a `static` place holds: whether it ran through, and the
    /// still-live blocks.
    fn run_program(src: &str) -> (bool, usize) {
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
        let mut scopes = ScopeStack::new();
        scopes.push(core.root_scope);
        // SAFETY: the root scope is a scope node from the store.
        unsafe { scopes.open_new(&mut store, core.scope) };
        let mut p = Parser::new(src, &mut store, &mut trie, &core, scopes).with_lower(&core.lower);
        let ran = p
            .read_lines(crate::parse::LinesEnd::TextEnd)
            .and_then(|_| p.finish())
            .and_then(|_| p.end_tail())
            .and_then(|()| p.exit());
        match &ran {
            Ok(()) => {}
            Err(ParseError::Run(_)) => p.exit_after_fault(),
            Err(e) => panic!("{src}: {e:?}"),
        }
        (ran.is_ok(), p.into_runtime().live_allocs())
    }

    /// A map, which nothing ends, is no less made for its taker where a line held for the run
    /// gives it, so it is not copied on its way out (›A last value moves out‹ [[R66]]).
    #[test]
    fn a_map_a_held_line_makes_is_not_copied_on_its_way_out() {
        let live = |call: &str| {
            run_hosted(&format!(
                "t := mut type i32, \
                 mm := fn (n := i32) -> hashmap i32 -> dyad ( \
                 m := mut hashmap i32 -> dyad, m.set(1, dyad (i32 n)), m ), \
                 h := fn (i := i32) -> hashmap i32 -> dyad ( mm(t i) ), z := {call}, 1"
            ))
        };
        assert_eq!(live("h(2)"), live("mm(2)"));
    }

    #[test]
    fn an_owning_place_takes_only_an_owning_value() {
        assert_eq!(
            parse_err("x := i32 1, a := mut (try alloc 1 of i32 5), a = &x"),
            ParseError::NonOwningIntoOwning
        );
        // A named owner is copied in: each name frees its own block.
        assert_eq!(
            run("a := mut (try alloc 1 of mut i32 5), b := try alloc 1 of mut i32 6, a = b, a@ = 9, b@"),
            (6, 0)
        );
        assert_eq!(free_log(), vec![5, 6, 9]);
        assert_eq!(run("x := i32 1, p := mut &x, p = &x, p@").0, 1);
        assert_eq!(run("a := try alloc 1 of mut i32 5, a@ = 9, a@"), (9, 0));

        // `=` frees the block it displaces, after building the right side, before the write.
        assert_eq!(run("a := mut (try alloc 1 of i32 5), a = try alloc 1 of i32 6, a@"), (6, 0));
        assert_eq!(free_log(), vec![5, 6]);
        assert_eq!(
            run("a := mut (try alloc 1 of i32 5), b := try alloc 1 of i32 6, a = move b, a@"),
            (6, 0)
        );
        assert_eq!(free_log(), vec![5, 6]);
        // The right side may read what it displaces.
        assert_eq!(
            run("a := mut (try alloc 1 of i32 5), a = try alloc 1 of i32 (a@ + 1), a@"),
            (6, 0)
        );
        // An owner never written frees nothing when the first value lands.
        assert_eq!(
            run("a := mut own @i32 ?, a = try alloc 1 of i32 5, a = try alloc 1 of i32 7, a@"),
            (7, 0)
        );
        assert_eq!(free_log(), vec![5, 7]);
    }

    #[test]
    fn a_dyad_place_frees_the_node_a_write_made_for_it() {
        for src in [
            "d := mut dyad, d = i64 5, 1",
            "d := mut dyad, d = i64 5, d = f64 2.5, d = 7, 1",
            "d := mut dyad, d = i32, d = i64 5, d = i32, 1",
            "d := mut dyad, d = i64 5, d.free(), 1",
            "d := mut dyad, d = i64 5, e := d, 1",
            "d := mut dyad, d = i64 5, e := move d, 1",
            "( d := mut dyad, d = i64 5 ), 1",
            "d := mut dyad, for 0..3 ( d = i64 5 ), 1",
            "f := fn (a := dyad) -> i32 ( 1 ), f(i64 42)",
            "f := fn (a := dyad) -> dyad ( a ), x := f(i64 42), 1",
            "f := fn (a := dyad) -> dyad ( a ), f(i64 42).free(), 1",
            "f := fn () -> dyad ( i32 5 ), f().free(), 1",
            "f := fn () -> i32 ( d := mut dyad, d = i64 5, d = 1/2, 1 ), f()",
        ] {
            assert_eq!(run(src), (1, 0), "{src}");
            let compiled = src.replacen("), ", "), f.compile(), ", 1);
            if src.starts_with("f := ") {
                assert_eq!(run(&compiled), (1, 0), "{compiled}");
            }
        }
    }

    #[test]
    fn a_dyad_place_ends_the_value_it_holds_with_its_node() {
        for src in [
            "d := mut dyad, d = try alloc 1 of i32 5, 1",
            "d := mut dyad, d = try alloc 1 of i32 5, d = try alloc 1 of i32 6, 1",
            "d := mut dyad, d = try alloc 1 of i32 5, d = i64 7, 1",
            "d := mut dyad, d = try alloc 1 of i32 5, d.free(), 1",
            "d := mut dyad, d = try alloc 1 of i32 5, e := d, 1",
            "d := mut dyad, d = try alloc 1 of i32 5, e := move d, 1",
            "p := try alloc 1 of i32 5, d := mut dyad, d = p, 1",
            "d := mut dyad, for 0..3 ( d = try alloc 1 of i32 5 ), 1",
            "f := fn (a := dyad) -> i32 ( 1 ), f(try alloc 1 of i32 5)",
            "f := fn (a := dyad) -> dyad ( a ), x := f(try alloc 1 of i32 5), 1",
            "f := fn () -> dyad! ( try alloc 1 of i32 5 ), x := try f(), 1",
            "f := fn () -> dyad! ( try alloc 1 of i32 5 ), (try f()).free(), 1",
            "f := fn () -> dyad! ( p := try alloc 1 of i32 5, p ), x := try f(), 1",
        ] {
            assert_eq!(run(src), (1, 0), "{src}");
        }
        // A body that makes no block compiles; the call's argument and result end as they do
        // interpreted.
        for src in [
            "f := fn (a := dyad) -> i32 ( 1 ), f.compile(), f(try alloc 1 of i32 5)",
            "f := fn (a := dyad) -> dyad ( a ), f.compile(), x := f(try alloc 1 of i32 5), 1",
        ] {
            assert_eq!(run(src), (1, 0), "{src}");
        }
        // A read that only lends the pointer leaves its block to the line; a place that owns takes it.
        for read in [
            "g(try f())",
            "s := mut i32 0, for 0..5 ( s = s + g(try f()) - 4 ), s",
            "x := mut (own @i32 ?), x = try f(), x@",
            "x := mut (own @i32 ?), x = try f(), x = try f(), x@",
        ] {
            let src = format!(
                "g := fn (q := @i32) -> i32 ( q@ ), \
                 f := fn () -> dyad! ( try alloc 1 of i32 5 ), {read}"
            );
            assert_eq!(run(&src), (5, 0), "{src}");
        }
    }

    #[test]
    fn a_dyad_parameter_borrows_a_value_a_name_holds() {
        let f = "f := fn (a := dyad) -> i32 ( 1 )";
        for (src, want) in [
            (format!("p := try alloc 1 of i32 5, {f}, f(p)"), 1),
            (format!("p := try alloc 1 of i32 5, {f}, f.compile(), f(p)"), 1),
            (
                format!(
                    "p := try alloc 1 of i32 5, {f}, g := fn () -> i32 ( f(p) ), g.compile(), g()"
                ),
                1,
            ),
            (format!("p := try alloc 1 of i32 5, {f}, for 0..3 ( f(p).free() ), p@"), 5),
            (
                "p := try alloc 1 of i32 5, f := fn (a := dyad) -> i32 ( a@ ), f(p).free(), p@"
                    .into(),
                5,
            ),
            (format!("d := mut dyad, d = try alloc 1 of i32 5, {f}, f(d)"), 1),
            (
                "p := try alloc 1 of i32 5, f := fn (a := dyad) -> dyad ( a ), x := f(p), p@"
                    .into(),
                5,
            ),
        ] {
            assert_eq!(run_hosted(&src), (want, 0), "{src}");
            if src.starts_with("p :=") {
                assert_eq!(free_log(), vec![5], "{src}");
            }
        }
        let held = format!("{f}, g := fn (a := dyad) -> i32 ( f(a) ), g(try alloc 1 of i32 5)");
        assert_eq!(run_hosted(&held), (1, 0), "{held}");
    }

    #[test]
    fn a_dyad_frees_the_node_each_run_made() {
        for src in [
            "d := dyad (i32 7), 1",
            "m := i32 3, d := dyad (i32 m), 1",
            "(dyad (i32 7)).free(), 1",
            "d := dyad (i32 7), d.free(), 1",
            "d := dyad (i32 7), e := d, 1",
            "d := mut dyad, d = dyad (i32 7), d = dyad (i64 8), 1",
            "for 0..3 ( d := dyad (i32 2) ), 1",
            "d := dyad void, 1",
            "(dyad void).free(), 1",
            "d := mut dyad, d = dyad void, d = dyad void, 1",
            "for 0..3 ( d := dyad void ), 1",
            "(dyad (i32 7) + 1).free(), 1",
            "x := dyad (i32 7) + dyad (i32 1), 1",
            "for 0..3 ( x := dyad (i32 2) + 1 ), 1",
            "g := fn () -> dyad ( i32 5 ), (g() + 1).free(), 1",
            "g := fn () -> dyad ( i32 5 ), x := g() + g(), 1",
            "g := fn () -> dyad ( i32 5 ), x := ( g().free(), g() + 1 ), 1",
            "g := fn () -> dyad ( i32 5 ), k := fn (a := i32, b := i32) -> i32 ( a + b ), k(1, g() + 1).free(), 1",
            "q := fn (a := i32) -> i32 ( a ), q(dyad (i32 7)).free(), 1",
            "x := mut i32, x = dyad (i32 7), 1",
            "x := i32 dyad (i32 7), 1",
            "x := try i32 lossy (dyad (f64 5.5)), 1",
            "for 0..3 ( x := mut i64, x = dyad (i32 2) ), 1",
            "g := fn () -> dyad ( i32 5 ), q := fn (a := i32) -> i32 ( a ), q(g()).free(), 1",
            "g := fn () -> dyad ( i32 5 ), x := mut i32, x = g(), 1",
            "g := fn () -> dyad ( i32 5 ), x := i64 (g()), 1",
            "g := fn () -> dyad ( rational_number 1/2 ), x := mut rational_number, x = g(), 1",
            "g := fn () -> dyad ( i32 5 ), f := fn () -> i32 ( g() ), for 0..3 ( f().free() ), 1",
        ] {
            assert_eq!(run(src), (1, 0), "{src}");
        }
        for (body, call) in [
            ("f := fn (m := i32) -> i32 ( d := dyad (i32 m), 1 )", "f(i32 3)"),
            ("f := fn (m := i32) -> dyad ( dyad (i32 m) )", "a := f(i32 3), b := f(i32 4), 1"),
            ("f := fn (m := i32) -> dyad ( dyad (i32 m) )", "f(i32 3).free(), 1"),
            ("f := fn (q := dyad) -> i32 ( 1 )", "f(dyad (i32 7))"),
            ("f := fn () -> dyad ( dyad void )", "a := f(), b := f(), f().free(), 1"),
            ("f := fn () -> i32 ( d := dyad void, 1 )", "f().free(), f()"),
            ("f := fn (q := dyad) -> i32 ( 1 )", "f(dyad void)"),
            ("f := fn (m := i32) -> i32 ( dyad (i32 m) * 1 )", "f(i32 1)"),
            ("f := fn (m := i32) -> i32 ( dyad (i32 m) )", "f(i32 1)"),
            ("f := fn (m := i32) -> i32 ( return dyad (i32 m) )", "f(i32 1)"),
            ("f := fn (m := i32) -> i32 ( x := mut i32, x = dyad (i32 m), x )", "f(i32 1)"),
            (
                "q := fn (a := i32) -> i32 ( a ), f := fn (m := i32) -> i32 ( q(dyad (i32 m)) )",
                "f(i32 1)",
            ),
        ] {
            for src in [format!("{body}, {call}"), format!("{body}, f.compile(), {call}")] {
                assert_eq!(run(&src), (1, 0), "{src}");
            }
        }
        let src = "f := fn (m := i32) -> i32 ( d := dyad (i32 m), d + 1 ), f(i32 3).free(), 1";
        assert_eq!(run_hosted(src), (1, 0), "{src}");
    }

    #[test]
    fn a_static_place_s_node_is_freed_at_the_program_s_end() {
        for tail in ["1", "abort «stop»", "Z := static dyad (try alloc 1 of i32 5), abort «stop»"]
        {
            for src in [
                "V := static dyad 5",
                "V := static dyad void",
                "V := static mut dyad void, V = dyad 5, V = dyad void",
                "V := static dyad void, V.free()",
                "t := type ( V := static dyad void, W := static dyad 5 ), d := dyad void",
                "t := type ( V := static pub mut dyad void ), t.V = dyad 6",
                "t := type ( V := static pub dyad void ), t.V.free()",
                "mk := fn (T := type) -> type ( type ( V := static dyad void, x := pub T ? ) ), \
                 a := mk(i32) (1), b := mk(i32) (2), c := mk(u8) (3)",
                "f := fn () -> i32 ( V := static dyad void, 1 ), f().free(), f().free()",
                "f := fn () -> i32 ( V := static dyad void, 1 ), f.compile(), f().free(), f().free()",
                "f := fn () -> i32 ( t := type ( V := static dyad void ), 1 ), f().free(), f().free()",
            ] {
                let src = format!("{src}, {tail}");
                assert_eq!(run_program(&src), (tail == "1", 0), "{src}");
            }
        }
    }

    #[test]
    fn a_line_parsed_when_it_runs_frees_what_it_made() {
        for src in [
            "f := fn (a := dyad) -> i64 ( a ), f(i64 42).free(), 1",
            "f := fn (a := dyad) -> i64 ( a * 2 ), f(i64 21).free(), 1",
            "f := fn (a := dyad) -> i64 ( d := mut dyad, d = a, d = d * 3, d ), f(i64 2).free(), 1",
            "g := fn () -> dyad ( i64 6 ), f := fn () -> i64 ( g() ), f().free(), 1",
            "d := mut dyad, d = i64 5, for 0..3 ( d = d + 1 ), 1",
            "f := fn (a := dyad) -> dyad ( a + 1 ), x := f(i64 1), 1",
            "f := fn (a := dyad) -> i64 ( if a > 0 ( f(i64 (a - 1)) + 1 ) else ( 0 ) ), f(i64 4).free(), 1",
            "d := mut dyad, d = i64 1, g := fn (a := dyad) -> i64 ( a ), g(d).free(), 1",
            "g := fn () -> dyad ( i64 6 ), f := fn () -> i64 ( g() + 1 ), f().free(), 1",
            "g := fn () -> dyad ( i64 6 ), f := fn () -> i64 ( 1 + g() * 2 ), for 0..3 ( f().free() ), 1",
            "f := fn (a := dyad) -> void ( print «{a + 1}» ), f(i64 5), f(f64 2.5), 1",
            "f := fn (a := dyad) -> void ( print «{a + 1/2}» ), f(1/3), 1",
            "f := fn (a := dyad) -> void ( for 0..3 ( print «{a * 2}» ) ), f(i64 5), 1",
            "f := fn (a := dyad) -> void ( if a > 0 ( print «{a + 1}» ) ), f(i64 5), 1",
        ] {
            assert_eq!(run_hosted(src), (1, 0), "{src}");
        }
    }

    /// Read through the walk, as no program reaches it yet: a body's close asks the walk before
    /// `commit_fn_body` sets where its lines land, and a call reads its callee's record.
    #[test]
    fn a_held_line_whose_value_lands_in_a_new_node_carries_the_own_mark() {
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
        for (output, ends) in [("dyad", Teardown::Dyad), ("i64", Teardown::Nothing)] {
            let mut scopes = ScopeStack::new();
            scopes.push(core.root_scope);
            let src = format!("fn (a := dyad) -> {output} ( a + 1 )");
            let mut p = Parser::new(&src, &mut store, &mut trie, &core, scopes);
            let f = p.parse_expression().expect("parse");
            // SAFETY: `f` is the `fn` node just parsed; its body is its one line, or a block.
            unsafe {
                let body = *(dyad::value(f) as *const DyadPtr).add(crate::parse::FN_BODY);
                let line = if dyad::ty(body) == core.scope {
                    crate::identities::flow::first_given(&core, body)
                } else {
                    body
                };
                assert_eq!(dyad::ty(line), core.waiting.line, "{src}");
                assert_eq!(teardown_of(&core, line), ends, "{src}");
            }
        }
    }

    fn free_log() -> Vec<i64> {
        FREE_LOG.with(|l| l.borrow().clone())
    }

    /// Parse and run `src`, which must fault; returns the fault and the still-live blocks.
    fn fault(src: &str) -> (RunError, usize) {
        FREE_LOG.with(|l| l.borrow_mut().clear());
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
        let mut scopes = ScopeStack::new();
        scopes.push(core.root_scope);
        let types = &core;
        let mut p = Parser::new(src, &mut store, &mut trie, types, scopes).with_lower(&core.lower);
        let root = p.parse_sequence().expect("parse");
        let mut rt = p.into_runtime();
        // SAFETY: `root` is the scope just parsed into `store`, which outlives `rt`.
        let fault = unsafe { rt.run(root) }.expect_err("expected a fault");
        (fault, rt.live_allocs())
    }

    #[test]
    fn a_fault_ends_what_every_scope_it_leaves_holds() {
        let f = "f := fn (k := i32) -> i32! ( p := try alloc 1 of i32 7, \
                 ( q := try alloc 1 of i32 8, if (k == 1) (abort «stop») ), 0 ),\n";
        let (e, live) = fault(&format!("{f}try f(1)"));
        assert!(matches!(e, RunError::Aborted(_)), "{e:?}");
        assert_eq!(live, 0);
        assert_eq!(free_log(), vec![8, 7], "the inner scope's first");
        // Only what was declared before the fault ends.
        let (_, live) = fault(
            "k := i32 1,\np := try alloc 1 of i32 7,\nif (k == 1) (abort «stop»),\nq := try alloc 1 of i32 8,\n1",
        );
        assert_eq!(live, 0);
        assert_eq!(free_log(), vec![7]);
    }

    #[test]
    fn a_fault_in_an_if_s_condition_ends_what_its_arms_end() {
        // Neither arm runs, so the `if` frees what either would have, last declared first;
        // then the scope's end frees what it still holds.
        let g = "g := fn () -> i32 ( abort «stop» ),\n";
        for (tail, freed) in [
            ("if (g() == 1) ( a.free() )", vec![7, 8]),
            ("if (g() == 1) ( a.free() ) else ( b.free() )", vec![8, 7]),
            ("if (g() == 1) ( b.free() ) else ( c := move a, 0 )", vec![8, 7]),
            ("if (g() == 1) ( 0 ) else if (g() == 2) ( a.free() )", vec![7, 8]),
            ("if (g() == 1) ( a.free() ) else ( a.free() )", vec![7, 8]),
            ("if (g() == 1) ( b.free(), a.free() ) else ( c := move a, b.free() )", vec![8, 7]),
        ] {
            let (e, live) = fault(&format!(
                "{g}a := try alloc 1 of i32 7,\nb := try alloc 1 of i32 8,\n{tail},\n1"
            ));
            assert!(matches!(e, RunError::Aborted(_)), "{tail}: {e:?}");
            assert_eq!(live, 0, "{tail}");
            assert_eq!(free_log(), freed, "{tail}");
        }
    }

    #[test]
    fn a_line_that_fails_frees_what_it_ended_and_did_not_reach() {
        // Before its `free` or `move` the place is not NULL and the failing line's cleanup
        // frees it; after, it is NULL and nothing frees it twice.
        let g = "g := fn () -> i32 ( abort «stop» ),\n";
        for line in [
            "x := g() + (a.free(), i32 1)",
            "x := (a.free(), i32 1) + g()",
            "x := g() + (b := move a, i32 1)",
            "x := (b := move a, i32 1) + g()",
            "x := ( c := i32 1, y := g() + (a.free(), i32 1), i32 2 )",
            "x := ( c := i32 1, y := (a.free(), i32 1) + g(), i32 2 )",
        ] {
            for src in [
                format!("{g}f := fn () -> i32! ( a := try alloc 1 of i32 7, {line}, x ),\ntry f()"),
                format!("{g}a := try alloc 1 of i32 7,\n{line},\n1"),
            ] {
                let (e, live) = fault(&src);
                assert!(matches!(e, RunError::Aborted(_)), "{src}: {e:?}");
                assert_eq!(live, 0, "{src}");
                assert_eq!(free_log(), vec![7], "{src}");
            }
        }
    }

    /// The parse error `src` raises; for the fail-closed paths.
    fn parse_err(src: &str) -> ParseError {
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
        let mut scopes = ScopeStack::new();
        scopes.push(core.root_scope);
        let types = &core;
        let mut p = Parser::new(src, &mut store, &mut trie, types, scopes);
        p.parse_sequence().expect_err("expected a parse error")
    }

    #[test]
    fn alloc_counts_its_cells_and_fills_them_from_the_value() {
        assert_eq!(run("n := i32 3,\na := try alloc n of i32 7,\na@"), (7, 0));
        assert_eq!(run("a := try alloc 2 of mut i32 ?,\na@ = 4,\na@"), (4, 0));
        assert_eq!(run("a := try alloc 0 of i32 1,\n9"), (9, 0));
    }

    #[test]
    fn alloc_of_a_bare_count_is_that_many_zeroed_bytes() {
        assert_eq!(run("a := try alloc 8,\na@"), (0, 0));
        // An `@u8` is read through only; bytes to write are `alloc n of mut u8 0`.
        assert_eq!(
            parse_err("a := mut (try alloc 8),\na@ = 200,\n1"),
            ParseError::PointeeNotMutable
        );
        assert_eq!(run("a := try alloc 8 of mut u8 0,\na@ = 200,\na@"), (200, 0));
        // The count-less spelling is gone: `i32 2` is a count, so this is two bytes.
        assert_eq!(run("a := try alloc i32 2,\na@"), (0, 0));
    }

    #[test]
    fn alloc_needs_an_integer_count_and_a_value_after_of() {
        assert_eq!(parse_err("a := try alloc f64 2 of i32 1"), ParseError::UnsupportedOperands);
        assert_eq!(parse_err("a := try alloc 2 of"), ParseError::MissingOperand);
        assert_eq!(parse_err("a := try alloc of i32 1"), ParseError::MissingOperand);
        assert!(matches!(
            try_run("n := i32 0 - 1,\na := try alloc n of i32 1,\n1"),
            Err(RunError::BadCount(-1))
        ));
    }

    #[test]
    fn a_plain_number_count_lands_in_u64() {
        assert_eq!(run("a := try alloc 3000000000 of u8 0,\n7"), (7, 0));
        assert_eq!(parse_err("a := try alloc -1 of u8 0"), ParseError::UncomputableLiteral);
        assert_eq!(run("a := try alloc (if true (2) else (3)) of i32 7,\na@"), (7, 0));
        assert_eq!(
            parse_err("a := try alloc (if true (1/2) else (3)) of u8 0"),
            ParseError::UncomputableLiteral
        );
        // A `u64` count past `i64::MAX` is too big a block, never a negative one.
        let e = try_run("n := u64 lossy (i64 -1),\na := try alloc n of u8 0,\n1");
        assert!(
            matches!(&e, Err(RunError::Raised(hop)) if hop.0 == "error.out_of_memory"),
            "{e:?}"
        );
    }

    #[test]
    fn an_alloc_that_gets_no_memory_gives_error_out_of_memory() {
        let refused = ("error.out_of_memory".to_string(), "this alloc got no memory".to_string());
        // A block too big for the address space, and one whose size overflows a word.
        for count in ["100000000000000000", "3000000000000000000"] {
            let e = try_run(&format!("p := try alloc {count} of i64 0,\n1"));
            assert!(matches!(&e, Err(RunError::Raised(hop)) if **hop == refused), "{e:?}");
        }
        // Each call gives its own error, of two hops: the `alloc`'s and the `try`'s.
        let g = "g := fn () -> i32! ( p := try alloc 100000000000000000 of i64 0, 1 ),\n";
        assert_eq!(run(&format!("{g}r := g(),\ns := g(),\nr.err.size + s.err.size")), (4, 0));
    }

    #[test]
    fn alloc_reads_back_and_frees_at_scope_exit() {
        let (v, live) = run("a := try alloc 1 of i32 5,\na@");
        assert_eq!(v, 5);
        assert_eq!(live, 0, "scope exit frees the allocation");
    }

    #[test]
    fn an_early_return_runs_the_teardowns_of_every_scope_it_leaves() {
        let f = "f := fn (n := i32) -> i32! ( p := try alloc 1 of i32 42, \
                 ( q := try alloc 1 of i32 1, for i in 0..n ( if (i == 2) (return p@ + q@) ) ), 0 ),\n";
        assert_eq!(run(&format!("{f}try f(5)")), (43, 0));
        assert_eq!(run(&format!("{f}try f(1)")), (0, 0));
    }

    #[test]
    fn a_return_ends_what_the_scope_holds_at_its_line() {
        let f = "f := fn (c := i32) -> i32! ( a := try alloc 1 of i32 5, \
                 if (c == 1) (return 1), a.free(), 2 ),\n";
        assert_eq!(run(&format!("{f}(try f(1)) + (try f(0))")), (3, 0));
        assert_eq!(free_log(), vec![5, 5], "freed once on each path");
        // A name declared after the return is not held there yet.
        let g = "g := fn (c := i32) -> i32! ( if (c == 1) (return 1), \
                 a := try alloc 1 of i32 5, a@ ),\n";
        assert_eq!(run(&format!("{g}(try g(1)) + (try g(0))")), (6, 0));
        assert_eq!(free_log(), vec![5]);
    }

    #[test]
    fn a_return_frees_what_its_line_ends_after_it() {
        // Freed once on each path, by whichever end the path reaches first: the `return`, a
        // block it leaves, the `if` it leaves, or the line's own `free`.
        let (ret, other) =
            ("(if (c == 1) (return 5), i32 2)", "(if (c == 1) (return 5) else (a.free()), i32 2)");
        let bodies = [
            format!("x := {ret} + (a.free(), i32 1)"),
            format!("x := ( ({ret}).free(), i32 7 ) + (a.free(), i32 1)"),
            format!("x := ( ({ret} + (a.free(), i32 1)).free(), i32 7 )"),
            format!("x := (a.free(), i32 1) + {ret}"),
            format!("x := ( ({ret}).free(), a.free(), i32 1 )"),
            format!("x := {other} + 1"),
            format!("x := (if (c > 0) ( ({ret}).free(), a.free(), i32 2 ) else (i32 3)) + 1"),
            format!("x := if ({ret} == 2) (a.free(), i32 1) else (i32 3)"),
        ];
        for body in bodies {
            let f =
                format!("f := fn (c := i32) -> i32! ( a := try alloc 1 of i32 7, {body}, x ),\n");
            for c in [1, 0] {
                let (v, live) = run(&format!("{f}try f({c})"));
                assert_eq!(live, 0, "{body}: c = {c}");
                assert_eq!(free_log(), vec![7], "{body}: c = {c}");
                if c == 1 {
                    assert_eq!(v, 5, "{body}");
                }
            }
        }
        // A name the block holds; the return's frees run where the names' lives end, before
        // the end of the block it leaves.
        let block = format!(
            "( b := try alloc 1 of i32 8, ({ret} + (a.free(), b.free(), i32 1)).free(), d := try alloc 1 of i32 9, d@ )"
        );
        let f =
            format!("f := fn (c := i32) -> i32! ( a := try alloc 1 of i32 7, x := {block}, x ),\n");
        assert_eq!(run(&format!("{f}try f(1)")), (5, 0));
        assert_eq!(free_log(), vec![8, 7]);
        assert_eq!(run(&format!("{f}try f(0)")), (9, 0));
        assert_eq!(free_log(), vec![7, 8, 9]);
    }

    #[test]
    fn the_address_of_a_held_name_does_not_leave_its_scope() {
        for src in [
            "p := ( c := try alloc 1 of i32 7, &c ),\n1",
            "f := fn () -> @@i32! ( c := try alloc 1 of i32 7, &c )",
            "f := fn (n := i32) -> i32! ( c := try alloc 1 of i32 7, if (n > 2) (return &c), 0 )",
        ] {
            assert_eq!(parse_err(src), ParseError::AddressOfHeld, "{src}");
        }
    }

    #[test]
    fn alloc_inside_a_function_frees_when_the_call_returns() {
        let (v, live) =
            run("main := fn () -> i32! ( p := try alloc 1 of i32 42, p@ ),\ntry main()");
        assert_eq!(v, 42);
        assert_eq!(live, 0, "the call's frame scope frees its alloc");
    }

    #[test]
    fn early_free_does_not_double_free() {
        let (v, live) = run("a := try alloc 1 of i32 3,\na.free(),\n99");
        assert_eq!(v, 99);
        assert_eq!(live, 0, "free frees once; the scope's end holds it no more");
        assert_eq!(free_log(), vec![3], "exactly one free happened");
    }

    #[test]
    fn move_moves_ownership_and_the_source_scope_frees_nothing() {
        let (v, live) = run("a := try alloc 1 of i32 7,\nb := move a,\nb@");
        assert_eq!(v, 7);
        assert_eq!(live, 0, "the moved pointer is freed once, through b");
        assert_eq!(free_log(), vec![7], "move does not double-free the source");
    }

    #[test]
    fn move_moves_the_value_of_any_name() {
        // A scalar is copied at its width, a borrowed pointer stays a borrow; the name ends.
        assert_eq!(run("a := i32 5,\nb := move a,\nb"), (5, 0));
        assert_eq!(run("a := i64 7,\nb := move a,\nb + 1"), (8, 0));
        assert_eq!(run("x := i32 3,\nq := &x,\nr := move q,\nr@"), (3, 0));
        assert_eq!(
            run("f := fn (n := i32) -> i32 ( m := move n, m + 1 ),\nf.compile(),\nf(4)"),
            (5, 0)
        );
        assert_eq!(
            parse_err("a := i32 5,\nb := move a,\na"),
            ParseError::Resolve(ResolveError::Dead("a".into()))
        );
        // A field moves only what it owns.
        assert_eq!(
            parse_err("p := type ( x := pub i32, y := i32 ),\nq := p (1, 2),\nb := move q.x"),
            ParseError::MoveOfUnownedPath
        );
    }

    #[test]
    fn move_out_of_an_inner_block_frees_at_the_outer_owner() {
        let (v, live) = run("b := ( a := try alloc 1 of i32 8, move a ),\nb@");
        assert_eq!(v, 8);
        assert_eq!(live, 0);
        assert_eq!(free_log(), vec![8], "freed once, at the outer owner");
    }

    #[test]
    fn teardown_runs_lifo() {
        let (_v, live) = run("a := try alloc 1 of i32 10,\nb := try alloc 1 of i32 20,\n0");
        assert_eq!(live, 0);
        assert_eq!(free_log(), vec![20, 10], "LIFO := last ? allocated frees first");
    }

    #[test]
    fn a_freed_name_takes_no_later_free() {
        // A later `a.free()` is a use of a dead name, refused before anything runs.
        assert_eq!(
            parse_err("a := try alloc 1 of i32 4,\na.free(),\na.free(),\n1"),
            ParseError::Resolve(ResolveError::Dead("a".into()))
        );
    }

    #[test]
    fn a_dead_name_may_be_redeclared_after_move() {
        // LIFO: the new `a` (9) frees before `b` (7).
        let (v, live) =
            run("a := try alloc 1 of i32 7,\nb := move a,\na := try alloc 1 of i32 9,\na@ + b@");
        assert_eq!(v, 16);
        assert_eq!(live, 0);
        assert_eq!(free_log(), vec![9, 7], "a fresh place; the old one held up to the move");
    }

    #[test]
    fn a_read_after_move_is_refused() {
        assert_eq!(
            parse_err("a := try alloc 1 of i32 7,\nb := move a,\na@"),
            ParseError::Resolve(ResolveError::Dead("a".into()))
        );
    }

    #[test]
    fn a_write_after_move_is_refused() {
        assert_eq!(
            parse_err("a := mut (try alloc 1 of i32 7),\nb := move a,\na = b"),
            ParseError::Resolve(ResolveError::Dead("a".into()))
        );
    }

    #[test]
    fn a_pass_after_free_is_refused_in_the_same_line() {
        // While the line is still parsing the entry's `end` is the `free` node itself.
        assert_eq!(
            parse_err(
                "h := fn (x := i32, p := @i32) -> i32 ( x ),\na := try alloc 1 of i32 1,\nh(a.free(), a)"
            ),
            ParseError::Resolve(ResolveError::Dead("a".into()))
        );
    }

    #[test]
    fn a_move_inside_a_nested_block_ends_the_outer_name_after_the_block() {
        assert_eq!(
            parse_err(
                "a := try alloc 1 of i32 7,\nc := i32 1,\nif (c == 1) ( b := move a, x := b@ ),\na@"
            ),
            ParseError::Resolve(ResolveError::Dead("a".into()))
        );
        // On both paths the old `a` ends at the `if`: moved into `b`, freed at the arm's end,
        // or freed in the arm the else-less `if` gains.
        for c in [0, 1] {
            let (v, live) = run(&format!(
                "a := try alloc 1 of i32 7,\nc := i32 {c},\nif (c == 1) ( b := move a, x := b@ ),\n\
                 a := try alloc 1 of i32 9,\na@"
            ));
            assert_eq!((v, live), (9, 0), "c = {c}");
            assert_eq!(free_log(), vec![7, 9], "c = {c}: the old a at the if, the new at the end");
        }
    }

    #[test]
    fn an_if_frees_what_one_arm_ended_at_the_end_of_the_other() {
        for c in [0, 1] {
            for body in [
                "if (c == 1) ( b := move a, x := b@ )",
                "if (c == 1) ( a.free() ) else ( x := 2 )",
                "if (c == 1) ( x := 2 ) else ( a.free() )",
                "if (c == 1) ( x := 2 ) else if (c == 3) ( x := 4 ) else ( b := move a, x := b@ )",
                "( if (c == 1) ( a.free() ), x := 5 )",
            ] {
                let src = format!("a := try alloc 1 of i32 7,\nc := i32 {c},\n{body},\n1");
                assert_eq!(run(&src), (1, 0), "c = {c}: {body}");
                assert_eq!(free_log(), vec![7], "c = {c}: {body}: freed once");
            }
        }
    }

    #[test]
    fn each_arm_of_an_if_starts_from_the_names_as_they_stood_when_it_began() {
        // What one arm ends the arms written after it still read and end, and an arm that ends
        // the name gets nothing more for it at its end.
        for (body, values) in [
            ("if (c == 1) ( a@ ) else ( a.free(), i32 0 )", [0, 7, 0]),
            ("if (c != 1) ( a.free(), i32 0 ) else ( a@ )", [0, 7, 0]),
            ("if (c == 1) ( b := move a, b@ ) else ( a.free(), i32 0 )", [0, 7, 0]),
            (
                "if (c == 1) ( a.free(), i32 1 ) else if (c == 2) ( a@ ) else ( b := move a, b@ )",
                [7, 1, 7],
            ),
            (
                "if (c == 1) ( a.free(), i32 1 ) else if (a@ == 7) ( a.free(), i32 2 ) else ( i32 3 )",
                [2, 1, 2],
            ),
            (
                "if (c > 0) ( if (c == 1) ( a.free(), i32 1 ) else ( a@ ) ) else ( a.free(), i32 0 )",
                [0, 1, 7],
            ),
        ] {
            for (c, value) in values.into_iter().enumerate() {
                let src = format!("a := try alloc 1 of i32 7,\nc := i32 {c},\nx := {body},\nx");
                assert_eq!(run(&src), (value, 0), "c = {c}: {body}");
                assert_eq!(free_log(), vec![7], "c = {c}: {body}: freed once");
            }
        }
        // The name is still live in the later arm, where a declaration of its spelling is one of
        // the arm's own scope and hides it, and it is dead after the `if`, in its own line too.
        let src = "a := try alloc 1 of i32 7,\nc := i32 1,\n\
                   if (c == 1) ( b := move a, x := b@ ) else ( a := i32 3 ),\n0";
        assert_eq!(run(src), (0, 0));
        assert_eq!(free_log(), vec![7], "freed once, by `b`");
        let dead = || ParseError::Resolve(ResolveError::Dead("a".into()));
        for (tail, refused) in [
            ("if (c == 1) ( a.free() ) else ( a.free() ),\na@", dead()),
            ("x := (if (c == 1) ( a.free(), i32 0 ) else ( i32 1 )) + a@", dead()),
            ("if (c == 1) ( a.free() ) else if (c == 2) ( x := 2 ) else ( a.free() ),\na@", dead()),
        ] {
            let src = format!("a := try alloc 1 of i32 7,\nc := i32 1,\n{tail}");
            assert_eq!(parse_err(&src), refused, "{tail}");
        }
    }

    #[test]
    fn a_branch_the_pass_drops_ends_no_name() {
        // A bare untaken branch is parsed only to find where it ends; it never runs.
        for src in [
            "a := try alloc 1 of i32 7,\nif true ((1).free()) else move a,\na@",
            "a := try alloc 1 of i32 7,\nif false (a.free()),\na@",
        ] {
            assert_eq!(run(src), (7, 0), "{src}");
            assert_eq!(free_log(), vec![7], "{src}: freed once, at the end");
        }
        assert_eq!(
            parse_err("a := try alloc 1 of i32 7,\nif false a.free(),\na@"),
            ParseError::BareArmEnd
        );
    }

    #[test]
    fn a_return_before_a_move_frees_what_it_would_have_moved() {
        // The arm that does not move frees on its way out; the moving arm holds the name up to
        // the line that moves it.
        let f = "f := fn (c := i32) -> i32! ( a := try alloc 1 of i32 7, \
                 if (c > 0) ( if (c == 2) (return 9), b := move a, b@ ) else ( return 2 ) ),\n";
        assert_eq!(run(&format!("{f}(try f(0)) + (try f(1)) + (try f(2))")), (18, 0));
        assert_eq!(free_log(), vec![7, 7, 7]);
    }

    #[test]
    fn a_move_of_an_outer_name_inside_a_loop_body_is_refused() {
        // The next pass would read a dead name.
        assert_eq!(
            parse_err(
                "a := try alloc 1 of i32 7,\nc := mut i32 1,\nwhile (c == 1) ( b := move a, c = 0 )"
            ),
            ParseError::MoveOfOuterName
        );
        assert_eq!(
            parse_err("a := try alloc 1 of i32 7,\nfor i in 0..2 ( b := move a )"),
            ParseError::MoveOfOuterName
        );
        assert_eq!(
            parse_err("a := try alloc 1 of i32 7,\nfor i in 0..2 ( a.free() )"),
            ParseError::MoveOfOuterName
        );
        // A `while` condition runs every pass as its body does.
        assert_eq!(
            parse_err(
                "a := try alloc 1 of i32 7,\nc := mut i32 0,\nwhile ((a.free(), c) < 2) ( c = c + 1 )"
            ),
            ParseError::MoveOfOuterName
        );
        // A range runs once, before the first pass.
        assert_eq!(run("a := try alloc 1 of i32 7,\nc := mut i32 0,\nfor i in 0..(a.free(), i32 3) ( c = c + 1 ),\nc"), (3, 0));
        // A body with no bracket is a scope as a bracketed one is, and a bracket inside either
        // runs every pass as the body does.
        for src in [
            "a := try alloc 1 of i32 7,\nc := mut bool false,\nwhile c b := move a",
            "a := try alloc 1 of i32 7,\nfor i in 0..2 b := move a",
            "a := try alloc 1 of i32 7,\nc := mut bool false,\nwhile (b := move a, c) ()",
            "a := try alloc 1 of i32 7,\nfor i in 0..2 ( ( b := move a ) )",
            "a := try alloc 1 of i32 7,\nf := fn () -> i32 ( for i in 0..2 ( b := move a ), 1 )",
        ] {
            assert_eq!(parse_err(src), ParseError::MoveOfOuterName, "{src}");
        }
    }

    #[test]
    fn a_body_that_runs_once_may_move_an_outer_name() {
        // An `if` arm runs at most once; a name declared in a loop body is the body's own.
        assert_eq!(
            run("a := try alloc 1 of i32 7,\nc := mut bool true,\nif c ( b := move a ),\n1"),
            (1, 0)
        );
        assert_eq!(run("for i in 0..2 ( a := try alloc 1 of i32 7, b := move a ),\n1"), (1, 0));
    }

    #[test]
    fn free_ends_the_name_of_a_plain_value() {
        let (v, live) = run("n := i32 5,\nn.free(),\nn := i32 6,\nn");
        assert_eq!(v, 6);
        assert_eq!(live, 0);
        assert_eq!(
            parse_err("n := i32 5,\nn.free(),\nn + 1"),
            ParseError::Resolve(ResolveError::Dead("n".into()))
        );
    }

    #[test]
    fn a_freed_parameter_is_reusable_in_its_body_and_still_compiles() {
        // A parameter is same-level with the body; the inert free lowers to unit, so the
        // function compiles.
        let (v, live) =
            run("f := fn (n := i32) -> i32 ( n.free(), n := i32 4, n ),\nf.compile(),\nf(1)");
        assert_eq!(v, 4);
        assert_eq!(live, 0);
    }

    #[test]
    fn a_move_of_an_outer_name_inside_a_fn_body_is_refused() {
        // A function may own only what its parameters hand it.
        assert_eq!(
            parse_err("a := try alloc 1 of i32 7,\nf := fn () -> i32 ( b := move a, b@ )"),
            ParseError::MoveOfOuterName
        );
    }

    /// A record type that fills `free`, so its values live behind a pointer of their own.
    const KEPT: &str =
        "r := type ( n := pub mut i32, free := static pub fn () -> void ( print «freed {n}» ) ),\n";

    #[test]
    fn a_record_behind_its_pointer_is_freed_once_and_never_leaks() {
        let body = "a := r(1), b := a, a.free(), c := mut r, c.n = 2, b.n + c.n";
        for (tail, want) in [
            ("a := r(1),\na.n".to_string(), 1),
            ("a := r(1),\nb := a,\na.free(),\nb.n".into(), 1),
            ("a := r(1),\nb := move a,\nb.n".into(), 1),
            ("a := mut r,\n1".into(), 1),
            ("a := mut r,\na = r(3),\na = r(4),\na.n".into(), 4),
            ("a := mut r,\na.n = 7,\na.n".into(), 7),
            ("p := try alloc 1 of r(1),\np@.free(),\np@.free(),\n1".into(), 1),
            ("p := try alloc 1 of mut r(1),\np@ = r(2),\np@.free(),\n1".into(), 1),
            ("r(1).free(),\n1".into(), 1),
            ("f := fn () -> r ( r(2) ),\nx := f(),\nx.n".into(), 2),
            ("d := dyad (r(1)),\ne := d,\n1".into(), 1),
            (
                "h := type ( b := mut r, free := static pub fn () -> void ( b.free() ) ),\na := r(1),\nv := h(a),\n1"
                    .into(),
                1,
            ),
            (format!("f := fn () -> i32 ( {body} ),\nf()"), 3),
            (format!("f := fn () -> i32 ( {body} ),\nf.compile(),\nf()"), 3),
        ] {
            assert_eq!(run(&format!("{KEPT}{tail}")), (want, 0), "{tail}");
        }
        let g = "g := fn () -> i32 ( abort «stop» ),\nk := fn (q := @r) -> i32 ( q@.n ),\n";
        for body in [
            "a := r(1), x := ( a.free(), g() ), x",
            "x := k(&r(3)) + g(), x",
            "x := g() + k(&r(3)), x",
            "for i in 0..2 ( x := (if i == 1 g() else i32 0) + k(&r(i)) ), 0",
        ] {
            for c in ["", "f.compile(),\n"] {
                let (e, live) = fault(&format!("{KEPT}{g}f := fn () -> i32 ( {body} ),\n{c}f()"));
                assert!(matches!(e, RunError::Aborted(_)), "{body} {c}{e:?}");
                assert_eq!(live, 0, "{body} {c}");
            }
        }
    }

    /// ›A value of several fields is filled one field at a time‹ [[R105]]: a default is a write, so
    /// the value `v := T` starts with its defaults is ended as any other, written whole or not.
    #[test]
    fn a_value_that_starts_with_a_default_is_ended_once_and_never_leaks() {
        let defs = "s := type ( k := pub mut i32, n := pub mut i32 7, \
                    free := static pub fn () -> void ( print «freed {n}» ) ),\n\
                    o := type ( p := pub mut s, free := static pub fn () -> void ( p.free() ) ),\n\
                    g := fn () -> i32 ( abort «stop» ),\n";
        for body in [
            "v := mut s, 1",
            "v := mut s, v.free(), 1",
            "v := mut s, v = s(4, 5), 1",
            "v := mut s, v.k = 3, u := move v, 1",
            "v := mut s, if v.n == 7 ( v = s(4, 5) ), 1",
            "for 0..3 ( v := mut s ), 1",
            "v := mut o, 1",
            "v := mut o, v.p = s(4, 5), 1",
            "v := mut vec i32, 1",
            "v := mut vec i32, v = vec i32 [1, 2], 1",
            "v := mut array i32, 1",
            "v := mut array i32, v = array i32 [1, 2], 1",
            "v := mut array s, 1",
        ] {
            for c in ["", "f.compile(),\n"] {
                let src = format!("{defs}f := fn () -> i32 ( {body} ),\n{c}f()");
                assert_eq!(run(&src), (1, 0), "{body} {c}");
            }
        }
        let held = "h := type ( a := pub s, b := pub array i32 [1, 2], c := pub vec s [s(1, 2)], y := pub i32 g(), \
                    free := static pub fn () -> void ( c.free(), b.free(), a.free() ) ),\n\
                    i := type ( a := pub vec i32 [1], q := pub h, free := static pub fn () -> void ( q.free(), a.free() ) ),\n";
        for body in ["v := mut o, g()", "v := h, 1", "v := i, 1", "for 0..2 ( v := i ), 1"] {
            for c in ["", "f.compile(),\n"] {
                let src = format!("{defs}{held}f := fn () -> i32 ( {body} ),\n{c}f()");
                let (e, live) = fault(&src);
                assert!(matches!(e, RunError::Aborted(_)), "{body} {c}{e:?}");
                assert_eq!(live, 0, "{body} {c}");
            }
        }
    }

    /// `x`, a record with two owning fields, `p` holding 5 and `q` 6.
    const PAIR: &str = "r := type ( p := pub mut own @i32 ?, q := pub mut own @i32 ?, \
        free := static pub fn () -> void ( p.free(), q.free() ), s := static fn () -> i32 ( 2 ) ),\n\
        x := mut r,\na := try alloc 1 of i32 5,\nx.p = move a,\nb := try alloc 1 of i32 6,\nx.q = move b,\n";

    #[test]
    fn a_field_of_a_record_that_fills_free_is_never_ended_alone() {
        let refused = |path: &str| ParseError::EndUnderFree(Box::new((path.into(), "x".into())));
        for (tail, want) in [
            ("c := move x.p,\nc@", refused("x.p")),
            ("x.p.free(),\n1", refused("x.p")),
            ("x.q.free(),\nx.p@", refused("x.q")),
            ("k := i32 1,\nif (k == 1) ( c := move x.p, 1 ),\n1", refused("x.p")),
            ("for i in 0..2 ( c := move x.p )", ParseError::MoveOfOuterName),
            ("f := fn () -> i32 ( c := move x.p, c@ )", ParseError::MoveOfOuterName),
        ] {
            assert_eq!(parse_err(&format!("{PAIR}{tail}")), want, "{tail}");
        }
        // `x` frees both fields, at its end.
        assert_eq!(run(&format!("{PAIR}x.p@ + x.q@")), (11, 0));
    }

    /// `q`, a record whose type fills no `free`, `x` holding 5 and `y` 6.
    const PLAIN: &str =
        "r := type ( x := pub i32, y := pub i32, s := pub static fn () -> i32 ( 2 ) ),\n\
        q := r (5, 6),\n";

    #[test]
    fn a_freed_path_ends_and_its_name_is_dead_as_a_whole() {
        let dead = |n: &str| ParseError::Resolve(ResolveError::Dead(n.into()));
        for (tail, want) in [
            ("q.x.free(),\nq.x", dead("q.x")),
            ("q.x.free(),\nq.x.free()", dead("q.x")),
            ("q.x.free(),\nq", dead("q")),
            ("q.x.free(),\nd := move q", dead("q")),
            ("q.x.free(),\nq.s()", dead("q")),
            ("q.x.free(),\nh := fn (v := r) -> i32 ( 1 ),\nh(q)", dead("q")),
            ("g := fn () -> i32 ( q.y ),\nq.x.free(),\ng()", dead("q")),
            ("q.x.free(),\nq := r (1, 2)", dead("q")),
            ("k := i32 1,\nif (k == 1) ( q.x.free() ),\nq.x", dead("q.x")),
            ("for i in 0..2 ( q.x.free() )", ParseError::MoveOfOuterName),
            ("f := fn () -> i32 ( q.x.free(), 1 )", ParseError::MoveOfOuterName),
            // A field that owns nothing moves nowhere yet.
            ("c := move q.x,\nc", ParseError::MoveOfUnownedPath),
        ] {
            assert_eq!(parse_err(&format!("{PLAIN}{tail}")), want, "{tail}");
        }
        for (tail, want) in [
            ("q.x.free(),\nq.y", 6),
            ("k := i32 1,\nif (k == 1) ( q.x.free() ),\nq.y", 6),
            ("k := i32 0,\nif (k == 1) ( q.x.free() ),\nq.y", 6),
            ("f := fn () -> i32 ( p := r (1, 2), p.x.free(), p.y ),\nf.compile(),\nf()", 2),
        ] {
            assert_eq!(run(&format!("{PLAIN}{tail}")), (want, 0), "{tail}");
        }
    }

    /// A value whose owning field holds an array, in the array's shape: `bag ()` is a node
    /// whose run makes a new `bagged`, and `bag` with no bracket is `bagged`.
    const BAG: &str = "import file «./identities/array.logos», t := type array i32, \
        bagged := type ( \
            items := pub mut t, \
            free := static pub fn () -> void ( items.free() ), \
            parse := static pub fn (tape := parsing_tape) -> void! ( tape.is_constructed[0] = true ) ), \
        bag := type ( \
            output_type := type, \
            run := static pub fn () -> output_type ( v := mut output_type, v.items = array i32 [4, 5, 6], move v ), \
            associativity := static pub left, \
            parse := static pub fn (tape := parsing_tape) -> void! ( \
                if (tape[1]:type == scope) ( \
                    tape[0].type = bag, tape[0].output_type = bagged, tape.remove(1) \
                ) else ( tape[0] = bagged ), \
                tape.is_constructed[0] = true \
            ) ),\n";

    #[test]
    fn a_value_the_pass_ran_early_ends_once() {
        let defs = "p := fn () -> (own @i32)! ( try alloc 1 of i32 5 ), g := fn () -> dyad ( i32 2 ), \
                    k := fn (a := @i32, b := i32) -> i32 ( a@ + b ), \
                    h := fn () -> i32 ( 1 ), k3 := fn (a := @i32, b := i32, c := i32) -> i32 ( a@ + b + c )";
        // Held by the call, or by the line where the callee holds nothing: freed once either way.
        for (tail, want) in [
            ("k(try p(), g() + 1)", 8),
            ("k3(try p(), h(), ( s := static h(), s ))", 7),
            ("x := k(try p(), g() + 1), x", 8),
            ("x := ( h().free(), k(try p(), g() + 1) ), x", 8),
            ("q := fn () -> i32! ( k(try p(), g() + 1) ), (try q()) + (try q())", 16),
            (
                "q := fn () -> i32! ( k(try p(), g() + 1) ), s := mut i32 0, \
                 for 0..20 ( s = s + (try q()) ), s",
                160,
            ),
        ] {
            assert_eq!(run_hosted(&format!("{defs}, {tail}")), (want, 0), "{tail}");
        }
        assert_eq!(run(&format!("{BAG}l := array bagged [bag (), bag ()], l[1].items[0]")), (4, 0));
    }

    #[test]
    fn an_owning_field_frees_its_array_once_through_the_owner_s_free() {
        for (tail, want) in [
            ("b := bag (), b.items[1]", 5),
            ("b := bag (), b.free(), 2", 2),
            ("f := fn () -> i32 ( b := bag (), b.items[2] ), f() + f()", 12),
            ("l := array bagged [bag (), bag ()], l[1].items[0]", 4),
            ("b := bag (), l := array bagged [move b], l[0].items.size", 3),
            ("a := mut t, a = array i32 [7], a[0]", 7),
        ] {
            assert_eq!(run(&format!("{BAG}{tail}")), (want, 0), "{tail}");
        }
        // `=` into an owned field frees the array it displaces.
        for tail in [
            "b := mut bag (), x := array i32 [1], b.items = move x, b.items[0]",
            "b := mut bag (), b.items = array i32 [1], b.items[0]",
            "a := mut t, a = array i32 [5], a = array i32 [1], a[0]",
            "a := mut array i32 [5], a = array i32 [a[0] - 4], a[0]",
        ] {
            assert_eq!(run(&format!("{BAG}{tail}")), (1, 0), "{tail}");
        }
        // The count sees the array: a free that leaves the field alone leaks its one block.
        let forgetful = BAG.replace(
            "free := static pub fn () -> void ( items.free() )",
            "free := static pub fn () -> void ( (0).free() )",
        );
        assert_eq!(run(&format!("{forgetful}b := bag (), 1")), (1, 1));
    }

    /// A value laid out as a `vec`'s, whose elements are read only, so `append` writes only the
    /// cell past them; `rows (…)` makes one as `vec i32 […]` does.
    const ROW: &str = "row := type ( \
            element_type := pub static type i32, \
            ptr := pub mut own @element_type ?, \
            size := pub mut u64 0, \
            capacity := pub mut u64 0, \
            free := static pub fn () -> void ( for i in 0..size ( (ptr + i)@.free() ), ptr.free() ), \
            at := pub static fn (k := u64) -> element_type ( (ptr + k)@ ), \
            append := pub static fn (x := element_type) -> void ( \
                if size == capacity ( \
                    room := if capacity == 0 ( u64 4 ) else ( capacity * 2 ), \
                    p := (alloc room of mut element_type ?).value, \
                    w := p + 0, \
                    for i in 0..size ( (w + i)@ = move (ptr + i)@ ), \
                    ptr = move p, \
                    capacity = room \
                ), \
                (ptr + size)@ = x, \
                size = size + 1 \
            ), \
            parse := static pub fn (tape := parsing_tape) -> void! ( tape.is_constructed[0] = true ) ), \
        rows := type ( \
            elements := scope, \
            output_type := type, \
            run := static pub fn () -> output_type ( \
                v := mut output_type, \
                p := (alloc elements.dyads.size of mut i32 ?).value, \
                w := p + 0, \
                v.ptr = move p, \
                v.capacity = elements.dyads.size, \
                for i in 0..elements.dyads.size ( (w + i)@ = elements.dyads[i], v.size = i + 1 ), \
                move v \
            ), \
            associativity := static pub left, \
            parse := static pub fn (tape := parsing_tape) -> void! ( \
                if (tape[1]:type == scope) ( \
                    tape[0].type = rows, tape[0].elements = tape[1], tape[0].output_type = row, tape.remove(1) \
                ) else ( tape[0] = row ), \
                tape.is_constructed[0] = true \
            ) ),\n";

    #[test]
    fn append_moves_the_elements_to_a_block_twice_as_big_when_size_reaches_capacity() {
        let grown = "f := fn (n := i32) -> u64 ( \
                     v := mut rows (1, 2), for k in 0..n ( v.append(k * 10) ), v.capacity * 100 + v.size ), ";
        let summed = "g := fn (n := i32) -> i32 ( \
                      v := mut rows (1, 2), for k in 0..n ( v.append(k * 10) ), \
                      s := mut i32 0, for i in 0..v.size ( s = s + v.at(i) ), s ), ";
        for (tail, want) in [
            // 2 fill the first block; the third moves them to 4, the fifth to 8, the ninth to 16.
            (format!("{grown}f(7)"), 1609),
            (format!("{grown}f(2)"), 404),
            (format!("{grown}f(0)"), 202),
            (format!("{grown}f.compile(), f(7)"), 1609),
            (format!("{grown}f.compile(), f(2)"), 404),
            (format!("{summed}g(7)"), 213),
            (format!("{summed}g.compile(), g(7)"), 213),
            (format!("{summed}g.compile(), g(2)"), 13),
            (
                "v := mut rows (1, 2), for k in 0..9 ( v.append(i32 k * 10) ), v.at(10)"
                    .to_string(),
                80,
            ),
            (
                "v := mut rows (1, 2), for k in 0..9 ( v.append(i32 k * 10) ), v.at(1)".to_string(),
                2,
            ),
        ] {
            assert_eq!(run(&format!("{ROW}{tail}")), (want, 0), "{tail}");
        }
    }

    #[test]
    fn append_moves_elements_that_fill_free_so_each_is_freed_once() {
        // Each `cell` owns a block holding its `k`, which its `free` ends through a name, so the
        // log sees it; the copy `append` takes of `c` holds a block of its own.
        let cells = "cell := type ( held := pub mut own @ mut i32 ?, \
                     free := static pub fn () -> void ( p := move held, p.free() ) ), ";
        let row = ROW
            .replace("element_type := pub static type i32", "element_type := pub static type cell");
        let summed = "f := fn (n := i32) -> i32 ( \
                      none := (alloc 0 of mut cell ?).value, \
                      v := mut row, v.ptr = move none, v.size = 0, v.capacity = 0, for k in 0..n ( \
                      c := mut cell, c.held = (alloc 1 of mut i32 k).value, v.append(c) ), \
                      s := mut i32 0, for i in 0..v.size ( s = s + v.at(i).held@ ), s ), ";
        // 6 grows the block twice, moving 4 cells, then 4 again with the 2 after them.
        for (n, want) in [(6, 15), (4, 6), (0, 0)] {
            let src = format!("{cells}{row}{summed}f({n})");
            assert_eq!(run(&src), (want, 0), "{src}");
            let mut freed = free_log();
            freed.sort_unstable();
            let each_twice: Vec<i64> = (0..n).flat_map(|k| [k, k]).collect();
            assert_eq!(freed, each_twice, "each `c` and each element freed once: {src}");
        }
    }

    #[test]
    fn a_move_out_of_a_type_s_own_block_is_followed_by_a_write_that_gives_the_block_up() {
        let boxed = |take: &str| {
            format!(
                "box := type ( ptr := pub mut own @ mut i32 ?, \
                 free := static pub fn () -> void ( ptr.free() ), take := pub static fn () -> i32 ( {take} ) ), "
            )
        };
        let fresh = "ptr = (alloc 1 of mut i32 0).value";
        for take in [
            "move ptr@".to_string(),
            format!("x := move ptr@, if true ( {fresh} ), x"),
            format!("x := mut i32 0, if true ( x = move ptr@ ), if true ( {fresh} ), x"),
        ] {
            assert_eq!(
                parse_err(&format!("{}0", boxed(&take))),
                ParseError::BlockKeptAfterMove(Box::new("ptr".into())),
                "{take}"
            );
        }
        let filled = "b := mut box, b.ptr = (alloc 1 of mut i32 7).value, ";
        for take in [
            format!("x := move ptr@, {fresh}, x"),
            format!("x := mut i32 0, if true ( x = move ptr@ ), {fresh}, x"),
        ] {
            assert_eq!(run(&format!("{}{filled}b.take() * 10 + b.ptr@", boxed(&take))), (70, 0));
        }
        // Outside a type's own code a cell still moves only what it owns, and a `free` of a cell
        // reached through the value a `static` function is about is still refused.
        assert_eq!(
            parse_err("p := (alloc 2 of mut i32 5).value, x := move (p + 1)@, x"),
            ParseError::MoveOfUnownedPath
        );
        assert_eq!(
            parse_err(
                "bag := type ( n := pub mut i32, free := static pub fn () -> void ( n = 0 ) ), \
                 holder := type ( ptr := pub mut own @ mut bag ?, \
                 drop1 := pub static fn () -> void ( ptr@.free() ) ), 0"
            ),
            ParseError::EndThroughBorrow
        );
    }

    /// A `return`, a raise or a `try` that can leave a type's own code between a move out of its
    /// block and the write that gives the block up is refused, written after the move or earlier
    /// in a loop around it, and so is the move in a `defer`, which runs after the write: on such a
    /// path the block is kept, which the type's code moves out of only to give up whole.
    #[test]
    fn leaving_a_type_s_own_code_before_its_block_is_given_up_is_refused() {
        let boxed = |out: &str, take: &str| {
            format!(
                "error.empty := «nothing to take», \
                 box := type ( ptr := pub mut own @ mut i32 ?, \
                 free := static pub fn () -> void ( ptr.free() ), \
                 take := pub static fn () -> {out} ( {take} ) ), "
            )
        };
        let fresh = "ptr = (alloc 1 of mut i32 0).value";
        let after: fn(Box<String>) -> ParseError = ParseError::ExitKeepsBlock;
        let looped: fn(Box<String>) -> ParseError = ParseError::LoopExitKeepsBlock;
        let deferred: fn(Box<String>) -> ParseError = ParseError::BlockMoveInDefer;
        for (out, take, refused) in [
            ("i32", format!("x := move ptr@, if true ( return x ), {fresh}, x"), after),
            (
                "i32!",
                format!("x := move ptr@, if x == 0 ( error.empty «empty» ), {fresh}, x"),
                after,
            ),
            (
                "i32!",
                format!(
                    "f := fn () -> i32! ( i32 1 ), x := move ptr@, y := try f(), {fresh}, x + y"
                ),
                after,
            ),
            (
                "i32",
                format!(
                    "x := mut i32 0, for i in 0..2 ( if i == 1 ( return x ), x = move ptr@ ), \
                     {fresh}, x"
                ),
                looped,
            ),
            (
                "i32",
                format!(
                    "x := mut i32 0, i := mut i32 0, \
                     while i < 2 ( if i == 1 ( return x ), x = move ptr@, i = i + 1 ), {fresh}, x"
                ),
                looped,
            ),
            (
                "i32",
                format!(
                    "x := mut i32 0, \
                     for i in 0..2 ( if i == 1 ( return x ), for j in 0..1 ( x = move ptr@ ) ), \
                     {fresh}, x"
                ),
                looped,
            ),
            ("i32", format!("defer ( x := move ptr@, print «{{x}}» ), {fresh}, 0"), deferred),
            (
                "i32",
                format!("if true ( defer ( x := move ptr@, print «{{x}}» ), 0 ), {fresh}, 0"),
                deferred,
            ),
        ] {
            let refused = refused(Box::new("ptr".into()));
            assert_eq!(parse_err(&format!("{}0", boxed(out, &take))), refused, "{take}");
        }
        // Leaving after the block is given up, on this pass or the next, or from a function
        // written inside, is not.
        let filled = "b := mut box, b.ptr = (alloc 1 of mut i32 7).value, ";
        for take in [
            format!("x := move ptr@, {fresh}, if true ( return x ), x"),
            format!("x := move ptr@, g := fn () -> i32 ( return 1 ), {fresh}, x + g() - 1"),
            format!(
                "x := mut i32 0, for i in 0..2 ( if i == 1 ( return x ), x = move ptr@, {fresh} ), x"
            ),
        ] {
            let src = format!("{}{filled}b.take() * 10 + b.ptr@", boxed("i32", &take));
            assert_eq!(run(&src), (70, 0), "{take}");
        }
        // A `defer` that gives the block up itself runs after the tail is read, here from 7 to 8.
        let take = "defer ( y := move ptr@, ptr = (alloc 1 of mut i32 (y + 1)).value ), ptr@";
        let src = format!("{}{filled}b.take() * 10 + b.ptr@", boxed("i32", take));
        assert_eq!(run(&src), (78, 0), "{take}");
        // A type written in a `defer` checks its own functions' moves as anywhere else.
        let written = boxed("i32", &format!("x := move ptr@, {fresh}, x"));
        let typed = format!("defer ( {} ), 1", written.trim_end_matches(", "));
        assert_eq!(run(&typed), (1, 0));
    }

    /// A `dyad` cell owns the node it holds, so what moves out of it is that node, which another
    /// cell takes: growing moves each node, and every one ends once.
    #[test]
    fn a_dyad_cell_takes_the_node_moved_out_of_another() {
        let nodes = ROW
            .replace("element_type := pub static type i32", "element_type := pub static type dyad");
        for (tail, want) in [
            (
                format!(
                    "{nodes}f := fn () -> u64 ( \
                     v := mut row, p := (alloc 0 of mut dyad ?).value, v.ptr = move p, \
                     v.size = 0, v.capacity = 0, \
                     for i in 0..9 ( v.append(i32 i) ), v.capacity * 100 + v.size ), f()"
                ),
                1609,
            ),
            ("p := (alloc 2 of mut dyad ?).value, d := dyad (i32 5), p@ = move d, p@.free(), free p, 1".into(), 1),
        ] {
            assert_eq!(run(&tail), (want, 0), "{tail}");
        }
    }

    #[test]
    fn only_the_cell_past_size_is_written_without_mut_and_only_by_the_type_s_own_code() {
        let with = |put: &str| ROW.replace("(ptr + size)@ = x", put);
        // `append`'s own write runs on read-only elements; `row`'s test above runs it.
        assert_eq!(run(&format!("{ROW}v := mut rows (1, 2), v.append(i32 3), v.at(2)")), (3, 0));
        for put in [
            "(ptr + 0)@ = x",
            "(ptr + capacity)@ = x",
            "(ptr + 1 + size)@ = x",
            "(ptr + (size + 0))@ = x",
            "(ptr - size)@ = x",
        ] {
            assert_eq!(
                parse_err(&format!("{}0", with(put))),
                ParseError::PointeeNotMutable,
                "{put}"
            );
        }
        // Outside the type's own code the same cell is refused.
        assert_eq!(
            parse_err(&format!("{ROW}v := mut rows (1, 2), (v.ptr + v.size)@ = i32 3, 0")),
            ParseError::PointeeNotMutable
        );
    }

    /// A plain record whose type fills `free`, kept behind its pointer, with a field of a node
    /// type and no word before it.
    const HELD: &str = "import file «./identities/array.logos», t := type array i32, \
        held := type ( z := pub mut i32, items := pub mut t, free := static pub fn () -> void ( items.free() ) ),\n";

    #[test]
    fn a_field_whose_type_fills_free_owns_the_node_written_into_it() {
        let array = "import file «./identities/array.logos», t := type array i32, ";
        assert_eq!(
            parse_err(&format!("{array}h := type ( items := pub mut t ), 0")),
            ParseError::FieldsNeedFree(vec!["items".into()])
        );
        for (tail, want) in [
            ("h := mut held, h.items = array i32 [1, 2], h.items[1]", 2),
            ("h := mut held, h.z = i32 1, h.items = array i32 [1, 2], h.items[0] + h.z", 2),
            // `=` frees the array it displaces.
            ("h := mut held, h.items = array i32 [1, 2], h.items = array i32 [3], h.items[0]", 3),
            ("h := mut held, x := array i32 [4], h.items = move x, h.items[0]", 4),
            (
                "f := fn () -> i32 ( h := mut held, h.items = array i32 [1, 2], h.items[1] ), \
                 f() + f()",
                4,
            ),
        ] {
            assert_eq!(run(&format!("{HELD}{tail}")), (want, 0), "{tail}");
        }
        // A bare name is copied deep into it, so field and name each free their own array.
        let written = HELD.replace("array i32", "array mut i32");
        let tail = "h := mut held, x := array mut i32 [4], h.items = x, h.items[0] = i32 5, x[0]";
        assert_eq!(run(&format!("{written}{tail}")), (4, 0), "{tail}");
        // The count sees the array: a free that leaves the field alone leaks its one block.
        let forgetful = HELD.replace(
            "free := static pub fn () -> void ( items.free() )",
            "free := static pub fn () -> void ( (0).free() )",
        );
        assert_eq!(run(&format!("{forgetful}h := mut held, h.items = array i32 [1], 1")), (1, 1));
        // A function writing such a field stays interpreted: stand-in for #164.
        let compiled = "f := fn () -> i32 ( h := mut held, h.items = array i32 [1, 2], \
                        h.items[1] ), f.compile(), f()";
        let result = try_run(&format!("{HELD}{compiled}"));
        assert!(matches!(result, Err(RunError::CompileFailed(_))), "{result:?}");
    }

    /// The scope `src` parses to, and the items of its exit.
    fn exit_items(
        store: &mut Store,
        trie: &mut RegexTrie,
        core: &Core,
        src: &str,
    ) -> Vec<ExitItem> {
        let mut scopes = ScopeStack::new();
        scopes.push(core.root_scope);
        let scope = {
            let mut p = Parser::new(src, store, trie, core, scopes);
            p.parse_sequence().expect("parse")
        };
        // SAFETY: `scope` is the sequence node just parsed; its exit holds exit items.
        let items: Vec<ExitItem> = unsafe {
            super::super::scope::exit_items(scope).iter().map(|&i| exit_item_of(i)).collect()
        };
        assert!(!items.is_empty(), "{src}: the scope has exit items");
        items
    }

    #[test]
    fn a_scope_s_exit_is_reflectable_graph_structure() {
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
        let src = "a := try alloc 1 of i32 5,\ndefer print «done»,\na.free(),\n0";
        let items = exit_items(&mut store, &mut trie, &core, src);
        // Nothing is inserted into the lines: the scope holds `a` until `a.free()` and
        // defers what its `defer` line wrote.
        assert_eq!(items.len(), 2, "{items:?}");
        assert_eq!((items[0].from, items[0].end), (1, Some(2)), "held from line 0 to line 2");
        // SAFETY: the items' `what` are dyads from the store.
        unsafe {
            assert_eq!(dyad::ty(items[0].what), core.binding_, "a held name");
            assert_eq!(dyad::ty(items[1].what), core.defer_, "an authored defer");
        }
        assert_eq!((items[1].from, items[1].end), (2, None));
    }

    #[test]
    fn owning_pointer_carries_a_destructor_but_a_borrow_does_not() {
        // Owning-ness rides the node `alloc` mints, not `@T`.
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
        let items = exit_items(&mut store, &mut trie, &core, "a := try alloc 1 of i32 5,\na@");
        let a = items[0].what;
        // SAFETY: `a` is the held name's binding, laid out over an owning pointer type.
        unsafe {
            assert!(numtype::is_pointer_type(core.type_of(a)), "a is a pointer place");
            assert!(
                !meta::destructor_of(core.type_of(a)).is_null(),
                "an owning pointer's logos carries the destructor"
            );
        }
    }

    #[test]
    fn an_owning_pointer_type_is_one_type_per_pointee() {
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
        let i32_ = core.numtypes[numtype::NumType::I32 as usize];
        let i64_ = core.numtypes[numtype::NumType::I64 as usize];
        use crate::identities::pointer::{make_owning_pointer_type, make_pointer_type};
        // SAFETY: `i32_` and `i64_` are type nodes `Core::build` minted.
        unsafe {
            let own = make_owning_pointer_type(&mut store, &core, i32_).expect("minted");
            let again = make_owning_pointer_type(&mut store, &core, i32_).expect("minted");
            let wide = make_owning_pointer_type(&mut store, &core, i64_).expect("minted");
            let borrow = make_pointer_type(&mut store, &core, i32_).expect("minted");
            assert_eq!(own, again, "two `own @i32` are one type");
            assert_ne!(own, wide, "`own @i64` is another");
            assert_ne!(own, borrow, "`@i32` is another");
        }
    }

    #[test]
    fn a_function_hands_on_another_s_owning_result_in_a_union() {
        let fs = "f := fn () -> (own @i32)! ( alloc 1 of i32 5 ),\n\
                  g := fn () -> (own @i32)! ( f() ),\n";
        assert_eq!(run(&format!("{fs}q := try g(),\nq@")), (5, 0));
        assert_eq!(free_log(), vec![5], "freed once, at `q`'s end");
    }

    #[test]
    fn a_call_frees_the_block_a_parameter_holds_as_it_returns() {
        let f = "f := fn (p := @i32) -> i32 ( p@ ),\n";
        assert_eq!(run(&format!("{f}f(try alloc 1 of i32 5)")), (5, 0));
        assert_eq!(run(&format!("{f}a := try alloc 1 of i32 6,\nf(move a)")), (6, 0));
        assert_eq!(free_log(), Vec::<i64>::new(), "the call frees it, not `a`'s end");
        assert_eq!(run(&format!("{f}a := try alloc 1 of i32 7,\nf(a) + a@")), (14, 0));
        assert_eq!(free_log(), vec![7], "a borrow: `a`'s end frees it, once");
        let raise = "g := fn () -> i32 ( abort «stop» ),\n";
        let f2 = "f := fn (p := @i32, n := i32) -> i32 ( p@ ),\n";
        for src in [
            "f := fn (p := @i32) -> i32 ( abort «stop» ),\nf(try alloc 1 of i32 5)".to_string(),
            format!("{raise}{f2}f(try alloc 1 of i32 5, g())"),
            format!("{raise}{f2}a := try alloc 1 of i32 6,\nf(move a, g())"),
        ] {
            let (e, live) = fault(&src);
            assert!(matches!(e, RunError::Aborted(_)), "{src}: {e:?}");
            assert_eq!(live, 0, "{src}");
        }
        assert_eq!(
            parse_err("f := fn (p := mut @i32) -> i32 ( p@ ),\nf(try alloc 1 of i32 5)"),
            ParseError::UnboundOwningValue
        );
    }

    #[test]
    fn an_own_hole_frees_what_is_written_into_it() {
        assert_eq!(run("a := mut own @i32 ?,\na = try alloc 1 of i32 5,\na@"), (5, 0));
        assert_eq!(free_log(), vec![5]);
        assert_eq!(run("a := mut own @i32 ?,\n1"), (1, 0), "an unwritten owner frees nothing");
        assert_eq!(run("a := mut own @i32 ?,\nb := try alloc 1 of i32 6,\na = b,\na@"), (6, 0));
        assert_eq!(free_log(), vec![6, 6]);
        assert_eq!(parse_err("a := own i32 ?"), ParseError::OwnNeedsPointer);
        assert_eq!(
            parse_err("f := fn (p := own @i32 ?) -> i32 ( p@ )"),
            ParseError::OwnParameterNotInSeed
        );
    }

    #[test]
    fn own_names_a_state_and_drop_is_no_word() {
        assert_eq!(
            parse_err("a := try alloc 1 of i32 7,\nb := own a,\nb@"),
            ParseError::OwnOutsideType
        );
        assert_eq!(parse_err("own.arity"), ParseError::BadReflectRead, "a gate word, as `pub`");
        assert_eq!(
            parse_err("a := try alloc 1 of i32 7,\ndrop a,\n1"),
            ParseError::Resolve(ResolveError::Unknown("drop".into()))
        );
        assert_eq!(parse_err("t := type ( a := i32, drop = ( 0 ) ),\n1"), ParseError::TypeBodyLine);
        assert_eq!(
            run("import file «./identities/array.logos», x := mut array i32 [1], y := move x, y.free(), 0"),
            (0, 0)
        );
    }

    #[test]
    fn free_of_a_value_runs_it_then_frees_what_it_owns() {
        assert_eq!(run("(try alloc 1 of i32 5).free(),\n1"), (1, 0));
        assert_eq!(
            parse_err("(try alloc 1 of i32 5),\n1"),
            ParseError::LineAfterValue,
            "the same value no word takes ends its scope, and the line after never runs"
        );
        assert_eq!(
            parse_err("alloc 1 of i32 5,\n1"),
            ParseError::FallibleUnread,
            "an `alloc` gives `@T!`, whose error nothing reads"
        );
        assert_eq!(
            run("import file «./identities/array.logos», (array i32 [1, 2])[1]"),
            (2, 0),
            "an array no name takes ends after its line has read it"
        );
        let mk = "mk := fn () -> (own @i32)! ( try alloc 1 of i32 7 ),\n";
        for tail in [
            "(try mk()).free(),\n1",
            "g := fn () -> i32! ( (try mk()).free(), 1 ),\ng.compile(),\ntry g()",
        ] {
            assert_eq!(run(&format!("{mk}{tail}")), (1, 0), "{tail}");
        }
        assert!(matches!(
            try_run("n := i32 0 - 1,\n(try alloc n of i32 1).free(),\n1"),
            Err(RunError::BadCount(-1))
        ));
        let counted = "n := mut i32 0,\nf := fn () -> i32 ( n = n + 1, n ),\n";
        for tail in [
            "f().free(),\nn",
            "(f()).free(),\nn",
            "(if (1 == 1) (f()) else (2)).free(),\nn",
            "x := ( defer f().free(), 2 ),\nn",
            "g := fn () -> i32 ( f().free(), 1 ),\ng.compile(),\ng().free(),\nn",
        ] {
            assert_eq!(run(&format!("{counted}{tail}")), (1, 0), "{tail}");
        }
        // A borrow is not the value's owner, so nothing is freed twice.
        assert_eq!(
            run("p := try alloc 1 of i32 3,\nid := fn (q := @i32) -> @i32 ( q ),\nid(p).free(),\np@"),
            (3, 0)
        );
        assert_eq!(free_log(), vec![3], "freed once, by its owner");
        for tail in [
            "b := bag (),\n(bag ()).free(),\n1",
            "(bag ()).free(),\n1",
            "g := fn () -> i32 ( (bag ()).free(), 1 ),\ng.compile(),\ng()",
        ] {
            assert_eq!(run(&format!("{BAG}{tail}")), (1, 0), "{tail}");
        }
    }

    #[test]
    fn a_hole_is_no_value_and_move_takes_only_a_place() {
        for src in [
            "(own @i32 ?).free(),\n1",
            "(@i32 ?).free(),\n1",
            "g := fn () -> i32 ( (own @i32 ?).free(), 1 )",
            "( defer (own @i32 ?).free(), 2 ),\n1",
        ] {
            assert_eq!(parse_err(src), ParseError::FreeOfHole, "{src}");
        }
        // A `?` of no type has no member to read, `free` as any other.
        assert_eq!(parse_err("?.free(),\n1"), ParseError::BadReflectRead);
        for src in [
            "f := fn () -> i32 ( 7 ),\nb := move (f())",
            "b := move 5",
            "b := move (try alloc 1 of i32 5)",
            "b := move (own @i32 ?)",
            "b := move ?",
            "a := try alloc 2 of i32 1,\nb := move (a + 1)",
        ] {
            assert_eq!(parse_err(src), ParseError::MoveOfValue, "{src}");
        }
        // `free` uses the value it frees, so it refuses what any use refuses, for that reason.
        let c = "c := i32 1,\nv := fn () -> void ( y := i32 1 ),\n";
        for (operand, e) in [
            (
                "if (c == 1) (try alloc 1 of i32 5) else (try alloc 1 of i64 6)",
                ParseError::ArmsDiffer,
            ),
            ("if (c == 1) (try alloc 1 of i32 5) else (i32 6)", ParseError::ArmsDiffer),
            ("if (c == 1) (i32 5) else (i64 6)", ParseError::ArmsDiffer),
            ("if (c == 1) (try alloc 1 of i32 5)", ParseError::MissingElse),
            ("if (c == 1) (try alloc 1 of i32 5) else (y := i32 2)", ParseError::ArmGivesNothing),
            ("x := i32 5", ParseError::StatementAsValue),
            ("v()", ParseError::StatementAsValue),
        ] {
            assert_eq!(parse_err(&format!("{c}({operand}).free(),\n1")), e, "{operand}");
        }
    }

    #[test]
    fn an_if_whose_every_arm_makes_or_moves_a_value_hands_it_on() {
        let c = "c := i32 1,\n";
        let free = "(if (c == 1) (try alloc 1 of i32 5) else (try alloc 1 of i32 6)).free(),\n1";
        assert_eq!(run(&format!("{c}{free}")), (1, 0));
        let mk = "mk := fn () -> (own @i32)! ( try alloc 1 of i32 5 ),\n";
        assert_eq!(
            run(&format!("{c}{mk}(if (c == 1) (try mk()) else (try mk())).free(),\n1")),
            (1, 0)
        );
        for (tail, freed) in [
            ("x := if (c == 1) (try alloc 1 of i32 5) else (try alloc 1 of i32 6),\n1", vec![5]),
            (
                "a := try alloc 1 of i32 5,\nb := try alloc 1 of i32 6,\n\
                 x := if (c == 1) (move a) else (move b),\n1",
                vec![6, 5],
            ),
            (
                "f := fn () -> (own @i32)! \
                 ( if (c == 1) (try alloc 1 of i32 5) else (try alloc 1 of i32 6) ),\n\
                 x := try f(),\n1",
                vec![5],
            ),
            // A call through `-> own` hands its value on from an arm as it does alone.
            (
                "mk := fn () -> (own @i32)! ( try alloc 1 of i32 5 ),\n\
                 x := if (c == 1) (try mk()) else (try alloc 1 of i32 6),\n1",
                vec![5],
            ),
        ] {
            assert_eq!(run(&format!("{c}{tail}")), (1, 0), "{tail}");
            assert_eq!(free_log(), freed, "{tail}");
        }
        // A long `else if` chain hands its block on as a short one does.
        let mut chain = String::from("x := if (c == 0) (try alloc 1 of i32 0)");
        for k in 1..40 {
            chain.push_str(&format!(" else if (c == {k}) (try alloc 1 of i32 {k})"));
        }
        chain.push_str(" else (try alloc 1 of i32 40),\n1");
        assert_eq!(run(&format!("{c}{chain}")), (1, 0));
        assert_eq!(free_log(), vec![1]);
    }

    #[test]
    fn an_if_that_makes_in_one_arm_and_borrows_in_another_is_refused_wherever_it_goes() {
        let c = "c := i32 1,\ny := i32 4,\nb := &y,\np := try alloc 1 of i32 7,\n\
                 f := fn (q := @i32) -> i32 ( q@ ),\n";
        for src in [
            "x := if (c == 1) (try alloc 1 of i32 5) else (move b),\n1",
            "x := if (c == 1) (move b) else (try alloc 1 of i32 5),\n1",
            "x := if (c == 1) (try alloc 1 of i32 5) else (p),\n1",
            "a := try alloc 1 of i32 5,\nx := if (c == 1) (move a) else (move b),\n1",
            "x := (z := i32 1, if (c == 1) (try alloc 1 of i32 5) else (move b)),\n1",
            "x := if (c == 1) (if (c == 1) (try alloc 1 of i32 5) else (try alloc 1 of i32 6)) else (b),\n1",
            "f(if (c == 1) (try alloc 1 of i32 5) else (move b))",
            "f(if (c == 1) (b) else (try alloc 1 of i32 5))",
            "(if (c == 1) (try alloc 1 of i32 5) else (p)).free(),\n1",
            "(if (c == 1) (try alloc 1 of i32 5) else (move b)).free(),\n1",
            "g := fn (q := @i32) -> @i32! ( return if (c == 1) (move q) else (try alloc 1 of i32 5) )",
            "g := fn (q := @i32) -> void! ( return if (c == 1) (move q) else (try alloc 1 of i32 5) )",
            "g := fn (q := @i32) -> void! ( return if (c == 1) (try alloc 1 of i32 5) else (move q) )",
            // A function's last line gives the call its value.
            "g := fn (q := @i32) -> @i32! ( if (c == 1) (try alloc 1 of i32 5) else (move q) )",
            "g := fn (q := @i32) -> @i32! ( if (c == 1) (return move q) else (try alloc 1 of i32 5) )",
            "g := fn (q := @i64) -> dyad! ( if (c == 1) (try alloc 1 of i32 5) else (move q) )",
            "g := fn (n := i32, q := @i32) -> @i32! \
             ( if (n == 0) (q) else (if (n == 1) (try alloc 1 of i32 5) else (try g(n - 1, q))) )",
            // A `dyad` ends the node it holds, so it makes or borrows as a pointer does.
            "d := mut dyad,\nd = i32 5,\nx := if (c == 1) (dyad (i32 6)) else (d),\n1",
            "d := mut dyad,\nd = i32 5,\n(if (c == 1) (d) else (dyad (i32 6))).free(),\n1",
        ] {
            assert_eq!(parse_err(&format!("{c}{src}")), ParseError::ArmsMakeAndBorrow, "{src}");
        }
        // A number has nothing to end, so beside a made value it mixes nothing: the `-> T`
        // refuses it for its type.
        for src in [
            "g := fn () -> i32! ( if (c == 1) (try alloc 1 of i32 5) else (i32 6) )",
            "g := fn () -> i32! ( if (c == 1) (i32 6) else (try alloc 1 of i32 5) )",
        ] {
            assert_eq!(parse_err(&format!("{c}{src}")), ParseError::TypeMismatch, "{src}");
        }
        assert_eq!(
            parse_err(&format!(
                "{BAG}c := i32 1,\na := bag (),\nx := if (c == 1) (bag ()) else (a),\n1"
            )),
            ParseError::ArmsMakeAndBorrow
        );
        // It gives no value, so a reader that asks only its type finds none.
        assert_eq!(
            parse_err(&format!("{c}x := (if (c == 1) (try alloc 1 of i32 5) else (move b))@,\n1")),
            ParseError::UnsupportedOperands
        );
        // `.` reads the `if` node itself, which has no field `items`.
        assert_eq!(
            parse_err(&format!(
                "{BAG}c := i32 1,\na := bag (),\nx := (if (c == 1) (bag ()) else (a)).items,\n1"
            )),
            ParseError::BadReflectRead
        );
        // Arms alike, or one that leaves at a function's end, mix nothing.
        for (tail, want) in [
            ("d := &y,\nf(if (c == 1) (move b) else (move d))", 4),
            ("g := fn (q := @i32) -> @i32 ( if (c == 1) (return q) else (move q) ),\ng(b)@", 4),
            ("x := if (c == 1) (p) else (b),\nx@", 7),
        ] {
            assert_eq!(run(&format!("{c}{tail}")), (want, 0), "{tail}");
        }
    }

    #[test]
    fn a_function_s_call_to_itself_reads_its_written_result() {
        // The call is answered by `-> own` while the body is still open, at any depth.
        let mk = "mk := fn (n := i32) -> (own @i32)! \
                  ( if (n == 0) (try alloc 1 of i32 5) else (try mk(n - 1)) )";
        for n in [3, 40] {
            assert_eq!(run(&format!("{mk},\nx := try mk({n}),\nx@")), (5, 0));
            assert_eq!(free_log(), vec![5], "freed once, by `x`");
        }
        let held = "mk := fn (n := i32) -> (own @i32)! \
                    ( if (n == 0) (try alloc 1 of i32 5) else ( x := try mk(n - 1), x ) )";
        assert_eq!(run(&format!("{held},\ny := try mk(4),\ny@")), (5, 0));
        assert_eq!(free_log(), vec![5]);
        // Beside an arm that makes, the call makes too; beside a borrow it disagrees.
        let c = "c := i32 1,\ny := i32 4,\n";
        let made = "x := if (c == 1) (try mk(3)) else (try alloc 1 of i32 6),\nx@";
        assert_eq!(run(&format!("{mk},\n{c}{made}")), (5, 0));
        assert_eq!(free_log(), vec![5], "`x` owns what the call made");
        assert_eq!(
            parse_err(&format!("{mk},\n{c}x := if (c == 1) (try mk(3)) else (&y)")),
            ParseError::ArmsMakeAndBorrow
        );
        // Without `own` the call borrows, so beside a made arm the two disagree.
        assert_eq!(
            parse_err(
                "mk := fn (n := i32) -> @i32! \
                 ( if (n == 0) (try alloc 1 of i32 5) else (try mk(n - 1)) )"
            ),
            ParseError::ArmsMakeAndBorrow
        );
    }

    #[test]
    fn a_function_s_result_says_whether_it_hands_on_a_made_value() {
        let owning = || ParseError::HandsOnMade("(own @i32)!".into());
        for (src, e) in [
            ("mk := fn () -> @i32! ( try alloc 1 of i32 5 )", owning()),
            ("mk := fn () -> (@i32)! ( try alloc 1 of i32 5 )", owning()),
            (
                "mk := fn () -> (mut @i32)! ( try alloc 1 of i32 5 )",
                ParseError::HandsOnMade("(mut own @i32)!".into()),
            ),
            (
                "mk := fn () -> mut @i32 ( (alloc 1 of i32 5).value )",
                ParseError::HandsOnMade("mut own @i32".into()),
            ),
            (
                "mk := fn () -> mut pub @ mut i32 ( (alloc 1 of mut i32 5).value )",
                ParseError::HandsOnMade("mut pub own @ mut i32".into()),
            ),
            ("mk := fn () -> mut @i32! ( try alloc 1 of i32 5 )", owning()),
            (
                "pp := type @i32,\nmk := fn () -> mut pp ( (alloc 1 of i32 5).value )",
                ParseError::HandsOnMade("mut own pp".into()),
            ),
            (
                "pp := type mut @i32,\nmk := fn () -> pp ( (alloc 1 of i32 5).value )",
                ParseError::HandsOnMadeNamed("mut own @T".into()),
            ),
            (
                "tt := type @i32!,\nmk := fn () -> tt ( try alloc 1 of i32 5 )",
                ParseError::HandsOnMadeNamed("(own @T)!".into()),
            ),
            (
                "c := i32 1,\nmk := fn () -> @i32! \
                 ( if (c == 1) (try alloc 1 of i32 5) else (try alloc 1 of i32 6) )",
                owning(),
            ),
            ("mk := fn (p := @i32) -> own @i32 ( p )", ParseError::OwnResultBorrows),
            ("mk := fn (p := @i32) -> (own @i32)! ( p )", ParseError::OwnResultBorrows),
            (
                "y := i32 4,\nmk := fn (c := i32) -> (own @i32)! \
                 ( if (c == 1) (return &y), try alloc 1 of i32 6 )",
                ParseError::OwnResultBorrows,
            ),
            ("mk := fn () -> own i32 ( i32 1 )", ParseError::OwnNeedsPointer),
            ("mk := fn () -> own own @i32 ( try alloc 1 of i32 5 )", ParseError::OwnNeedsPointer),
            ("mk := fn () -> own 5 ( try alloc 1 of i32 5 )", ParseError::OwnNeedsPointer),
            ("mk := fn () -> own «a» ( try alloc 1 of i32 5 )", ParseError::OwnNeedsPointer),
            ("p := try alloc 1 of i32 5,\nq := own p", ParseError::OwnOutsideType),
        ] {
            assert_eq!(parse_err(src), e, "{src}");
        }
        // A block's last value still moves out with no `own`.
        assert_eq!(run("x := ( a := try alloc 1 of i32 8, a ),\nx@"), (8, 0));
        assert_eq!(free_log(), vec![8]);
        // A value with no end needs no `own`, and a borrow none.
        assert_eq!(run("mk := fn () -> i32 ( i32 3 ),\nmk()"), (3, 0));
        assert_eq!(run("x := i32 4,\nmk := fn () -> @i32 ( &x ),\nmk()@"), (4, 0));
    }

    #[test]
    fn a_name_the_run_starts_with_is_not_ended_by_a_program() {
        for src in ["free i32,\n1", "b := move i32", "g := fn () -> i32 ( free i32, 1 )"] {
            assert_eq!(
                parse_err(src),
                ParseError::EndsPrimordialName(Box::new("i32".into())),
                "{src}"
            );
        }
        assert_eq!(run("t := type i32,\nfree t,\nx := i32 4,\nx"), (4, 0));
    }

    #[test]
    fn a_return_hands_on_what_it_made_or_holds_only_under_own() {
        for mk in [
            "mk := fn () -> (own @i32)! ( p := try alloc 1 of i32 7, return p )",
            "mk := fn () -> (own @i32)! ( p := try alloc 1 of i32 7, return move p )",
            "mk := fn () -> (own @i32)! ( return try alloc 1 of i32 7 )",
        ] {
            assert_eq!(run(&format!("{mk},\nm := try mk(),\nm@")), (7, 0), "{mk}");
            assert_eq!(free_log(), vec![7], "{mk}: freed once, by the caller's owner");
        }
        // The names it leaves are freed on the way out; an arm that does not return frees
        // what the returning arm moved.
        let mk = "mk := fn () -> (own @i32)! \
                  ( p := try alloc 1 of i32 7, q := try alloc 1 of i32 8, return p )";
        assert_eq!(run(&format!("{mk},\nm := try mk(),\nm@")), (7, 0));
        assert_eq!(free_log(), vec![8, 7]);
        let mk = "mk := fn (n := i32) -> (own @i32)! ( p := try alloc 1 of i32 7, \
                  if (n > 2) (return p) else (try alloc 1 of i32 8) )";
        assert_eq!(run(&format!("{mk},\nm := try mk(3),\nm@")), (7, 0));
        assert_eq!(run(&format!("{mk},\nm := try mk(1),\nm@")), (8, 0));
        assert_eq!(free_log(), vec![7, 8]);
        let mk = "mk := fn (n := i32) -> (own @i32)! ( ( p := try alloc 1 of i32 7, \
                  if (n > 2) (return p) ), try alloc 1 of i32 8 )";
        assert_eq!(run(&format!("{mk},\nm := try mk(3),\nm@")), (7, 0));
        assert_eq!(free_log(), vec![7]);
        assert_eq!(run(&format!("{mk},\nm := try mk(1),\nm@")), (8, 0));
        assert_eq!(free_log(), vec![7, 8]);
        for mk in [
            "mk := fn () -> @i32! ( p := try alloc 1 of i32 7, return p )",
            "mk := fn () -> @i32! ( return try alloc 1 of i32 7 )",
        ] {
            let e = parse_err(&format!("{mk},\nmk()"));
            assert!(matches!(e, ParseError::HandsOnMade(_)), "{mk}: {e:?}");
        }
    }

    #[test]
    fn a_function_s_last_value_moves_ownership_to_the_caller() {
        for mk in [
            "mk := fn () -> (own @i32)! ( p := try alloc 1 of i32 7, p )",
            "mk := fn () -> (own @i32)! ( p := try alloc 1 of i32 7, move p )",
            "mk := fn () -> (own @i32)! ( try alloc 1 of i32 7 )",
        ] {
            assert_eq!(run(&format!("{mk},\nm := try mk(),\nm@")), (7, 0), "{mk}");
            assert_eq!(free_log(), vec![7], "{mk}: freed once, by the caller's owner");
        }
        // A block's last value moves to its binder the same way.
        assert_eq!(run("b := ( a := try alloc 1 of i32 8, a ),\nb@"), (8, 0));
        assert_eq!(free_log(), vec![8]);
        // A moved-out value thrown away is freed at its line.
        assert_eq!(
            run("mk := fn () -> (own @i32)! ( try alloc 1 of i32 7 ),\n(try mk()).free(),\n1"),
            (1, 0)
        );
        // A call's result is owned only through the callee's `-> own`.
        assert_eq!(
            run("id := fn (q := @i32) -> @i32 ( q ),\np := try alloc 1 of i32 3,\nr := id(p),\nr@"),
            (3, 0)
        );
        assert_eq!(free_log(), vec![3], "the borrow `r` frees nothing");
    }

    #[test]
    fn a_call_is_a_use_of_the_outer_names_the_body_reads() {
        // Calling a function is a use of each outer name its body reads, at the call.
        assert_eq!(
            parse_err(
                "n := mut i32 0,\nclimb := fn () -> i32 ( n = n + 1, n ),\nclimb().free(),\nn.free(),\nclimb()"
            ),
            ParseError::Resolve(ResolveError::Dead("n".into()))
        );
        assert_eq!(
            parse_err(
                "n := mut i32 0,\nclimb := fn () -> i32 ( n ),\nn.free(),\nn := mut i32 10,\nclimb()"
            ),
            ParseError::Resolve(ResolveError::Dead("n".into()))
        );
        let (v, live) = run(
            "n := mut i32 0,\nclimb := fn () -> i32 ( n = n + 1, n ),\nclimb().free(),\nn.free(),\n\
             n := mut i32 10,\nclimb2 := fn () -> i32 ( n = n + 1, n ),\nclimb2()",
        );
        assert_eq!(v, 11);
        assert_eq!(live, 0);
    }

    #[test]
    fn a_call_reading_a_freed_owning_pointer_is_refused() {
        // A freed name's place may hold anything, here a freed block.
        assert_eq!(
            parse_err("p := try alloc 1 of i32 5,\nf := fn () -> i32 ( p@ ),\np.free(),\nf()"),
            ParseError::Resolve(ResolveError::Dead("p".into()))
        );
        let (v, live) = run(
            "p := try alloc 1 of i32 5,\nf := fn (q := @i32) -> i32 ( q@ ),\nr := try alloc 1 of i32 4,\np.free(),\nf(r)",
        );
        assert_eq!(v, 4);
        assert_eq!(live, 0);
    }

    #[test]
    fn a_call_is_a_use_of_what_its_callees_read() {
        // A callee's outer names join the caller's list.
        assert_eq!(
            parse_err(
                "n := i32 0,\nclimb := fn () -> i32 ( n ),\ng := fn () -> i32 ( climb() ),\n\
                 n.free(),\ng()"
            ),
            ParseError::Resolve(ResolveError::Dead("n".into()))
        );
        assert_eq!(
            parse_err(
                "n := i32 1,\nouter := fn () -> i32 ( inner := fn () -> i32 ( n ), inner() ),\n\
                 n.free(),\nouter()"
            ),
            ParseError::Resolve(ResolveError::Dead("n".into()))
        );
    }

    #[test]
    fn a_node_of_a_run_type_is_a_use_of_every_name_its_body_reads() {
        const POW: &str = "n := i32 2,\n\
            ^ := type (\n\
                a := i32, b := i32, output_type := type, run := static pub fn () -> output_type ( a * b * n ),\n\
                parse_rank := static pub (*.parse_rank + 1),\n\
                associativity := static pub right,\n\
                parse := static pub fn (tape := parsing_tape) -> void! (\n\
                    tape[0].type = ^, tape[0].a = tape[-1],\n\
                    tape[0].b = tape[1],\n\
                    tape[0].output_type = i32,\n\
                    ,\n\
                    tape.is_constructed[0] = true,\n\
                    tape.remove(1),\n\
                    tape.remove(-1)\n\
                )\n\
            ),\n";
        let (v, live) = run(&format!("{POW}2 ^ 3"));
        assert_eq!(v, 12);
        assert_eq!(live, 0);
        // Whether the body is constructed after the free or was built before it.
        assert_eq!(
            parse_err(&format!("{POW}n.free(),\n2 ^ 3")),
            ParseError::Resolve(ResolveError::Dead("n".into()))
        );
        assert_eq!(
            parse_err(&format!("{POW}(2 ^ 3).free(),\nn.free(),\n2 ^ 3")),
            ParseError::Resolve(ResolveError::Dead("n".into()))
        );
    }

    #[test]
    fn a_borrow_may_still_be_handed_out_as_a_scope_value() {
        // Only places the scope itself frees are owned; a borrow carries no destructor.
        let (v, live) = run("x := i32 9,\nr := ( &x ),\nr@");
        assert_eq!(v, 9);
        assert_eq!(live, 0);
    }

    #[test]
    fn a_loop_body_frees_every_iteration() {
        let (_v, live) =
            run("i := mut i32 0,\nwhile (i < 3) ( p := try alloc 1 of i32 5, i = i + 1 ),\ni");
        assert_eq!(live, 0, "no allocation outlives its iteration");
        assert_eq!(free_log().len(), 3, "one free per iteration");
    }

    /// ›A union holds one of its members at a time: `union ( a := T, b := U )`‹ [[R379]]: the
    /// owning pointer a union holds is freed when another member is written, when a write of the
    /// member displaces it, and at the union's end; as a cell that owns, a member takes a copy of a
    /// value a name holds, and the cell, too, frees the pointer a write displaces.
    #[test]
    fn a_union_frees_the_owning_pointer_it_holds() {
        let u = "u := type union ( p := mut own @i32 ?, i := mut i32 ),\nv := mut u,\n";
        let (v, live) = run(&format!(
            "{u}v.p = try alloc 1 of i32 4,\nv.p = try alloc 1 of i32 5,\nx := v.p@,\nv.i = 3,\n\
             v.p = try alloc 1 of i32 6,\nx"
        ));
        assert_eq!((v, live), (5, 0));
        let (v, live) = run(&format!("{u}q := try alloc 1 of i32 7,\nv.p = move q,\nv.p@"));
        assert_eq!((v, live), (7, 0));
        let (v, live) = run(&format!(
            "{u}q := try alloc 1 of mut i32 7,\nv.p = q,\nv.p = q,\nq@ = 8,\nv.p@ * 10 + q@"
        ));
        assert_eq!((v, live), (78, 0));
        let (v, live) = run(
            "c := try alloc 1 of mut own @i32 ?,\nq := try alloc 1 of mut i32 7,\nc@ = q,\nc@ = q,\n\
             q@ = 8,\nx := c@@ * 10 + q@,\nc@.free(),\nc.free(),\nx",
        );
        assert_eq!((v, live), (78, 0));
        assert_eq!(
            parse_err(&format!("{u}x := i32 7,\nv.p = &x")),
            ParseError::NonOwningIntoOwning
        );
        let (v, live) = run(
            "c := try alloc 1 of mut own @i32 ?,\nc@ = try alloc 1 of i32 4,\nc@ = try alloc 1 of i32 5,\n\
             x := c@@,\nc@.free(),\nc.free(),\nx",
        );
        assert_eq!((v, live), (5, 0));
    }

    #[test]
    fn the_compiled_tier_reads_heap_memory_identically() {
        let (v, live) = run(
            "f := fn (p := @i32) -> i32 ( p@ + 1 ),\na := try alloc 1 of i32 41,\nb := f(a),\nf.compile(),\nc := f(a),\nb + c",
        );
        assert_eq!(v, 84, "interpreted and compiled reads agree");
        assert_eq!(live, 0);
    }

    #[test]
    fn a_function_with_a_heap_path_declines_to_compile() {
        // Heap paths have no lowering, so the function stays interpreted, never miscompiled.
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
        let mut scopes = ScopeStack::new();
        scopes.push(core.root_scope);
        let types = &core;
        let src = "main := fn () -> i32! ( p := try alloc 1 of i32 5, p@ ),\nmain.compile()";
        let mut p = Parser::new(src, &mut store, &mut trie, types, scopes).with_lower(&core.lower);
        let root = p.parse_sequence().expect("parse");
        let mut rt = p.into_runtime();
        // SAFETY: `root` is the script just parsed into `store`.
        let result = unsafe { rt.run(root) };
        assert!(
            matches!(result, Err(RunError::CompileFailed(_))),
            "compiling a heap function declines (deopt), got {result:?}"
        );
    }
}
