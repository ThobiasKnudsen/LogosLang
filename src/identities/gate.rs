// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The attribute words `pub`, `mut`, `static`, `lossy` and `offset`, which mark the type of the
//! value to their right or, right of `is`, ask the value to their left; and the relation node that
//! holds the attributes over a type `X`: `[relation | → X | → its attributes, size]`, each
//! attribute a pointer to an instance of it. `type_mint` keeps the relation nodes over a type
//! and the one instance of each word; no relation node is no attribute.
//! ›A type's attributes are one relation node, its type: `x := mut i32 5`; the binding holds none‹ [[R381]]

use cranelift_codegen::ir::Value;

use super::callable::{self, Callables};
use super::type_mint::KeyPart;
use super::{hole, meta, type_mint, Cx};
use crate::binding::Binding;
use crate::compile::{CompileError, Lowerer};
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::parse::{Constructed, ParseError};
use crate::run::{RunError, Runtime};
use crate::store::Store;
use crate::Core;

/// The attribute words: `pub`, `mut`, `static`, `lossy`; `offset`; `relation`, the type of
/// every relation node; the node that asks a value a tape holds for an attribute, with its leaf;
/// and the node that marks a type when its line runs ([`marks_at_run`]), with the leaf that runs
/// it.
pub(super) struct GateIds {
    pub(super) words: [DyadPtr; 4],
    pub(super) offset: DyadPtr,
    pub(super) relation: DyadPtr,
    pub(super) asks: DyadPtr,
    pub(super) asks_leaf: DyadPtr,
    pub(super) marks_at_run: DyadPtr,
    pub(super) marks_at_run_leaf: DyadPtr,
}

/// The attribute words as written, in the order [`GateIds::words`] and [`words`] keep them. They
/// stand in the one rank with the number types (›Every identity has a `parse_rank`, and `(` works
/// in two steps‹ [[R259]]): in `i32 lossy f64 2.5`, `f64` is built first, then `lossy`, then `i32`.
const WORDS: [&str; 4] = ["pub", "mut", "static", "lossy"];

/// The words of a relation node's value: the type it marks, then its attributes as the words of
/// an array that never grows, the pointer to its elements and its size.
pub(crate) const MARKED: usize = 0;
pub(crate) const ATTRIBUTES: usize = 1;
const WORDS_OF_NODE: usize = ATTRIBUTES + 2;

/// The words of an array that never grows, from its first.
pub(crate) const POINTER: usize = 0;
pub(crate) const SIZE: usize = 1;

/// What an `offset` instance takes: its one field `bit`, the number of bits [`offset_instance`]
/// stores as a `u64` (›`.size_bytes` is a `u64`, and `.align_bytes` is a field beside it‹
/// [[R282]]).
const OFFSET_EXTENT: meta::Extent =
    meta::Extent { size_bytes: size_of::<u64>() as u64, align: align_of::<u64>() };

/// Where a field starts in each value of its type, as its `offset N` says it: `N` bits from the
/// value's first, a whole number of bytes (›Inside a type body, where a field starts is its
/// `offset N` relation, counted in bits: `a := offset 8 mut i32`‹ [[R385]]). Bits become a byte,
/// and a byte bits, here alone.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Start {
    bits: u64,
}

impl Start {
    const BITS_PER_BYTE: u64 = u8::BITS as u64;

    /// The start an `offset` written with the number `bits` says.
    ///
    /// # Errors
    /// `OffsetInsideByte` where `bits` is no whole number of bytes.
    pub(crate) fn at_bit(bits: u64) -> Result<Self, ParseError> {
        if bits.is_multiple_of(Self::BITS_PER_BYTE) {
            Ok(Self { bits })
        } else {
            Err(ParseError::OffsetInsideByte(bits))
        }
    }

    /// The start at `byte`, one a layout gave, so inside the store's whole room and its bits a
    /// `u64`.
    pub(crate) fn at_byte(byte: u64) -> Self {
        debug_assert!(byte <= crate::store::ARENA_CAP as u64, "a layout ends inside the store");
        Self { bits: byte * Self::BITS_PER_BYTE }
    }

    pub(crate) fn bits(self) -> u64 {
        self.bits
    }

    pub(crate) fn byte(self) -> u64 {
        self.bits / Self::BITS_PER_BYTE
    }
}

pub(super) fn register(cx: &mut Cx, cs: &Callables) -> GateIds {
    let words = WORDS.map(|spelling| {
        let id = word(cx, spelling);
        cx.metas.insert(id, construct);
        id
    });
    let sides = &["bit", "rhs"];
    let record = meta::token_record(cx, meta::prec::ONE_RANK, crate::parse::Assoc::Right, sides);
    let offset = cx.store.alloc_head(cx.type_, record);
    // SAFETY: `offset` was just allocated with its record.
    unsafe { meta::keep_extent(offset, OFFSET_EXTENT) };
    cx.declare("offset", offset);
    cx.metas.insert(offset, |p, _id, tape| p.construct_offset(tape));
    let record = meta::record(cx.store, meta::RELATION_TAG, meta::prec::INERT);
    let relation = cx.store.alloc_head(cx.type_, record);
    // A relation node is a type, held by its address (›A type's attributes are one relation node,
    // its type: `x := mut i32 5`; the binding holds none‹ [[R381]]).
    // SAFETY: `relation` was just allocated with its record.
    unsafe { meta::keep_extent(relation, meta::NODE_ADDRESS) };
    cx.declare("relation", relation);
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        crate::parse::Assoc::Left,
        &["value", "asked", "op", "output_type"],
        &["value", "asked"],
    );
    let asks = cx.store.alloc_head(cx.type_, record);
    let asks_leaf = callable::mint_native(cx.store, cs.callable, run_asks, cs.seed_native);
    cx.placings.insert(asks, super::place::run_now);
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        crate::parse::Assoc::Left,
        &["bit", "gates", "marked", "op", "output_type"],
        &["bit", "gates", "marked"],
    );
    let marks_at_run = cx.store.alloc_head(cx.type_, record);
    cx.lower.insert(marks_at_run, lower_marks);
    let marks_at_run_leaf = callable::mint_native(cx.store, cs.callable, run_marks, cs.seed_native);
    GateIds { words, offset, relation, asks, asks_leaf, marks_at_run, marks_at_run_leaf }
}

/// The words of a [`marks_at_run`] node's value: the node giving the bits of an `offset`, null
/// where it has none; the attributes known where the line is read, a relation node over nothing,
/// null where there is none; and the node giving the type to mark.
const BITS: usize = 0;
const KNOWN: usize = 1;
const TO_MARK: usize = 2;

