// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The record every type carries in its value slot: first the fields identities/type.logos
//! declares first in `type`'s body, then the seed's own words, its Rust copy of the type's slots
//! and of the layout its values are read by.
//!
//! Record layout (unaligned, native-endian), each part right after the one before it:
//!
//! ```text
//! TYPE_FIELDS, laid out as C lays out a struct:
//!   body            word  the scope the type was written with, its lines the type's fields
//!                         (`defined` below); for a type the seed builds itself the scope that
//!                         holds the lines its Rust declares, 0 until a read asks for one
//!   size_bytes      u64   the bytes a value of the type takes, written once where the type is
//!                         built; 0 for a type whose fields take none
//!   origin          word  the type this one is a mint of, or 0
//!   align_bytes     u64   the byte a place of the type starts at a multiple of, written with
//!                         `size_bytes`; 1 where that is 0, and 0 in a type that is not built
//!                         yet, whose `parse` is still running
//!   translations    map   how each backend translates a node of the type, a `hashmap`'s eight
//!                         bytes: null for the empty map
//! kind              u8    the type-tag namespace (see below)
//! associativity     u8    0 left-to-right, 1 right-to-left
//! parse_rank        f64
//! constructor       word  a `seed-parse` callable leaf, the `fn` a type body's `parse` filled,
//!                         or 0; every record type has one, `type`'s derived one by default
//! destructor        word  the owning pointer's teardown, else 0
//! run body          word  the lexed body the `run` line held, or 0
//! extent            word  a `seed-extent` callable leaf for a token that reads its own extent,
//!                         or 0
//! chooser           word  a `seed-choose` callable leaf that makes a built-in operation's mint
//!                         for a set of field types, or 0
//! node value        u8   1 where the type's definition says a value of it is its node's address
//! own               u8    where its nodes carry the `own` mark: `EVERY_NODE` here for every
//!                         node, else the slot of each node that holds it, the `own` word or
//!                         null; `NO_SLOT` nowhere
//! hands on          u8    the slots whose node a node of this type hands on as its value, one
//!                         bit each
//! hands on lines    u8    the slots whose lines it hands on the last of, one bit each
//! takes             u8    the slots whose operand's value it takes, one bit each
//! takes when taken  u8    the slots whose operand's value it takes where its own is taken
//! takes items       u8    whether it takes the value of each item of its tail
//! place slot        u8    the slot where a node of this type takes a place, `NO_SLOT` for none
//! placing           word  a `seed-place` callable leaf saying what a parse's placed right side
//!                         makes of a node of this type, or 0 for a node placed operand by operand
//! node words        u64   the words a node of a TUPLE, LIST or TOKEN record holds after its type
//!                         word, before a list's tail: its arity, or more where its registration
//!                         says so; 0 for any other kind
//! block bytes       u64   the bytes the type's own layout gives a value, written with
//!                         `size_bytes` where the type is built; where a place holds the
//!                         value's address, it stays the heap block's size while `size_bytes`
//!                         becomes 8, the address's width
//! place read        u8    the `PlaceRead` of the type's `PlaceEntry`, kept by `keep_entries_in`
//! place node        u8    its `node_read` bits
//! run read          u8    the type's `RunRead`, kept with them
//! values called     u8    1 where a node whose type word is a value of the type calls it
//! defined           u8    1 where the record was laid out with a body, the one its definition
//!                         gave it; 0 where it was laid out with none, whose body, if any,
//!                         holds the lines a read gave it: the fields and slots Rust declares
//! copy keeps        u8    1 where a copy keeps an attribute of this type, 0 where it drops it
//! value bits        u8    how many bits of its place a value of a machine type fills, from the
//!                         lowest; 0 for a type of any other kind
//! number            u8    1 for a number type the machine has or a narrow one, 0 for any other
//! payload, per kind, from PAYLOAD_OFF:
//!              ADDR              pointee type node (`dyad@`)
//!              TUPLE/LIST/TOKEN   u8 arity, u8 op slot, u8 output slot (`NO_SLOT` for
//!                                 none), u64 the slots that are the seed's own, one bit
//!                                 each, then arity × `dyad@` role-name strings; a token's
//!                                 roles name the sides it stands between, never a slot
//!              a narrow number   the array of its `add`, `sub`, `mul`, `div` and `rem`
//!                                 instructions (`dyad@`)
//!              RECORD            see `RECORD_TAG`
//!              RELATION          see `RELATION_TAG`
//!            a mint's is its origin's, no op or output slot, then `[output_type, op, key,
//!            instruction]`: the words its nodes share, the array of field types it was made for
//!            and the machine instruction whose operation `op` is, null for none
//! ```
//!
//! The kind byte continues `numtype`'s tag space (`NumType` 0–9, `VOID_TAG` 10,
//! `STRING_TAG` 11, `COMMENT_TAG` 12, `ADDR_TAG` 13).

use crate::dyad::DyadPtr;
use crate::parse::{Assoc, ExtentFn};
use crate::store::Store;

use super::mint::ChooseFn;
use super::numtype::{NumType, ADDR_TAG, COMMENT_TAG, VOID_TAG};
use super::{string, Cx};
use crate::dyad;

/// Values are `arity` fixed `dyad@` operand slots, each named by a role string; a
/// null slot is an absent optional. Also an fn value's `[input, output, body, bcode]`.
pub(crate) const TUPLE_TAG: u8 = 14;
/// Values are `arity` fixed named `dyad@` slots, then a null-terminated variadic tail.
pub(crate) const LIST_TAG: u8 = 15;
/// Values are `[num: i64, den: i64]` comptime fractions.
pub(crate) const FRACTION_TAG: u8 = 16;
/// Values are themselves types, each carrying a record like this one; the root's kind.
pub(crate) const TYPEREC_TAG: u8 = 18;
/// A parse-only token; no values exist. Its roles name the sides it stands between: `lhs` first
/// where it continues what stands to its left, none where it starts what follows it.
pub(crate) const TOKEN_TAG: u8 = 19;
/// Values are `[entry: @exec, convention]`, 16 bytes; every exec leaf is one.
pub(crate) const CALLABLE_TAG: u8 = 20;
/// Values are calling-convention identities; the value slot holds the name string node.
pub(crate) const CONVENTION_TAG: u8 = 21;
/// Values are the seed's growing arrays of `dyad@`, laid out by identities/array.rs; a list never
/// lives inline in a node.
pub(crate) const ARRAY_TAG: u8 = 22;
/// A record type node's record: payload `[scope: @dyad][fields: @dyad][free: @dyad]
/// [bracket builder: @dyad][field bindings: @dyad][instruction: @dyad]`, 48 bytes, locked at
/// definition but for the instruction; `free` is null where its body fills none. Then
/// `[count: u64]` and that many `@dyad`, the arguments a mint was made for.
pub(crate) const RECORD_TAG: u8 = 23;
/// Values are dyad views: the value IS the viewed node's address.
pub(crate) const DYAD_TAG: u8 = 24;
/// `relation`'s record, no payload: a node typed `relation` is a relation node, the type it marks
/// and then its attributes as an array that never grows, pointer and size (›A type's attributes
/// are one relation node, its type: `x := mut i32 5`; the binding holds none‹ [[R381]]).
pub(crate) const RELATION_TAG: u8 = 25;

const WORD: usize = std::mem::size_of::<DyadPtr>();

/// What a place of a field of [`TYPE_FIELDS`] holds, as the seed lays out its declared type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TypeField {
    /// A node's address, 0 for none: a `scope`'s or a `type`'s.
    Node,
    U64,
    /// A `hashmap`'s eight bytes, null for the empty map, read and written where they lie.
    Map,
}

impl TypeField {
    /// The bytes a place of it takes, which are also its alignment.
    pub(crate) const fn bytes(self) -> usize {
        match self {
            TypeField::Node | TypeField::Map => WORD,
            TypeField::U64 => 8,
        }
    }
}

/// The fields identities/type.logos declares first in `type`'s body, in its order: every record
/// starts with them.
pub(crate) const TYPE_FIELDS: [(&str, TypeField); 5] = [
    ("body", TypeField::Node),
    ("size_bytes", TypeField::U64),
    ("origin", TypeField::Node),
    ("align_bytes", TypeField::U64),
    (TRANSLATIONS, TypeField::Map),
];

/// The field of `type` that holds how each backend translates a node of the type (›Backends are
/// identities, and lowering is keyed by them‹ [[R309]]).
pub(crate) const TRANSLATIONS: &str = "translations";

/// Where the `k`th of [`TYPE_FIELDS`] lies, as C lays out a struct: at the next multiple of its
/// bytes.
pub(crate) const fn type_field_offset(k: usize) -> usize {
    let mut end = 0usize;
    let mut i = 0;
    while i < k {
        end = end.next_multiple_of(TYPE_FIELDS[i].1.bytes()) + TYPE_FIELDS[i].1.bytes();
        i += 1;
    }
    end.next_multiple_of(TYPE_FIELDS[k].1.bytes())
}

/// The offset of the field of [`TYPE_FIELDS`] spelled `name`; no other spelling compiles.
const fn type_field_at(name: &str) -> usize {
    let name = name.as_bytes();
    let mut k = 0;
    while k < TYPE_FIELDS.len() {
        let spelled = TYPE_FIELDS[k].0.as_bytes();
        let mut same = spelled.len() == name.len();
        let mut i = 0;
        while same && i < name.len() {
            same = spelled[i] == name[i];
            i += 1;
        }
        if same {
            return type_field_offset(k);
        }
        k += 1;
    }
    panic!("no field of `TYPE_FIELDS` is spelled so")
}

/// The field of `type` spelled `name`, read by [`TYPE_FIELDS`], the native version of
/// identities/type.logos's lines for them: what it holds, and where it lies in every type's record
/// (›A scope lays out its declarations; a use reaches the offset through its binding‹ [[R294]]).
pub(crate) fn type_field(name: &str) -> Option<(TypeField, usize)> {
    let k = TYPE_FIELDS.iter().position(|&(spelled, _)| spelled == name)?;
    Some((TYPE_FIELDS[k].1, type_field_offset(k)))
}

/// The fields of `type` that hold a map, each with where it lies, as [`type_field`] gives it.
pub(crate) fn map_fields() -> impl Iterator<Item = (&'static str, usize)> {
    let maps = |&(_, &(_, holds)): &(usize, &(&str, TypeField))| holds == TypeField::Map;
    let fields = TYPE_FIELDS.iter().enumerate().filter(maps);
    fields.map(|(k, &(name, _))| (name, type_field_offset(k)))
}

/// The word the field of `type` at `at` holds in the record of `id`.
///
/// # Safety
/// `id` must carry a record; `at` must be an offset [`type_field`] gave.
pub(crate) unsafe fn type_field_word(id: DyadPtr, at: usize) -> u64 {
    std::ptr::read_unaligned(dyad::head(id).add(at) as *const u64)
}

