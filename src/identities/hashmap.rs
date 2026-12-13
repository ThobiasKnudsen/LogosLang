// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! `hashmap K -> V`, the native map the seed owes (DESIGN ›The reflection boundary
//! is callable-versus-data‹): the map type interned per `(K, V)`, whose empty place is the
//! empty map; `m[k]` read and `m[k] = v` write (›The dyad's read
//! surface‹). An instance's eight bytes hold its table in the store, null, the
//! empty map, until the first write, or `?`'s address where the map is the unknown; no
//! field names them, so no Logos code forges one. The natives run interpreted, but for the one
//! that empties a map's place, which runs compiled too.

use cranelift_codegen::ir::Value;

use super::callable::{self, Callables};
use super::{array, meta, Cx};
use crate::compile::{CompileError, Lowerer};
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::parse::{Constructed, ParseError, Parser, ParsingTape};
use crate::run::{RunError, Runtime};
use crate::store::Store;
use crate::Core;

type Table = std::collections::HashMap<i64, i64>;

#[derive(Debug, Clone, Copy)]
pub struct HashmapIds {
    pub hashmap: DyadPtr,
    /// `m[k]`: `[map, key, op, output_type]`.
    pub get: DyadPtr,
    pub get_leaf: DyadPtr,
    /// `m[k] = v`: `[map, key, value, value type, op]`.
    pub put: DyadPtr,
    pub put_leaf: DyadPtr,
    /// `hashmap K -> V { … }`: `[op, map type, key, value, …, null]`, a new map of those entries.
    pub entries: DyadPtr,
    pub entries_leaf: DyadPtr,
    /// `m := hashmap K -> V` run: `[place, op]`, the empty map written into the name's place.
    pub empty: DyadPtr,
    pub empty_leaf: DyadPtr,
    /// The eight bytes of the unknown map, which a value copies out.
    pub(crate) unknown_bytes: *mut u8,
}

pub(super) fn register(cx: &mut Cx, cs: &Callables) -> HashmapIds {
    let record = meta::token_record(cx, meta::prec::TIGHT, crate::parse::Assoc::Left, &[]);
    let hashmap = cx.store.alloc_head(cx.type_, record);
    cx.declare("hashmap", hashmap);
    cx.metas.insert(hashmap, |p, _id, tape| construct(p, tape));
    let op = |cx: &mut Cx, roles: &[&str], fields: &[&str], run: crate::run::RunFn| {
        let record = meta::operand_record(
            cx,
            meta::TUPLE_TAG,
            meta::prec::INERT,
            crate::parse::Assoc::Left,
            roles,
            fields,
        );
        let id = cx.store.alloc_head(cx.type_, record);
        let leaf = callable::mint_native(cx.store, cs.callable, run, cs.seed_native);
        (id, leaf)
    };
    let (get, get_leaf) = op(cx, &["map", "key", "op", "output_type"], &["map", "key"], run_get);
    let (put, put_leaf) =
        op(cx, &["map", "key", "value", "type", "op"], &["map", "key", "value"], run_put);
    // SAFETY: both carry the record `op` built above, whose roles name `map`.
    unsafe {
        meta::install_place_slot(get, "map");
        meta::install_place_slot(put, "map");
    }
    let record = meta::operand_record(
        cx,
        meta::LIST_TAG,
        meta::prec::INERT,
        crate::parse::Assoc::Left,
        &["op", "output_type"],
        &[],
    );
    let entries = cx.store.alloc_head(cx.type_, record);
    let entries_leaf = callable::mint_native(cx.store, cs.callable, run_entries, cs.seed_native);
    let (empty, empty_leaf) = op(cx, &["place", "op"], &[], run_empty);
    cx.lower.insert(empty, lower_empty);
    let unknown_bytes = cx.store.alloc_bytes(&(cx.unknown as usize).to_ne_bytes());
    HashmapIds {
        hashmap,
        get,
        get_leaf,
        put,
        put_leaf,
        entries,
        entries_leaf,
        empty,
        empty_leaf,
        unknown_bytes,
    }
}