/// The words of the node `node` that [`marks_at_run`] built.
///
/// # Safety
/// `node` must be such a node.
unsafe fn marks_parts(node: DyadPtr) -> (DyadPtr, Gates, DyadPtr) {
    let ops = dyad::value(node) as *const DyadPtr;
    (ops.add(BITS).read(), Gates { node: ops.add(KNOWN).read() }, ops.add(TO_MARK).read())
}

/// A node that gives the type `marked` gives when its line runs, with `gates` among its
/// attributes and, where `bits` is a node, `offset` holding the number it gives: one node for every
/// attribute word over a type known only then, `offset` one attribute among the rest (›A type
/// known only when the program runs still works; what needs it is parsed when its line runs‹
/// [[R377]]).
///
/// # Safety
/// `bits` must be null or a node giving a `u64`, and `gates` then carry no `offset`; `marked` a
/// reduced dyad from the store giving a type.
unsafe fn marks_at_run(
    store: &mut Store,
    types: &Core,
    bits: DyadPtr,
    gates: Gates,
    marked: DyadPtr,
) -> DyadPtr {
    let ops = [bits, gates.node, marked, types.ops.marks_at_run_, types.type_];
    store.alloc_words(types.marks_at_run, &ops)
}

/// The node `node` that [`marks_at_run`] built, with `gates` and, where `bits` is a node,
/// `offset` holding the number it gives among the attributes it holds, as a value the attribute
/// words gave has its one relation node grow (›A value's gates are one ordered set in its type,
/// combined as grants and vetoes‹ [[R81]]).
///
/// # Errors
/// `DoubleGate` where both give an `offset`, and the run error of a mint.
///
/// # Safety
/// `node` must be such a node; `bits` null or a node giving a `u64`.
unsafe fn grown_marks(
    store: &mut Store,
    types: &Core,
    bits: DyadPtr,
    gates: Gates,
    node: DyadPtr,
) -> Result<DyadPtr, ParseError> {
    let (had_bits, had, marked) = marks_parts(node);
    let given = [!bits.is_null(), !had_bits.is_null()];
    let offsets =
        [given[0] || has(gates.node, types.offset), given[1] || has(had.node, types.offset)];
    if offsets[0] && offsets[1] {
        return Err(ParseError::DoubleGate);
    }
    let bits = if given[0] { bits } else { had_bits };
    let gates = union(store, types, had, gates).map_err(ParseError::Run)?;
    Ok(marks_at_run(store, types, bits, gates, marked))
}

fn run_marks(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is what `marks_at_run` built: its bits' node runs to a `u64`, and the node it
    // marks to a type node's address.
    unsafe {
        let (bits, _, marked) = marks_parts(node);
        let bits = if bits.is_null() { 0 } else { rt.run(bits)? };
        let t = rt.run(marked)?;
        marked_at_run(rt, node, bits as u64, t as usize as DyadPtr)
    }
}

/// What the node `node` gives when its line runs: the type `t` with the attributes it holds among
/// its own, and `offset bits` where it has a node for them. The words join the one set the type
/// marked has (›A value's gates are one ordered set in its type, combined as grants and vetoes‹
/// [[R81]]).
///
/// # Errors
/// As [`Start::at_bit`], and `DoubleGate` where the type marked has an `offset` already and the
/// node gives one too.
///
/// # Safety
/// `node` must be what [`marks_at_run`] built, and `t` a type node from the store.
unsafe fn marked_at_run(
    rt: &mut Runtime,
    node: DyadPtr,
    bits: u64,
    t: DyadPtr,
) -> Result<i64, RunError> {
    let (bits_node, known, _) = marks_parts(node);
    let types: *const Core = rt.types();
    let gates = if bits_node.is_null() {
        known
    } else {
        let start = Start::at_bit(bits).map_err(|e| RunError::Parse(Box::new(e)))?;
        let at = offset(rt.store(), &*types, start)?;
        union(rt.store(), &*types, known, at)?
    };
    if has(t, (*types).offset) && has(gates.node, (*types).offset) {
        return Err(RunError::Parse(Box::new(ParseError::DoubleGate)));
    }
    Ok(gated(rt.store(), &*types, gates, t)? as i64)
}

fn lower_marks(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: as `run_marks`.
    unsafe {
        let (bits, _, marked) = marks_parts(node);
        let bits = if bits.is_null() { lw.const_i64(0) } else { lw.lower(bits)? };
        let t = lw.lower(marked)?;
        let node = lw.node_addr(node);
        lw.call_seed(compiled_marks as *const () as usize, &[node, bits, t])
    }
}

/// # Safety
/// Called only by compiled code, with its context, `node` what [`marks_at_run`] built, `bits` a
/// `u64` and `t` a type node's address.
unsafe extern "C" fn compiled_marks(
    ctx: *mut crate::run::Context,
    node: i64,
    bits: i64,
    t: i64,
) -> i64 {
    // SAFETY: the caller's contract.
    crate::run::interpret_step(ctx, |rt| unsafe {
        marked_at_run(rt, node as usize as _, bits as u64, t as usize as _)
    })
}

/// The attributes a relation node holds apart from the type it marks, carried as that node, so
/// whatever moves them onto another node moves their instances, an `offset` with its number.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Gates {
    node: DyadPtr,
}

impl Gates {
    pub(crate) const NONE: Self = Self { node: std::ptr::null_mut() };

    pub(crate) fn is_none(self) -> bool {
        self.node.is_null()
    }
}

/// The attributes of the words `words`.
///
/// # Safety
/// Each of `words` must be an attribute word's identity from the store, and none `offset`, which
/// [`offset`] gives with its number.
pub(crate) unsafe fn of_words(
    store: &mut Store,
    types: &Core,
    words: &[DyadPtr],
) -> Result<Gates, RunError> {
    debug_assert!(!words.contains(&types.offset), "`offset` is given with its number");
    let instances =
        words.iter().map(|&w| instance_of(store, types, w)).collect::<Result<_, _>>()?;
    carried(store, types, instances)
}

/// The attribute `offset` alone, saying `start`.
pub(crate) fn offset(store: &mut Store, types: &Core, start: Start) -> Result<Gates, RunError> {
    let at = offset_instance(store, types, start)?;
    // SAFETY: `at` is an `offset` instance.
    unsafe { carried(store, types, vec![at]) }
}

/// The one instance of `offset` holding the bits of `start`, made once per number and kept by
/// `type_mint`, as each other word's one instance is.
pub(crate) fn offset_instance(
    store: &mut Store,
    types: &Core,
    start: Start,
) -> Result<DyadPtr, RunError> {
    let bits = start.bits();
    let make = |store: &mut Store| Ok(Some(store.alloc_blob(types.offset, &bits.to_ne_bytes())));
    // SAFETY: `types.offset` is the attribute word's identity, the former of its instances.
    let made = unsafe {
        type_mint::mint_of_parts(store, types, types.offset, &[KeyPart::Word(bits)], make)
    }?;
    Ok(made.expect("an `offset` instance is made"))
}

