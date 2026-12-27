// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! `hashmap K -> V`, the native map the seed owes (DESIGN ›The reflection boundary
//! is callable-versus-data‹): the map type interned per `(K, V)`, whose empty place is the
//! empty map; `m[k]` read, `m[k] = v` over a key that is there, and `m.set(k, v)`, a member of
//! each map type, which adds one (›`a[k]` is an application, exactly as `a(k)`‹ [[R227]]). An
//! instance's eight bytes hold its table in the store, null, the empty map, until the first
//! `set`, or `?`'s address where the map is the unknown; no field names them, so no Logos code
//! forges one. Compiled code calls the Rust functions the interpreter runs.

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
    /// The body of `m.set(k, v)`, its words as [`Self::put`]'s.
    pub set: DyadPtr,
    pub set_leaf: DyadPtr,
    /// `hashmap K -> V { … }`: `[op, map type, key, value, …, null]`, a new map of those entries.
    pub entries: DyadPtr,
    pub entries_leaf: DyadPtr,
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
    let written = ["map", "key", "value", "type", "op"];
    let (put, put_leaf) = op(cx, &written, &written[..3], run_put);
    let (set, set_leaf) = op(cx, &written, &written[..3], run_set);
    for id in [get, put, set] {
        // SAFETY: each carries the record `op` built above, whose roles name `map`.
        unsafe { meta::install_place_slot(id, "map") };
    }
    for id in [put, set] {
        // SAFETY: as above, their roles naming `value`.
        unsafe { meta::install_takes(id, &["value"]) };
    }
    cx.lower.insert(get, lower_get);
    cx.lower.insert(put, lower_put);
    cx.lower.insert(set, lower_set);
    let record = meta::operand_record(
        cx,
        meta::LIST_TAG,
        meta::prec::INERT,
        crate::parse::Assoc::Left,
        &["op", "output_type"],
        &[],
    );
    let entries = cx.store.alloc_head(cx.type_, record);
    // SAFETY: `entries` carries the list record built above.
    unsafe { meta::install_takes_items(entries) };
    let entries_leaf = callable::mint_native(cx.store, cs.callable, run_entries, cs.seed_native);
    let unknown_bytes = cx.store.alloc_bytes(&(cx.unknown as usize).to_ne_bytes());
    HashmapIds {
        hashmap,
        get,
        get_leaf,
        put,
        put_leaf,
        set,
        set_leaf,
        entries,
        entries_leaf,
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
/// is written. The scope makes the map in place of its record's value, so its lines still run
/// first. `None` when `value` is no `{ … }`.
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
    if !super::instance::gives_kept(types, value) {
        return Ok(None);
    }
    let (k, v) = params_of(types, map_ty).expect("`map_type` mints a hashmap");
    if k != types.string_ {
        return Err(ParseError::ScopeKeysAreText);
    }
    let mut ops = vec![types.hashmap.entries_leaf, map_ty];
    for name in super::instance::kept_names(types, value) {
        let spelling = crate::binding::Binding::spelling(name);
        if crate::binding::Binding::read(name).pattern {
            return Err(ParseError::PatternIsNoKey(Box::new(spelling)));
        }
        p.read_gate(name).map_err(|e| p.fail_at(at, e))?;
        let store = p.store();
        ops.push(super::string::build_text(store, types.string_, spelling.as_bytes()));
        ops.push(super::land_held(store, types, name, v, super::dyad_place::Holder::Owner)?);
    }
    ops.push(std::ptr::null_mut());
    let map = p.store().alloc_words(types.hashmap.entries, &ops);
    super::scope::set_kept_by(value, map);
    super::scope::forget_kept(value);
    Ok(Some(value))
}

/// The map type `K -> V` right of the center names, its three cells consumed.
fn map_type(p: &mut Parser, tape: &mut ParsingTape) -> Result<DyadPtr, ParseError> {
    let types = p.types();
    let key = param(p, tape, 1, Param::Key)?;
    let arrow = p.cell_at(tape, 2)?.ok_or(ParseError::HashmapShape)?;
    if arrow.constructed || arrow.identity(types) != types.arrow_ {
        return Err(ParseError::HashmapShape);
    }
    let marked = value_type(p, tape, 3)?;
    for _ in 0..3 {
        tape.remove(1);
    }
    // SAFETY: `key` and `marked` are type identities from the store, and a map type's body is a
    // scope of its own.
    unsafe {
        let map_ty = mint(p.store(), types, key, marked).map_err(ParseError::Run)?;
        let value = super::gate::under(marked);
        let params = [("key", key), ("value", value)];
        p.declare_writer(map_ty, "set", &params, value, |store, types, names| {
            build_set(store, types, names, value)
        })?;
        Ok(map_ty)
    }
}