/// `hashmap K -> V`: consumes the three cells to its right and places the interned map type, of
/// which `:=` makes the empty place, the empty map (›A declared hashmap is the empty map: `m :=
/// hashmap K -> V`‹ [[R17]]), or the map of a `{ … }`'s names when one follows.
fn construct(p: &mut Parser, tape: &mut ParsingTape) -> Result<Constructed, ParseError> {
    let ty = map_type(p, tape)?;
    let filled = match p.cell_at(tape, 1)?.filter(|c| c.constructed) {
        // SAFETY: a constructed cell holds a node from the store; `ty` is the mint just read.
        Some(c) => unsafe { from_scope(p, ty, c.node(), c.start) }?,
        None => None,
    };
    match filled {
        Some(filled) => {
            tape.remove(1);
            tape.place(filled);
        }
        None => tape.place(ty),
    }
    Ok(Constructed::Placed)
}

/// `hashmap K -> V { … }` when `value` is a `{ … }`: each name the scope keeps is an entry, its
/// spelling the key and its value converted into `V` (›`{ … }` outside text is a scope kept as a
/// value, read with `.`‹ [[R374]]). `hashmap` reads the scope from outside, so each name is one
/// the gate read lets through, a `pub` one; one it refuses is refused at `at`, where the `{ … }`
/// is written. The scope's last line makes the map in place of its record's value, so its lines
/// still run first. `None` when `value` is no `{ … }`.
///
/// # Safety
/// `map_ty` must be a mint of `hashmap` and `value` a node from the store.
unsafe fn from_scope(
    p: &mut Parser,
    map_ty: DyadPtr,
    value: DyadPtr,
    at: usize,
) -> Result<Option<DyadPtr>, ParseError> {
    let types = p.types();
    let Some((names, line)) = super::instance::kept_value(types, value) else {
        return Ok(None);
    };
    let (k, v) = params_of(types, map_ty).expect("`map_type` mints a hashmap");
    if k != types.string_ {
        return Err(ParseError::ScopeKeysAreText);
    }
    let mut ops = vec![types.hashmap.entries_leaf, map_ty];
    for name in names {
        let spelling = crate::binding::Binding::spelling(name);
        if crate::binding::Binding::read(name).pattern {
            return Err(ParseError::PatternIsNoKey(Box::new(spelling)));
        }
        p.read_gate(name).map_err(|e| p.fail_at(at, e))?;
        let store = p.store();
        ops.push(super::string::build_text(store, types.string_, spelling.as_bytes()));
        ops.push(super::land(store, types, name, v)?);
    }
    ops.push(std::ptr::null_mut());
    let map = p.store().alloc_words(types.hashmap.entries, &ops);
    if line == value {
        return Ok(Some(map));
    }
    let lines = array::items(super::scope::exprs_array(value));
    let at = lines.iter().rposition(|&l| l == line).expect("`kept_value` found the line in it");
    super::scope::set_item(value, at, map);
    super::scope::forget_kept(value);
    Ok(Some(value))
}

/// The map type `K -> V` right of the center names, its three cells consumed. A value type
/// written `hashmap K2 -> V2` is read the same way where it stands, so a map's values may be maps.
fn map_type(p: &mut Parser, tape: &mut ParsingTape) -> Result<DyadPtr, ParseError> {
    let types = p.types();
    let key = param(p, tape, 1)?;
    let arrow = p.cell_at(tape, 2)?.ok_or(ParseError::HashmapShape)?;
    if arrow.constructed || arrow.identity(types) != types.arrow_ {
        return Err(ParseError::HashmapShape);
    }
    let value = match p.cell_at(tape, 3)? {
        Some(c) if !c.constructed && c.identity(types) == types.hashmap.hashmap => {
            let mark = tape.mark();
            tape.recenter(3);
            let inner = map_type(p, tape);
            tape.restore(mark);
            inner?
        }
        _ => param(p, tape, 3)?,
    };
    for _ in 0..3 {
        tape.remove(1);
    }
    // SAFETY: `key` and `value` are type identities from the store.
    unsafe { mint(p.store(), types, key, value) }.map_err(ParseError::Run)
}

