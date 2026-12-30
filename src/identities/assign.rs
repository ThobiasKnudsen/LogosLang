// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! `=`: assignment. Constructed at discovery, it reads the place to its left
//! and drives its right side to the boundary. Its node over a frame's place is `[mint, lhs,
//! rhs]`, the mint `=`'s for the place's type, holding the store leaf for how that type moves.
//! `=` returns nothing. Beside it, the one mover every whole-value write runs.
//! ›`=` sits beside `:=`, and returns nothing‹ [[R277]]

use crate::Core;
use cranelift_codegen::ir::Value;

use super::numtype::{read_scalar_nt, write_scalar_nt, NumType};
use super::read::{
    call_place, carry_of, is_lex_rank_field, place_of, read_kind, unheld, Carry, Place, Read,
};
use super::{meta, mint, operands, Cx};
use crate::compile::{CompileError, Lowerer};
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::parse::{Assoc, ParseError};
use crate::run::{RunError, Runtime};
use crate::store::Store;

/// `=`, whose run natives are the per-width store leaves ([`crate::identities::ops`]), and the
/// node `=` builds over `x.:lex_rank`, `[lhs, rhs, op]`, run by [`run_rank_write`].
pub(super) fn register(cx: &mut Cx) -> (DyadPtr, DyadPtr) {
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::DECLARE,
        Assoc::Right,
        &["lhs", "rhs"],
        &["lhs", "rhs"],
    );
    let id = cx.store.alloc_head(cx.type_, record);
    // SAFETY: `id` carries the record built above, which names both; its mints copy the slots.
    unsafe {
        meta::install_place_slot(id, "lhs");
        meta::install_takes(id, &["rhs"]);
    }
    cx.declare("=", id);
    cx.metas.insert(id, construct);
    cx.lower.insert(id, lower);
    cx.choosers.insert(id, choose);
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        Assoc::Left,
        &["lhs", "rhs", "op"],
        &["lhs", "rhs"],
    );
    let rank_write = cx.store.alloc_head(cx.type_, record);
    // SAFETY: as above.
    unsafe {
        meta::install_place_slot(rank_write, "lhs");
        meta::install_takes(rank_write, &["rhs"]);
    }
    cx.lower.insert(rank_write, lower_rank_write);
    (id, rank_write)
}

/// What `=`'s mint over the field type `key`, the type of the place it writes, gives back,
/// nothing, and runs: the write of a whole value of that type; `None` for a type no whole value
/// of which moves into a place; stand-in for #462.
///
/// # Safety
/// `key` must hold a type node from the store, or null.
unsafe fn choose(
    _: &mut Store,
    types: &Core,
    key: &[DyadPtr],
) -> Result<Option<mint::Made>, RunError> {
    let &[place_type] = key else {
        return Ok(None);
    };
    let made = carry_of(types, place_type)
        .map(|carry| mint::Made { output_type: types.void_, op: types.ops.put_leaf(carry) });
    Ok(made)
}

/// The place an `=` at the center of `tape` writes, read before its right side: the nearest node
/// to its left, a word there not built yet built first, and removed. The gates that grant the
/// write are checked by the caller ([`crate::parse::Parser::check_write`]), since whether a place
/// may be written needs nothing from the right side.
fn read_place(
    p: &mut crate::parse::Parser,
    tape: &mut crate::parse::ParsingTape,
) -> Result<crate::parse::Cell, ParseError> {
    let types = p.types();
    let at = tape.at(0).map(|c| c.start);
    // `free` built on its own would read the `=` as its operand.
    if tape.at(-1).is_some_and(|c| !c.constructed && c.identity(types) == types.free_) {
        return Err(ParseError::FreeIsNoPlace);
    }
    let Some(mut target) = p.side_at(tape, -1)? else {
        return Err(ParseError::MissingOperand);
    };
    target.set_node(p.as_use(target)?);
    target.constructed = true;
    tape.remove(-1);
    // The place is reached when the `=` runs, after its right side.
    if let Some(at) = at {
        p.runs_inside(target.start, at);
    }
    Ok(target)
}