/// The place of `id`'s field `translations`; `None` where `id` is no type, or its map is empty.
///
/// # Safety
/// `id` must be null or a valid dyad from the store.
pub(crate) unsafe fn translations_of(id: DyadPtr) -> Option<*const u8> {
    let held = !id.is_null() && kind_of(id).is_some() && type_field_word(id, TRANSLATIONS_OFF) != 0;
    held.then(|| dyad::head(id).add(TRANSLATIONS_OFF).cast_const())
}

/// Where [`TYPE_FIELDS`] end, and the seed's own words begin.
const TYPE_FIELDS_END: usize = {
    let last = TYPE_FIELDS.len() - 1;
    (type_field_offset(last) + TYPE_FIELDS[last].1.bytes()).next_multiple_of(WORD)
};

const BODY_OFF: usize = type_field_at("body");
const SIZE_OFF: usize = type_field_at("size_bytes");
/// The type this one is a mint of, which `origin` reads.
const ORIGIN_OFF: usize = type_field_at("origin");
const ALIGN_OFF: usize = type_field_at("align_bytes");
const TRANSLATIONS_OFF: usize = type_field_at(TRANSLATIONS);

const KIND_OFF: usize = TYPE_FIELDS_END;
const ASSOC_OFF: usize = KIND_OFF + 1;
/// The parse_rank.
const PREC_OFF: usize = ASSOC_OFF + 1;
const CTOR_OFF: usize = PREC_OFF + 8;
const DTOR_OFF: usize = CTOR_OFF + WORD;
/// The lexed `run` body with its constructed functions.
const RUN_BODY_OFF: usize = DTOR_OFF + WORD;
const EXTENT_OFF: usize = RUN_BODY_OFF + WORD;
const CHOOSER_OFF: usize = EXTENT_OFF + WORD;
const NODE_VALUE_OFF: usize = CHOOSER_OFF + WORD;
const OWN_OFF: usize = NODE_VALUE_OFF + 1;
const HANDS_ON_OFF: usize = OWN_OFF + 1;
const HANDS_ON_LINES_OFF: usize = HANDS_ON_OFF + 1;
const TAKES_OFF: usize = HANDS_ON_LINES_OFF + 1;
const TAKES_WHEN_TAKEN_OFF: usize = TAKES_OFF + 1;
const TAKES_ITEMS_OFF: usize = TAKES_WHEN_TAKEN_OFF + 1;
const PLACE_SLOT_OFF: usize = TAKES_ITEMS_OFF + 1;
const PLACE_OFF: usize = PLACE_SLOT_OFF + 1;
/// The `node words` of the layout above.
const NODE_WORDS_OFF: usize = PLACE_OFF + WORD;
const BLOCK_OFF: usize = NODE_WORDS_OFF + WORD;
/// The [`PlaceEntry`], its read and its node bits.
const PLACE_READ_OFF: usize = BLOCK_OFF + 8;
const PLACE_NODE_OFF: usize = PLACE_READ_OFF + 1;
/// The [`RunRead`] entry.
const RUN_READ_OFF: usize = PLACE_NODE_OFF + 1;
const VALUES_CALLED_OFF: usize = RUN_READ_OFF + 1;
const DEFINED_OFF: usize = VALUES_CALLED_OFF + 1;
const COPY_KEEPS_OFF: usize = DEFINED_OFF + 1;
const VALUE_BITS_OFF: usize = COPY_KEEPS_OFF + 1;
const NUMBER_OFF: usize = VALUE_BITS_OFF + 1;
pub(crate) const PAYLOAD_OFF: usize = NUMBER_OFF + 1;

/// The one parse_rank axis. Higher binds tighter. A constructor at or above `OPEN`
/// runs at discovery, one below at the segment boundary, highest first, associativity
/// breaking ties. DESIGN fixes the order and the threshold, never the numbers.
/// DESIGN ›The scope's constructor is the driver‹.
pub(crate) mod prec {
    /// Above `(`, so it acts at discovery as a segment boundary.
    pub const COMMA: f64 = 100.0;
    /// A number, `«…»`, `true`/`false`, and `#`: constructed the moment it is lexed.
    pub const LITERAL: f64 = 96.0;
    /// `import`: consumes its raw path token at discovery.
    pub const IMPORT: f64 = 95.0;
    /// `:=` and `=`: each reads its left and drives its right side to the boundary.
    pub const DECLARE: f64 = 93.0;
    /// The identities that read their own bracket or right side: `for`, `while`, `defer`, `if`,
    /// `scope`.
    pub const READER: f64 = 92.0;
    /// `(`: the discovery threshold.
    pub const OPEN: f64 = 90.0;
    /// Application (`f(x)`, `pt(1, 2)`): reads its bracket lazily in source order, so the
    /// tight reads sit above it and the bracket readers above those.
    pub const APPLY: f64 = 91.0;
    /// `&`: built at discovery below the reads after a node (`.`, `.:`, `@`, a call), so it takes
    /// the node to its right once they are built: `&p.x` is `&(p.x)` (›Every identity has a
    /// `parse_rank`, and `(` works in two steps‹ [[R259]]).
    pub const ADDRESS: f64 = 90.5;
    /// `?`: above a type that takes a value, so in `i32 ?` the unknown stands before `i32` takes it.
    pub const HOLE: f64 = 87.0;
    /// `.`, `.:`, `@`: the tight reads of the cell to their left, above the readers and
    /// below `:=`/`=`; the right cell is lexed lazily inside the constructor.
    pub const TIGHT: f64 = 92.5;
    /// One rank, built before every operation, of the words that take the nearest value to their
    /// right and no operation: the types a program writes before a value ([`value_type_record`]),
    /// `fn`, the gate words `mut`, `pub`, `static`, `own` and `lossy`, `alloc`, and `free`
    /// (stand-in for #384). Each associates right, so of two in a row the one nearer the value is
    /// built first (›Every identity has a `parse_rank`, and `(` works in two steps‹ [[R259]]).
    ///
    /// [`value_type_record`]: super::value_type_record
    pub const ONE_RANK: f64 = 82.0;
    /// A pointer type taking the pointer to its right, `@i32 &a`: below `&`, whose pointer it
    /// takes, above the one rank, whose words take its hole whole, `own @i32 ?`. ›A parse is ranked
    /// by what it takes from its right‹ [[R116]].
    pub const POINTER_TYPE: f64 = 84.0;
    /// A negating `-`, built after `^`, whose rank is `*`'s and one, and before `*`, so `-x ^ 2`
    /// is `-(x ^ 2)` and `-a * b` is `(-a) * b` (›`-` negates where a space stands before it and
    /// none after, or no value stands to its left; any other `-` subtracts‹ [[R157]]).
    pub const NEGATE: f64 = 70.5;
    pub const MULTIPLICATIVE: f64 = 70.0;
    pub const ADDITIVE: f64 = 60.0;
    /// The comparisons `==`, `!=`, `<`, `>`, `<=`, `>=` and `⊆`, and `..`, the range `for`
    /// reads: one rank, built from the left (›Every identity has a `parse_rank`, and `(` works in
    /// two steps‹ [[R259]]).
    pub const COMPARE: f64 = 50.0;
    /// Above `and` so `a and not b` reads as in Python; below the comparisons so `not a == b`
    /// negates the comparison.
    pub const NOT: f64 = 35.0;
    pub const AND: f64 = 30.0;
    /// `or` and `xor`.
    pub const OR: f64 = 20.0;
    /// Built after `or`, so `a or b implies c` is `(a or b) implies c`.
    pub const IMPLIES: f64 = 15.0;
    /// `return` and `try`.
    pub const RETURN: f64 = 10.0;
    /// `move`, the act that ends a name, built last, so a bare arm of `if`, `while` or `for`
    /// starts it as its own (›Every identity has a `parse_rank`, and `(` works in two steps‹
    /// [[R259]]).
    pub const ENDS: f64 = 5.0;
    /// No constructor: a delimiter, a data type, a node record; never constructed by the driver.
    pub const INERT: f64 = 0.0;

    /// A cell whose construction is its lexing: `(`, `[`, a literal, a raw-text word. Only
    /// these are built when a constructor's read lexes them.
    pub fn built_as_lexed(rank: f64) -> bool {
        rank == OPEN || rank >= IMPORT
    }

    /// A word built at discovery once the node to its right stands with the reads after it,
    /// which outrank it: `&`.
    pub fn waits_for_reads(rank: f64) -> bool {
        OPEN < rank && rank < APPLY
    }

    /// The ranks of the reads after a node, which a word that waits for them lets build first:
    /// application up to the tight reads `.`, `.:` and `@`. The readers between them never
    /// stand after a node.
    pub fn reads_after_node(rank: f64) -> bool {
        (APPLY..=TIGHT).contains(&rank)
    }
}

/// How a place declared with a type reads its bytes, as far as the type's own record decides it:
/// worked out again by each write here of what decides it, and kept in the record, so a read
/// loads it (›Reading a program takes time in step with its size; no walk runs once per path‹
/// [[R170]]). What another node decides, the `fn` a `parse` line wrote and the teardowns of the
/// fields, the reader asks where `node` says it may.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PlaceEntry {
    pub(crate) read: PlaceRead,
    /// The [`node_read`] bits.
    pub(crate) node: u8,
}

/// What a place reads as where it holds the value's own bytes; `None` where no place of the type
/// can exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlaceRead {
    None,
    Rational,
    Scalar,
    Pointer,
    Container,
    Aggregate,
}

/// In the order of their discriminants, which the record keeps.
const PLACE_READS: [PlaceRead; 6] = [
    PlaceRead::None,
    PlaceRead::Rational,
    PlaceRead::Scalar,
    PlaceRead::Pointer,
    PlaceRead::Container,
    PlaceRead::Aggregate,
];

/// Where a place of the type may hold the address of the value's node instead of its bytes.
pub(crate) mod node_read {
    /// The record says its values are nodes.
    pub(crate) const ALWAYS: u8 = 1;
    /// A record type with no `run` whose constructor slot is filled: its values are nodes where
    /// a `parse` line wrote what fills it.
    pub(crate) const PARSE: u8 = 2;
    /// A record type with no `run` whose body fills `free`: its values are kept behind a pointer
    /// unless a field has a teardown of its own.
    pub(crate) const FREE: u8 = 4;
}

/// The [`PlaceEntry`] the bytes of `record` give.
///
/// # Safety
/// `record` must be a record this module laid, a `RECORD_TAG` one with its payload.
pub(crate) unsafe fn place_entry_in(record: *const u8) -> PlaceEntry {
    let filled = |at: usize| !std::ptr::read_unaligned(record.add(at) as *const DyadPtr).is_null();
    let kind = kind_in(record);
    let plain_record = kind == RECORD_TAG && !filled(RUN_BODY_OFF);
    let read = match kind {
        FRACTION_TAG => PlaceRead::Rational,
        k if k < VOID_TAG => PlaceRead::Scalar,
        ADDR_TAG => PlaceRead::Pointer,
        TYPEREC_TAG | DYAD_TAG => PlaceRead::Container,
        // A node of a type with a run is a call, so the type has no place.
        RECORD_TAG if plain_record => PlaceRead::Aggregate,
        _ => PlaceRead::None,
    };
    let mut node = 0;
    if *record.add(NODE_VALUE_OFF) != 0 {
        node |= node_read::ALWAYS;
    }
    if plain_record && filled(CTOR_OFF) {
        node |= node_read::PARSE;
    }
    if plain_record && filled(INSTANCES_FREE_OFF) {
        node |= node_read::FREE;
    }
    PlaceEntry { read, node }
}