/// The value type at `offset`, built there into the one cell: a map's own `K2 -> V2` and the
/// attribute words before a type are read here, so a `{ … }` or a `?` after them stays the outer
/// map's.
fn value_type(
    p: &mut Parser,
    tape: &mut ParsingTape,
    offset: isize,
) -> Result<DyadPtr, ParseError> {
    let types = p.types();
    let word = p.cell_at(tape, offset)?.filter(|c| !c.constructed).map(|c| c.identity(types));
    let center = tape.mark();
    match word {
        Some(id) if id == types.hashmap.hashmap => {
            tape.recenter(offset);
            let inner = map_type(p, tape).inspect(|&inner| tape.place(inner));
            tape.restore(center);
            inner
        }
        Some(id) if super::gate::is_word(types, id) || id == types.offset => {
            // `offset 8 T` has its number between the word and the type.
            let over = if id == types.offset { 2 } else { 1 };
            tape.recenter(offset);
            let built = value_type(p, tape, over).and_then(|_| {
                tape.set_constructed(over, true);
                p.build_center(tape)
            });
            tape.restore(center);
            built?;
            param(p, tape, offset, Param::Value)
        }
        _ => param(p, tape, offset, Param::Value),
    }
}

/// The body of a map type's `set`, over the bindings `names` of the map it is called on, the key
/// and the value, a value of the type `v`. A map or a node handed over is the caller's, so the
/// entry keeps a copy of it, as `=` does.
///
/// # Safety
/// `names` must be three parameter bindings and `v` a type node, from the store.
unsafe fn build_set(
    store: &mut Store,
    types: &Core,
    names: &[DyadPtr],
    v: DyadPtr,
) -> Result<DyadPtr, ParseError> {
    let &[map, key, value] = names else { unreachable!("`set` takes a map, a key and a value") };
    let value = if is_hashmap(types, v) {
        super::mint::node_of_any(store, types, types.copy_, &[v], &[value])
            .map_err(ParseError::Run)?
    } else if v == types.dyad_ {
        super::dyad_place::build_new_node(store, types, value, v)
    } else {
        value
    };
    Ok(store.alloc_words(types.hashmap.set, &[map, key, value, v, types.hashmap.set_leaf]))
}

#[derive(Clone, Copy, PartialEq)]
enum Param {
    Key,
    Value,
}