/// Whether `=` writes `target` in place: a name Rust made, written in a line of the version's own
/// bracket (›`=` sits beside `:=`, and returns nothing‹ [[R277]], ›A version of Logos is a type,
/// `logos_v0_1_0`: the core files write its fields inside `logos_v0_1_0 ( … )` …‹ [[R408]]).
fn writes_in_place(p: &crate::parse::Parser, target: &crate::parse::Cell) -> bool {
    use crate::binding::Binding;
    let types = p.types();
    let named = target.value(types);
    // SAFETY: a cell holds a reduced dyad from the store; a binding's origin is a binding.
    p.in_version_bracket()
        && target.path.is_null()
        && unsafe {
            dyad::ty(named) == types.binding_
                && Binding::read(Binding::origin_of(named)).scope == types.root_scope
        }
}

/// `x = type ( … )` for a type `x` Rust made: its right side built, reading the Rust `x`, and
/// written into the node Rust made for it; the line then holds nothing to run.
fn construct_in_place(
    p: &mut crate::parse::Parser,
    place: crate::parse::Cell,
    tape: &mut crate::parse::ParsingTape,
) -> Result<crate::parse::Constructed, ParseError> {
    use crate::binding::Binding;
    use crate::parse::SlotKind;
    let types = p.types();
    let binding = place.value(types);
    // SAFETY: `writes_in_place` found `place`'s value a binding dyad.
    let (native, spelled) =
        unsafe { (Binding::read(binding).dyad, Box::new(Binding::spelling(binding))) };
    // SAFETY: a binding holds a dyad from the store.
    if !unsafe { super::type_mod::is_native(types, native) } {
        return Err(ParseError::WrittenInPlaceNoNative(spelled));
    }
    let value = p.parse_expression_cell()?;
    // SAFETY: a parsed cell holds a reduced dyad from the store.
    let made = unsafe { types.through(p.held_type_or(value.value(types))) };
    // SAFETY: `made` is a reduced dyad from the store.
    if made == types.type_ || !unsafe { meta::is_record_type(made) } {
        return Err(ParseError::NativeWrittenByBody(spelled));
    }
    let written = super::type_mod::Written {
        made,
        parse: p.built_declares(SlotKind::Parse),
        run: p.built_declares(SlotKind::Run),
        rank: p.built_declares(SlotKind::ParseRank),
        assoc: p.built_declares(SlotKind::Associativity),
    };
    // Every line held so far saw the version Rust made.
    // SAFETY: `is_native` found `native` a type node carrying a record.
    p.keep_as_held(&[native], |store| unsafe { meta::record_as_it_stands(store, native) });
    // SAFETY: as above; `made` is the record type the type body on the right just built.
    unsafe { super::type_mod::write_in_place(types, native, written) }
        .map_err(|e| p.fail_at(place.start, e))?;
    tape.remove(0);
    Ok(crate::parse::Constructed::Placed)
}

fn construct(
    p: &mut crate::parse::Parser,
    id: DyadPtr,
    tape: &mut crate::parse::ParsingTape,
) -> Result<crate::parse::Constructed, ParseError> {
    let place = read_place(p, tape)?;
    if writes_in_place(p, &place) {
        return construct_in_place(p, place, tape);
    }
    // A wait for the run met past the place carries it: its line writes it when it runs.
    write_into(p, id, tape, &place).map_err(|e| e.written_into(&place))
}