/// The [`PlaceEntry`] the record of `id` keeps.
///
/// # Safety
/// `id` must carry a record.
pub(crate) unsafe fn place_entry_of(id: DyadPtr) -> PlaceEntry {
    let record = dyad::head(id);
    PlaceEntry {
        read: PLACE_READS[*record.add(PLACE_READ_OFF) as usize],
        node: *record.add(PLACE_NODE_OFF),
    }
}

/// What running a node of a type does, as far as the type's own record decides it, kept as the
/// [`PlaceEntry`] is (›Slots are named for the moment they run: `parse`, `run`, `free`‹ [[R213]]).
/// What the entry does not hold, the reader reads where it says to: the function a node's
/// field-type set was built into, the leaf in a node's op slot, the operation a mint or an
/// instruction names. Whether the values are nodes comes first, from the [`PlaceEntry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunRead {
    /// No whole-value read.
    Opaque,
    /// Runs as nothing: prose, or a value of a type whose values are called, standing alone.
    Unit,
    Scalar,
    Rational,
    Pointer,
    Identity,
    Address,
    /// A record type whose run is kept as one instruction: its nodes run the instruction's
    /// operation.
    Instruction,
    /// A record type with a run: a node runs the function its field-type set was built into.
    Spec,
    /// A record type with neither: a node is a record value.
    Record,
    /// A built-in operation's mint: its nodes run the operation it names.
    Mint,
    /// An operand type that does not mint: a node runs the leaf in its op slot.
    OpSlot,
    /// An operand type that names no operation.
    NoOp,
}

/// In the order of their discriminants, which the record keeps.
const RUN_READS: [RunRead; 13] = [
    RunRead::Opaque,
    RunRead::Unit,
    RunRead::Scalar,
    RunRead::Rational,
    RunRead::Pointer,
    RunRead::Identity,
    RunRead::Address,
    RunRead::Instruction,
    RunRead::Spec,
    RunRead::Record,
    RunRead::Mint,
    RunRead::OpSlot,
    RunRead::NoOp,
];

/// The [`RunRead`] the bytes of `record` give.
///
/// # Safety
/// As [`place_entry_in`].
pub(crate) unsafe fn run_entry_in(record: *const u8) -> RunRead {
    let filled = |at: usize| !std::ptr::read_unaligned(record.add(at) as *const DyadPtr).is_null();
    match kind_in(record) {
        _ if *record.add(VALUES_CALLED_OFF) != 0 => RunRead::Unit,
        k if k < VOID_TAG => RunRead::Scalar,
        ADDR_TAG => RunRead::Pointer,
        TYPEREC_TAG => RunRead::Identity,
        DYAD_TAG => RunRead::Address,
        RECORD_TAG if filled(INSTRUCTION_OFF) => RunRead::Instruction,
        RECORD_TAG if filled(RUN_BODY_OFF) => RunRead::Spec,
        RECORD_TAG => RunRead::Record,
        TUPLE_TAG if filled(ORIGIN_OFF) => RunRead::Mint,
        TUPLE_TAG | LIST_TAG if *record.add(OP_SLOT_OFF) == NO_SLOT => RunRead::NoOp,
        TUPLE_TAG | LIST_TAG => RunRead::OpSlot,
        FRACTION_TAG => RunRead::Rational,
        COMMENT_TAG | VOID_TAG => RunRead::Unit,
        _ => RunRead::Opaque,
    }
}

/// The [`RunRead`] the record of `id` keeps.
///
/// # Safety
/// `id` must carry a record.
pub(crate) unsafe fn run_entry_of(id: DyadPtr) -> RunRead {
    RUN_READS[*dyad::head(id).add(RUN_READ_OFF) as usize]
}

/// Makes `id` a type whose values are called: a node whose type word is a value of it calls that
/// value, and the value standing alone runs as nothing (›`fn` is not a primitive: `fn (…) -> T`
/// is a function's type, and its body the value‹ [[R199]]).
///
/// # Safety
/// `id` must carry a record this module laid.
pub(crate) unsafe fn keep_values_called(id: DyadPtr) {
    *dyad::head(id).add(VALUES_CALLED_OFF) = 1;
    keep_entries(id);
}

/// Whether a node whose type word is a value of `t` calls it, as `t`'s record keeps it; false
/// where `t` carries no record by [`kind_of`]'s rule, as a call's own type, its function, does not.
///
/// # Safety
/// `t` must be a valid dyad from the store.
pub(crate) unsafe fn values_are_called(t: DyadPtr) -> bool {
    kind_of(t).is_some() && *dyad::head(t).add(VALUES_CALLED_OFF) != 0
}

/// Whether `x` is a function: a value of a type whose values are called, its signature.
///
/// # Safety
/// `x` must be null or a valid dyad from the store.
pub(crate) unsafe fn is_function(x: DyadPtr) -> bool {
    !x.is_null() && values_are_called(dyad::ty(x))
}

/// Keeps in `record` the entries its bytes give, after a write of what decides them.
///
/// # Safety
/// As [`place_entry_in`].
unsafe fn keep_entries_in(record: *mut u8) {
    let place = place_entry_in(record);
    *record.add(PLACE_READ_OFF) = place.read as u8;
    *record.add(PLACE_NODE_OFF) = place.node;
    *record.add(RUN_READ_OFF) = run_entry_in(record) as u8;
}

/// # Safety
/// `id` must carry a record this module laid.
unsafe fn keep_entries(id: DyadPtr) {
    keep_entries_in(dyad::head(id));
}

/// The record `blob` lays, in the store, its entries kept.
fn alloc_record(store: &mut Store, blob: &mut [u8]) -> *mut u8 {
    debug_assert!(
        blob[KIND_OFF] != RECORD_TAG || blob.len() >= RECORD_END,
        "a record type's record carries its payload"
    );
    debug_assert!(
        !matches!(blob[KIND_OFF], TUPLE_TAG | LIST_TAG) || blob.len() > OP_SLOT_OFF,
        "an operand type's record carries its op slot"
    );
    // SAFETY: `blob` is a whole record this module laid.
    unsafe { keep_entries_in(blob.as_mut_ptr()) };
    store.alloc_bytes(blob)
}

/// A record with no payload.
pub(crate) fn record(store: &mut Store, kind: u8, parse_rank: f64) -> *mut u8 {
    debug_assert_ne!(kind, TOKEN_TAG, "a token's record names its sides: `token_record`");
    alloc_record(store, &mut header(kind, Assoc::Left, parse_rank))
}

/// A record with no payload, for a type whose values are their nodes' addresses, a word each.
pub(crate) fn record_of_nodes(store: &mut Store, kind: u8, parse_rank: f64) -> *mut u8 {
    of_nodes(store, header(kind, Assoc::Left, parse_rank))
}

/// The record of a type a program writes before a value, `i64 m`, `bool true` (›A type's `parse`
/// decides what converts into it; unwritten, a value converts only into a type that holds it
/// exactly‹ [[R155]]).
pub(crate) fn value_type_record(store: &mut Store, kind: u8) -> *mut u8 {
    alloc_record(store, &mut value_type_header(kind))
}

/// As [`value_type_record`], for a number type the machine has.
pub(crate) fn number_record(store: &mut Store, kind: u8) -> *mut u8 {
    let mut blob = value_type_header(kind);
    blob[NUMBER_OFF] = 1;
    alloc_record(store, &mut blob)
}

/// As [`number_record`], for a number type whose values fill only `bits` of the bits of `kind`;
/// [`keep_narrow_arithmetic`] fills its payload.
pub(crate) fn narrow_number_record(store: &mut Store, kind: u8, bits: u8) -> *mut u8 {
    let mut blob = value_type_header(kind).to_vec();
    blob[NUMBER_OFF] = 1;
    blob[VALUE_BITS_OFF] = bits;
    blob.extend_from_slice(&[0; WORD]);
    alloc_record(store, &mut blob)
}

/// As [`value_type_record`], for a type that is no number and whose values fill only `bits` of the
/// bits of `kind`.
pub(crate) fn narrow_type_record(store: &mut Store, kind: u8, bits: u8) -> *mut u8 {
    let mut blob = value_type_header(kind);
    blob[VALUE_BITS_OFF] = bits;
    alloc_record(store, &mut blob)
}

/// How many bits a value of `id` fills; 0 where `id` is no machine type.
///
/// # Safety
/// `id` must carry a record.
pub(crate) unsafe fn value_bits_of(id: DyadPtr) -> u8 {
    *dyad::head(id).add(VALUE_BITS_OFF)
}

/// Whether `id` is a number type the machine has or a narrow one; safe on any node, as `kind_of`
/// is.
///
/// # Safety
/// `id` must be null or a valid dyad from the store.
pub(crate) unsafe fn is_number(id: DyadPtr) -> bool {
    !id.is_null() && kind_of(id).is_some() && *dyad::head(id).add(NUMBER_OFF) != 0
}

/// Whether `id` is a number type whose values leave bits of their place unused.
///
/// # Safety
/// As [`is_number`].
pub(crate) unsafe fn is_narrow_number(id: DyadPtr) -> bool {
    is_number(id) && u64::from(value_bits_of(id)) != 8 * size_bytes_of(id)
}

/// Keeps `instructions`, the array of the five of the narrow number type `id`.
///
/// # Safety
/// `id`'s record must be from [`narrow_number_record`].
pub(crate) unsafe fn keep_narrow_arithmetic(id: DyadPtr, instructions: DyadPtr) {
    std::ptr::write_unaligned(dyad::head(id).add(PAYLOAD_OFF) as *mut DyadPtr, instructions);
}

/// The array [`keep_narrow_arithmetic`] kept.
///
/// # Safety
/// As [`keep_narrow_arithmetic`].
pub(crate) unsafe fn narrow_arithmetic_of(id: DyadPtr) -> DyadPtr {
    std::ptr::read_unaligned(dyad::head(id).add(PAYLOAD_OFF) as *const DyadPtr)
}

/// As [`value_type_record`], for a type whose values are their nodes' addresses.
pub(crate) fn value_type_record_of_nodes(store: &mut Store, kind: u8) -> *mut u8 {
    of_nodes(store, value_type_header(kind))
}

/// In the one rank, associating right so that in a chain, `bool bool true`, the rightmost runs
/// first and each finds its operand constructed.
fn value_type_header(kind: u8) -> [u8; PAYLOAD_OFF] {
    header(kind, Assoc::Right, prec::ONE_RANK)
}

fn of_nodes(store: &mut Store, mut blob: [u8; PAYLOAD_OFF]) -> *mut u8 {
    blob[NODE_VALUE_OFF] = 1;
    put_extent(&mut blob, NODE_ADDRESS);
    alloc_record(store, &mut blob)
}