/// A key or value type: one whose value fits the table's `i64` exactly, so a node
/// type by identity, text by its node or an integer type by its bits. A map as the value is
/// [`map_type`]'s.
fn param(p: &mut Parser, tape: &mut ParsingTape, offset: isize) -> Result<DyadPtr, ParseError> {
    let types = p.types();
    let cell = p.cell_at(tape, offset)?.ok_or(ParseError::HashmapShape)?;
    let d = p.operand_dyad(cell)?;
    // SAFETY: `d` is a resolved dyad from the store.
    unsafe {
        let t = super::type_identity_of(types, d).ok_or(ParseError::HashmapShape)?;
        let integer =
            super::is_numtype_node(types, t) && !super::numtype::of_type_node(t).is_float();
        let fits = t == types.type_ || t == types.dyad_ || t == types.string_ || integer;
        if fits {
            Ok(t)
        } else {
            Err(ParseError::HashmapShape)
        }
    }
}

/// `hashmap key -> value`, the one mint `type_mint` keeps under `hashmap` and the two types
/// (›Every type is minted by its contents through `type_mint`; the name that holds a
/// `type ( … )` gives it its identity‹ [[R383]]). `type_mint` is built from maps itself, so the
/// map types its own file writes are made before it stands and handed to it.
///
/// # Safety
/// `key` and `value` must be type identities from the store.
unsafe fn mint(
    store: &mut Store,
    types: &Core,
    key: DyadPtr,
    value: DyadPtr,
) -> Result<DyadPtr, RunError> {
    let former = types.hashmap.hashmap;
    let made = |store: &mut Store| {
        let scope = super::scope::mint(store, types.scope, std::ptr::null_mut(), 0, 0);
        let none = array::build(store, types.array_, &[]);
        // The scope is its body too, so a map moves whole by its eight bytes, as a value of a
        // type with a body does: into a name, and into another map. Those bytes are one pointer,
        // aligned as one.
        let extent = meta::Extent { size_bytes: 8, align: 8 };
        let parse = types.derived_parse;
        let record = meta::minted_record(store, former, &[key, value], scope, none, extent, parse);
        Ok(Some(store.alloc_head(types.type_, record)))
    };
    let map = super::type_mint::mint_of(store, types, former, &[key, value], made)?;
    Ok(map.expect("a map type is made"))
}

/// The `(K, V)` a mint was built for, or `None` when `t` is no `hashmap` type.
///
/// # Safety
/// `t` must be null or a dyad from the store.
pub(crate) unsafe fn params_of(types: &Core, t: DyadPtr) -> Option<(DyadPtr, DyadPtr)> {
    (meta::is_record_type(t) && meta::mint_of(t) == types.hashmap.hashmap)
        .then(|| (meta::minted_argument_of(t, 0), meta::minted_argument_of(t, 1)))
}

/// # Safety
/// `t` must be null or a dyad from the store.
pub(crate) unsafe fn is_hashmap(types: &Core, t: DyadPtr) -> bool {
    params_of(types, t).is_some()
}

/// What `m := hashmap K -> V` runs, each time its line runs: the empty map written into `place`,
/// so a map declared in a loop's body is empty on every pass (›A declared hashmap is the empty
/// map: `m := hashmap K -> V`‹ [[R17]]).
pub(crate) fn build_empty(store: &mut Store, types: &Core, place: DyadPtr) -> DyadPtr {
    store.alloc_words(types.hashmap.empty, &[place, types.hashmap.empty_leaf])
}

fn run_empty(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is an empty node `build_empty` built over a map's place, eight bytes.
    unsafe {
        let place = *(dyad::value(node) as *const DyadPtr);
        let at = rt.place_addr(place).ok_or(RunError::NoActivation)?;
        std::ptr::write_unaligned(at as *mut usize, 0);
    }
    Ok(0)
}

fn lower_empty(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: as [`run_empty`].
    unsafe {
        let place = *(dyad::value(node) as *const DyadPtr);
        let at = lw.place_addr(place)?;
        lw.zero_bytes(at, std::mem::size_of::<usize>());
    }
    Ok(lw.const_i32(0))
}

/// `m[k]` when `map` gives a `hashmap`, a name or any other value, else `None` (›`a[k]` is an
/// application, exactly as `a(k)`‹ [[R227]]).
///
/// # Safety
/// `map` and `key` must be reduced dyads from the store.
pub(crate) unsafe fn build_get(
    store: &mut Store,
    types: &Core,
    map: DyadPtr,
    key: DyadPtr,
) -> Result<Option<DyadPtr>, ParseError> {
    let Some((k, v)) = params_of(types, super::read::output_type(types, map)) else {
        return Ok(None);
    };
    let key = super::land(store, types, key, k)?;
    Ok(Some(store.alloc_words(types.hashmap.get, &[map, key, types.hashmap.get_leaf, v])))
}