/// `=` over `place`, read by [`read_place`].
fn write_into(
    p: &mut crate::parse::Parser,
    id: DyadPtr,
    tape: &mut crate::parse::ParsingTape,
    place: &crate::parse::Cell,
) -> Result<crate::parse::Constructed, ParseError> {
    let types = p.types();
    let target = place.value(types);
    // SAFETY: a read place holds a reduced dyad from the store.
    let into_cell = unsafe { super::tape::is_stamp_place(types, target) };
    p.check_write(place)?;
    p.write_waits(place)?;
    // SAFETY: as above.
    let value = if unsafe { super::place::is_placed_into(types, target) } {
        p.parse_placed_side()?
    } else {
        p.parse_expression_cell()?
    };
    let held_name = value.held_name(types);
    let at = value.start;
    let value = value.value(types);
    let handed = value;
    // A `dyad` name the pass read as the node it holds is given to a `dyad` place as the name, as a
    // read of it in a body is (›A `dyad ?` place is transparent: a placeholder for a new node of
    // any type‹ [[R293]]).
    // SAFETY: `target` is the reduced dyad of the cell to the left.
    let takes_node =
        !into_cell && unsafe { super::read::output_type(types, target) } == types.dyad_;
    let value = held_name.filter(|_| takes_node).unwrap_or(value);
    // A right side that ends in a line held for the run gives a `dyad`, as a landing does.
    // SAFETY: `value` is a reduced dyad just parsed.
    unsafe { super::waiting::lands_in(types, value, types.dyad_) };
    let value = p.held_type_or(value);
    // SAFETY: `target` and `value` are reduced dyads from the store.
    let value = unsafe { p.land_in_run_type(target, value) }?;
    let value = if into_cell {
        value
    } else {
        // SAFETY: `target` and `value` are reduced dyads from the store.
        unsafe { p.bracket_into(target, value) }?
    };
    // A place takes a copy of a value it would only borrow, one an owner must free only where
    // the place holds its value (›`:=` decides nothing about copy or reference; the type's
    // reading rule does‹ [[R107]]). A tape cell and a line's side hold the operand node itself
    // (›A field is filled at run, per evaluation; its type decides how the operand is used‹
    // [[R193]], ›Reading a path runs nothing‹ [[R273]]).
    // SAFETY: `target` and `value` are reduced dyads from the store.
    let value = unsafe {
        let holds_node = into_cell
            || super::tape::is_cell_read(types, target)
            // stand-in for #947
            || super::this::is_field_read(types, target)
                && super::this::is_line_side(types, target);
        let copies = || match super::read::value_type(types, value) {
            Ok(ty) => {
                !super::copy::needs_owner(types, ty) || super::drop_model::holds_place(p, target)
            }
            Err(_) => false,
        };
        if !holds_node && copies() {
            super::copy::taken(p.store(), types, value).map_err(ParseError::Run)?
        } else {
            value
        }
    };
    if into_cell {
        // SAFETY: `target` is a cell type read, `value` a reduced dyad.
        let node = unsafe { p.stamp(target, value) }?;
        tape.place(node);
        return Ok(crate::parse::Constructed::Placed);
    }
    // A value whose type owns nothing, a `&` or a plain `@T`, has no copy an owner could free.
    // SAFETY: `target` and `value` are reduced dyads from the store.
    if unsafe {
        (dyad::ty(target) == types.binding_ && p.owns_node(target) || p.is_owning_read(target))
            && super::drop_model::teardown_of(types, value) == super::drop_model::Teardown::Nothing
    } {
        return Err(ParseError::NonOwningIntoOwning);
    }
    // SAFETY: `target` is the reduced dyad of the cell to the left, here a binding dyad;
    // `handed` the reduced dyad the right side gave.
    unsafe {
        if place.root.is_null() && dyad::ty(target) == types.binding_ {
            p.note_function_write(target, handed, at)?;
            p.note_parameter_shares(target, value)?;
        }
    }
    let node = build_store(p.store(), types, id, target, value)?;
    // SAFETY: `target` is the reduced dyad of the cell to the left; `node` the write just built
    // over it.
    unsafe {
        p.refuse_ended_address(target, place.start)?;
        if let Some(free) = super::drop_model::displaced_free(p, target)? {
            displace(p.store(), types, node, free);
        }
        p.note_memory_ended(target);
        p.note_receiver_write(target)?;
    }
    p.note_write(node, place);
    p.note_place_write(place);
    tape.place(node);
    Ok(crate::parse::Constructed::Placed)
}