/// A built-in type's record: `roles` its slots in order, `fields` the ones its type defines.
/// `output_type` is a field and every other slot the seed's own, `op` and `own` among them
/// (›A built-in node's slots are its type's fields or the seed's own, and a read or a write by
/// name reaches only the fields‹ [[R405]]).
pub(crate) fn operand_record(
    cx: &mut Cx,
    kind: u8,
    parse_rank: f64,
    assoc: Assoc,
    roles: &[&str],
    fields: &[&str],
) -> *mut u8 {
    debug_assert!(matches!(kind, TUPLE_TAG | LIST_TAG), "operand records carry operand kinds");
    roles_record(cx, kind, parse_rank, assoc, roles, fields)
}

/// A parse-only token's record, `sides` the sides it stands between, `lhs` first where it
/// continues what stands to its left (`..`, `.`), none where it starts what follows it
/// (`«`, `(`, a gate word).
pub(crate) fn token_record(cx: &mut Cx, parse_rank: f64, assoc: Assoc, sides: &[&str]) -> *mut u8 {
    roles_record(cx, TOKEN_TAG, parse_rank, assoc, sides, sides)
}

fn roles_record(
    cx: &mut Cx,
    kind: u8,
    parse_rank: f64,
    assoc: Assoc,
    roles: &[&str],
    fields: &[&str],
) -> *mut u8 {
    debug_assert!(!cx.string_.is_null(), "role names need the string logos registered");
    debug_assert!(roles.len() <= 64, "one bit per slot");
    debug_assert!(fields.iter().all(|f| roles.contains(f)), "the fields are among roles");
    debug_assert!(
        !fields.iter().any(|&f| matches!(f, "op" | "own")),
        "`op` and `own` are the seed's"
    );
    let mut blob = header(kind, assoc, parse_rank).to_vec();
    let slot_of = |name: &str| roles.iter().position(|&r| r == name).map_or(NO_SLOT, |i| i as u8);
    let seed = (0..roles.len())
        .filter(|&slot| roles[slot] != "output_type" && !fields.contains(&roles[slot]))
        .fold(0u64, |bits, slot| bits | 1 << slot);
    blob[OWN_OFF] = slot_of("own");
    blob[NODE_WORDS_OFF..NODE_WORDS_OFF + WORD]
        .copy_from_slice(&(roles.len() as u64).to_ne_bytes());
    blob.extend_from_slice(&[roles.len() as u8, slot_of("op"), slot_of("output_type")]);
    blob.extend_from_slice(&seed.to_ne_bytes());
    for role in roles {
        let name = string::build_text(cx.store, cx.string_, role.as_bytes());
        blob.extend_from_slice(&(name as usize).to_ne_bytes());
    }
    alloc_record(cx.store, &mut blob)
}

/// A built-in's mint's record: its operand record's roles with no op slot and no output slot,
/// then the words every node of the mint shares: the type they give back, what they run, the
/// field types it was made for and the instruction it names, null for none.
///
/// # Safety
/// `origin` must carry a `TUPLE_TAG` operand record; `key` must be an array node; `instruction`
/// null or a mint from [`instruction_record`] whose operation is `op`.
pub(crate) unsafe fn mint_record(
    store: &mut Store,
    origin: DyadPtr,
    [output_type, op, key, instruction]: [DyadPtr; 4],
) -> *mut u8 {
    alloc_record(store, &mut mint_blob(origin, [output_type, op, key, instruction]))
}

/// A signature's record (›`fn` is not a primitive: `fn (…) -> T` is a function's type, and its
/// body the value‹ [[R199]]): a mint of `origin`, `fn`, under `key`, whose values are its
/// functions' nodes, a word each, ranked as a call. `input` is the parameter record a call
/// through a place of it is read by; its key's last type is the output.
///
/// # Safety
/// As [`mint_record`]; `input` must be a record node.
pub(crate) unsafe fn signature_record(
    store: &mut Store,
    origin: DyadPtr,
    key: DyadPtr,
    input: DyadPtr,
) -> *mut u8 {
    let none = std::ptr::null_mut();
    let mut blob = mint_blob(origin, [none, none, key, none]);
    blob[PREC_OFF..CTOR_OFF].copy_from_slice(&prec::APPLY.to_ne_bytes());
    blob.extend_from_slice(&(input as usize).to_ne_bytes());
    blob[NODE_VALUE_OFF] = 1;
    put_extent(&mut blob, NODE_ADDRESS);
    alloc_record(store, &mut blob)
}

/// The parameter record a signature keeps, from [`signature_record`].
///
/// # Safety
/// `id` must be a signature, its record from [`signature_record`].
pub(crate) unsafe fn signature_input_of(id: DyadPtr) -> DyadPtr {
    mint_word_at(id, SIGNATURE_INPUT).read_unaligned()
}

/// # Safety
/// As [`mint_record`].
unsafe fn mint_blob(origin: DyadPtr, shared: [DyadPtr; 4]) -> Vec<u8> {
    let kind = kind_of(origin).expect("a mint's origin carries a record");
    debug_assert_eq!(kind, TUPLE_TAG, "a built-in's mint's nodes are fixed operand runs");
    let mut blob = header(kind, Assoc::Left, prec::INERT).to_vec();
    put_origin(&mut blob, origin);
    // Its nodes carry the `own` mark, hand on, take a place and are placed as the origin's are.
    let kept = OWN_OFF..PAYLOAD_OFF;
    blob[kept.clone()]
        .copy_from_slice(std::slice::from_raw_parts(dyad::head(origin).add(OWN_OFF), kept.len()));
    let arity = arity_of(origin);
    blob.extend_from_slice(&[arity as u8, NO_SLOT, NO_SLOT]);
    blob.extend_from_slice(&seed_slots_of(origin).to_ne_bytes());
    for i in 0..arity {
        blob.extend_from_slice(&(role_of(origin, i) as usize).to_ne_bytes());
    }
    for word in shared {
        blob.extend_from_slice(&(word as usize).to_ne_bytes());
    }
    blob
}

/// A machine instruction's record: a mint's, ranked as application, so its name reads the bracket
/// to its right as a call's callee does.
///
/// # Safety
/// As [`mint_record`].
pub(crate) unsafe fn instruction_record(
    store: &mut Store,
    origin: DyadPtr,
    output_type: DyadPtr,
    op: DyadPtr,
    key: DyadPtr,
) -> *mut u8 {
    let record = mint_record(store, origin, [output_type, op, key, std::ptr::null_mut()]);
    record.add(PREC_OFF).cast::<f64>().write_unaligned(prec::APPLY);
    record
}

/// The type `id` is a mint of; null for a type that is no mint.
///
/// # Safety
/// As `parse_rank_of`.
pub(crate) unsafe fn mint_of(id: DyadPtr) -> DyadPtr {
    std::ptr::read_unaligned(dyad::head(id).add(ORIGIN_OFF) as *const DyadPtr)
}

const MINT_OUTPUT: usize = 0;
const MINT_OP: usize = 1;
const MINT_KEY: usize = 2;
const MINT_INSTRUCTION: usize = 3;
const SIGNATURE_INPUT: usize = 4;

/// How many words follow `id`'s roles, those its nodes share: none where `id` is no mint, four
/// for a mint, and for a signature, whose values are called, its input after those four.
///
/// # Safety
/// `id` must carry a `TUPLE_TAG`, `LIST_TAG` or `TOKEN_TAG` record.
unsafe fn mint_words(id: DyadPtr) -> usize {
    if mint_of(id).is_null() {
        0
    } else if values_are_called(id) {
        SIGNATURE_INPUT + 1
    } else {
        MINT_INSTRUCTION + 1
    }
}

/// Where the mint's `k`th shared word lies, after its payload.
///
/// # Safety
/// `id` must be a mint (`mint_of` non-null), its record from `mint_record`.
unsafe fn mint_word_at(id: DyadPtr, k: usize) -> *mut DyadPtr {
    let words = ROLES_OFF + arity_of(id) * std::mem::size_of::<DyadPtr>();
    dyad::head(id).add(words + k * std::mem::size_of::<DyadPtr>()) as *mut DyadPtr
}

/// The type every node of the mint gives back.
///
/// # Safety
/// As `mint_word_at`.
pub(crate) unsafe fn mint_output_of(id: DyadPtr) -> DyadPtr {
    mint_word_at(id, MINT_OUTPUT).read_unaligned()
}

/// What every node of the mint runs, its machine operation.
///
/// # Safety
/// As `mint_word_at`.
pub(crate) unsafe fn mint_op_of(id: DyadPtr) -> DyadPtr {
    mint_word_at(id, MINT_OP).read_unaligned()
}

/// The array of field types the mint was made for.
///
/// # Safety
/// As `mint_word_at`.
pub(crate) unsafe fn mint_key_of(id: DyadPtr) -> DyadPtr {
    mint_word_at(id, MINT_KEY).read_unaligned()
}

/// The machine instruction whose operation the mint's nodes run; null where it names none.
///
/// # Safety
/// As `mint_word_at`.
pub(crate) unsafe fn mint_instruction_of(id: DyadPtr) -> DyadPtr {
    mint_word_at(id, MINT_INSTRUCTION).read_unaligned()
}

pub(crate) fn pointer_record(
    store: &mut Store,
    pointee: DyadPtr,
    assoc: Assoc,
    parse_rank: f64,
) -> *mut u8 {
    let mut blob = header(ADDR_TAG, assoc, parse_rank).to_vec();
    blob.extend_from_slice(&(pointee as usize).to_ne_bytes());
    alloc_record(store, &mut blob)
}

/// What a value of a type takes: its `size_bytes`, and its `align_bytes`, the alignment a place of
/// it starts at, as C lays out a struct (›Every name of a scope is seen from anywhere in it; written
/// order counts in four cases only‹ [[R372]], ›`.size_bytes` is a `u64`, and `.align_bytes` is a
/// field beside it‹ [[R282]]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Extent {
    pub(crate) size_bytes: u64,
    pub(crate) align: usize,
}

/// What a place holding a node's address takes: one word, aligned as one.
pub(crate) const NODE_ADDRESS: Extent = Extent { size_bytes: 8, align: 8 };

/// What the record of a type holds until the `parse` that makes it ends, which [`built`] reads.
pub(crate) const UNBUILT: Extent = Extent { size_bytes: 0, align: 0 };

/// What the record of a type holds from when nothing will build it any more, which [`given_up`]
/// reads: not [`built`] either.
pub(crate) const GIVEN_UP: Extent = Extent { size_bytes: 1, align: 0 };

/// The words a `parse` has written into the fields of the type it builds, which the type's record
/// takes when the parse ends.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct WrittenFields {
    /// The address of a scope.
    pub(crate) body: Option<u64>,
    pub(crate) size_bytes: Option<u64>,
    pub(crate) align_bytes: Option<u64>,
}

impl WrittenFields {
    /// The word of the field of `type` at `at`, as [`type_field`] gives it; `None` for `origin`,
    /// which no parse writes.
    pub(crate) fn word(&mut self, at: usize) -> Option<&mut Option<u64>> {
        match at {
            BODY_OFF => Some(&mut self.body),
            SIZE_OFF => Some(&mut self.size_bytes),
            ALIGN_OFF => Some(&mut self.align_bytes),
            _ => None,
        }
    }
}