/// Every attribute word with its spelling.
pub(crate) fn words(types: &Core) -> [(DyadPtr, &'static str); 4] {
    let ids = [types.pub_, types.mut_, types.static_, types.lossy];
    std::array::from_fn(|i| (ids[i], WORDS[i]))
}

/// Whether `id` is an attribute word.
pub(crate) fn is_word(types: &Core, id: DyadPtr) -> bool {
    words(types).iter().any(|&(word, _)| word == id)
}

/// No node is ever typed by an attribute word but its instances, which a relation node points to.
pub(super) fn word(cx: &mut Cx, name: &str) -> DyadPtr {
    let record = meta::token_record(cx, meta::prec::ONE_RANK, crate::parse::Assoc::Right, &[]);
    let id = cx.store.alloc_head(cx.type_, record);
    cx.declare(name, id);
    id
}

/// The one instance of the word `word`, which holds nothing, made once and kept by `type_mint`.
///
/// # Safety
/// `word` must be an attribute word's identity from the store.
unsafe fn instance_of(store: &mut Store, types: &Core, word: DyadPtr) -> Result<DyadPtr, RunError> {
    let make = |store: &mut Store| Ok(Some(store.alloc_leaf(word)));
    let made = type_mint::mint_of(store, types, word, &[], make)?;
    Ok(made.expect("an attribute's instance is made"))
}

/// The attributes of `p`, one pointer to an instance each, in the one order a set of them is
/// kept in; none where `p` is no relation node. Every read of an attribute asks here.
///
/// # Safety
/// As [`is_node`].
pub(crate) unsafe fn attributes<'a>(p: DyadPtr) -> &'a [DyadPtr] {
    if !is_node(p) {
        return &[];
    }
    let array = (dyad::value(p) as *const u64).add(ATTRIBUTES);
    let block = array.add(POINTER).read() as usize as *const DyadPtr;
    let size = array.add(SIZE).read() as usize;
    // SAFETY: the node's array holds `size` instance pointers from `block` on.
    std::slice::from_raw_parts(block, size)
}

/// The relation node whose attributes `x:attributes` finds for the thing `node` stands for:
/// `node` itself where it is one, a type that carries marks, else the one the value `node` gives,
/// as `is` reads it ([`marked_type`]); null where neither holds marks (›A type's attributes are
/// one relation node, its type: `x := mut i32 5`; the binding holds none‹ [[R381]]).
///
/// # Safety
/// `node` must be null or a reduced dyad from the store.
pub(crate) unsafe fn relation_of(types: &Core, node: DyadPtr) -> DyadPtr {
    if is_node(node) {
        return node;
    }
    let t = marked_type(types, node);
    if is_node(t) {
        t
    } else {
        std::ptr::null_mut()
    }
}

/// The attribute words of the attributed type `t` as written before it, `offset 8 pub mut`:
/// `offset` with its number first, then the others in the order the node keeps; `None` where `t` is
/// no relation node.
///
/// # Safety
/// As [`is_node`].
pub(crate) unsafe fn written(types: &Core, t: DyadPtr) -> Option<String> {
    if !is_node(t) {
        return None;
    }
    let all = words(types);
    let mut written: Vec<String> =
        start_of(types, t).map(|at| format!("offset {}", at.bits())).into_iter().collect();
    written.extend(set_of(t).into_iter().filter(|&g| g != types.offset).map(|g| {
        let word = all.iter().find(|&&(id, _)| id == g);
        word.expect("a relation node holds only attribute words").1.to_string()
    }));
    Some(written.join(" "))
}

/// Where the `offset` attribute of `p` says a field starts; `None` where `p` is no relation node or
/// has no `offset`.
///
/// # Safety
/// As [`is_node`].
pub(crate) unsafe fn start_of(types: &Core, p: DyadPtr) -> Option<Start> {
    let at = attributes(p).iter().copied().find(|&a| dyad::ty(a) == types.offset)?;
    Some(start_in(at))
}

/// What the `offset` instance `at` says, the number in its field `bit`.
///
/// # Safety
/// `at` must be an `offset` instance from the store.
pub(crate) unsafe fn start_in(at: DyadPtr) -> Start {
    Start { bits: (dyad::value(at) as *const u64).read_unaligned() }
}

/// Whether the value `node` gives is of a type marked `lossy`, which a number type takes with
/// loss (›A type's `parse` decides what converts into it; unwritten, a value converts only into
/// a type that holds it exactly‹ [[R155]]): a name, a parameter or a field declared so, a value
/// the attribute word gave, or a call whose result is.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn is_lossy(types: &Core, node: DyadPtr) -> bool {
    of_value(types, node).is_some_and(|gates| has(gates.node, types.lossy))
}

/// The attributes of the value `node` gives, those of the relation node [`marked_type`] gives;
/// `None` where that type is known only when the program runs.
///
/// # Safety
/// `node` must be null or a reduced dyad from the store.
pub(crate) unsafe fn of_value(types: &Core, node: DyadPtr) -> Option<Gates> {
    let t = marked_type(types, node);
    (!t.is_null()).then(|| parts(t).1)
}

/// The type the value `node` gives with its marks, as `is`, a name's gates and `&` read them
/// (›A type's attributes are one relation node, its type: `x := mut i32 5`; the binding holds
/// none‹ [[R381]]): a name's as it was declared, its own relation node where it denotes a
/// function, a type or a number (`n := pub 5`), a parameter's; a field's, read through a value,
/// through a pointer, which keeps the field it reads, or bare in its type's function; a place
/// through a pointer, as the pointer's type marks what it points at; a value an attribute word
/// gave, a call's result, a value the pass ran early. A name's marks are not those of the type it
/// holds: `t := type mut i32` has none. Null where that type is known only when the program runs;
/// stand-in for #669.
///
/// # Safety
/// `node` must be null or a reduced dyad from the store.
pub(crate) unsafe fn marked_type(types: &Core, node: DyadPtr) -> DyadPtr {
    if !node.is_null() && dyad::ty(node) == types.binding_ {
        let word = word_of_name(types, node);
        if is_node(word) || Binding::read(node).is_storage() {
            return word;
        }
        if Binding::read(node).bound != super::binding::Bound::Nothing {
            // A name bound to another node has the marks its own declaration wrote.
            return under(read_marked_type(types, crate::binding::through(types, node)));
        }
    }
    read_marked_type(types, crate::binding::through(types, node))
}