/// `node` writes a place that holds its value: its right side becomes the node that builds it
/// and then frees the value it displaces, so the write comes last (DESIGN ›`=` sits beside
/// `:=`, and returns nothing‹). A name's write holds its right side second, a field's third.
///
/// # Safety
/// `node` must be an `=` or a field write just built; `free` a free node.
unsafe fn displace(store: &mut Store, types: &Core, node: DyadPtr, free: DyadPtr) {
    let at = if mint::origin(dyad::ty(node)) == types.assign { 1 } else { 2 };
    let slot = (dyad::value(node) as *mut DyadPtr).add(at);
    *slot = super::drop_model::build_displace(store, types, *slot, free);
}

/// A literal right side commits to the target's type; a non-literal one must
/// already be it. Shared with the declaration's first write, so a name's first write and
/// every later one over a place of one type are nodes of one mint. The gates were checked
/// where `=` read its place ([`write_into`]); a declaration's first write has none to meet.
pub(super) fn build_store(
    store: &mut Store,
    types: &Core,
    op: DyadPtr,
    lhs: DyadPtr,
    rhs: DyadPtr,
) -> Result<DyadPtr, ParseError> {
    // An `if` whose arms give two types gives one where a typed place lands each arm, and a `?`
    // written in place of code one where a typed place lands it.
    // SAFETY: `rhs` is a reduced dyad from the store.
    let (arms_differ, unwritten) = match unsafe { super::read::value_type(types, rhs) } {
        Ok(_) => (false, false),
        Err(ParseError::ArmsDiffer) => (true, false),
        Err(ParseError::UnwrittenValue) => (false, true),
        Err(e) => return Err(e),
    };
    // A name bound to a node has no place of its own until the run builds one:
    // stand-in for #696.
    // SAFETY: `lhs` is a reduced dyad from the store, a binding dyad where its type says so.
    if unsafe {
        use crate::binding::{Binding, Bound};
        dyad::ty(lhs) == types.binding_ && Binding::read(lhs).bound != Bound::Nothing
    } {
        return Err(ParseError::BadAssignTarget);
    }
    // SAFETY: `lhs` is a reduced dyad from the store.
    let lhs_d = unsafe { types.through(lhs) };
    // SAFETY: `through` hands back its argument, the dyad a binding names, or the storage.
    let lhs_ty = unsafe { dyad::ty(lhs_d) };
    // SAFETY: `lhs_d` is a reduced dyad from the store.
    if unsafe { is_lex_rank_field(types, lhs_d) } {
        // SAFETY: as above.
        return unsafe { build_rank_write(store, types, lhs_d, rhs) };
    }
    // SAFETY: as above.
    let place = unsafe { place_of(types, lhs_d) };
    if place.is_none() {
        return Err(if lhs_ty == types.rational {
            // SAFETY: as above; a node of `rational_number` holds its fraction's bytes.
            let spelled = unsafe { super::rational::spell(lhs_d) };
            ParseError::AssignToLiteral(Box::new(spelled))
        } else {
            ParseError::BadAssignTarget
        });
    }
    // SAFETY: `lhs` is a reduced dyad from the store.
    if unsafe { unheld(&mut store.ends, types, lhs) }.is_some() {
        return Err(ParseError::UnheldTarget);
    }
    // A tape's cell and its flag take the value as it stands, landing it nowhere.
    // SAFETY: `lhs_d` is a reduced dyad from the store.
    let on_tape =
        unsafe { super::tape::is_cell_read(types, lhs_d) } || lhs_ty == types.tape.is_constructed;
    if unwritten && on_tape {
        return Err(ParseError::UnwrittenValue);
    }
    // SAFETY: `lhs_d` is a reduced dyad from the store.
    if unsafe { super::tape::is_cell_read(types, lhs_d) } {
        if arms_differ {
            return Err(ParseError::ArmsDiffer);
        }
        // SAFETY: `lhs_d` is a tape cell read, `rhs` a reduced dyad.
        return unsafe { super::tape::build_write(store, types, lhs_d, rhs) };
    }
    if lhs_ty == types.hashmap.get {
        // SAFETY: `lhs_d` is a get node, `rhs` a reduced dyad.
        return unsafe { super::hashmap::build_write(store, types, lhs_d, rhs) };
    }
    if lhs_ty == types.tape.is_constructed {
        if arms_differ {
            return Err(ParseError::ArmsDiffer);
        }
        // SAFETY: `rhs` is a reduced dyad from the store.
        if unsafe { super::read::output_type(types, rhs) } != types.bool_ {
            return Err(ParseError::FlagTakesBool);
        }
        // SAFETY: `lhs_d` is a flag slot node, `rhs` a reduced bool dyad.
        return Ok(unsafe { super::tape::build_flag_write(store, types, lhs_d, rhs) });
    }
    // SAFETY: `lhs_d` is a reduced dyad from the store.
    if unsafe { super::this::is_named(types, lhs_d) } {
        // SAFETY: `lhs_d` is a named field read, `rhs` a reduced dyad.
        return unsafe { super::this::build_named_write(store, types, lhs_d, rhs) };
    }
    // SAFETY: `lhs_d` is a reduced dyad from the store.
    if unsafe { super::this::is_field_read(types, lhs_d) } {
        // SAFETY: `lhs_d` is a field read, `rhs` a reduced dyad.
        return unsafe { super::this::build_write(store, types, lhs_d, rhs) };
    }
    // Left: a place with an address, a frame's or a dereference's cell, a call place's
    // included, written through it whole.
    let lhs_d = match place {
        Some(Place::Call(call)) => {
            // SAFETY: `call` came from `place_of`.
            unsafe { call_place(store, types, call) }.map_err(ParseError::Run)?
        }
        _ => lhs_d,
    };
    // SAFETY: `lhs_d` is a reduced dyad from the store.
    let (through_pointer, place_type) =
        unsafe { (dyad::ty(lhs_d) == types.deref_, super::read::output_type(types, lhs_d)) };
    // SAFETY: as above; `place_type` is null or a type node.
    let moves_whole = unsafe {
        (through_pointer || types.is_storage(lhs_d)) && carry_of(types, place_type).is_some()
    };
    if !moves_whole {
        return Err(ParseError::BadAssignTarget);
    }
    // SAFETY: `rhs` is a reduced dyad from the store.
    let rhs = unsafe {
        use super::dyad_place::{build_in_field, holds_its_node, Holder};
        if holds_its_node(types, lhs_d) {
            super::land_held(store, types, rhs, place_type, Holder::Owner)?
        } else {
            let landed = super::land(store, types, rhs, place_type)?;
            let is_field = place_type == types.dyad_ && dyad::ty(lhs_d) != types.binding_;
            if is_field {
                build_in_field(store, types, landed)
            } else {
                landed
            }
        }
    };
    // A value that owns nothing here, in an owning place, is freed by an owner that never had it.
    // SAFETY: `rhs` is a reduced dyad from the store.
    let rhs_ends = unsafe { super::drop_model::teardown_of(types, rhs) };
    if super::drop_model::is_owning_place(types, lhs_d)
        && rhs_ends == super::drop_model::Teardown::Nothing
    {
        return Err(ParseError::NonOwningIntoOwning);
    }
    // A frame's place stays the name, which lifting a `?`'s read veto reads; a cell is held as
    // its dereference, which both tiers write through.
    let written = if through_pointer { lhs_d } else { lhs };
    // SAFETY: `op` is `=`, an operand record of two roles; `place_type` is the type node `carry`
    // was read from.
    unsafe { mint::node(store, types, op, &[place_type], &[written, rhs]) }
}