/// `bindings` is the array of the fields' bindings, in the order of `fields`; `parse` the
/// constructor a type body that fills none runs, `type`'s derived one.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_layout(
    store: &mut Store,
    scope: DyadPtr,
    fields: DyadPtr,
    bindings: DyadPtr,
    extent: Extent,
    body: DyadPtr,
    parse_rank: f64,
    assoc: Assoc,
    parse: DyadPtr,
) -> *mut u8 {
    let mut blob = record_blob(scope, fields, bindings, extent, body, parse_rank, assoc, parse);
    alloc_record(store, &mut blob)
}

#[allow(clippy::too_many_arguments)]
fn record_blob(
    scope: DyadPtr,
    fields: DyadPtr,
    bindings: DyadPtr,
    extent: Extent,
    body: DyadPtr,
    parse_rank: f64,
    assoc: Assoc,
    parse: DyadPtr,
) -> Vec<u8> {
    debug_assert!(!parse.is_null(), "every record type has a constructor");
    let mut blob = header(RECORD_TAG, assoc, parse_rank).to_vec();
    blob[CTOR_OFF..DTOR_OFF].copy_from_slice(&(parse as usize).to_ne_bytes());
    blob[BODY_OFF..BODY_OFF + WORD].copy_from_slice(&(body as usize).to_ne_bytes());
    blob[DEFINED_OFF] = u8::from(!body.is_null());
    put_extent(&mut blob, extent);
    blob.extend_from_slice(&(scope as usize).to_ne_bytes());
    blob.extend_from_slice(&(fields as usize).to_ne_bytes());
    blob.extend_from_slice(&0usize.to_ne_bytes());
    blob.extend_from_slice(&0usize.to_ne_bytes());
    blob.extend_from_slice(&(bindings as usize).to_ne_bytes());
    blob.extend_from_slice(&0usize.to_ne_bytes());
    blob.extend_from_slice(&0u64.to_ne_bytes());
    blob
}

/// Fills the record of the type `id`, laid out with nothing in it and still [`UNBUILT`], where it
/// lies, so every node over that record is the type filled.
///
/// # Safety
/// `id` must carry a record [`record_layout`] laid; the rest as its arguments.
pub(crate) unsafe fn fill_record(
    id: DyadPtr,
    scope: DyadPtr,
    fields: DyadPtr,
    bindings: DyadPtr,
    body: DyadPtr,
) {
    debug_assert!(!built(id), "a type is filled once, as the parse that makes it ends");
    let record = dyad::head(id);
    for (at, node) in [
        (BODY_OFF, body),
        (PAYLOAD_OFF, scope),
        (PAYLOAD_OFF + 8, fields),
        (FIELD_BINDINGS_OFF, bindings),
    ] {
        std::ptr::write_unaligned(record.add(at) as *mut DyadPtr, node);
    }
    *record.add(DEFINED_OFF) = u8::from(!body.is_null());
}

/// [`record_layout`] of a type the former `former` mints, with the former in its header, which
/// [`mint_of`] reads.
#[allow(clippy::too_many_arguments)]
pub(crate) fn formed_record(
    store: &mut Store,
    former: DyadPtr,
    scope: DyadPtr,
    fields: DyadPtr,
    bindings: DyadPtr,
    extent: Extent,
    body: DyadPtr,
    parse: DyadPtr,
) -> *mut u8 {
    let mut blob =
        record_blob(scope, fields, bindings, extent, body, prec::APPLY, Assoc::Left, parse);
    put_origin(&mut blob, former);
    alloc_record(store, &mut blob)
}

/// Where a record type's payload ends, and the count of the arguments it was minted for begins,
/// each a word after it.
const RECORD_END: usize = INSTRUCTION_OFF + 8;

const INSTRUCTION_OFF: usize = FIELD_BINDINGS_OFF + 8;

/// The machine instruction a mint's run names, kept on the mint once its run is built, which its
/// nodes run in place of the run (›Which machine operation an operator is (`+` over `i32` →
/// `add_i32`) is named by its mint when it is made, through the operand type's own member‹
/// [[R185]]); null where none is kept.
///
/// # Safety
/// As `record_scope_of`.
pub(crate) unsafe fn instruction_of(id: DyadPtr) -> DyadPtr {
    std::ptr::read_unaligned(dyad::head(id).add(INSTRUCTION_OFF) as *const DyadPtr)
}

/// # Safety
/// `id` must carry a `RECORD_TAG` record; `instruction` an instruction identity from the store.
pub(crate) unsafe fn keep_instruction(id: DyadPtr, instruction: DyadPtr) {
    std::ptr::write_unaligned(dyad::head(id).add(INSTRUCTION_OFF) as *mut DyadPtr, instruction);
    keep_entries(id);
}

/// The record of a type with no fields that `former` mints for `arguments`: as `record_layout`
/// lays it, `scope` its body too, with the former in its header and the arguments after its
/// payload, for [`minted_argument_of`].
pub(crate) fn minted_record(
    store: &mut Store,
    former: DyadPtr,
    arguments: &[DyadPtr],
    scope: DyadPtr,
    none: DyadPtr,
    extent: Extent,
    parse: DyadPtr,
) -> *mut u8 {
    let mut blob = record_blob(scope, none, none, extent, scope, prec::APPLY, Assoc::Left, parse);
    put_origin(&mut blob, former);
    blob[RECORD_END..RECORD_END + 8].copy_from_slice(&(arguments.len() as u64).to_ne_bytes());
    for &argument in arguments {
        blob.extend_from_slice(&(argument as usize).to_ne_bytes());
    }
    alloc_record(store, &mut blob)
}

/// The `k`th argument a record type was minted for.
///
/// # Safety
/// `id` must carry a record [`minted_record`] laid, for more than `k` arguments.
pub(crate) unsafe fn minted_argument_of(id: DyadPtr, k: usize) -> DyadPtr {
    let at = RECORD_END + WORD + k * WORD;
    std::ptr::read_unaligned(dyad::head(id).add(at) as *const DyadPtr)
}

/// The bytes the record of `id` takes, and the byte of each word in it that holds a node's
/// address: the header's, then its kind's payload's. stand-in for identities/type.logos.
///
/// # Safety
/// `id` must carry a record.
pub(crate) unsafe fn record_words(id: DyadPtr) -> (usize, Vec<usize>) {
    let header = (0..TYPE_FIELDS.len())
        .filter(|&k| TYPE_FIELDS[k].1 == TypeField::Node)
        .map(type_field_offset)
        .chain([CTOR_OFF, DTOR_OFF, RUN_BODY_OFF, EXTENT_OFF, CHOOSER_OFF, PLACE_OFF]);
    let words = |from: usize, to: usize| (from..to).step_by(WORD);
    let (len, payload): (usize, Vec<usize>) = match kind_in(dyad::head(id)) {
        TUPLE_TAG | LIST_TAG | TOKEN_TAG => {
            let end = ROLES_OFF + (arity_of(id) + mint_words(id)) * WORD;
            (end, words(ROLES_OFF, end).collect())
        }
        ADDR_TAG => (PAYLOAD_OFF + WORD, vec![PAYLOAD_OFF]),
        _ if is_narrow_number(id) => (PAYLOAD_OFF + WORD, vec![PAYLOAD_OFF]),
        RECORD_TAG => {
            let count = std::ptr::read_unaligned(dyad::head(id).add(RECORD_END) as *const u64);
            let end = RECORD_END + WORD + count as usize * WORD;
            (end, words(PAYLOAD_OFF, RECORD_END).chain(words(RECORD_END + WORD, end)).collect())
        }
        _ => (PAYLOAD_OFF, Vec::new()),
    };
    (len, header.chain(payload).collect())
}

/// Where a record type's field names are declared.
///
/// # Safety
/// `id` must carry a `RECORD_TAG` record.
pub(crate) unsafe fn record_scope_of(id: DyadPtr) -> DyadPtr {
    std::ptr::read_unaligned(dyad::head(id).add(PAYLOAD_OFF) as *const DyadPtr)
}

/// # Safety
/// As `record_scope_of`.
pub(crate) unsafe fn record_fields_of(id: DyadPtr) -> DyadPtr {
    std::ptr::read_unaligned(dyad::head(id).add(PAYLOAD_OFF + 8) as *const DyadPtr)
}

/// The bytes the fields of the record type `id` take, a heap block's where a place holds the
/// value's address: its [`size_bytes_of`] wherever a place holds the value itself.
///
/// # Safety
/// As `record_scope_of`.
pub(crate) unsafe fn block_bytes_of(id: DyadPtr) -> u64 {
    std::ptr::read_unaligned(dyad::head(id).add(BLOCK_OFF) as *const u64)
}

/// Writes the record type `id`'s [`block_bytes_of`].
///
/// # Safety
/// `id` must carry a `RECORD_TAG` record no value of which is laid out yet.
pub(crate) unsafe fn keep_block_bytes(id: DyadPtr, bytes: u64) {
    std::ptr::write_unaligned(dyad::head(id).add(BLOCK_OFF) as *mut u64, bytes);
}

/// The bytes a value of the type `id` takes, its `size_bytes` (›`.size_bytes` is a `u64`‹
/// [[R282]]), as written where the type was built.
///
/// # Safety
/// `id` must carry a record.
pub(crate) unsafe fn size_bytes_of(id: DyadPtr) -> u64 {
    std::ptr::read_unaligned(dyad::head(id).add(SIZE_OFF) as *const u64)
}

/// Writes the type `id`'s `size_bytes`, as the code that builds the type does.
///
/// # Safety
/// `id` must carry a record no value of which is laid out yet.
pub(crate) unsafe fn keep_size_bytes(id: DyadPtr, bytes: u64) {
    std::ptr::write_unaligned(dyad::head(id).add(SIZE_OFF) as *mut u64, bytes);
}

/// The alignment a place of the type `id` starts at, its `align_bytes` (›`.size_bytes` is a `u64`,
/// and `.align_bytes` is a field beside it‹ [[R282]]), as written where the type was built.
///
/// # Safety
/// `id` must carry a record.
pub(crate) unsafe fn align_bytes_of(id: DyadPtr) -> u64 {
    std::ptr::read_unaligned(dyad::head(id).add(ALIGN_OFF) as *const u64)
}

/// Writes the type `id`'s `align_bytes`, as the code that builds the type does.
///
/// # Safety
/// As [`keep_size_bytes`].
pub(crate) unsafe fn keep_align_bytes(id: DyadPtr, bytes: u64) {
    std::ptr::write_unaligned(dyad::head(id).add(ALIGN_OFF) as *mut u64, bytes);
}

/// Whether the `parse` that makes the type `id` has ended: every type built has an alignment.
///
/// # Safety
/// `id` must carry a record.
pub(crate) unsafe fn built(id: DyadPtr) -> bool {
    align_bytes_of(id) != 0
}

/// Whether the `parse` that stamped the type `id` left it without building it.
///
/// # Safety
/// `id` must carry a record.
pub(crate) unsafe fn given_up(id: DyadPtr) -> bool {
    !built(id) && size_bytes_of(id) == GIVEN_UP.size_bytes
}