/// [`marked_type`] of the node a name reads.
///
/// # Safety
/// `node` must be null or a reduced dyad from the store.
unsafe fn read_marked_type(types: &Core, node: DyadPtr) -> DyadPtr {
    use super::{numtype, pointer, this};
    if node.is_null() {
        return node;
    }
    let ty = dyad::ty(node);
    if ty == types.binding_ {
        return word_of_name(types, node);
    }
    if ty == types.field_ {
        return word_of_name(types, super::instance::field_parts(node).1);
    }
    if this::is_field_read(types, node) && !this::field_binding_of(types, node).is_null() {
        return word_of_name(types, this::field_binding_of(types, node));
    }
    if ty == types.deref_ {
        let field = pointer::field_of(node);
        if !field.is_null() {
            return word_of_name(types, field);
        }
        let (ptr, pointee, _) = pointer::deref_parts(node);
        let target = super::read::output_type(types, ptr);
        if numtype::is_pointer_type(target) && under(numtype::gated_pointee_of(target)) == pointee {
            return numtype::gated_pointee_of(target);
        }
    }
    super::read::given_type(types, node)
}

/// Whether `gates` hold `asked`: an attribute word, `offset` among them for any number, or an
/// `offset` instance, for its number.
///
/// # Safety
/// `gates` must come from this store; `asked` an attribute word's identity or an `offset`
/// instance.
pub(crate) unsafe fn holds(types: &Core, gates: Gates, asked: DyadPtr) -> bool {
    if dyad::ty(asked) == types.offset {
        return start_of(types, gates.node) == Some(start_in(asked));
    }
    has(gates.node, asked)
}

/// Whether the word at the center stands right of `is`, which asks it of the value to the left
/// of `is` (›`x is c` is membership‹ [[R281]]); `is` is still unbuilt there, its rank below the
/// word's.
pub(crate) fn asked_by_is(p: &crate::parse::Parser, tape: &crate::parse::ParsingTape) -> bool {
    tape.at(-1).is_some_and(|c| !c.constructed && p.cell_identity(c) == p.types().is_)
}

/// `x is w`: whether `x` has `asked` among the attributes of its type, the attribute word `w`
/// taking nothing on its right (›`x is c` is membership‹ [[R281]]). `x` is read as a path, the
/// node its expression stands for, also where the pass ran it and its value stands in its place
/// (›Reading a path runs nothing‹ [[R273]]). It is a `bool` known here, or, where `x` is a read
/// [`super::tape::node_read`] knows, asked when the parse runs; `x`, `is` and `w` become one
/// cell holding it.
///
/// # Safety
/// `asked` must be an attribute word's identity or an `offset` instance.
///
/// # Panics
/// Where `is` does not stand left of the center, as [`asked_by_is`] finds it.
pub(crate) unsafe fn ask(
    p: &mut crate::parse::Parser,
    tape: &mut crate::parse::ParsingTape,
    asked: DyadPtr,
) -> Result<Constructed, ParseError> {
    let is_at = tape.at(-1).expect("`is` stands left of the word it asks").start;
    let Some(value) = p.path_at(tape, -2)? else {
        return Err(p.fail_at(is_at, ParseError::MissingOperand));
    };
    let types = p.types();
    let ran = tape.at(-2).map_or(std::ptr::null_mut(), |c| c.ran);
    let value = if ran.is_null() { value } else { ran };
    let node = if super::tape::node_read(types, value, || false).is_some() {
        let ops = [value, asked, types.asks_attribute_leaf, types.bool_];
        p.store().alloc_words(types.asks_attribute, &ops)
    } else {
        let gates = of_value(types, value);
        let Some(gates) = gates.filter(|_| !super::dyad_place::known_only_at_run(types, value))
        else {
            let at = tape.at(-2).map_or(is_at, |c| c.start);
            return Err(p.fail_at(at, ParseError::TypeKnownOnlyAtRun));
        };
        super::bool_mod::literal_node(p.store(), types.bool_, holds(types, gates, asked))
    };
    tape.reduce_left(2, node);
    Ok(Constructed::Placed)
}

/// The node [`ask`] builds over a read of a tape: the node read now, asked for the attribute. A
/// type the tape holds, read as one, has the marks the read is written with, as a value has (›A
/// gate word reads the nearest value to its right and gives it with its type gated‹ [[R102]]), and
/// the read still runs, since its run checks.
fn run_asks(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is `[value, asked, op, output_type]`, built by `ask` with `value` a read of
    // a tape node and `asked` what `holds` takes.
    unsafe {
        let ops = dyad::value(node) as *const DyadPtr;
        let (read, asked) = (*ops, *ops.add(1));
        let held = rt.run(read)? as DyadPtr;
        let types = rt.types();
        let marked = if super::tape::gives_type(types, read) { read } else { held };
        Ok(i64::from(of_value(types, marked).is_some_and(|gates| holds(types, gates, asked))))
    }
}

/// Whether `p` is a value an attribute word gave, `[G | v]`: a node whose type word `G` is a
/// relation node, over the type the value `v` gives (›A gate word reads the nearest value to its
/// right and gives it with its type gated‹ [[R102]]).
///
/// # Safety
/// `p` must be null or a dyad from the store.
pub(crate) unsafe fn is_value(p: DyadPtr) -> bool {
    !p.is_null() && is_node(dyad::ty(p))
}

/// The value an attribute word gave `p` over, and its attributes; `None` for any other node.
///
/// # Safety
/// As [`is_value`].
pub(crate) unsafe fn value_parts(p: DyadPtr) -> Option<(DyadPtr, Gates)> {
    is_value(p).then(|| (dyad::head(p) as DyadPtr, parts(dyad::ty(p)).1))
}

/// The value an attribute word gave `p` over; `p` itself for any other node.
///
/// # Safety
/// As [`is_value`].
pub(crate) unsafe fn value_under(p: DyadPtr) -> DyadPtr {
    value_parts(p).map_or(p, |(value, _)| value)
}

/// `value` with `gates` among the attributes of its type (›A gate word reads the nearest value to
/// its right and gives it with its type gated‹ [[R102]]): a type standing as itself gives the
/// attributed type, `mut i32`; a value the attribute words gave has its one relation node grow;
/// any other value, a type held as a value ([`super::type_value`]) among them, gives
/// `[G | value]`, `G` the relation node of the attributes over the type the value gives. A name
/// read there is a copy, so of its own attributes only those a copy keeps are among them
/// ([`kept`]). A group's members are marked each (›`and`/`or` on non-booleans build a group; every
/// operator on a group applies to each member‹ [[R37]]). No attribute gives `value` as it is. An
/// `offset` is carried wherever the value goes, and only a type's layout reads it, on a field line
/// (›Inside a type body, where a field starts is its `offset N` relation, counted in bits: `a :=
/// offset 8 mut i32`‹ [[R385]]).
///
/// # Errors
/// `DoubleGate` where an `offset` is given and the attributes hold one already,
/// `TypeKnownOnlyAtRun` where the type the value gives is known only when the program runs, and
/// the run error of a mint.
///
/// # Safety
/// `value` must be a reduced dyad from the store.
pub(crate) unsafe fn give(
    store: &mut Store,
    types: &Core,
    gates: Gates,
    value: DyadPtr,
) -> Result<DyadPtr, ParseError> {
    give_marks(store, types, gates, std::ptr::null_mut(), value)
}