/// `x.:lex_rank = rhs`, `rhs` landed in the rank's type: a node whose run sets the rank on `x`
/// as every rank is set ([`Binding::set_lex_rank`]), which tells the reader which spelling moved.
///
/// # Safety
/// `lhs` must be an `x.:lex_rank` read and `rhs` a reduced dyad, both from the store.
///
/// [`Binding::set_lex_rank`]: crate::binding::Binding::set_lex_rank
unsafe fn build_rank_write(
    store: &mut Store,
    types: &Core,
    lhs: DyadPtr,
    rhs: DyadPtr,
) -> Result<DyadPtr, ParseError> {
    if types.binding_read_of(lhs).is_none() {
        return Err(ParseError::BadAssignTarget);
    }
    let rhs = super::land(store, types, rhs, super::read::output_type(types, lhs))?;
    Ok(store.alloc_words(types.rank_write, &[lhs, rhs, types.ops.rank_write]))
}

/// The run of the node [`build_rank_write`] built.
pub(super) fn run_rank_write(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is what `build_rank_write` built: its right side runs to an `f64`.
    unsafe {
        let (lhs, rhs) = operands(node);
        let rank = rt.run(rhs)?;
        set_rank(rt.types(), lhs, rank)
    }
}

/// Sets the rank `rank`, an `f64`'s bits, on the name the `x.:lex_rank` read `lhs` reads.
///
/// # Safety
/// `lhs` must be the left side of a node [`build_rank_write`] built.
unsafe fn set_rank(types: &Core, lhs: DyadPtr, rank: i64) -> Result<i64, RunError> {
    let named =
        types.binding_read_of(lhs).ok_or(RunError::Parse(Box::new(ParseError::BadAssignTarget)))?;
    crate::binding::Binding::set_lex_rank(named, f64::from_bits(rank as u64));
    Ok(0)
}