/// Why nothing of the type `id`, which is not built, is read: the `parse` that stamped it is still
/// to build it, or left it.
///
/// # Safety
/// `id` must be a type node.
pub(crate) unsafe fn why_unbuilt(id: DyadPtr) -> crate::parse::ParseError {
    if kind_of(id).is_some() && given_up(id) {
        crate::parse::ParseError::TypeGivenUp
    } else {
        crate::parse::ParseError::TypeNotBuilt
    }
}

/// Whether the word the field of `type` at `at` holds in the record of `id` is the type's: of one
/// not built yet, only its `origin` is, since every other field is written by the parse that makes
/// it.
///
/// # Safety
/// `id` must carry a record.
pub(crate) unsafe fn settled(id: DyadPtr, at: usize) -> bool {
    at == ORIGIN_OFF || built(id)
}

/// Writes the type `id`'s `size_bytes` and `align_bytes` together, as the code that builds the
/// type does.
///
/// # Safety
/// As [`keep_size_bytes`].
pub(crate) unsafe fn keep_extent(id: DyadPtr, extent: Extent) {
    keep_size_bytes(id, extent.size_bytes);
    keep_align_bytes(id, extent.align as u64);
}

/// [`keep_extent`] of a type whose block takes the bytes its value does.
///
/// # Safety
/// As [`keep_extent`].
pub(crate) unsafe fn keep_whole_extent(id: DyadPtr, extent: Extent) {
    keep_extent(id, extent);
    keep_block_bytes(id, extent.size_bytes);
}

/// The scope the type's members are declared in: a definition body's, or the one its slots were
/// given; null until either is.
///
/// # Safety
/// `id` must carry a record.
pub(crate) unsafe fn body_of(id: DyadPtr) -> DyadPtr {
    std::ptr::read_unaligned(dyad::head(id).add(BODY_OFF) as *const DyadPtr)
}

/// # Safety
/// `id` must carry a record; `body` a scope node from the store.
pub(crate) unsafe fn give_body(id: DyadPtr, body: DyadPtr) {
    std::ptr::write_unaligned(dyad::head(id).add(BODY_OFF) as *mut DyadPtr, body);
}

/// Whether `id`'s record was laid out with a body, which a body given later for the lines Rust
/// declares leaves as it was.
///
/// # Safety
/// `id` must carry a record.
pub(crate) unsafe fn defined(id: DyadPtr) -> bool {
    *dyad::head(id).add(DEFINED_OFF) != 0
}

const INSTANCES_FREE_OFF: usize = PAYLOAD_OFF + 16;

/// The `fn` the `free` line declared, over the one unnamed value parameter; null where the type
/// body declares none.
///
/// # Safety
/// As `record_scope_of`.
pub(crate) unsafe fn instances_free_of(id: DyadPtr) -> DyadPtr {
    std::ptr::read_unaligned(dyad::head(id).add(INSTANCES_FREE_OFF) as *const DyadPtr)
}

/// # Safety
/// `id` must carry a `RECORD_TAG` record; `free` must be null or a `fn` node from the store.
pub(crate) unsafe fn install_instances_free(id: DyadPtr, free: DyadPtr) {
    std::ptr::write_unaligned(dyad::head(id).add(INSTANCES_FREE_OFF) as *mut DyadPtr, free);
    keep_entries(id);
}

const BRACKET_BUILDER_OFF: usize = PAYLOAD_OFF + 24;

/// The run type whose node builds a value of this type from a bracket; null where none
/// does. stand-in for #462.
///
/// # Safety
/// As `record_scope_of`.
pub(crate) unsafe fn bracket_builder_of(id: DyadPtr) -> DyadPtr {
    std::ptr::read_unaligned(dyad::head(id).add(BRACKET_BUILDER_OFF) as *const DyadPtr)
}

/// # Safety
/// `id` must carry a `RECORD_TAG` record; `builder` a type node from the store.
pub(crate) unsafe fn install_bracket_builder(id: DyadPtr, builder: DyadPtr) {
    std::ptr::write_unaligned(dyad::head(id).add(BRACKET_BUILDER_OFF) as *mut DyadPtr, builder);
}

const FIELD_BINDINGS_OFF: usize = PAYLOAD_OFF + 32;

/// The array of the fields' bindings, in the order of `record_fields_of`, each carrying its
/// field's offset in a value (DESIGN ›A scope lays out its declarations; a use reaches the
/// offset through its binding‹).
///
/// # Safety
/// As `record_scope_of`.
pub(crate) unsafe fn record_field_bindings_of(id: DyadPtr) -> DyadPtr {
    std::ptr::read_unaligned(dyad::head(id).add(FIELD_BINDINGS_OFF) as *const DyadPtr)
}

fn header(kind: u8, assoc: Assoc, parse_rank: f64) -> [u8; PAYLOAD_OFF] {
    let mut h = [0u8; PAYLOAD_OFF];
    h[KIND_OFF] = kind;
    h[ASSOC_OFF] = match assoc {
        Assoc::Left => 0,
        Assoc::Right => 1,
    };
    h[PREC_OFF..CTOR_OFF].copy_from_slice(&parse_rank.to_ne_bytes());
    h[OWN_OFF] = NO_SLOT;
    h[PLACE_SLOT_OFF] = NO_SLOT;
    let extent = native_extent(kind);
    put_extent(&mut h, extent);
    if kind < VOID_TAG {
        h[VALUE_BITS_OFF] = 8 * extent.size_bytes as u8;
    }
    // The body, the origin and the slots from CTOR_OFF on stay zero until their writers fill
    // them.
    h
}

/// The kind byte of the record at `record`.
///
/// # Safety
/// `record` must be a record from the store.
pub(crate) unsafe fn kind_in(record: *const u8) -> u8 {
    *record.add(KIND_OFF)
}

/// The `size_bytes` and `align_bytes` the seed's native `type` writes into a type of `kind` it
/// builds, whose values that kind alone lays out (›A dependency cycle among core identities is
/// broken with native versions first‹ [[R16]]), aligned as C aligns them: a number its width,
/// `void` no bytes at 1, a pair of `i64`s sixteen bytes at 8, and a pointer, a type and a node
/// address a word. Any other kind keeps no bytes at 1 until its builder writes its own, a type
/// whose fields take none keeping them (›`.size_bytes` is a `u64`, and `.align_bytes` is a field
/// beside it‹ [[R282]]).
fn native_extent(kind: u8) -> Extent {
    let (size_bytes, align) = match kind {
        k if k < VOID_TAG => {
            let bytes = NumType::from_tag(k).bytes() as u64;
            (bytes, bytes)
        }
        FRACTION_TAG => (16, 8),
        ADDR_TAG | TYPEREC_TAG | DYAD_TAG => (8, 8),
        _ => (0, 1),
    };
    Extent { size_bytes, align: align as usize }
}

fn put_extent(record: &mut [u8], extent: Extent) {
    record[SIZE_OFF..SIZE_OFF + 8].copy_from_slice(&extent.size_bytes.to_ne_bytes());
    record[BLOCK_OFF..BLOCK_OFF + 8].copy_from_slice(&extent.size_bytes.to_ne_bytes());
    record[ALIGN_OFF..ALIGN_OFF + 8].copy_from_slice(&(extent.align as u64).to_ne_bytes());
}

fn put_origin(record: &mut [u8], origin: DyadPtr) {
    record[ORIGIN_OFF..ORIGIN_OFF + WORD].copy_from_slice(&(origin as usize).to_ne_bytes());
}

/// Null is the undefined constructor of a delimiter token or a data type, inert on the tape.
///
/// # Safety
/// As `parse_rank_of`.
pub(crate) unsafe fn constructor_of(id: DyadPtr) -> DyadPtr {
    std::ptr::read_unaligned(dyad::head(id).add(CTOR_OFF) as *const DyadPtr)
}

/// The `fn` a type body's `parse` filled the constructor slot with; null where the slot holds a
/// native leaf or nothing.
///
/// # Safety
/// `id` must carry a record.
pub(crate) unsafe fn written_parse_of(id: DyadPtr) -> DyadPtr {
    let parse = constructor_of(id);
    if is_function(parse) {
        parse
    } else {
        std::ptr::null_mut()
    }
}

/// Null on every identity but an owning pointer type; never faked with a no-op.
///
/// # Safety
/// As `parse_rank_of`.
pub(crate) unsafe fn destructor_of(id: DyadPtr) -> DyadPtr {
    std::ptr::read_unaligned(dyad::head(id).add(DTOR_OFF) as *const DyadPtr)
}

/// A node of `id`'s type over a copy of its record: its slots as they stand now, which a later
/// write into `id`'s record leaves as they are.
///
/// # Safety
/// `id` must carry a record.
pub(crate) unsafe fn record_as_it_stands(store: &mut Store, id: DyadPtr) -> DyadPtr {
    let record = std::slice::from_raw_parts(dyad::head(id), record_words(id).0);
    let copy = store.alloc_bytes(record);
    store.alloc_head(dyad::ty(id), copy)
}

/// # Safety
/// `id` must carry a record and `leaf` must be a callable leaf whose entry is a `ConstructFn`.
pub(crate) unsafe fn install_constructor(id: DyadPtr, leaf: DyadPtr) {
    std::ptr::write_unaligned(dyad::head(id).add(CTOR_OFF) as *mut DyadPtr, leaf);
    keep_entries(id);
}

/// # Safety
/// `id` must carry a record and `leaf` must be a callable leaf whose entry runs the
/// identity's teardown.
pub(crate) unsafe fn install_destructor(id: DyadPtr, leaf: DyadPtr) {
    std::ptr::write_unaligned(dyad::head(id).add(DTOR_OFF) as *mut DyadPtr, leaf);
}

/// The lexed body the `run` line held, constructed per field-type set;
/// null for a type with no run.
///
/// # Safety
/// As `parse_rank_of`.
pub(crate) unsafe fn run_body_of(id: DyadPtr) -> DyadPtr {
    std::ptr::read_unaligned(dyad::head(id).add(RUN_BODY_OFF) as *const DyadPtr)
}

/// # Safety
/// `id` must carry a record and `body` must be a run-body node from the store.
pub(crate) unsafe fn install_run_body(id: DyadPtr, body: DyadPtr) {
    std::ptr::write_unaligned(dyad::head(id).add(RUN_BODY_OFF) as *mut DyadPtr, body);
    keep_entries(id);
}

/// Null on every identity whose extent is its spelling.
///
/// # Safety
/// As `parse_rank_of`.
pub(crate) unsafe fn extent_of(id: DyadPtr) -> DyadPtr {
    std::ptr::read_unaligned(dyad::head(id).add(EXTENT_OFF) as *const DyadPtr)
}

/// # Safety
/// `id` must carry a record and `leaf` must be a callable leaf whose entry is an `ExtentFn`.
pub(crate) unsafe fn install_extent(id: DyadPtr, leaf: DyadPtr) {
    std::ptr::write_unaligned(dyad::head(id).add(EXTENT_OFF) as *mut DyadPtr, leaf);
}