/// `node` with `gates` joined to its own attributes, the instance of `gates` kept where both hold
/// one word: a type standing as itself gives the attributed type, and any other node the value it
/// gives, marked as [`give`] marks one.
///
/// # Safety
/// As [`give`].
pub(crate) unsafe fn joined_onto(
    store: &mut Store,
    types: &Core,
    gates: Gates,
    node: DyadPtr,
) -> Result<DyadPtr, RunError> {
    if !is_value(node) && !super::type_value::is_row(types, node) {
        if let Some(t) = super::type_identity_of(types, node) {
            let (under, own) = parts(t);
            let gates = union(store, types, gates, own)?;
            return gated(store, types, gates, under);
        }
    }
    let (value, own) = value_parts(node).unwrap_or((node, Gates::NONE));
    let gates = union(store, types, gates, own)?;
    give(store, types, gates, value).map_err(|e| RunError::Parse(Box::new(e)))
}

/// [`give`], with `offset` also among the attributes where `bits` is a node, holding the number it
/// gives when its line runs. A type the line gives only when it runs, a `type ?` parameter or
/// box or a `-> type` call, and any type where that number is known only then, is marked by the one
/// node [`marks_at_run`] builds, as the type it gives then would be marked here (›A type known
/// only when the program runs still works; what needs it is parsed when its line runs‹
/// [[R377]]); over such a node the words grow it.
///
/// # Errors
/// As [`give`]; `OffsetBitsAtRun` over a value where `bits` is a node.
///
/// # Safety
/// As [`give`]; `bits` null or a reduced dyad from the store giving a `u64`.
unsafe fn give_marks(
    store: &mut Store,
    types: &Core,
    gates: Gates,
    bits: DyadPtr,
    value: DyadPtr,
) -> Result<DyadPtr, ParseError> {
    if gates.is_none() && bits.is_null() {
        return Ok(value);
    }
    if let Some((connective, a, b)) = super::group::members(types, value) {
        let a = give_marks(store, types, gates, bits, a)?;
        let b = give_marks(store, types, gates, bits, b)?;
        return super::group::join(store, types, connective, a, b);
    }
    if dyad::ty(value) == types.marks_at_run {
        return grown_marks(store, types, bits, gates, value);
    }
    let held = !is_value(value) && super::type_value::stands_for_type(types, value);
    let identity = super::type_identity_of(types, value);
    let (under, own, is_type) = match value_parts(value) {
        Some((v, own)) => (v, own, false),
        // `?` is a value, the unknown, though the seed spells it as a type node (›`?` is one
        // value, the unknown; `key := T` declares without a value, and `key := T ?` is refused‹
        // [[R103]]).
        None => match identity.filter(|&t| !held && !dyad::is_unknown(types, t)) {
            Some(t) => {
                let (under, own) = parts(t);
                (under, own, true)
            }
            None if held => (value, Gates::NONE, false),
            None => (value, kept_by_copy(store, types, value).map_err(ParseError::Run)?, false),
        },
    };
    // A word the type holds already adds nothing, the attributes being a set, as the run joins
    // them ([`marked_at_run`]); only two offsets cannot be one.
    let starts = !bits.is_null() || has(gates.node, types.offset);
    if starts && has(own.node, types.offset) {
        return Err(ParseError::DoubleGate);
    }
    let gates = union(store, types, own, gates).map_err(ParseError::Run)?;
    // A place that holds nothing yet holds no type, so `a := pub type ?` marks a place of `type`,
    // and so does a path that reached such a place (›Reading a path runs nothing‹ [[R273]]).
    let holds_nothing = super::dyad_place::path_reached(types, value)
        .map_or_else(|| types.is_hole(value), |n| types.holds_nothing(n));
    let given_at_run = !held
        && under == value
        && identity.is_none()
        && !holds_nothing
        && super::read::output_type(types, value) == types.type_;
    if given_at_run || (is_type && !bits.is_null()) {
        return Ok(marks_at_run(store, types, bits, gates, under));
    }
    if is_type {
        return over(store, types, gates, under).map_err(ParseError::Run);
    }
    if !bits.is_null() {
        return Err(ParseError::OffsetBitsAtRun);
    }
    let t = super::read::output_type(types, under);
    if t.is_null() {
        return Err(ParseError::TypeKnownOnlyAtRun);
    }
    let marked = over(store, types, gates, t).map_err(ParseError::Run)?;
    Ok(store.alloc_head(marked, under as *mut u8))
}

/// What a declaration takes from the value `node`: the value an attribute word gave and its
/// attributes, as [`value_parts`] gives them; for the attribute words over a type known only when
/// the line runs, the node giving that type and the attributes known here, which the name takes
/// as it takes those of a type known here (›A type known only when the program runs still works;
/// what needs it is parsed when its line runs‹ [[R377]]). An `offset` known only then stays with
/// the type, in a node of its own. `None` for any other node.
///
/// # Safety
/// `node` must be null or a dyad from the store.
pub(crate) unsafe fn declared_parts(
    store: &mut Store,
    types: &Core,
    node: DyadPtr,
) -> Option<(DyadPtr, Gates)> {
    if !node.is_null() && dyad::ty(node) == types.marks_at_run {
        let (bits, known, marked) = marks_parts(node);
        if bits.is_null() {
            return Some((marked, known));
        }
        return Some((marks_at_run(store, types, bits, Gates::NONE, marked), known));
    }
    value_parts(node)
}

/// Whether `p` is a relation node, a node typed `relation`. Most nodes asked are types the
/// self-typed root types, which is never `relation`, so the type word alone answers (›The ground
/// is one identity, spelled `type`; `logos` is a type‹ [[R134]]).
///
/// # Safety
/// `p` must be null or a dyad from the store.
#[inline]
pub(crate) unsafe fn is_node(p: DyadPtr) -> bool {
    if p.is_null() {
        return false;
    }
    let ty = dyad::ty(p);
    !ty.is_null() && dyad::ty(ty) != ty && meta::kind_of(ty) == Some(meta::RELATION_TAG)
}