fn lower_rank_write(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: as `run_rank_write`.
    unsafe {
        let (lhs, rhs) = operands(node);
        let rank = lw.lower(rhs)?;
        let rank = lw.container(rhs, rank);
        let lhs = lw.node_addr(lhs);
        lw.call_seed(compiled_rank_write as *const () as usize, &[lhs, rank])
    }
}

/// # Safety
/// Called only by compiled code, with its context, `lhs` the left side of a node
/// [`build_rank_write`] built and `rank` an `f64`'s bits.
unsafe extern "C" fn compiled_rank_write(
    ctx: *mut crate::run::Context,
    lhs: i64,
    rank: i64,
) -> i64 {
    // SAFETY: the caller's contract.
    crate::run::interpret_step(ctx, |rt| unsafe { set_rank(rt.types(), lhs as usize as _, rank) })
}

/// What `value` hands a place of `carry`: the word it runs to, or the address of its bytes.
///
/// # Safety
/// `value` must be a reduced dyad from the store whose type moves as `carry`.
pub(crate) unsafe fn take(rt: &mut Runtime, carry: Carry, value: DyadPtr) -> Result<i64, RunError> {
    match carry {
        Carry::Word(_) => rt.run(value),
        Carry::Bytes(_) => super::by_copy::record_addr(rt, value).map(|addr| addr as i64),
    }
}

/// Write what [`take`] handed over into the place at `dest`, the type's width of bytes.
///
/// # Safety
/// `dest` must be writable for `carry.width()` bytes; `taken` what [`take`] gave for `carry`.
pub(crate) unsafe fn put(carry: Carry, dest: *mut u8, taken: i64) {
    match carry {
        Carry::Word(nt) => write_scalar_nt(nt, dest, taken),
        // `v = v` copies a place onto itself.
        Carry::Bytes(width) => std::ptr::copy(taken as usize as *const u8, dest, width),
    }
}

/// What a whole read of the place at `at` hands over, as [`take`] does.
///
/// # Safety
/// `at` must be readable for `carry.width()` bytes.
pub(crate) unsafe fn load(carry: Carry, at: *mut u8) -> i64 {
    match carry {
        Carry::Word(nt) => read_scalar_nt(nt, at),
        Carry::Bytes(_) => at as i64,
    }
}