/// The reader of a token that reads its own extent (DESIGN ›Unknown spellings are two
/// pattern identities‹), or `None`. Safe on any node, as `kind_of` is.
///
/// # Safety
/// `id` must be null or a valid dyad from the store.
pub(crate) unsafe fn extent_reader(id: DyadPtr) -> Option<ExtentFn> {
    if id.is_null() || kind_of(id).is_none() {
        return None;
    }
    let leaf = extent_of(id);
    if leaf.is_null() {
        return None;
    }
    // SAFETY: `install_extent` is the one writer, and takes only a leaf minted from an `ExtentFn`.
    Some(std::mem::transmute::<usize, ExtentFn>(super::callable::entry_of(leaf)))
}

/// The chooser leaf of a built-in operation; null on every other identity, a mint among them.
///
/// # Safety
/// As `parse_rank_of`.
pub(crate) unsafe fn chooser_of(id: DyadPtr) -> DyadPtr {
    std::ptr::read_unaligned(dyad::head(id).add(CHOOSER_OFF) as *const DyadPtr)
}

/// A type that chooses a mint per set of operand types holds no bytes of its own: its nodes are
/// its mints' (›`array` is a chooser‹ [[R223]]). It aligns at 1, as a record of no fields does.
///
/// # Safety
/// `id` must carry a record and `leaf` must be a callable leaf whose entry is a `ChooseFn`.
pub(crate) unsafe fn install_chooser(id: DyadPtr, leaf: DyadPtr) {
    std::ptr::write_unaligned(dyad::head(id).add(CHOOSER_OFF) as *mut DyadPtr, leaf);
    keep_size_bytes(id, 0);
    keep_align_bytes(id, 1);
}

/// # Safety
/// `id` must carry a record and `leaf` must be a callable leaf whose entry is a `PlaceFn`.
pub(crate) unsafe fn install_placing(id: DyadPtr, leaf: DyadPtr) {
    std::ptr::write_unaligned(dyad::head(id).add(PLACE_OFF) as *mut DyadPtr, leaf);
}

/// What a parse's placed right side makes of a node of `id`, or `None` where the node is placed
/// operand by operand. Safe on any node, as `kind_of` is.
///
/// # Safety
/// `id` must be null or a valid dyad from the store.
pub(crate) unsafe fn placing_of(id: DyadPtr) -> Option<super::place::PlaceFn> {
    if id.is_null() || kind_of(id).is_none() {
        return None;
    }
    let leaf = std::ptr::read_unaligned(dyad::head(id).add(PLACE_OFF) as *const DyadPtr);
    if leaf.is_null() {
        return None;
    }
    // SAFETY: `install_placing` is the one writer, and takes only a leaf minted from a `PlaceFn`.
    Some(std::mem::transmute::<usize, super::place::PlaceFn>(super::callable::entry_of(leaf)))
}

/// The function that makes `id`'s mints, or `None` where `id` is no built-in operation. Safe on
/// any node, as `kind_of` is.
///
/// # Safety
/// `id` must be null or a valid dyad from the store.
pub(crate) unsafe fn chooser(id: DyadPtr) -> Option<ChooseFn> {
    if id.is_null() || kind_of(id).is_none() {
        return None;
    }
    let leaf = chooser_of(id);
    if leaf.is_null() {
        return None;
    }
    // SAFETY: `install_chooser` is the one writer, and takes only a leaf minted from a `ChooseFn`.
    Some(std::mem::transmute::<usize, ChooseFn>(super::callable::entry_of(leaf)))
}

/// `None` where there is no record to read: no head yet (a type still being defined) or a
/// node that is no type. A type is typed by the self-typed root, or by a type whose values are
/// types, as `logos` is by `language`. Every accessor below contracts on `Some`, so this is
/// where a node that is not an identity is turned away.
///
/// # Safety
/// `id` must be a valid dyad from the store.
#[inline]
pub(crate) unsafe fn kind_of(id: DyadPtr) -> Option<u8> {
    let v = dyad::head(id);
    let t = dyad::ty(id);
    if v.is_null() || (dyad::ty(t) != t && !values_are_types(t)) {
        None
    } else {
        Some(kind_in(v))
    }
}

/// Whether the values of `t`, no self-typed root, are types. Out of line, so that [`kind_of`] of
/// a type the root types makes no call.
///
/// # Safety
/// As [`kind_of`].
#[inline(never)]
unsafe fn values_are_types(t: DyadPtr) -> bool {
    kind_of(t) == Some(TYPEREC_TAG)
}

/// Safe on any node: `kind_of` turns away a node with no record and one that is no type.
///
/// # Safety
/// `id` must be null or a valid dyad from the store.
pub(crate) unsafe fn is_record_type(id: DyadPtr) -> bool {
    !id.is_null() && kind_of(id) == Some(RECORD_TAG)
}

/// A record type whose values a Logos-written `parse` builds and no `run` executes: a value
/// of it is the node's address, eight bytes in a place. DESIGN ›A value of a type built by a
/// Logos `parse` travels as a pointer‹.
///
/// # Safety
/// `id` must be null or a valid dyad from the store.
pub(crate) unsafe fn is_node_valued(id: DyadPtr) -> bool {
    is_record_type(id) && run_body_of(id).is_null() && !written_parse_of(id).is_null()
}

/// Whether a value of `id` is its node's address, eight bytes in a place: the type's definition
/// says so, or its values are nodes a Logos `parse` builds (`is_node_valued`). Safe on any node,
/// as `kind_of` is.
///
/// # Safety
/// `id` must be null or a valid dyad from the store.
pub(crate) unsafe fn value_is_node(id: DyadPtr) -> bool {
    if id.is_null() || kind_of(id).is_none() {
        return false;
    }
    *dyad::head(id).add(NODE_VALUE_OFF) != 0 || is_node_valued(id)
}

/// Where a node of a type carries the `own` mark a type's `run` gets at its close: what the node
/// gives is made for whoever takes it (›Three fail-closed ownership rules, and `-> own @T`‹
/// [[R62]]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OwnMark {
    Nowhere,
    /// On the type's record, for every node.
    Every,
    /// In this slot of each node: the `own` word, or null.
    Slot(usize),
}

/// # Safety
/// `id` must carry a record.
pub(crate) unsafe fn mark_own(id: DyadPtr) {
    *dyad::head(id).add(OWN_OFF) = EVERY_NODE;
}

/// Safe on any node, as `kind_of` is.
///
/// # Safety
/// `id` must be null or a valid dyad from the store.
pub(crate) unsafe fn own_mark_of(id: DyadPtr) -> OwnMark {
    if id.is_null() || kind_of(id).is_none() {
        return OwnMark::Nowhere;
    }
    match *dyad::head(id).add(OWN_OFF) {
        NO_SLOT => OwnMark::Nowhere,
        EVERY_NODE => OwnMark::Every,
        slot => OwnMark::Slot(slot as usize),
    }
}

/// Says that a copy keeps an attribute of `id`, as it keeps `own` (›A type's attributes are one
/// relation node, its type: `x := mut i32 5`; the binding holds none‹ [[R381]]).
///
/// # Safety
/// `id` must carry a record.
pub(crate) unsafe fn mark_copy_keeps(id: DyadPtr) {
    *dyad::head(id).add(COPY_KEEPS_OFF) = 1;
}

/// Whether a copy keeps an attribute of `id`; safe on any node, as `kind_of` is.
///
/// # Safety
/// `id` must be null or a valid dyad from the store.
pub(crate) unsafe fn copy_keeps(id: DyadPtr) -> bool {
    !id.is_null() && kind_of(id).is_some() && *dyad::head(id).add(COPY_KEEPS_OFF) != 0
}

/// Says that a node of `id` hands on as its value what its operands `roles` give, every one
/// alike, and of the lines its operands `lines` hold, those that give it
/// ([`super::flow::giving_lines`]).
///
/// # Safety
/// `id` must carry an operand record whose roles name each of `roles` and `lines`.
pub(crate) unsafe fn install_hands_on(id: DyadPtr, roles: &[&str], lines: &[&str]) {
    *dyad::head(id).add(HANDS_ON_OFF) = slot_bits(id, roles);
    *dyad::head(id).add(HANDS_ON_LINES_OFF) = slot_bits(id, lines);
}

/// The slots of a node of `id` that `roles` name, one bit each.
///
/// # Safety
/// As [`install_hands_on`].
unsafe fn slot_bits(id: DyadPtr, roles: &[&str]) -> u8 {
    roles.iter().fold(0, |bits, name| {
        let slot = (0..arity_of(id))
            .find(|&i| crate::reflect::text_of(role_of(id, i)) == name.as_bytes())
            .expect("the record names each role");
        assert!(slot < u8::BITS as usize, "one bit per slot");
        bits | 1 << slot
    })
}

/// Which operands' values a node takes, a name, a place, the caller or an end of its own holding
/// each from there on (›Holding is decided at the binding site, parameters included‹ [[R61]]):
/// the slots it takes every time and those it takes where its own value is taken, one bit each,
/// and whether it takes the items of its tail.
#[derive(Clone, Copy, Default)]
pub(crate) struct Takes {
    pub(crate) always: u8,
    pub(crate) when_taken: u8,
    pub(crate) items: bool,
}

/// Says that a node of `id` takes what its operands `roles` give ([`Takes`]).
///
/// # Safety
/// `id` must carry an operand record whose roles name each of `roles`.
pub(crate) unsafe fn install_takes(id: DyadPtr, roles: &[&str]) {
    *dyad::head(id).add(TAKES_OFF) = slot_bits(id, roles);
}

/// Says that a node of `id` takes what its operands `roles` give where its own value is taken.
///
/// # Safety
/// As [`install_takes`].
pub(crate) unsafe fn install_takes_when_taken(id: DyadPtr, roles: &[&str]) {
    *dyad::head(id).add(TAKES_WHEN_TAKEN_OFF) = slot_bits(id, roles);
}

/// Says that a node of `id` takes what each item of its tail gives.
///
/// # Safety
/// `id` must carry a list record.
pub(crate) unsafe fn install_takes_items(id: DyadPtr) {
    *dyad::head(id).add(TAKES_ITEMS_OFF) = 1;
}

/// What a node of `id` takes. Safe on any node, as `kind_of` is.
///
/// # Safety
/// `id` must be null or a valid dyad from the store.
pub(crate) unsafe fn takes_of(id: DyadPtr) -> Takes {
    if id.is_null() || kind_of(id).is_none() {
        return Takes::default();
    }
    let h = dyad::head(id);
    Takes {
        always: *h.add(TAKES_OFF),
        when_taken: *h.add(TAKES_WHEN_TAKEN_OFF),
        items: *h.add(TAKES_ITEMS_OFF) != 0,
    }
}