/// The type the relation node `p` marks: `p` itself where it is no relation node.
///
/// # Safety
/// As [`is_node`].
pub(crate) unsafe fn under(p: DyadPtr) -> DyadPtr {
    parts(p).0
}

/// The type the relation node `p` marks, and its attributes: `p` itself and none where `p` is no
/// relation node.
///
/// # Safety
/// As [`is_node`].
pub(crate) unsafe fn parts(p: DyadPtr) -> (DyadPtr, Gates) {
    if is_node(p) {
        ((dyad::value(p) as *const DyadPtr).add(MARKED).read(), Gates { node: p })
    } else {
        (p, Gates::NONE)
    }
}

/// Whether an instance of `word` is among the attributes of `p`; none where `p` is no relation
/// node.
///
/// # Safety
/// As [`is_node`].
pub(crate) unsafe fn has(p: DyadPtr, word: DyadPtr) -> bool {
    attributes(p).iter().any(|&a| dyad::ty(a) == word)
}

/// The words of the attributes of `p`, in the order the node keeps.
///
/// # Safety
/// As [`is_node`].
pub(crate) unsafe fn set_of(p: DyadPtr) -> Vec<DyadPtr> {
    attributes(p).iter().map(|&a| dyad::ty(a)).collect()
}

/// `instances` in the one order a set of attributes is kept in, one of each word, the first
/// given kept: `pub mut` and `mut pub` are one.
///
/// # Safety
/// Each of `instances` must be an attribute's instance from the store.
unsafe fn ordered(mut instances: Vec<DyadPtr>) -> Vec<DyadPtr> {
    instances.sort_by_key(|&a| dyad::ty(a));
    instances.dedup_by_key(|a| dyad::ty(*a));
    instances
}

/// The attributes `instances` carried as one, no attribute where there is none.
///
/// # Safety
/// As [`ordered`].
unsafe fn carried(
    store: &mut Store,
    types: &Core,
    instances: Vec<DyadPtr>,
) -> Result<Gates, RunError> {
    if instances.is_empty() {
        return Ok(Gates::NONE);
    }
    Ok(Gates { node: node_over(store, types, std::ptr::null_mut(), &ordered(instances))? })
}

/// The relation node over `x` holding `instances`, made once per type, set of attribute words and
/// number an `offset` among them holds, and kept by `type_mint` from then on.
///
/// # Safety
/// `x` must be null or a dyad from the store that is no relation node; `instances` some
/// attributes' instances, in the order [`ordered`] gives.
unsafe fn node_over(
    store: &mut Store,
    types: &Core,
    x: DyadPtr,
    instances: &[DyadPtr],
) -> Result<DyadPtr, RunError> {
    let words: Vec<DyadPtr> = instances.iter().map(|&a| dyad::ty(a)).collect();
    let start = instances.iter().find(|&&a| dyad::ty(a) == types.offset).map(|&a| start_in(a));
    kept_node(store, types, x, &words, start, |_| Ok(instances.to_vec()))
}

/// [`node_over`] for `words`, the words of the attributes in their one order, and `start`, the one
/// an `offset` among them says; `instances` gives the attributes themselves where no node of
/// these stands yet.
///
/// # Safety
/// As [`node_over`], for what `instances` gives.
unsafe fn kept_node(
    store: &mut Store,
    types: &Core,
    x: DyadPtr,
    words: &[DyadPtr],
    start: Option<Start>,
    instances: impl FnOnce(&mut Store) -> Result<Vec<DyadPtr>, RunError>,
) -> Result<DyadPtr, RunError> {
    debug_assert!(!is_node(x), "relation nodes never nest");
    let relation = types.relation;
    let key: Vec<KeyPart> = std::iter::once(&x)
        .chain(words)
        .map(|&node| KeyPart::Node(node))
        .chain(start.map(|at| KeyPart::Word(at.bits())))
        .collect();
    let make = |store: &mut Store| {
        let instances = instances(store)?;
        Ok(Some(made(store, relation, x, &instances)))
    };
    let node = type_mint::mint_of_parts(store, types, relation, &key, make)?;
    Ok(node.expect("a relation node is made"))
}

/// A new relation node of type `relation` over `x`, its array holding `instances`: a set of
/// attributes is made whole and never grown, a new attribute making a new node.
///
/// # Safety
/// As [`node_over`]; `relation` must be the type of relation nodes.
unsafe fn made(store: &mut Store, relation: DyadPtr, x: DyadPtr, instances: &[DyadPtr]) -> DyadPtr {
    debug_assert!(!instances.is_empty(), "a relation node holds some attribute");
    let block = store.alloc_operands(instances);
    let mut words = [0u64; WORDS_OF_NODE];
    words[MARKED] = x as usize as u64;
    words[ATTRIBUTES + POINTER] = block as usize as u64;
    words[ATTRIBUTES + SIZE] = instances.len() as u64;
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_ne_bytes()).collect();
    store.alloc_blob(relation, &bytes)
}

/// The relation node of `gates` over `x`, made once per type and attributes; where `offset` is
/// among them, once per type, attributes and number.
///
/// # Safety
/// `gates` must be some attribute; `x` null or a dyad from the store that is no relation node.
pub(crate) unsafe fn over(
    store: &mut Store,
    types: &Core,
    gates: Gates,
    x: DyadPtr,
) -> Result<DyadPtr, RunError> {
    node_over(store, types, x, attributes(gates.node))
}

/// The relation node of `gates` over the node `x` a name denotes, a function, a type or a
/// number: it marks `x` for that one name, so it is the name's own and `type_mint` keeps none.
///
/// # Safety
/// As [`over`].
pub(super) unsafe fn over_node(store: &mut Store, gates: Gates, x: DyadPtr) -> DyadPtr {
    debug_assert!(!is_node(x), "relation nodes never nest");
    made(store, dyad::ty(gates.node), x, attributes(gates.node))
}

/// The type `t` with `gates` among its own attributes, `t` itself where there is no attribute:
/// an attribute word over a type with nothing after it gives the attributed type, `mut i32`, as
/// `i32` alone gives `i32` (›A gate word reads the nearest value to its right and gives it with
/// its type gated‹ [[R102]]).
///
/// # Safety
/// `t` must be a type node from the store.
pub(crate) unsafe fn gated(
    store: &mut Store,
    types: &Core,
    gates: Gates,
    t: DyadPtr,
) -> Result<DyadPtr, RunError> {
    if gates.is_none() {
        return Ok(t);
    }
    let (t, own) = parts(t);
    let gates = union(store, types, own, gates)?;
    over(store, types, gates, t)
}