/// # Safety
/// `get` must be a get node and `value` a reduced dyad from the store.
pub(crate) unsafe fn build_put(
    store: &mut Store,
    types: &Core,
    get: DyadPtr,
    value: DyadPtr,
) -> Result<DyadPtr, ParseError> {
    let ops = dyad::value(get) as *const DyadPtr;
    // A map nothing holds keeps no entry: a name, a field, another map's entry or what a `dyad`
    // place holds does.
    let map = types.through(*ops);
    if super::read::place_of(types, map).is_none() && !super::dyad_place::is_reach(types, map) {
        return Err(ParseError::BadAssignTarget);
    }
    let v = super::read::output_type(types, get);
    let value = super::land(store, types, value, v)?;
    let put = [*ops, *ops.add(1), value, v, types.hashmap.put_leaf];
    Ok(store.alloc_words(types.hashmap.put, &put))
}

/// The eight bytes a map kept as another map's value lives in, holding a copy of `table`, a
/// table of the map type `map_ty`.
///
/// # Safety
/// `table` must be null or a table `run_put` allocated, of a map of type `map_ty`.
unsafe fn held_copy(store: &mut Store, types: &Core, table: *mut Table, map_ty: DyadPtr) -> i64 {
    let copy = copy_table(store, types, table, map_ty);
    store.alloc_bytes(&(copy as usize).to_ne_bytes()) as i64
}

/// The eight bytes at `at`, a map of the type `map_ty` copied bit for bit, come to hold a copy
/// of the table they share.
///
/// # Safety
/// `at` must hold a map of type `map_ty`: null, `?`'s address or a table `run_put` allocated.
pub(crate) unsafe fn deepen(store: &mut Store, types: &Core, map_ty: DyadPtr, at: *mut u8) {
    let table = std::ptr::read_unaligned(at as *const *mut Table);
    let copy = copy_table(store, types, table, map_ty);
    std::ptr::write_unaligned(at as *mut *mut Table, copy);
}

/// A new table holding `table`'s entries, each map among its values copied too; the empty
/// map's null and the unknown's `?` as they are.
///
/// # Safety
/// As [`held_copy`].
unsafe fn copy_table(
    store: &mut Store,
    types: &Core,
    table: *mut Table,
    map_ty: DyadPtr,
) -> *mut Table {
    if table.is_null() || holds_unknown(types, table) {
        return table;
    }
    let maps = params_of(types, map_ty).map(|(_, v)| v).filter(|&v| is_hashmap(types, v));
    let entries: Vec<(i64, i64)> = (*table).iter().map(|(&k, &v)| (k, v)).collect();
    let copy = store.alloc_table();
    for (k, v) in entries {
        let v = match maps {
            Some(inner) => {
                let held = std::ptr::read_unaligned(v as usize as *const *mut Table);
                held_copy(store, types, held, inner)
            }
            None => v,
        };
        (*copy).insert(k, v);
    }
    copy
}

/// The slot the table pointer of the map `map` gives lives in, and the table there: null for the
/// empty map; a map that is `?` has none to read or write.
unsafe fn table_slot(
    rt: &mut Runtime,
    map: DyadPtr,
) -> Result<(*mut *mut Table, *mut Table), RunError> {
    let addr = super::by_copy::record_addr(rt, map)? as *mut *mut Table;
    if addr.is_null() {
        return Err(RunError::NullPointer);
    }
    let table = std::ptr::read_unaligned(addr);
    if holds_unknown(rt.types(), table) {
        return Err(RunError::UnknownMap);
    }
    Ok((addr, table))
}

/// Whether a map's eight bytes hold `?` in place of a table.
fn holds_unknown(types: &Core, table: *mut Table) -> bool {
    std::ptr::eq(table.cast::<dyad::Dyad>(), types.unknown)
}