/// A key or value type: one whose value fits the table's `i64` exactly, so a node
/// type by identity, text by its node or an integer type by its bits. A value type may be a map
/// too, and has the attributes it is written with, which say what may be done to an entry
/// (›`a[k]` is an application, exactly as `a(k)`‹ [[R227]]); a key type has none.
fn param(
    p: &mut Parser,
    tape: &mut ParsingTape,
    offset: isize,
    which: Param,
) -> Result<DyadPtr, ParseError> {
    let types = p.types();
    let cell = p.cell_at(tape, offset)?.ok_or(ParseError::HashmapShape)?;
    let d = p.operand_dyad(cell)?;
    // SAFETY: `d` is a resolved dyad from the store.
    unsafe {
        let marked = super::type_identity_of(types, d).ok_or(ParseError::HashmapShape)?;
        let t = super::gate::under(marked);
        let integer =
            super::is_numtype_node(types, t) && !super::numtype::of_type_node(t).is_float();
        let fits = t == types.type_ || t == types.dyad_ || t == types.string_ || integer;
        let allowed = match which {
            Param::Key => fits && t == marked,
            Param::Value => fits || is_hashmap(types, t),
        };
        if allowed {
            Ok(marked)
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

/// The `(K, V)` a mint was built for, `V` without its attributes, or `None` when `t` is no
/// `hashmap` type.
///
/// # Safety
/// `t` must be null or a dyad from the store.
pub(crate) unsafe fn params_of(types: &Core, t: DyadPtr) -> Option<(DyadPtr, DyadPtr)> {
    (meta::is_record_type(t) && meta::mint_of(t) == types.hashmap.hashmap)
        .then(|| (meta::minted_argument_of(t, 0), super::gate::under(marked_value_of(t))))
}

/// The value type of the map type `t` with its attributes, what a write into an entry is judged by
/// (›`a[k]` is an application, exactly as `a(k)`‹ [[R227]]).
///
/// # Safety
/// `t` must be a mint of `hashmap`.
unsafe fn marked_value_of(t: DyadPtr) -> DyadPtr {
    meta::minted_argument_of(t, 1)
}

/// # Safety
/// `t` must be null or a dyad from the store.
pub(crate) unsafe fn is_hashmap(types: &Core, t: DyadPtr) -> bool {
    params_of(types, t).is_some()
}

/// Whether `body` is a `set`'s, which has made its copy of the value by the time it ends the entry
/// it replaces.
///
/// # Safety
/// `body` must be null or a dyad from the store.
pub(crate) unsafe fn is_set(types: &Core, body: DyadPtr) -> bool {
    !body.is_null() && dyad::ty(body) == types.hashmap.set
}

/// The map the get node `node` reads an entry of.
///
/// # Safety
/// `node` must be a get node from [`build_get`].
pub(crate) unsafe fn map_of(node: DyadPtr) -> DyadPtr {
    *(dyad::value(node) as *const DyadPtr)
}

/// The key the get node `node` reads its entry at.
///
/// # Safety
/// As [`map_of`].
pub(crate) unsafe fn key_of(node: DyadPtr) -> DyadPtr {
    *(dyad::value(node) as *const DyadPtr).add(1)
}

/// `m[k]` when `map` gives a `hashmap`, a name or any other value, else `None`, read from the place
/// where `map` is a call that ends in a dereference (›`a[k]` is an application, exactly as `a(k)`‹
/// [[R227]]).
///
/// # Safety
/// `map` and `key` must be reduced dyads from the store.
pub(crate) unsafe fn build_get(
    store: &mut Store,
    types: &Core,
    map: DyadPtr,
    key: DyadPtr,
) -> Result<Option<DyadPtr>, ParseError> {
    let map_ty = super::read::output_type(types, map);
    let Some((k, _)) = params_of(types, map_ty) else {
        return Ok(None);
    };
    let key = super::land(store, types, key, k)?;
    let map = super::read::on_path(store, types, map).map_err(ParseError::Run)?;
    Ok(Some(store.alloc_words(
        types.hashmap.get,
        &[map, key, types.hashmap.get_leaf, marked_value_of(map_ty)],
    )))
}

/// `m[k] = v`, the place `get` reads written.
///
/// # Safety
/// `get` must be a get node and `value` a reduced dyad from the store.
pub(crate) unsafe fn build_write(
    store: &mut Store,
    types: &Core,
    get: DyadPtr,
    value: DyadPtr,
) -> Result<DyadPtr, ParseError> {
    let ops = dyad::value(get) as *const DyadPtr;
    let v = super::read::output_type(types, get);
    let value = super::land_held(store, types, value, v, super::dyad_place::Holder::Owner)?;
    let put = [*ops, *ops.add(1), value, v, types.hashmap.put_leaf];
    Ok(store.alloc_words(types.hashmap.put, &put))
}

/// The eight bytes a map kept as another map's value lives in, holding a copy of `table`, a
/// table of the map type `map_ty`.
///
/// # Safety
/// `table` must be null or a table [`put_word`] allocated, of a map of type `map_ty`.
unsafe fn held_copy(rt: &mut Runtime, table: *mut Table, map_ty: DyadPtr) -> Result<i64, RunError> {
    let copy = copy_table(rt, table, map_ty)?;
    Ok(rt.store().alloc_bytes(&(copy as usize).to_ne_bytes()) as i64)
}

/// The eight bytes at `at`, a map of the type `map_ty` copied bit for bit, come to hold a copy
/// of the table they share.
///
/// # Safety
/// `at` must hold a map of type `map_ty`: null, `?`'s address or a table [`put_word`] allocated.
pub(crate) unsafe fn deepen(
    rt: &mut Runtime,
    map_ty: DyadPtr,
    at: *mut u8,
) -> Result<(), RunError> {
    let table = std::ptr::read_unaligned(at as *const *mut Table);
    let copy = copy_table(rt, table, map_ty)?;
    std::ptr::write_unaligned(at as *mut *mut Table, copy);
    Ok(())
}

/// A new table holding `table`'s entries, each map and each `dyad`'s node among its values copied
/// too; the empty map's null and the unknown's `?` as they are.
///
/// # Safety
/// As [`held_copy`].
unsafe fn copy_table(
    rt: &mut Runtime,
    table: *mut Table,
    map_ty: DyadPtr,
) -> Result<*mut Table, RunError> {
    if table.is_null() || holds_unknown(rt.types(), table) {
        return Ok(table);
    }
    let (_, value_ty) = params_of(rt.types(), map_ty).expect("a table is a hashmap mint's");
    let entries: Vec<(i64, i64)> = (*table).iter().map(|(&k, &v)| (k, v)).collect();
    let copy = rt.store().alloc_table();
    for (k, v) in entries {
        let v = if is_hashmap(rt.types(), value_ty) {
            let held = std::ptr::read_unaligned(v as usize as *const *mut Table);
            held_copy(rt, held, value_ty)?
        } else if value_ty == rt.types().dyad_ {
            super::dyad_place::copy(rt, v as usize as DyadPtr)?
        } else {
            v
        };
        (*copy).insert(k, v);
    }
    Ok(copy)
}

/// The table the map at `addr` holds: null for the empty map; a map that is `?` has none to read
/// or write.
///
/// # Safety
/// `addr` must be null or the address of a map's eight bytes.
unsafe fn table_at(types: &Core, addr: *const u8) -> Result<*mut Table, RunError> {
    if addr.is_null() {
        return Err(RunError::NullPointer);
    }
    let table = std::ptr::read_unaligned(addr as *const *mut Table);
    if holds_unknown(types, table) {
        return Err(RunError::UnknownMap);
    }
    Ok(table)
}

/// The entry of the map at `addr` that a read of `m[k]` reads and `m[k] = v` writes; `None` where
/// the map holds no such key.
///
/// # Safety
/// As [`table_at`]; nothing else may use the table while the entry is held.
pub(crate) unsafe fn entry<'t>(
    types: &Core,
    addr: *const u8,
    key: i64,
) -> Result<Option<&'t mut i64>, RunError> {
    Ok(table_at(types, addr)?.as_mut().and_then(|table| table.get_mut(&key)))
}

/// Whether a map's eight bytes hold `?` in place of a table.
fn holds_unknown(types: &Core, table: *mut Table) -> bool {
    std::ptr::eq(table.cast::<dyad::Dyad>(), types.unknown)
}

/// `key` run, as a table keys it.
///
/// # Safety
/// `key` must be a reduced dyad from the store.
unsafe fn run_key(rt: &mut Runtime, key: DyadPtr) -> Result<i64, RunError> {
    let bits = rt.run(key)?;
    if super::read::output_type(rt.types(), key) == rt.types().string_ {
        return Ok(text_key(rt, bits));
    }
    Ok(bits)
}

/// The key of the text whose node is at `text`: the one node the store keeps for it, so two nodes
/// of one text are one key (›A type with a canonical form ships a normalizer; equality there is
/// identification‹ [[R325]]). Any other key is its bits.
///
/// # Safety
/// `text` must be the address of a string node from the store.
unsafe fn text_key(rt: &mut Runtime, text: i64) -> i64 {
    let node = text as usize as DyadPtr;
    rt.store().text_key(super::string::text(node), node) as i64
}

/// [`run_key`]'s compiled half.
///
/// # Safety
/// As [`run_key`].
unsafe fn lower_key(lw: &mut Lowerer, key: DyadPtr) -> Result<Value, CompileError> {
    let bits = lw.lower(key)?;
    let bits = lw.container(key, bits);
    if super::read::output_type(lw.types(), key) == lw.types().string_ {
        return lw.call_seed(compiled_text_key as *const () as usize, &[bits]);
    }
    Ok(bits)
}

/// # Safety
/// Called only by compiled code, with its context and the address of a string node.
unsafe extern "C" fn compiled_text_key(ctx: *mut crate::run::Context, text: i64) -> i64 {
    crate::run::interpret_step(ctx, |rt| Ok(text_key(rt, text)))
}

/// The value the map at `addr` holds at `key`. A missing key hands back the unknown where the
/// places of the value type `v` hold it, and is the checked error where they do not (›`?` is one
/// value, the unknown; `key := T ?` declares without a value‹ [[R103]]). A map value is handed
/// back as the address of its eight bytes, `?`'s for a missing key.
///
/// # Safety
/// As [`table_at`]; `v` must be the map's value type, its attributes on it or not.
unsafe fn read(types: &Core, addr: *const u8, key: i64, v: DyadPtr) -> Result<i64, RunError> {
    if let Some(value) = entry(types, addr, key)? {
        return Ok(*value);
    }
    let v = super::gate::under(v);
    if v == types.type_ || v == types.dyad_ {
        Ok(types.unknown as i64)
    } else if is_hashmap(types, v) {
        Ok(types.hashmap.unknown_bytes as i64)
    } else {
        Err(RunError::MissingKey)
    }
}

fn run_get(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a get node `build_get` built, whose map gives the address of its eight
    // bytes.
    unsafe {
        let ops = dyad::value(node) as *const DyadPtr;
        let key = run_key(rt, *ops.add(1))?;
        let addr = super::by_copy::record_addr(rt, *ops)?;
        read(rt.types(), addr, key, *ops.add(3))
    }
}

fn lower_get(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: as [`run_get`].
    unsafe {
        let ops = dyad::value(node) as *const DyadPtr;
        let v = *ops.add(3);
        let key = lower_key(lw, *ops.add(1))?;
        let addr = super::by_copy::lower_record_addr(lw, *ops)?;
        let ty = lw.node_addr(v);
        let value = lw.call_seed(compiled_read as *const () as usize, &[addr, key, ty])?;
        if super::is_numtype_node(lw.types(), v) {
            return Ok(lw.narrow(value, super::numtype::of_type_node(v)));
        }
        Ok(value)
    }
}

/// # Safety
/// Called only by compiled code, with its context and the words [`read`] takes.
unsafe extern "C" fn compiled_read(
    ctx: *mut crate::run::Context,
    addr: i64,
    key: i64,
    v: DyadPtr,
) -> i64 {
    crate::run::interpret_step(ctx, |rt| read(rt.types(), addr as usize as *const u8, key, v))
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
                held_copy(rt, std::ptr::read_unaligned(addr as *const _), v)?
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

/// `value`, handed over for an entry of the value type `v`, as the table keeps it: a map comes as
/// the address of its eight bytes, a copy the entry owns, and is kept in eight bytes of its own.
///
/// # Safety
/// `value` must be a word [`run_operands`] or its compiled half gave.
unsafe fn kept_word(rt: &mut Runtime, value: i64, v: DyadPtr) -> i64 {
    if !is_hashmap(rt.types(), v) {
        return value;
    }
    let table = std::ptr::read_unaligned(value as usize as *const *mut Table);
    rt.store().alloc_bytes(&(table as usize).to_ne_bytes()) as i64
}

/// The end of `word`, which an entry of the value type `v` held or was to hold: a `dyad`'s node
/// ends (›A `dyad ?` place is transparent: a placeholder for a new node of any type‹ [[R293]]);
/// a map's table the store keeps.
///
/// # Safety
/// `word` must be 0 or a word [`kept_word`] gave for `v`, which no entry holds.
unsafe fn end_word(rt: &mut Runtime, word: i64, v: DyadPtr) -> Result<(), RunError> {
    if v != rt.types().dyad_ {
        return Ok(());
    }
    super::dyad_place::end(rt, word)
}

/// `value` handed over to the entry at `key`, a new one where `adds`: `m.set(k, v)`, which `m[k] = v`
/// is not. A value no entry took ends here, and the fault stays the error shown.
///
/// # Safety
/// As [`table_at`] and [`kept_word`].
unsafe fn write(
    rt: &mut Runtime,
    addr: *mut u8,
    key: i64,
    value: i64,
    v: DyadPtr,
    adds: bool,
) -> Result<i64, RunError> {
    let word = kept_word(rt, value, v);
    match put_word(rt, addr, key, word, v, adds) {
        Ok(()) => Ok(0),
        Err(fault) => {
            let _ = end_word(rt, word, v);
            Err(fault)
        }
    }
}

/// `word` put at `key`. What the entry held ends first, the entry empty from then on, as a name's
/// and a cell's does (›`=` sits beside `:=`, and returns nothing‹ [[R277]]); its `free` may write
/// the map, so the entry is looked up again. The empty map gets its table here.
///
/// # Safety
/// As [`write`], `word` one [`kept_word`] gave for `v`.
unsafe fn put_word(
    rt: &mut Runtime,
    addr: *mut u8,
    key: i64,
    word: i64,
    v: DyadPtr,
    adds: bool,
) -> Result<(), RunError> {
    if let Some(held) = entry(rt.types(), addr, key)? {
        let displaced = std::mem::take(held);
        end_word(rt, displaced, v)?;
    }
    if let Some(held) = entry(rt.types(), addr, key)? {
        *held = word;
        return Ok(());
    }
    if !adds {
        return Err(RunError::MissingKey);
    }
    let mut table = table_at(rt.types(), addr)?;
    if table.is_null() {
        table = rt.store().alloc_table();
        std::ptr::write_unaligned(addr as *mut *mut Table, table);
    }
    (*table).insert(key, word);
    Ok(())
}

/// The words a write into a map takes, of a put or a set node: the address of the map's eight
/// bytes, the key, the value and the value type. The key and the value run first, so the map is
/// read after anything they write.
///
/// # Safety
/// `node` must be a put or a set node.
unsafe fn run_operands(
    rt: &mut Runtime,
    node: DyadPtr,
) -> Result<(*mut u8, i64, i64, DyadPtr), RunError> {
    let ops = dyad::value(node) as *const DyadPtr;
    let v = *ops.add(3);
    let key = run_key(rt, *ops.add(1))?;
    let value = if is_hashmap(rt.types(), v) {
        super::by_copy::record_addr(rt, *ops.add(2))? as i64
    } else {
        rt.run(*ops.add(2))?
    };
    Ok((super::by_copy::record_addr(rt, *ops)?, key, value, v))
}

fn run_put(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a put node `build_write` built.
    unsafe {
        let (addr, key, value, v) = run_operands(rt, node)?;
        write(rt, addr, key, value, v, false)
    }
}

fn run_set(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a set node `build_set` built.
    unsafe {
        let (addr, key, value, v) = run_operands(rt, node)?;
        write(rt, addr, key, value, v, true)
    }
}

fn lower_put(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: as [`run_put`].
    unsafe { lower_write(lw, node, compiled_put) }
}

fn lower_set(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: as [`run_set`].
    unsafe { lower_write(lw, node, compiled_set) }
}

type CompiledWrite = unsafe extern "C" fn(*mut crate::run::Context, i64, i64, i64, DyadPtr) -> i64;

/// [`run_operands`]'s compiled half, its words handed to `entry`.
///
/// # Safety
/// As [`run_operands`].
unsafe fn lower_write(
    lw: &mut Lowerer,
    node: DyadPtr,
    entry: CompiledWrite,
) -> Result<Value, CompileError> {
    let ops = dyad::value(node) as *const DyadPtr;
    let (value, v) = (*ops.add(2), *ops.add(3));
    let key = lower_key(lw, *ops.add(1))?;
    let word = if is_hashmap(lw.types(), v) {
        super::by_copy::lower_record_addr(lw, value)?
    } else {
        let word = lw.lower(value)?;
        lw.container(value, word)
    };
    let addr = super::by_copy::lower_record_addr(lw, *ops)?;
    let ty = lw.node_addr(v);
    lw.call_seed(entry as *const () as usize, &[addr, key, word, ty])?;
    Ok(lw.const_i32(0))
}

/// # Safety
/// Called only by compiled code, with its context and the words [`write`] takes.
unsafe extern "C" fn compiled_put(
    ctx: *mut crate::run::Context,
    addr: i64,
    key: i64,
    value: i64,
    v: DyadPtr,
) -> i64 {
    let addr = addr as usize as *mut u8;
    crate::run::interpret_step(ctx, |rt| write(rt, addr, key, value, v, false))
}

/// # Safety
/// As [`compiled_put`].
unsafe extern "C" fn compiled_set(
    ctx: *mut crate::run::Context,
    addr: i64,
    key: i64,
    value: i64,
    v: DyadPtr,
) -> i64 {
    let addr = addr as usize as *mut u8;
    crate::run::interpret_step(ctx, |rt| write(rt, addr, key, value, v, true))
}