/// The type `t` with `offset`, saying `start`, among its own attributes: what [`gated`]
/// gives for [`offset`], asked of `type_mint` once where the node stands already.
///
/// # Safety
/// `t` must be a type node from the store with no `offset` among its attributes.
pub(crate) unsafe fn started_at(
    store: &mut Store,
    types: &Core,
    start: Start,
    t: DyadPtr,
) -> Result<DyadPtr, RunError> {
    let (t, own) = parts(t);
    let own = attributes(own.node);
    let mut words: Vec<DyadPtr> = own.iter().map(|&a| dyad::ty(a)).collect();
    words.push(types.offset);
    words.sort();
    kept_node(store, types, t, &words, Some(start), |store| {
        let at = offset_instance(store, types, start)?;
        Ok(ordered(own.iter().copied().chain([at]).collect()))
    })
}

/// The attributes `a` and `b` together, none where neither has one; where both hold one word,
/// `a`'s instance is kept.
///
/// # Safety
/// `a` and `b` must come from this store.
pub(crate) unsafe fn union(
    store: &mut Store,
    types: &Core,
    a: Gates,
    b: Gates,
) -> Result<Gates, RunError> {
    if a.is_none() || b.is_none() {
        return Ok(if a.is_none() { b } else { a });
    }
    let instances = attributes(a.node).iter().chain(attributes(b.node)).copied().collect();
    carried(store, types, instances)
}

/// `gates` without the attribute `word`, none where none is left.
///
/// # Safety
/// As [`union`]; `word` an attribute word's identity.
pub(crate) unsafe fn without(
    store: &mut Store,
    types: &Core,
    gates: Gates,
    word: DyadPtr,
) -> Result<Gates, RunError> {
    let instances = attributes(gates.node).iter().copied().filter(|&a| dyad::ty(a) != word);
    carried(store, types, instances.collect())
}

/// The attributes of `gates` a copy keeps, those whose own type says so (›A type's attributes are
/// one relation node, its type: `x := mut i32 5`; the binding holds none‹ [[R381]]); none where
/// none is kept.
///
/// # Safety
/// `gates` must be none or a relation node from the store.
pub(crate) unsafe fn kept(
    store: &mut Store,
    types: &Core,
    gates: Gates,
) -> Result<Gates, RunError> {
    let instances = attributes(gates.node).iter().copied();
    carried(store, types, instances.filter(|&a| meta::copy_keeps(dyad::ty(a))).collect())
}

/// The attributes a copy of the value `node` keeps of those its type has, as [`kept`] keeps them;
/// none where that type is known only when the program runs.
///
/// # Safety
/// `node` must be null or a reduced dyad from the store.
pub(crate) unsafe fn kept_by_copy(
    store: &mut Store,
    types: &Core,
    node: DyadPtr,
) -> Result<Gates, RunError> {
    of_value(types, node).map_or(Ok(Gates::NONE), |gates| kept(store, types, gates))
}

/// The type `t` without its attributes of the words `words`, the type it marks where none is
/// left; `t` itself where it has none of them.
///
/// # Safety
/// `t` must be a dyad from the store; each of `words` an attribute word's identity.
pub(crate) unsafe fn stripped(
    store: &mut Store,
    types: &Core,
    t: DyadPtr,
    words: &[DyadPtr],
) -> Result<DyadPtr, RunError> {
    if !words.iter().any(|&word| has(t, word)) {
        return Ok(t);
    }
    let (under, gates) = parts(t);
    let gates = words.iter().try_fold(gates, |gates, &word| without(store, types, gates, word))?;
    gated(store, types, gates, under)
}

/// [`of_words`] while the seed registers its identities, before a core stands.
///
/// # Safety
/// As [`of_words`]; `relation` must be the type [`register`] gave.
pub(super) unsafe fn early_gates(store: &mut Store, relation: DyadPtr, words: &[DyadPtr]) -> Gates {
    let instances = words.iter().map(|&word| {
        let make = |store: &mut Store| Ok(Some(store.alloc_leaf(word)));
        type_mint::early(store, word, &[], make)
            .expect("making an attribute's instance cannot fail")
            .expect("an attribute's instance is made")
    });
    let instances = ordered(instances.collect());
    Gates { node: early_node(store, relation, std::ptr::null_mut(), &instances) }
}

/// [`over`] while the seed registers its identities.
///
/// # Safety
/// As [`over`]; `gates` must be what [`early_gates`] gave.
pub(super) unsafe fn early_over(store: &mut Store, gates: Gates, x: DyadPtr) -> DyadPtr {
    early_node(store, dyad::ty(gates.node), x, attributes(gates.node))
}

/// [`node_over`] while the seed registers its identities, with no `offset` among `instances`.
///
/// # Safety
/// As [`node_over`]; `relation` must be the type [`register`] gave.
unsafe fn early_node(
    store: &mut Store,
    relation: DyadPtr,
    x: DyadPtr,
    instances: &[DyadPtr],
) -> DyadPtr {
    let key: Vec<KeyPart> = std::iter::once(x)
        .chain(instances.iter().map(|&a| dyad::ty(a)))
        .map(KeyPart::Node)
        .collect();
    let make = |store: &mut Store| Ok(Some(made(store, relation, x, instances)));
    type_mint::early(store, relation, &key, make)
        .expect("making a relation node cannot fail")
        .expect("a relation node is made")
}

/// The word of the name `binding` its relation node stands in: the declared type a field's `?`
/// node holds, else what the binding points at.
///
/// # Safety
/// `binding` must be a binding dyad from the store.
pub(crate) unsafe fn word_of_name(types: &Core, binding: DyadPtr) -> DyadPtr {
    let word = Binding::gated(binding);
    if hole::is_hole(types.unknown, word) {
        hole::gated_type_in(word)
    } else {
        word
    }
}

/// Whether the name `binding` has the attribute `word`, as [`marked_type`] reads it.
///
/// # Safety
/// As [`word_of_name`]; `word` an attribute word's identity.
pub(crate) unsafe fn name_has(types: &Core, binding: DyadPtr, word: DyadPtr) -> bool {
    has(marked_type(types, binding), word)
}

/// Gives the name `binding` `gates` beside the attributes it has.
///
/// # Safety
/// As [`name_has`].
pub(crate) unsafe fn add_to_name(
    store: &mut Store,
    types: &Core,
    binding: DyadPtr,
    gates: Gates,
) -> Result<(), RunError> {
    if gates.is_none() {
        return Ok(());
    }
    let word = Binding::gated(binding);
    // A hole a path reached is every name's bound to it, so such a name marks a node of its own.
    let own_hole = Binding::read(binding).bound == super::binding::Bound::Nothing;
    if own_hole && hole::is_hole(types.unknown, word) {
        hole::set_type(word, gated(store, types, gates, hole::gated_type_in(word))?);
    } else if Binding::read(binding).is_storage() {
        Binding::set_dyad(binding, gated(store, types, gates, word)?);
    } else {
        let (under, own) = parts(word);
        let gates = union(store, types, own, gates)?;
        Binding::set_dyad(binding, made(store, types.relation, under, attributes(gates.node)));
    }
    Ok(())
}