/// The slots of a node of `id` whose operands it hands on as its value, one bit each, as
/// `(nodes, lines)`: those whose node it hands on, and those whose lines it hands on the giving
/// ones of.
/// `(0, 0)` where it gives its own value. Safe on any node, as `kind_of` is.
///
/// # Safety
/// `id` must be null or a valid dyad from the store.
pub(crate) unsafe fn hands_on_of(id: DyadPtr) -> (u8, u8) {
    if id.is_null() || kind_of(id).is_none() {
        return (0, 0);
    }
    (*dyad::head(id).add(HANDS_ON_OFF), *dyad::head(id).add(HANDS_ON_LINES_OFF))
}

/// Says in which slot a node of `id` takes a place, the one its run reaches through the place's
/// address: what `:=` and `=` write, what `for` counts in, what `&` points at, what `free` and
/// `move` end, the record, map or union whose field, entry or member a node reads or writes.
///
/// # Safety
/// `id` must carry an operand record whose roles name `role`.
pub(crate) unsafe fn install_place_slot(id: DyadPtr, role: &str) {
    let slot = (0..arity_of(id))
        .find(|&i| crate::reflect::text_of(role_of(id, i)) == role.as_bytes())
        .expect("the record names the role that takes the place");
    *dyad::head(id).add(PLACE_SLOT_OFF) = slot as u8;
}

/// The slot where a node of `id` takes a place ([`install_place_slot`]); `None` where it takes
/// none. Safe on any node, as `kind_of` is.
///
/// # Safety
/// `id` must be null or a valid dyad from the store.
pub(crate) unsafe fn place_slot_of(id: DyadPtr) -> Option<usize> {
    if id.is_null() || kind_of(id).is_none() {
        return None;
    }
    match *dyad::head(id).add(PLACE_SLOT_OFF) {
        NO_SLOT => None,
        slot => Some(slot as usize),
    }
}

const NO_SLOT: u8 = u8::MAX;
const EVERY_NODE: u8 = u8::MAX - 1;
const OP_SLOT_OFF: usize = PAYLOAD_OFF + 1;
const OUTPUT_SLOT_OFF: usize = PAYLOAD_OFF + 2;
const SEED_SLOTS_OFF: usize = PAYLOAD_OFF + 3;
const ROLES_OFF: usize = SEED_SLOTS_OFF + 8;

/// The slot named `op`, where a resolved node stores its callable leaf; `None` for kinds
/// without fixed slots and for a record that names none.
///
/// # Safety
/// `id` must be a valid dyad from the store whose non-null value is a record.
pub(crate) unsafe fn op_slot_of(id: DyadPtr) -> Option<usize> {
    named_slot(id, OP_SLOT_OFF)
}

/// [`op_slot_of`] where the type's [`RunRead`] is already known to be `OpSlot`.
///
/// # Safety
/// `id` must carry a record whose `run_entry_of` is `RunRead::OpSlot`.
pub(crate) unsafe fn op_slot_in(id: DyadPtr) -> usize {
    *dyad::head(id).add(OP_SLOT_OFF) as usize
}

/// The slot named `output_type`, where the parse writes the type the node gives back.
/// ›A mint's output type is written in its `static output_type` declaration; a type that does not
/// mint has its parse write it into each node‹ [[R194]].
///
/// # Safety
/// As `op_slot_of`.
pub(crate) unsafe fn output_slot_of(id: DyadPtr) -> Option<usize> {
    named_slot(id, OUTPUT_SLOT_OFF)
}

unsafe fn named_slot(id: DyadPtr, at: usize) -> Option<usize> {
    match kind_of(id) {
        Some(TUPLE_TAG | LIST_TAG) => {
            let slot = *dyad::head(id).add(at);
            (slot != NO_SLOT).then_some(slot as usize)
        }
        _ => None,
    }
}

/// # Safety
/// `id` must carry a record (`kind_of` is `Some`).
pub(crate) unsafe fn parse_rank_of(id: DyadPtr) -> f64 {
    let v = dyad::head(id);
    f64::from_ne_bytes(std::ptr::read_unaligned(v.add(PREC_OFF) as *const [u8; 8]))
}

/// # Safety
/// As `parse_rank_of`.
pub(crate) unsafe fn assoc_of(id: DyadPtr) -> Assoc {
    if *dyad::head(id).add(ASSOC_OFF) == 0 {
        Assoc::Left
    } else {
        Assoc::Right
    }
}

/// Writes the type `id`'s `parse_rank` and associativity.
///
/// # Safety
/// As `parse_rank_of`.
pub(crate) unsafe fn keep_rank(id: DyadPtr, parse_rank: f64, assoc: Assoc) {
    let v = dyad::head(id);
    std::ptr::write_unaligned(v.add(PREC_OFF) as *mut [u8; 8], parse_rank.to_ne_bytes());
    *v.add(ASSOC_OFF) = matches!(assoc, Assoc::Right).into();
}

/// The slots a node of `id` names, the seed's own among them.
///
/// # Safety
/// `id` must carry an operand record (a `TUPLE_TAG` or `LIST_TAG` kind) or a token's.
pub(crate) unsafe fn arity_of(id: DyadPtr) -> usize {
    *dyad::head(id).add(PAYLOAD_OFF) as usize
}

/// # Safety
/// As `arity_of`.
unsafe fn seed_slots_of(id: DyadPtr) -> u64 {
    std::ptr::read_unaligned(dyad::head(id).add(SEED_SLOTS_OFF) as *const u64)
}

/// The slots of a node of `id` that are its type's fields, in slot order: every named slot but
/// the seed's own (›A built-in node's slots are its type's fields or the seed's own, and a read
/// or a write by name reaches only the fields‹ [[R405]]).
///
/// # Safety
/// As `arity_of`.
pub(crate) unsafe fn field_slots(id: DyadPtr) -> impl Iterator<Item = usize> {
    let seed = seed_slots_of(id);
    (0..arity_of(id)).filter(move |&i| (seed >> i) & 1 == 0)
}

/// The words a node of `id` holds after its type word (›`dyad v` makes a new node holding `v`
/// each time its line runs‹ [[R371]]): as many as it names roles, unless its registration says
/// more.
///
/// # Safety
/// As `arity_of`.
pub(crate) unsafe fn node_words_of(id: DyadPtr) -> usize {
    std::ptr::read_unaligned(dyad::head(id).add(NODE_WORDS_OFF) as *const u64) as usize
}

/// Writes that a node of `id` holds `words` words, its named slots then words no role names.
///
/// # Safety
/// As `arity_of`, `words` at least `arity_of(id)`, no node of `id` laid out yet.
pub(crate) unsafe fn keep_node_words(id: DyadPtr, words: usize) {
    debug_assert!(words >= arity_of(id), "a node holds at least the slots its record names");
    std::ptr::write_unaligned(dyad::head(id).add(NODE_WORDS_OFF) as *mut u64, words as u64);
}

/// # Safety
/// As `arity_of`, with `i < arity_of(id)`.
pub(crate) unsafe fn role_of(id: DyadPtr, i: usize) -> DyadPtr {
    let p = dyad::head(id).add(ROLES_OFF + i * std::mem::size_of::<DyadPtr>());
    std::ptr::read_unaligned(p as *const DyadPtr)
}

/// Whether `id` reads what stands to its left: an operator whose first operand is `lhs`, or a
/// token whose first side is.
///
/// # Safety
/// `id` must be a non-null dyad from the store; `kind_of` turns away a node with no record.
pub(crate) unsafe fn takes_lhs(id: DyadPtr) -> bool {
    matches!(kind_of(id), Some(TUPLE_TAG | LIST_TAG | TOKEN_TAG))
        && arity_of(id) > 0
        && crate::reflect::text_of(role_of(id, 0)) == b"lhs"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identities::{array, declare, read, Core};
    use crate::parse::{Parser, ScopeStack};
    use crate::regex_trie::RegexTrie;

    /// A write of what decides a place entry that keeps no entry fails at the next read of a
    /// place of the type, naming it.
    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "was not kept after a write of what decides it")]
    fn a_write_that_keeps_no_entry_fails_at_the_next_read() {
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
        let mut scopes = ScopeStack::new();
        scopes.push(core.root_scope);
        let source = "w := type ( y := i64 ),\nw.size_bytes";
        let mut p = Parser::new(source, &mut store, &mut trie, &core, scopes);
        let line = p.parse_sequence().expect("the type reads");
        // SAFETY: a sequence node's first slot is its expression array, whose first item declares
        // the record type `w`; its run word is written as `install_run_body` writes it.
        unsafe {
            let items = array::items(*(dyad::value(line) as *const DyadPtr));
            let w = declare::declared_of(items[0]);
            assert_eq!(read::place_layout(&core, w), Some((read::Read::Aggregate, 8)));
            std::ptr::write_unaligned(dyad::head(w).add(RUN_BODY_OFF) as *mut DyadPtr, w);
            read::place_layout(&core, w);
        }
    }

    /// A write of what decides a run entry that keeps no entry fails at the next run of a node of
    /// the type, naming it.
    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "the run entry of `type` at")]
    fn a_write_that_keeps_no_run_entry_fails_at_the_next_run() {
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
        let mut scopes = ScopeStack::new();
        scopes.push(core.root_scope);
        let source = "w := type ( y := i64 ),\ns := mut i32 0,\ns + s";
        let mut p = Parser::new(source, &mut store, &mut trie, &core, scopes);
        let line = p.parse_sequence().expect("the type reads");
        // SAFETY: a sequence node's first slot is its expression array, whose first item declares
        // the record type `w` and whose third is a node of the record type `+` is over two `i32`;
        // the instruction word is written as `keep_instruction` writes it, and no node is run.
        unsafe {
            let items = array::items(*(dyad::value(line) as *const DyadPtr));
            let w = declare::declared_of(items[0]);
            let node = store.alloc_head(w, std::ptr::null_mut());
            assert_eq!(read::read_kind(&core, node), read::Read::Aggregate);
            let plus = dyad::ty(items[2]);
            assert!(is_record_type(plus) && !instruction_of(plus).is_null());
            let instruction = instruction_of(plus);
            std::ptr::write_unaligned(
                dyad::head(w).add(INSTRUCTION_OFF) as *mut DyadPtr,
                instruction,
            );
            read::read_kind(&core, node);
        }
    }

    /// A write that makes a type's values called but keeps no entry fails at the next run of a
    /// value of it standing alone.
    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "the run entry of `type` at")]
    fn a_write_of_values_called_that_keeps_no_run_entry_fails_at_the_next_run() {
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
        let mut scopes = ScopeStack::new();
        scopes.push(core.root_scope);
        let source = "w := type ( y := i64 ),\nw.size_bytes";
        let mut p = Parser::new(source, &mut store, &mut trie, &core, scopes);
        let line = p.parse_sequence().expect("the type reads");
        // SAFETY: a sequence node's first slot is its expression array, whose first item declares
        // the record type `w`; its byte is written as `keep_values_called` writes it, and no node
        // is run.
        unsafe {
            let items = array::items(*(dyad::value(line) as *const DyadPtr));
            let w = declare::declared_of(items[0]);
            let node = store.alloc_head(w, std::ptr::null_mut());
            assert_eq!(read::read_kind(&core, node), read::Read::Aggregate);
            *dyad::head(w).add(VALUES_CALLED_OFF) = 1;
            read::read_kind(&core, node);
        }
    }
}