/// `key` run, as a table keys it: a text by the one node the store keeps for it, so two nodes of
/// one text are one key (›A type with a canonical form ships a normalizer; equality there is
/// identification‹ [[R325]]); any other key by its bits.
///
/// # Safety
/// `key` must be a reduced dyad from the store.
unsafe fn run_key(rt: &mut Runtime, key: DyadPtr) -> Result<i64, RunError> {
    let bits = rt.run(key)?;
    if super::read::output_type(rt.types(), key) != rt.types().string_ {
        return Ok(bits);
    }
    let node = bits as usize as DyadPtr;
    Ok(rt.store().text_key(super::string::text(node), node) as i64)
}

/// A missing key hands back the unknown where the value type's places hold it, and
/// is the checked error where they do not (›`?` is one value, the unknown; `key := T ?`
/// declares without a value‹ [[R103]]). A map value is handed back as the address of its eight
/// bytes, `?`'s for a missing key.
fn run_get(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a get node `build_get` built; the slot is an instance's eight
    // bytes, null, `?` or a table `run_put` allocated in the store.
    unsafe {
        let ops = dyad::value(node) as *const DyadPtr;
        let key = run_key(rt, *ops.add(1))?;
        let (_, table) = table_slot(rt, *ops)?;
        if let Some(&v) = table.as_ref().and_then(|t| t.get(&key)) {
            return Ok(v);
        }
        let types = rt.types();
        let v = super::read::output_type(types, node);
        if v == types.type_ || v == types.dyad_ {
            Ok(types.unknown as i64)
        } else if is_hashmap(types, v) {
            Ok(types.hashmap.unknown_bytes as i64)
        } else {
            Err(RunError::MissingKey)
        }
    }
}

/// A new table of the entries `from_scope` read, each key and value run in written order, a map
/// among the values copied as `=` copies one; the address of eight bytes holding it, which the
/// place taking the value copies.
fn run_entries(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is an entries node `from_scope` built, `[op, map type, key, value, …,
    // null]`; a map value's address is that of a map's eight bytes.
    unsafe {
        let ops = dyad::value(node) as *const DyadPtr;
        let types: *const Core = rt.types();
        let (_, v) = params_of(&*types, *ops.add(1)).expect("`from_scope` keeps a hashmap mint");
        let mut entries = Vec::new();
        let mut at = 2;
        while !(*ops.add(at)).is_null() {
            let key = run_key(rt, *ops.add(at))?;
            let value = if is_hashmap(&*types, v) {
                let addr = super::by_copy::record_addr(rt, *ops.add(at + 1))?;
                held_copy(rt.store(), &*types, std::ptr::read_unaligned(addr as *const _), v)
            } else {
                rt.run(*ops.add(at + 1))?
            };
            entries.push((key, value));
            at += 2;
        }
        let table = rt.store().alloc_table();
        (*table).extend(entries);
        Ok(rt.store().alloc_bytes(&(table as usize).to_ne_bytes()) as i64)
    }
}

/// Whether the map `map` gives holds `?`.
///
/// # Safety
/// `map` must be a node from the store that gives a map, as the address of its eight bytes.
pub(crate) unsafe fn is_unknown(rt: &mut Runtime, map: DyadPtr) -> Result<bool, RunError> {
    let addr = super::by_copy::record_addr(rt, map)?;
    Ok(holds_unknown(rt.types(), std::ptr::read_unaligned(addr as *const *mut Table)))
}

/// The operands run first, so the table is read after anything they write. A map value is
/// handed over as the address of its eight bytes, a copy `=` took, and kept in eight bytes of
/// its own.
fn run_put(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: as `run_get`; a null table is replaced by a fresh one before the insert. A map
    // value's address is that of a map's eight bytes, null or a table `run_put` allocated.
    unsafe {
        let ops = dyad::value(node) as *const DyadPtr;
        let key = run_key(rt, *ops.add(1))?;
        let value = if is_hashmap(rt.types(), *ops.add(3)) {
            let addr = super::by_copy::record_addr(rt, *ops.add(2))?;
            let table = std::ptr::read_unaligned(addr as *const *mut Table);
            rt.store().alloc_bytes(&(table as usize).to_ne_bytes()) as i64
        } else {
            rt.run(*ops.add(2))?
        };
        let (slot, mut table) = table_slot(rt, *ops)?;
        if table.is_null() {
            table = rt.store().alloc_table();
            std::ptr::write_unaligned(slot, table);
        }
        (*table).insert(key, value);
        Ok(0)
    }
}