/// Whether `binding`'s attributes grant a read from the scope `from`: with no `pub` it is read
/// from its own scope and below, along the parent links, and with `pub` from any scope (›A value's
/// gates are one ordered set in its type, combined as grants and vetoes‹ [[R81]]). A `.` from
/// outside a file, a type or a `{ … }` reaches only its `pub` names so (›Fields are read with a
/// dot outside their type, and bare inside it‹ [[R234]]).
///
/// # Safety
/// `binding` must be a binding dyad from the store; `from` null or a scope node.
pub(crate) unsafe fn grants_read(types: &Core, binding: DyadPtr, from: DyadPtr) -> bool {
    name_has(types, binding, types.pub_) || within(from, Binding::read(binding).scope)
}

/// Whether the scope `from` is `own` or below it, along the parent links: where a name without
/// `pub` is read.
///
/// # Safety
/// `from` must be null or a scope node.
pub(crate) unsafe fn within(from: DyadPtr, own: DyadPtr) -> bool {
    let mut at = from;
    while !at.is_null() {
        if at == own {
            return true;
        }
        at = super::scope::parent_of(at);
    }
    false
}

/// `gates` and the attribute word `word`.
///
/// # Safety
/// As [`union`]; `word` an attribute word's identity.
pub(crate) unsafe fn joined(
    store: &mut Store,
    types: &Core,
    gates: Gates,
    word: DyadPtr,
) -> Result<Gates, RunError> {
    let added = of_words(store, types, &[word])?;
    union(store, types, gates, added)
}

/// The words of the attributes `gates` carries, `offset` among them where it is one.
///
/// # Safety
/// `gates` must come from this store.
pub(crate) unsafe fn words_of(gates: Gates) -> Vec<DyadPtr> {
    set_of(gates.node)
}

/// An attribute word reads the nearest value to its right, as a type does
/// (`Parser::type_operand`), and gives it with `id` among the attributes of its type, as [`give`]
/// gives it (›A gate word reads the nearest value to its right and gives it with its type gated‹
/// [[R102]]). A declaration is no value to mark, its attributes standing right of its own `:=`
/// (›Left of `:=` stands one name (or regex), and nothing else‹ [[R101]]), and neither is any
/// other line that gives nothing; a place is one, whatever its type.
fn construct(
    p: &mut crate::parse::Parser,
    id: DyadPtr,
    tape: &mut crate::parse::ParsingTape,
) -> Result<Constructed, ParseError> {
    if asked_by_is(p, tape) {
        // SAFETY: `id` is an attribute word.
        return unsafe { ask(p, tape, id) };
    }
    if !p.finds_right_side(tape) {
        return Ok(Constructed::Decline);
    }
    let word_at = tape.at(0).map(|word| word.start);
    let types = p.types();
    // SAFETY: `id` is an attribute word.
    let gates = unsafe { of_words(p.store(), types, &[id]) }.map_err(ParseError::Run)?;
    mark(p, tape, gates, std::ptr::null_mut(), word_at)
}

/// The value right of the word at the center, given with `gates` among the attributes of its
/// type, and `offset` holding the number `bits` gives where it is a node, as [`give_marks`] gives
/// it, in that word's place; an error is placed at `word_at`, where the word stands.
pub(crate) fn mark(
    p: &mut crate::parse::Parser,
    tape: &mut crate::parse::ParsingTape,
    gates: Gates,
    bits: DyadPtr,
    word_at: Option<usize>,
) -> Result<Constructed, ParseError> {
    // The value as built, so an attribute word nearer the value built there joins this one's:
    // `lossy mut f64 2.5` is `mut lossy f64`.
    let Some(right) = p.type_operand(tape, 1)? else {
        let e = if tape.at(1).is_some() {
            ParseError::GateBeforeLaterWord
        } else {
            ParseError::MissingOperand
        };
        return Err(match word_at {
            Some(at) => p.fail_at(at, e),
            None => e,
        });
    };
    let word_at = word_at.unwrap_or(right.start);
    let inner = p.as_operand(right)?;
    let types = p.types();
    // A value that ends in a line held for the run gives a `dyad`, as a landing does (`land`).
    // SAFETY: `inner` is a reduced dyad just parsed.
    unsafe { super::waiting::lands_in(types, inner, types.dyad_) };
    // SAFETY: as above.
    let (declares, gives_nothing) =
        unsafe { (dyad::ty(inner) == types.declare_, super::read::returns_nothing(types, inner)) };
    if declares {
        return Err(p.fail_at(word_at, ParseError::GateNeedsValue));
    }
    let mut value = right;
    value.constructed = true;
    // Code not written yet has no type for the attribute to gate: it stands as written, a bracket
    // as the line it holds, as `T ( ? )` takes it, and the place it lands in says its type, or
    // refuses it where nothing does.
    // SAFETY: as above.
    if unsafe { super::read::value_type(types, inner) } == Err(ParseError::UnwrittenValue) {
        // SAFETY: as above.
        value.set_node(unsafe { super::unwritten::line_of(types, inner) }.unwrap_or(inner));
        tape.remove(1);
        tape.place_gated(value);
        return Ok(Constructed::Placed);
    }
    if gives_nothing {
        return Err(p.fail_at(right.start, ParseError::StatementAsValue));
    }
    // The type gated is that of the node a `dyad` gives, and a name for a type is that type; a
    // `dyad` name is a place for any node, so the word gates the place.
    let inner = p.read_for_its_type(tape, 1, inner)?;
    // SAFETY: `inner` is a reduced dyad.
    let names_type = unsafe { super::read::output_type(types, inner) } == types.type_;
    // SAFETY: as above.
    let held = unsafe { super::type_value::stands_for_type(types, inner) };
    let inner = if names_type && !held { p.held_type_or(inner) } else { inner };
    // Over a node a path reached, the word marks the node itself, read each time the line runs,
    // and the value it gives carries the marks written here (›Reading a path runs nothing‹
    // [[R273]]).
    value.reached = crate::parse::Reached::NONE;
    tape.remove(1);
    // SAFETY: `inner` is a reduced dyad, and `bits` null or one giving a `u64`.
    let gated = unsafe { give_marks(p.store(), types, gates, bits, inner) };
    let gated = gated.map_err(|e| match e {
        ParseError::DoubleGate => p.fail_at(word_at, e),
        e => p.fail_at(right.start, e),
    })?;
    value.set_node(gated);
    tape.place_gated(value);
    Ok(Constructed::Placed)
}