/// [`take`]'s compiled half.
///
/// # Safety
/// As [`take`].
pub(crate) unsafe fn lower_take(
    lw: &mut Lowerer,
    carry: Carry,
    value: DyadPtr,
) -> Result<Value, CompileError> {
    match carry {
        Carry::Word(_) => lw.lower(value),
        Carry::Bytes(_) => super::by_copy::lower_record_addr(lw, value),
    }
}

/// [`put`]'s compiled half, `offset` bytes past `dest`.
pub(crate) fn lower_put(lw: &mut Lowerer, carry: Carry, dest: Value, offset: i64, taken: Value) {
    match carry {
        Carry::Word(nt) => lw.store_at(nt.cranelift_type(), dest, offset, taken),
        Carry::Bytes(width) => {
            let dest = lw.offset_addr(dest, offset);
            lw.copy_bytes(dest, taken, width);
        }
    }
}

/// [`load`]'s compiled half, `offset` bytes past `at`.
pub(crate) fn lower_load(lw: &mut Lowerer, carry: Carry, at: Value, offset: i64) -> Value {
    match carry {
        Carry::Word(nt) => lw.load_at(nt.cranelift_type(), at, offset),
        Carry::Bytes(_) => lw.offset_addr(at, offset),
    }
}

/// The machine type what [`lower_take`] and [`lower_load`] hand over is held at.
pub(crate) fn handed_type(carry: Carry) -> cranelift_codegen::ir::Type {
    match carry {
        Carry::Word(nt) => nt.cranelift_type(),
        Carry::Bytes(_) => NumType::U64.cranelift_type(),
    }
}

/// Whether a `t` box, `type` or `dyad`, takes `value`: a type, whoever gives it, a name whose
/// place holds one, or into a `dyad` box any node, named or not. A number would be followed as a
/// node's address by every later reader. DESIGN ›A `dyad ?` place is transparent: a placeholder
/// for a new node of any type‹.
///
/// # Safety
/// `value` must be a reduced dyad from the store.
pub(crate) unsafe fn box_takes(types: &Core, t: DyadPtr, value: DyadPtr) -> bool {
    let any_node = t == types.dyad_;
    // A value made when the call runs, a run's own or a record's place, is a node's address too.
    if any_node && [types.this.pack, types.by_copy.out].contains(&dyad::ty(value)) {
        return true;
    }
    match read_kind(types, value) {
        Read::Identity => true,
        Read::Container(c) => {
            if any_node {
                !c.is_null()
            } else {
                c == types.type_
            }
        }
        Read::Address => any_node,
        Read::Executable(_) if super::read::output_type(types, value) == types.type_ => true,
        _ => any_node && super::node_value_output(types, value).is_some(),
    }
}

/// Guards a null storage address like the interpreter's `Uninitialized`; what moves is what
/// the place's type moves as, the decision the leaf was picked by.
fn lower(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: `node` is a node of one of `=`'s mints, `[lhs, rhs]` over a place with an address.
    unsafe {
        let (lhs, rhs) = operands(node);
        let lhs = lw.through(lhs);
        if lw.types().is_hole(lhs) {
            return Err(CompileError::Uninitialized);
        }
        let Some(carry) = carry_of(lw.types(), super::read::output_type(lw.types(), lhs)) else {
            return Err(CompileError::Internal("a store node's place moves whole"));
        };
        super::drop_model::lower_store_over(lw, carry, rhs, |lw, v| {
            // A frame's word may live in a register the place was promoted to, which has no
            // address.
            if let (Carry::Word(nt), true) = (carry, lw.types().is_storage(lhs)) {
                lw.write_place(lhs, nt.cranelift_type(), v)?;
                return Ok(v);
            }
            super::pointer::lower_at_place(lw, lhs, handed_type(carry), |s, dest| {
                lower_put(s, carry, dest, 0, v);
                Ok(v)
            })
        })
    }
}
