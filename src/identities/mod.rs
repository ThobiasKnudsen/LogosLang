// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The seed's hand-built core identities, one file each: the node cell (`dyad`),
//! the name binding (`binding`), and every primitive. `Core::build` wires them into
//! the graph; parse and run behaviour ride the graph as callable leaves, and only
//! the Cranelift lowering is still a native table.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};

use crate::binding::Binding;
use crate::compile::LowerTable;
use crate::dyad::DyadPtr;
use crate::parse::{Assoc, ConstructFn, ParseError};
use crate::regex_trie::RegexTrie;
use crate::store::Store;

pub use numtype::NumType;

pub mod binding;
pub mod dyad;
pub mod read;

pub mod abort;
pub(crate) mod array;
pub(crate) mod assign;
pub(crate) mod binary;
#[path = "bool.rs"]
pub(crate) mod bool_mod;
pub(crate) mod by_copy;
pub(crate) mod callable;
pub(crate) mod carried;
pub(crate) mod catch;
mod colon;
mod comment;
pub(crate) mod convert;
pub(crate) mod copy;
pub(crate) mod cranelift;
pub(crate) mod declare;
pub(crate) mod direction;
pub(crate) mod drop_model;
pub(crate) mod dyad_place;
mod entries;
pub mod error;
#[path = "extern.rs"]
pub(crate) mod extern_mod;
pub mod file;
pub(crate) mod fills;
pub(crate) mod flow;
#[path = "fn.rs"]
pub(crate) mod fn_mod;
#[path = "for.rs"]
mod for_mod;
pub(crate) mod fresh;
mod frozen;
pub(crate) mod gate;
pub(crate) mod group;
pub(crate) mod hashmap;
pub(crate) mod held_type;
pub mod here;
pub(crate) mod hole;
#[path = "if.rs"]
pub(crate) mod if_mod;
pub mod import;
pub mod inline;
pub(crate) mod instance;
pub(crate) mod instruction;
pub mod lex;
mod logos;
#[path = "macro.rs"]
mod macro_mod;
pub(crate) mod membership;
pub(crate) mod meta;
pub(crate) mod mint;
mod not;
pub(crate) mod numtype;
pub(crate) mod ops;
mod paren;
pub(crate) mod parse_tape;
pub(crate) mod place;
pub(crate) mod pointer;
pub mod print;
pub(crate) mod ran;
pub(crate) mod rational;
mod regex_mod;
#[path = "return.rs"]
pub(crate) mod return_mod;
pub(crate) mod run_body;
pub(crate) mod scope;
pub(crate) mod slots;
pub(crate) mod start;
pub(crate) mod string;
mod subset;
pub mod tape;
pub mod this;
#[path = "try.rs"]
pub(crate) mod try_mod;
pub(crate) mod type_mint;
#[path = "type.rs"]
pub(crate) mod type_mod;
pub(crate) mod type_value;
pub(crate) mod union;
pub(crate) mod unwritten;
mod value_type;
pub(crate) mod version;
pub(crate) mod waiting;
#[path = "while.rs"]
mod while_mod;
pub(crate) mod written;

pub struct Core {
    /// The root type, the one node whose type is itself.
    pub type_: DyadPtr,
    /// The Logos language, a value of `language`.
    pub logos: DyadPtr,
    /// The version of Logos being built, whose body is the root scope.
    pub version: DyadPtr,
    pub scope: DyadPtr,
    /// The type of an item that ran in the pass and carries its result; never spelled.
    pub root_scope: DyadPtr,
    pub fn_type: DyadPtr,
    /// The same node as `numtypes[I32]`.
    pub i32_: DyadPtr,
    /// Indexed by `NumType`; an unregistered type is null.
    pub numtypes: [DyadPtr; 10],
    pub lossy: DyadPtr,
    pub bool_: DyadPtr,
    /// Associativity's type; `left_` and `right_` are its two values.
    pub direction: DyadPtr,
    pub void_: DyadPtr,
    pub assign: DyadPtr,
    /// `[lhs, rhs, op]`: `=` over `x.:lex_rank`, setting the rank on `x`.
    pub rank_write: DyadPtr,
    /// The scalar numeric conversion `T(value)`; it has no spelling of its own.
    pub convert: DyadPtr,
    /// The written conversion of a float into an integer type, read as the `T!` it gives.
    pub checked_convert: DyadPtr,
    pub checked_convert_leaf: DyadPtr,
    pub plus: DyadPtr,
    /// Subtraction; negation is the other identity `-` spells.
    pub minus: DyadPtr,
    pub negate: DyadPtr,
    pub times: DyadPtr,
    pub div_: DyadPtr,
    pub rem_: DyadPtr,
    pub lt: DyadPtr,
    pub gt: DyadPtr,
    pub eq: DyadPtr,
    pub le: DyadPtr,
    pub ge: DyadPtr,
    pub ne: DyadPtr,
    pub and_: DyadPtr,
    pub or_: DyadPtr,
    pub not_: DyadPtr,
    pub subset: DyadPtr,
    pub if_: DyadPtr,
    pub while_: DyadPtr,
    pub for_: DyadPtr,
    pub return_: DyadPtr,
    pub declare_: DyadPtr,
    /// The binding the trie resolves `:=` to: a node pointing at it is the `:=` written there,
    /// the one that declares, where a name or a value that holds `:=` stands as that value (›A
    /// tape node is a pointer to the binding the trie resolved‹ [[R246]]).
    pub declare_binding: DyadPtr,
    pub compile_: DyadPtr,
    /// `type_mint.contents_key(at, b)`'s node; stand-in for #668.
    pub(crate) contents_key: DyadPtr,
    /// `type_mint.named(found, line)`'s node; stand-in for #902.
    pub(crate) named: DyadPtr,
    /// `rational_number`, the numeric literal's type.
    pub rational: DyadPtr,
    /// The text type; inert in the seed.
    pub string_: DyadPtr,
    /// `«`, the token that builds a string; it reads its own extent.
    pub quote_: DyadPtr,
    /// The reader that turns a quote into the recognizer `:=` declares as a spelling.
    pub regex_: DyadPtr,
    /// The prose node a statement-level `#` builds; invisible to value flow.
    pub comment_: DyadPtr,
    /// `#`, the token that builds a comment; it reads its own extent.
    pub hash_: DyadPtr,
    pub construct_: DyadPtr,
    /// `p.x` over a record's storage: a place read through two bindings.
    pub field_: DyadPtr,
    pub deref_: DyadPtr,
    /// `&`, the type of the node its parse builds.
    pub amp_: DyadPtr,
    /// The address node no `&` was written for.
    pub addr_: DyadPtr,
    pub alloc_: DyadPtr,
    /// The gate word in a type position, `own @T ?`.
    pub own_: DyadPtr,
    pub move_: DyadPtr,
    pub free_: DyadPtr,
    pub defer_: DyadPtr,
    /// The type of an item of a scope's exit: a held name or an authored `defer`.
    pub exit_item: DyadPtr,
    /// The type of an `=`'s right side over a place that holds: built, then the displaced
    /// value freed.
    pub displace_: DyadPtr,
    /// The type of a call's argument the call holds: its value made or moved there, ended
    /// when the call returns.
    pub hold_: DyadPtr,
    /// The copy a place that holds its value takes of a value it would only borrow.
    pub copy_: DyadPtr,
    /// The attribute words; each is the type of the one instance a relation node points to.
    pub pub_: DyadPtr,
    pub mut_: DyadPtr,
    pub static_: DyadPtr,
    /// The type of every relation node, and the former `type_mint` keeps them under.
    pub relation: DyadPtr,
    /// `offset`, the attribute a type body's field takes its byte from, and the type of its
    /// instances, each holding its byte.
    pub offset: DyadPtr,
    /// `x is w` for an attribute word `w` over a value a tape holds, asked when the parse runs.
    pub asks_attribute: DyadPtr,
    pub asks_attribute_leaf: DyadPtr,
    /// `[byte, gates, marked, op, output_type]`: the attribute words over a type known only when
    /// the line runs, or over any type where `offset`'s byte is known only then, giving that type
    /// with them among its attributes then.
    pub marks_at_run: DyadPtr,
    /// Its node is the trace of the load; running it does nothing.
    pub import_: DyadPtr,
    pub file: DyadPtr,
    pub extern_: DyadPtr,
    /// The scope every file the start reads stands in, whose names no program sees.
    pub start_scope: DyadPtr,
    /// The cell type.
    pub dyad_: DyadPtr,
    pub binding_: DyadPtr,
    /// `.:`, the raw read.
    pub raw_read_: DyadPtr,
    /// `:`, the finder.
    pub finder_: DyadPtr,
    /// `?`, the one unknown.
    pub unknown: DyadPtr,
    /// The type of the node a fresh spelling lexes to, holding the spelling.
    pub unknown_name: DyadPtr,
    pub tape: tape::TapeIds,
    pub hashmap: hashmap::HashmapIds,
    pub type_mint: Cell<type_mint::Members>,
    /// The section each file the seed carries was read into, whose names live for the run.
    pub carried: carried::Sections,
    /// The operations written in Logos, each with the native version whose name it took.
    pub written: Cell<written::Written>,
    pub(crate) instructions: instruction::Instructions,
    pub(crate) cranelift: DyadPtr,
    pub held_type: held_type::HeldTypeIds,
    /// The first word of a type written as a value, never spelled.
    pub type_value: DyadPtr,
    pub this: this::ThisIds,
    pub place: place::PlaceIds,
    pub lex: lex::LexIds,
    pub print: print::PrintIds,
    pub inline: inline::InlineIds,
    pub macro_: DyadPtr,
    pub error: Cell<error::ErrorIds>,
    /// The `parse` every word built in Rust shares on the tape written in Logos; null until
    /// identities/parse_tape.logos is read.
    pub parse_in_rust: Cell<DyadPtr>,
    /// What gives Rust the word before a place on that tape; null as `parse_in_rust` is.
    pub word_before: Cell<DyadPtr>,
    pub abort: abort::AbortIds,
    pub union: union::UnionIds,
    pub slots: slots::SlotIds,
    pub start: start::StartIds,
    pub try_: try_mod::TryIds,
    pub catch: catch::CatchIds,
    pub run_body: run_body::RunBodyIds,
    pub by_copy: by_copy::ByCopyIds,
    pub here: here::HereIds,
    pub dyad_place: dyad_place::DyadPlaceIds,
    pub waiting: waiting::WaitingIds,
    pub unwritten: unwritten::UnwrittenIds,
    pub ran: ran::RanIds,
    pub element: array::ElementIds,
    /// The identity of the cell a `[` lands, as `scope` is a `(`'s.
    pub square_brackets: DyadPtr,
    /// `array` of `dyad@`; a sequence's expression list lives behind one, never inline.
    pub array_: DyadPtr,
    pub callable_: DyadPtr,
    pub convention_: DyadPtr,
    /// The Rust-shim convention, `fn(&mut Runtime, node)`.
    pub conv_seed_native: DyadPtr,
    /// The compiled-artifact convention, `(argv, argc)` over i64 containers.
    pub conv_container: DyadPtr,
    /// The constructor convention, one `ConstructFn` signature for every identity.
    pub conv_seed_parse: DyadPtr,
    /// The constructor a record type whose body fills no `parse` runs, `type`'s derived one.
    pub derived_parse: DyadPtr,
    /// The constructor a function's signature gives its values: the call.
    pub call_parse: DyadPtr,
    pub open_: DyadPtr,
    pub close_: DyadPtr,
    pub open_sq_: DyadPtr,
    pub close_sq_: DyadPtr,
    pub open_curly_: DyadPtr,
    pub close_curly_: DyadPtr,
    pub sep_: DyadPtr,
    pub left_: DyadPtr,
    pub right_: DyadPtr,
    pub arrow_: DyadPtr,
    pub else_: DyadPtr,
    pub in_: DyadPtr,
    /// `is`, which the word to its right takes (›`x is c` is membership‹ [[R281]]).
    pub is_: DyadPtr,
    pub of_: DyadPtr,
    pub dotdot_: DyadPtr,
    pub dot_: DyadPtr,
    pub at_: DyadPtr,
    /// The constructor leaf every pointer type carries: a written conversion, `@i32 &a`.
    pub pointer_ctor: DyadPtr,
    pub ops: ops::OpLeaves,
    pub lower: LowerTable,
}

impl Core {
    /// The core, and each file the seed carries read into it.
    ///
    /// # Errors
    /// The report of the first carried file the start refuses.
    pub fn build(store: &mut Store, trie: &mut RegexTrie) -> Result<Core, String> {
        let core = Self::before_carried(store, trie);
        carried::read_all(store, trie, &core)?;
        Ok(core)
    }

    /// The core as it stands before the start reads the files the seed carries.
    fn before_carried(store: &mut Store, trie: &mut RegexTrie) -> Core {
        // Foundations first; everything below references them.
        let type_ = type_mod::register_root(store);
        let scope_ = scope::register(store, type_);
        let root_scope = scope::mint(store, scope_, std::ptr::null_mut(), 0, 0);
        // `binding` and `string` are minted before the first declaration, which needs
        // both; their own definitions are filled in below.
        let binding_ = store.alloc_leaf(type_);
        let string_ = store.alloc_leaf(type_);
        let fn_type = fn_mod::register(store, type_);

        let mut cx = Cx {
            store,
            trie,
            type_,
            fn_type,
            root_scope,
            binding_,
            string_,
            unknown: std::ptr::null_mut(),
            pointer_ctor: std::ptr::null_mut(),
            derived_parse: std::ptr::null_mut(),
            natives: Vec::new(),
            metas: BTreeMap::new(),
            extents: BTreeMap::new(),
            choosers: BTreeMap::new(),
            placings: BTreeMap::new(),
            holdings: BTreeMap::new(),
            lower: HashMap::new(),
        };
        let mut numtypes: [DyadPtr; 10] = [std::ptr::null_mut(); 10];
        for &(spelling, nt) in &[
            ("i8", NumType::I8),
            ("i16", NumType::I16),
            ("i32", NumType::I32),
            ("i64", NumType::I64),
            ("u8", NumType::U8),
            ("u16", NumType::U16),
            ("u32", NumType::U32),
            ("u64", NumType::U64),
            ("f32", NumType::F32),
            ("f64", NumType::F64),
        ] {
            numtypes[nt as usize] = numtype::register_type(&mut cx, spelling, nt);
        }
        let i32_ = numtypes[NumType::I32 as usize];
        let void = numtype::register_void(&mut cx);
        let bool_ = bool_mod::register(&mut cx);
        let (direction, left_, right_) = direction::register(&mut cx);
        let rational = rational::register(&mut cx);
        // Before the operators: their records name operands with string nodes.
        let quote_ = string::register(&mut cx);
        let (comment_, hash_) = comment::register(&mut cx);
        let regex_ = regex_mod::register(&mut cx);
        // After `string`, before anything executable.
        let callables = callable::register(&mut cx);
        let derived_parse = callable::mint(
            cx.store,
            callables.callable,
            crate::parse::derived_parse as ConstructFn as usize,
            callables.seed_parse,
        );
        cx.derived_parse = derived_parse;
        let call_parse = callable::mint(
            cx.store,
            callables.callable,
            crate::parse::call_parse as ConstructFn as usize,
            callables.seed_parse,
        );
        // The single-native leaves (`and`, `convert`, …) are patched in below.
        let mut op_leaves = ops::register(&mut cx, &callables);
        let array_ = array::register(&mut cx);
        let record = meta::value_type_record(cx.store, meta::TYPEREC_TAG);
        // SAFETY: `type_` was minted above with a null value nothing has read.
        unsafe {
            dyad::set_head(type_, record);
        }
        // The root's spelling and constructor come with `type_mod::register_syntax` below.
        let record = meta::operand_record(
            &mut cx,
            meta::TUPLE_TAG,
            meta::prec::READER,
            Assoc::Left,
            &["exprs", "op"],
            &["exprs"],
        );
        // SAFETY: `scope_` was minted above and nothing has read its value yet; the record names
        // `exprs`.
        unsafe {
            dyad::set_head(scope_, record);
            meta::install_hands_on(scope_, &[], &["exprs"]);
            meta::keep_node_words(scope_, scope::SLOTS);
            meta::keep_extent(scope_, meta::NODE_ADDRESS);
        }
        let (assign, rank_write) = assign::register(&mut cx);
        // No spelling: the parser builds conversions from the `T(value)` call surface.
        let (convert, convert_leaf) = convert::register(&mut cx, &callables);
        op_leaves.convert_ = convert_leaf;
        let (checked_convert, checked_convert_leaf) =
            convert::register_checked(&mut cx, &callables);
        let binary::BinaryIds {
            plus,
            minus,
            negate,
            times,
            div: div_,
            rem: rem_,
            lt,
            gt,
            eq,
            le,
            ge,
            ne,
            and_,
            or_,
        } = binary::register_all(&mut cx);
        let mut numbers = [rational; 11];
        numbers[..numtypes.len()].copy_from_slice(&numtypes);
        let instructions = instruction::register(
            &mut cx,
            type_,
            array_,
            numbers,
            bool_,
            &op_leaves,
            [plus, minus, times, div_, rem_, lt, gt, le, ge, eq, ne],
        );
        let cranelift = cranelift::register(&mut cx);
        let (not_, not_leaf) = not::register(&mut cx, &callables);
        op_leaves.not_ = not_leaf;
        let (subset, subset_leaf) = subset::register(&mut cx, &callables);
        op_leaves.subset_ = subset_leaf;
        let is_ = membership::register(&mut cx);
        let (if_, if_leaf, else_) = if_mod::register(&mut cx, &callables);
        op_leaves.if_ = if_leaf;
        let (while_, while_leaf) = while_mod::register(&mut cx, &callables);
        op_leaves.while_ = while_leaf;
        let (for_, for_leaf, in_, dotdot_) = for_mod::register(&mut cx, &callables);
        op_leaves.for_ = for_leaf;
        let arrow_ = fn_mod::register_syntax(&mut cx);
        // No spelling: it resolves after `.` on an fn-typed value.
        let (compile_, compile_leaf) = fn_mod::register_compile(&mut cx, &callables);
        op_leaves.compile_ = compile_leaf;
        let [(contents_key, contents_key_leaf), (named, named_leaf)] =
            type_mint::register(&mut cx, &callables);
        op_leaves.contents_key_ = contents_key_leaf;
        op_leaves.named_ = named_leaf;
        let (open_, close_) = paren::register(&mut cx);
        let (return_, return_leaf) = return_mod::register(&mut cx, &callables);
        op_leaves.return_ = return_leaf;
        let (declare_, declare_leaf, declare_binding) = declare::register(&mut cx, &callables);
        op_leaves.declare_ = declare_leaf;
        let gate::GateIds {
            words: [pub_, mut_, static_, lossy],
            offset,
            relation,
            asks: asks_attribute,
            asks_leaf: asks_attribute_leaf,
            marks_at_run,
            marks_at_run_leaf,
        } = gate::register(&mut cx, &callables);
        op_leaves.marks_at_run_ = marks_at_run_leaf;
        // SAFETY: `relation` is the type `gate::register` gave, and `pub_` an attribute word.
        let pub_gates = unsafe { gate::early_gates(cx.store, relation, &[pub_]) };
        let (import_, import_leaf) = import::register(&mut cx, &callables);
        op_leaves.import_ = import_leaf;
        let file = file::register(&mut cx);
        let (extern_, start_scope) = extern_mod::register(&mut cx, scope_);
        let dyad_ = dyad::register(&mut cx);
        let (raw_read_, finder_) = colon::register(&mut cx);
        let unknown = hole::register(&mut cx);
        cx.unknown = unknown;
        let sep_ = type_mod::register_syntax(&mut cx);
        let logos = logos::register(&mut cx);
        let version = version::register(&mut cx);
        let unknown_name = fresh::register(&mut cx);
        let instance::InstanceIds {
            construct: construct_,
            construct_leaf,
            field: field_,
            dot: dot_,
            square_brackets,
            open_sq: open_sq_,
            close_sq: close_sq_,
            open_curly: open_curly_,
            close_curly: close_curly_,
        } = instance::register(&mut cx, &callables);
        op_leaves.construct_ = construct_leaf;
        let pointer::PointerIds {
            deref: deref_,
            amp: amp_,
            addr: addr_,
            deref_leaf,
            addr_leaf,
            at: at_,
            convert_ctor: pointer_ctor,
        } = pointer::register(&mut cx, &callables);
        op_leaves.deref_ = deref_leaf;
        op_leaves.addr_ = addr_leaf;
        // After pointers: the owning pointer is an `@T`.
        let dm = drop_model::register(&mut cx, &callables);
        op_leaves.alloc_ = dm.alloc_leaf;
        op_leaves.move_ = dm.move_leaf;
        op_leaves.free_ = dm.free_leaf;
        op_leaves.held_free_ = dm.held_free_leaf;
        op_leaves.instance_free_ = dm.instance_free_leaf;
        op_leaves.field_free_ = dm.field_free_leaf;
        op_leaves.value_release_ = dm.value_release_leaf;
        op_leaves.teardown_ = dm.teardown_leaf;
        op_leaves.defer_ = dm.defer_leaf;
        op_leaves.displace_ = dm.displace_leaf;
        op_leaves.hold_ = dm.hold_leaf;
        let (alloc_, own_, move_, free_, defer_, exit_item, displace_, hold_, of_) = (
            dm.alloc_,
            dm.own_,
            dm.move_,
            dm.free_,
            dm.defer_,
            dm.exit_item,
            dm.displace_,
            dm.hold_,
            dm.of_,
        );
        let tape = tape::register(&mut cx, &callables, scope_, void, pub_gates);
        let hashmap = hashmap::register(&mut cx, &callables);
        let held_type = held_type::register(&mut cx, &callables);
        let type_value = type_value::register(&mut cx);
        let this = this::register(&mut cx, &callables);
        let place = place::register(&mut cx, &callables);
        let lex = lex::register(&mut cx, &callables);
        let print = print::register(&mut cx, &callables);
        let inline = inline::register(&mut cx, &callables);
        let macro_ = macro_mod::register(&mut cx);
        let error = error::register(&mut cx, &callables);
        let abort = abort::register(&mut cx, &callables);
        let union = union::register(&mut cx, &callables);
        let slots = slots::register(&mut cx, &callables);
        let start = start::register(&mut cx, &callables);
        let try_ = try_mod::register(&mut cx, &callables);
        let catch = catch::register(&mut cx, &callables);
        let run_body = run_body::register(&mut cx);
        let by_copy = by_copy::register(&mut cx, &callables);
        let (copy_, copy_leaf) = copy::register(&mut cx, &callables);
        op_leaves.copy_ = copy_leaf;
        let here = here::register(&mut cx, &callables);
        let dyad_place = dyad_place::register(&mut cx, &callables);
        let waiting = waiting::register(&mut cx, &callables);
        let unwritten = unwritten::register(&mut cx, &callables);
        let ran = ran::register(&mut cx, &callables);
        let element = array::register_element(&mut cx, &callables);
        // Last: the `binding` type's fields are `@dyad` places, so it waits for `dyad` and `@`.
        binding::register_type(
            &mut cx,
            scope_,
            dyad_,
            numtypes[NumType::F64 as usize],
            numtypes[NumType::U64 as usize],
            pub_gates,
        );
        op_leaves.scope_ = scope::register_exec(&mut cx, scope_, &callables);

        // Every constructor, extent reader, chooser, placing and holding moves onto a callable leaf
        // in its record; the tables drop before any parsing runs.
        let Cx {
            store, trie, natives, metas, extents, choosers, placings, holdings, lower, ..
        } = cx;
        // SAFETY: every key in `metas`, `extents`, `choosers`, `placings` and `holdings` has its
        // record built, and each entry is a `ConstructFn`, an `ExtentFn`, a `ChooseFn`, a `PlaceFn`
        // or a `HoldFn`.
        unsafe {
            for (&id, &construct) in &metas {
                let leaf = callable::mint(
                    store,
                    callables.callable,
                    construct as usize,
                    callables.seed_parse,
                );
                meta::install_constructor(id, leaf);
            }
            for (&id, &extent) in &extents {
                let leaf = callable::mint(
                    store,
                    callables.callable,
                    extent as usize,
                    callables.seed_extent,
                );
                meta::install_extent(id, leaf);
            }
            for (&id, &choose) in &choosers {
                let leaf = callable::mint(
                    store,
                    callables.callable,
                    choose as usize,
                    callables.seed_choose,
                );
                meta::install_chooser(id, leaf);
            }
            for (&id, &placing) in &placings {
                let leaf = callable::mint(
                    store,
                    callables.callable,
                    placing as usize,
                    callables.seed_place,
                );
                meta::install_placing(id, leaf);
            }
            for (&id, &holding) in &holdings {
                let leaf = callable::mint(
                    store,
                    callables.callable,
                    holding as usize,
                    callables.seed_hold,
                );
                meta::install_holding(id, leaf);
            }
        }
        drop(metas);
        drop(extents);
        drop(choosers);
        drop(placings);
        drop(holdings);
        let core = Core {
            type_,
            logos,
            version,
            scope: scope_,
            array_,
            root_scope,
            fn_type,
            i32_,
            numtypes,
            lossy,
            bool_,
            direction,
            void_: void,
            assign,
            rank_write,
            convert,
            checked_convert,
            checked_convert_leaf,
            plus,
            minus,
            negate,
            times,
            div_,
            rem_,
            lt,
            gt,
            eq,
            le,
            ge,
            ne,
            and_,
            or_,
            not_,
            subset,
            if_,
            while_,
            for_,
            return_,
            declare_,
            declare_binding,
            compile_,
            contents_key,
            named,
            rational,
            string_,
            quote_,
            regex_,
            comment_,
            hash_,
            construct_,
            field_,
            deref_,
            amp_,
            addr_,
            alloc_,
            own_,
            move_,
            free_,
            defer_,
            exit_item,
            displace_,
            hold_,
            copy_,
            pub_,
            mut_,
            static_,
            relation,
            offset,
            asks_attribute,
            asks_attribute_leaf,
            marks_at_run,
            import_,
            file,
            extern_,
            start_scope,
            dyad_,
            binding_,
            raw_read_,
            finder_,
            unknown,
            unknown_name,
            tape,
            hashmap,
            type_mint: Cell::new(type_mint::Members::unread()),
            carried: carried::unread(),
            written: Cell::new(written::unread()),
            instructions,
            cranelift,
            held_type,
            type_value,
            this,
            place,
            lex,
            print,
            inline,
            macro_,
            error: Cell::new(error),
            parse_in_rust: Cell::new(std::ptr::null_mut()),
            word_before: Cell::new(std::ptr::null_mut()),
            abort,
            union,
            slots,
            start,
            try_,
            catch,
            run_body,
            by_copy,
            here,
            dyad_place,
            waiting,
            unwritten,
            ran,
            element,
            square_brackets,
            callable_: callables.callable,
            convention_: callables.convention,
            conv_seed_native: callables.seed_native,
            conv_container: callables.container_i64,
            conv_seed_parse: callables.seed_parse,
            derived_parse,
            call_parse,
            open_,
            close_,
            open_sq_,
            close_sq_,
            open_curly_,
            close_curly_,
            sep_,
            left_,
            right_,
            arrow_,
            else_,
            in_,
            is_,
            of_,
            dotdot_,
            dot_,
            at_,
            pointer_ctor,
            ops: op_leaves,
            lower,
        };
        core.error.set(error::native(store, &core));
        for native in &natives {
            // SAFETY: `Cx::declare_fields` made `native`, and nothing has built it since.
            unsafe { carried::root_parser(store, trie, &core).build_native(native) }
                .expect("the fields Rust declares are laid out, each of a type that has a width");
        }
        core
    }

    /// The native version whose name the operation `written`, written in Logos, took; `None` for
    /// any other identity, null among them.
    pub(crate) fn native_of(&self, written: DyadPtr) -> Option<DyadPtr> {
        let replaced = self.written.get();
        let found = replaced.iter().find(|r| !written.is_null() && r.written == written);
        found.map(|r| r.native)
    }

    /// Each opener with the closer that ends its bracket: `( )`, `[ ]` and `{ }`, one mechanism
    /// under three names (›Brackets divide by role‹ [[R204]]).
    pub fn brackets(&self) -> [(DyadPtr, DyadPtr); 3] {
        [
            (self.open_, self.close_),
            (self.open_sq_, self.close_sq_),
            (self.open_curly_, self.close_curly_),
        ]
    }

    pub fn is_bracket(&self, id: DyadPtr) -> bool {
        self.brackets().into_iter().any(|(open, close)| id == open || id == close)
    }

    /// A binding yields the dyad it names, and a value an attribute word gave the value it marks,
    /// whose attributes its type alone carries (›A type's attributes are one relation node, its
    /// type: `x := mut i32 5`; the binding holds none‹ [[R381]]), where a path reached that value
    /// too; anything else passes through.
    ///
    /// # Safety
    /// `p` must be null or a valid dyad from the store.
    pub unsafe fn through(&self, p: DyadPtr) -> DyadPtr {
        binding::unmarked(self, p).0
    }

    /// What one read of `p` asks, its `node` what [`Core::through`] gives, with its storage at the
    /// walk's end.
    ///
    /// # Safety
    /// As [`Core::through`].
    #[inline]
    pub(crate) unsafe fn denoted(&self, p: DyadPtr) -> binding::Denoted {
        binding::denoted_unmarked(self, p)
    }

    /// Whether `p` holds nothing yet, under every binding, mark and path that leads to it: a node
    /// a path reached over `a := pub type` is that field's hole (›Reading a path runs nothing‹
    /// [[R273]]).
    ///
    /// # Safety
    /// `p` must be null or a valid dyad from the store.
    pub unsafe fn holds_nothing(&self, mut p: DyadPtr) -> bool {
        loop {
            let next = self.through(p);
            if next == p {
                return self.is_hole(p);
            }
            p = next;
        }
    }

    /// The frame a storage node's bytes lie in, with its offset: a binding laid out in
    /// the program frame or a call frame. `None` for a definition, a field's binding, a
    /// literal, a node.
    ///
    /// # Safety
    /// `p` must be null or a valid dyad from the store.
    pub(crate) unsafe fn frame_of(&self, p: DyadPtr) -> Option<(binding::Frame, usize)> {
        binding::storage_of(self, p).map(|at| (at.frame, at.offset))
    }

    /// Whether `p` is storage: bytes reached through a binding, never a value word.
    ///
    /// # Safety
    /// As `frame_of`.
    pub(crate) unsafe fn is_storage(&self, p: DyadPtr) -> bool {
        self.denoted(p).storage.is_some()
    }

    /// The type a storage node's bytes are read by; `None` for what is not storage.
    ///
    /// # Safety
    /// As `frame_of`.
    pub(crate) unsafe fn storage_type(&self, p: DyadPtr) -> Option<DyadPtr> {
        self.denoted(p).storage.map(|at| at.ty)
    }

    /// The field's binding when `p` is a `field` place over a binding's own record, the
    /// `x.:f` read; `None` for any other node.
    ///
    /// # Safety
    /// As `frame_of`.
    pub(crate) unsafe fn binding_field_of(&self, p: DyadPtr) -> Option<DyadPtr> {
        if p.is_null() || dyad::ty(p) != self.field_ {
            return None;
        }
        let (record, field) = instance::field_parts(p);
        (self.type_of(record) == self.binding_).then_some(field)
    }

    /// `x`'s binding when `p` is an `x.:f` read; `None` for any other node, a field read of a
    /// value of type `binding` included.
    ///
    /// # Safety
    /// As `frame_of`.
    pub(crate) unsafe fn binding_read_of(&self, p: DyadPtr) -> Option<DyadPtr> {
        self.binding_field_of(p)?;
        let (record, _) = instance::field_parts(p);
        if dyad::ty(record) != self.binding_ {
            return None;
        }
        let over = Binding::read(record).over;
        (!over.is_null()).then_some(over)
    }

    /// The type of what a reduced operand denotes: its storage's declared type, or the
    /// type slot of the dyad it names or is.
    ///
    /// # Safety
    /// `p` must be null or a valid dyad from the store.
    pub unsafe fn type_of(&self, p: DyadPtr) -> DyadPtr {
        let at = self.denoted(p);
        match at.storage {
            _ if at.node.is_null() => at.node,
            Some(storage) => storage.ty,
            None => self.logos_of(at.node),
        }
    }

    /// The type a node presents: a hole's or a field node's held type, a relation node over an
    /// identity the one that identity presents, `type` for `mut i32` (›A type's attributes are one
    /// relation node, its type: `x := mut i32 5`; the binding holds none‹ [[R381]]), else its type
    /// word.
    ///
    /// # Safety
    /// `p` must be a valid dyad from the store.
    pub(crate) unsafe fn logos_of(&self, p: DyadPtr) -> DyadPtr {
        if dyad::ty(p) == self.unknown {
            hole::type_in(p)
        } else if gate::is_node(p) && read::read_kind(self, p) == read::Read::Identity {
            self.logos_of(gate::under(p))
        } else {
            dyad::ty(p)
        }
    }

    /// Whether `p` is a `T ?` hole or a field node, a `?` holding its type.
    ///
    /// # Safety
    /// `p` must be null or a valid dyad from the store.
    pub(crate) unsafe fn is_hole(&self, p: DyadPtr) -> bool {
        hole::is_hole(self.unknown, p)
    }

    /// Whether `id` is `.` or `:`, the reads whose right side is a member's or a word's spelling,
    /// read as written and never resolved where it stands.
    pub(crate) fn reads_member(&self, id: Option<DyadPtr>) -> bool {
        id.is_some_and(|id| id == self.dot_ || id == self.finder_)
    }
}

/// The build context each identity registers itself into.
pub(crate) struct Cx<'a> {
    store: &'a mut Store,
    trie: &'a mut RegexTrie,
    type_: DyadPtr,
    fn_type: DyadPtr,
    root_scope: DyadPtr,
    /// Minted first: every declaration allocates a binding dyad of this type.
    binding_: DyadPtr,
    /// Minted before any declaration: every binding's name is a string node.
    string_: DyadPtr,
    /// `?`, the type of every hole and field node; null until `hole::register`.
    unknown: DyadPtr,
    /// The constructor leaf every pointer type carries; null until `pointer::register`.
    pointer_ctor: DyadPtr,
    /// `Core::derived_parse`; null until the callables are registered.
    derived_parse: DyadPtr,
    /// The types whose fields Rust declares, each built once the core stands.
    natives: Vec<type_mod::Native>,
    /// Ordered by address, so the leaves are minted in one order wherever the arena lies, and
    /// two starts lay out one graph (›The seed carries its start graph inside its binary‹ [[R386]]).
    metas: BTreeMap<DyadPtr, ConstructFn>,
    extents: BTreeMap<DyadPtr, crate::parse::ExtentFn>,
    choosers: BTreeMap<DyadPtr, mint::ChooseFn>,
    placings: BTreeMap<DyadPtr, place::PlaceFn>,
    holdings: BTreeMap<DyadPtr, drop_model::HoldFn>,
    lower: LowerTable,
}

impl Cx<'_> {
    /// Declare `spelling` at the root scope; returns the name's binding.
    pub(crate) fn declare(&mut self, spelling: &str, id: DyadPtr) -> DyadPtr {
        let root = self.root_scope;
        self.declare_in(root, spelling, id)
    }

    /// A native record type's field names live in the type's own scope. The
    /// spelling enters the index as a literal key, as a declared name does.
    pub(crate) fn declare_in(&mut self, scope: DyadPtr, spelling: &str, id: DyadPtr) -> DyadPtr {
        self.enter(scope, spelling, false, id)
    }

    /// Declares the `fields` of `ty`, each a name and its type with its gates, in a scope of their
    /// own, which it gives. `ty` gets a record with nothing in it, which
    /// [`crate::parse::Parser::build_native`] fills.
    fn declare_fields(
        &mut self,
        ty: DyadPtr,
        scope_ty: DyadPtr,
        fields: &[(&str, DyadPtr)],
    ) -> DyadPtr {
        let null = std::ptr::null_mut();
        let scope = scope::mint(self.store, scope_ty, null, 0, 0);
        let mut bindings = Vec::with_capacity(fields.len());
        for &(name, gated) in fields {
            let field = hole::build(self.store, self.unknown, gated, null);
            bindings.push(self.declare_in(scope, name, field));
        }
        let record = meta::record_layout(
            self.store,
            null,
            null,
            null,
            meta::UNBUILT,
            null,
            meta::prec::APPLY,
            Assoc::Left,
            self.derived_parse,
        );
        // SAFETY: `ty` is a type node its register minted with no record.
        unsafe { dyad::set_head(ty, record) };
        self.natives.push(type_mod::Native { ty, scope, bindings });
        scope
    }

    /// Declare `pattern` at the root scope, entered as the recognizer it is.
    pub(crate) fn declare_pattern(&mut self, pattern: &str, id: DyadPtr) -> DyadPtr {
        let root = self.root_scope;
        self.enter(root, pattern, true, id)
    }

    fn enter(&mut self, scope: DyadPtr, spelling: &str, pattern: bool, id: DyadPtr) -> DyadPtr {
        let name = string::build_text(self.store, self.string_, spelling.as_bytes());
        let rec = Binding { pattern, ..Binding::new(id, scope, name) };
        let binding = Binding::alloc(self.store, self.binding_, rec);
        self.trie.insert(&rec.key(spelling), scope, binding).expect("the start's patterns compile");
        binding
    }
}

/// The one infix constructor over a file's `build` fn: the two operands flanking the
/// cursor, read by the parser's `$operands`, `binary_operands` where none is named. With none
/// (an extender that opened fresh) it declines, and the operator shifts as a pending token.
macro_rules! infix_construct {
    ($build:path) => {
        $crate::identities::infix_construct!($build, binary_operands)
    };
    ($build:path, $operands:ident) => {{
        fn construct(
            p: &mut crate::parse::Parser,
            id: crate::dyad::DyadPtr,
            tape: &mut crate::parse::ParsingTape,
        ) -> Result<crate::parse::Constructed, crate::parse::ParseError> {
            let Some((lhs, rhs)) = p.$operands(tape)? else {
                return Ok(crate::parse::Constructed::Decline);
            };
            let types = p.types();
            let node = crate::identities::group::apply(p.store(), &types, id, lhs, rhs, $build)?;
            // SAFETY: `node` was just built over reduced dyads.
            let node = unsafe { crate::identities::rational::slotted(p, node) };
            p.reduce_infix(tape, node, (lhs, rhs))?;
            Ok(crate::parse::Constructed::Placed)
        }
        construct as crate::parse::ConstructFn
    }};
}
pub(crate) use infix_construct;

/// The end of a scope every line of which completed: exposed so the binary can end the
/// REPL's session.
///
/// # Safety
/// `scope` must be a scope node from the store, its places in the frame `rt` runs.
pub unsafe fn run_scope_exit(
    rt: &mut crate::run::Runtime,
    scope: DyadPtr,
) -> Result<(), crate::run::RunError> {
    scope::run_exit(rt, scope, usize::MAX)
}

/// How many lines a scope's `dyads` hold: what a REPL line that fails gives back.
///
/// # Safety
/// `scope` must be a scope node from the store.
pub unsafe fn scope_lines(scope: DyadPtr) -> usize {
    scope::exprs_of(scope).map_or(0, <[_]>::len)
}

/// The scope keeps its first `kept` lines, so a failed REPL line leaves none in the session.
///
/// # Safety
/// `scope` must be a scope node from the store.
pub unsafe fn keep_scope_lines(scope: DyadPtr, kept: usize) {
    let lines = scope::exprs_array(scope);
    if !lines.is_null() {
        array::truncate(lines, kept);
    }
}

/// # Safety
/// `node.value` must point at an operand record of at least two `dyad@` fields.
pub(crate) unsafe fn operands(node: DyadPtr) -> (DyadPtr, DyadPtr) {
    let p = dyad::value(node) as *const DyadPtr;
    (*p, *p.add(1))
}

/// What a numeric operator's operand is, for type resolution.
pub(crate) enum Operand {
    Concrete(NumType),
    /// An uncommitted literal; it molds to context.
    Literal,
    /// Carries the pointee type; pointer types compare by pointee, never by node.
    Pointer(DyadPtr),
    NonNumeric,
}

/// An uncommitted literal molds to context; anything else is the type it gives back.
///
/// # Safety
/// `node` must be a valid dyad from the store.
pub(crate) unsafe fn operand_of(types: &Core, node: DyadPtr) -> Operand {
    if dyad::ty(types.through(node)) == types.rational {
        return Operand::Literal;
    }
    operand_of_type(types, read::output_type(types, node))
}

/// A value of type `t` as an operand: a rational holds a run-time rational, which no machine
/// type takes silently, a `bool` is no number, and a bracket parameter's container (`t` null)
/// is none either.
///
/// # Safety
/// `t` must be null or a type node from the store.
unsafe fn operand_of_type(types: &Core, t: DyadPtr) -> Operand {
    if t.is_null() || t == types.rational {
        Operand::NonNumeric
    } else if numtype::is_pointer_type(t) {
        Operand::Pointer(numtype::pointee_of(t))
    } else if is_numtype_node(types, t) {
        Operand::Concrete(numtype::of_type_node(t))
    } else {
        Operand::NonNumeric
    }
}

/// The number type two operands of `a` and `b` meet in: the one the other lies inside.
///
/// # Safety
/// `types` holds the number type nodes.
unsafe fn joint(types: &Core, a: NumType, b: NumType) -> Result<NumType, ParseError> {
    let node = |nt: NumType| types.numtypes[nt as usize];
    if subset::includes(types, node(a), node(b)) == Some(true) {
        Ok(b)
    } else if subset::includes(types, node(b), node(a)) == Some(true) {
        Ok(a)
    } else {
        Err(ParseError::NumberMayLose)
    }
}

/// Two number types meet in the one the other lies inside, the other operand converted; a
/// literal lands in the other operand's type, two literals in `i32`.
///
/// # Safety
/// `lhs`/`rhs` are valid dyads from the store.
pub(crate) unsafe fn resolve_binary(
    store: &mut Store,
    types: &Core,
    lhs: DyadPtr,
    rhs: DyadPtr,
) -> Result<([DyadPtr; 2], NumType), ParseError> {
    let a = operand_of(types, lhs);
    let b = operand_of(types, rhs);
    let nt = match (&a, &b) {
        // A pointer step is built before this; any other pointer operand is refused.
        (Operand::Pointer(_), _) | (_, Operand::Pointer(_)) => {
            return Err(ParseError::UnsupportedOperands)
        }
        (Operand::NonNumeric, _) | (_, Operand::NonNumeric) => {
            return Err(ParseError::UnsupportedOperands)
        }
        (Operand::Concrete(x), Operand::Concrete(y)) => joint(types, *x, *y)?,
        (Operand::Concrete(x), Operand::Literal) | (Operand::Literal, Operand::Concrete(x)) => *x,
        (Operand::Literal, Operand::Literal) => NumType::I32,
    };
    let type_node = types.numtypes[nt as usize];
    let lhs = land(store, types, lhs, type_node)?;
    let rhs = land(store, types, rhs, type_node)?;
    Ok(([lhs, rhs], nt))
}

/// What lands in a place of type `ty`: a tape's cell or line as `ty` takes it when the parse runs
/// ([`tape::build_cell_into`]), the value itself where its type is `ty`, a plain number
/// converted exactly, a value whose type lies inside `ty` under the conversion node a written
/// `ty (value)` builds, and a number of a type gated `lossy` into a number type `ty` with loss;
/// anything else is refused where it is written. An `if` lands each arm,
/// so arms of two types meet in `ty`, and a block its last line; a line held for the run gives
/// a `dyad` there, read through at `ty` (›A type known only when the program runs still works;
/// what needs it is parsed when its line runs‹ [[R377]]), and a `?` written in place of code
/// gives a value of `ty`. A type no place can have takes the value as it stands. DESIGN ›A
/// type's `parse` decides what converts into it; unwritten, a value converts only into a type
/// that holds it exactly‹, ›`if` reads its own right side‹.
///
/// # Safety
/// `value` must be a reduced dyad and `ty` null or a type node, both from the store.
pub(crate) unsafe fn land(
    store: &mut Store,
    types: &Core,
    value: DyadPtr,
    ty: DyadPtr,
) -> Result<DyadPtr, ParseError> {
    land_with(store, types, value, ty, Landing::default())
}

/// A value of `rational_number` lands in the number type `ty` as [`land`] lands it: each plain
/// number it gives, an `if`'s arms and a block's last line included, converts, and a rational
/// known only when the program runs is refused. Any other value stands as written, for the
/// reader to take or refuse by its own type.
///
/// # Safety
/// As [`land`].
pub(crate) unsafe fn land_rational(
    store: &mut Store,
    types: &Core,
    value: DyadPtr,
    ty: DyadPtr,
) -> Result<DyadPtr, ParseError> {
    if read::output_type(types, value) != types.rational {
        return Ok(value);
    }
    land(store, types, value, ty)
}

/// As [`land`]; with `lossy`, what `ty lossy (value)` gives, the `lossy` gate standing on the
/// value's cell: a number of any number type, a plain number or a rational value also converts
/// into the number type `ty`, losing what `ty` cannot hold.
///
/// # Safety
/// As [`land`].
pub(crate) unsafe fn land_as(
    store: &mut Store,
    types: &Core,
    value: DyadPtr,
    ty: DyadPtr,
    lossy: bool,
) -> Result<DyadPtr, ParseError> {
    let how = Landing { lossy, ..Landing::default() };
    land_with(store, types, value, ty, how)
}

/// As [`land_as`], for a `dyad` read landing in `ty` when the program runs: a float with no whole
/// number converted into an integer type stops the run there; stand-in for #452.
///
/// # Safety
/// As [`land`].
pub(crate) unsafe fn land_read(
    store: &mut Store,
    types: &Core,
    value: DyadPtr,
    ty: DyadPtr,
    lossy: bool,
) -> Result<DyadPtr, ParseError> {
    land_with(store, types, value, ty, Landing { lossy, at_run: true, ..Landing::default() })
}

/// As [`land`], into a place `holder` holds, which ends what it takes: a `dyad ?` place takes a
/// value that is no node in a new node of its own (›Holding is decided at the binding site,
/// parameters included‹ [[R61]]).
///
/// # Safety
/// As [`land`].
pub(crate) unsafe fn land_held(
    store: &mut Store,
    types: &Core,
    value: DyadPtr,
    ty: DyadPtr,
    holder: dyad_place::Holder,
) -> Result<DyadPtr, ParseError> {
    land_with(store, types, value, ty, Landing { holder, ..Landing::default() })
}

/// `value` landed where nothing says a type for it, and the type it then gives: a line held for
/// the run gives a `dyad`, and a part that gives a `dyad` beside one of a known type is read at
/// that type ([`flow::land_parts`]). `value` itself stands, its parts written over.
///
/// # Safety
/// `value` must be a reduced dyad from the store, parsed just now.
pub(crate) unsafe fn land_untyped(
    store: &mut Store,
    types: &Core,
    value: DyadPtr,
) -> Result<DyadPtr, ParseError> {
    waiting::lands_in(types, value, types.dyad_);
    match read::value_type(types, value) {
        Err(ParseError::ArmsDiffer) => {
            flow::land_parts(store, types, value)?;
            read::value_type(types, value)
        }
        given => given,
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct Landing {
    lossy: bool,
    holder: dyad_place::Holder,
    /// The value is a node only the run knows: a float converted into an integer type faults where
    /// it has no whole number, rather than being refused as a `T!` the place cannot hold.
    at_run: bool,
}

/// # Safety
/// As [`land`].
unsafe fn land_with(
    store: &mut Store,
    types: &Core,
    value: DyadPtr,
    ty: DyadPtr,
    how: Landing,
) -> Result<DyadPtr, ParseError> {
    // A conversion with loss converts what the line gives, which a cell's own landing never does.
    if !how.lossy {
        if let Some(into) = tape::build_cell_into(store, types, value, ty) {
            return Ok(into);
        }
    }
    let Some((ty, (place, _))) =
        read::type_under(types, ty).and_then(|t| Some((t, read::place_layout(types, t)?)))
    else {
        return Ok(value);
    };
    waiting::lands_in(types, value, types.dyad_);
    match read::value_type(types, value) {
        Ok(_) | Err(ParseError::ArmsDiffer | ParseError::UnwrittenValue) => {}
        Err(e) => return Err(e),
    }
    let mut landed = value;
    // The place says the type a `?` written in place of code gives; a `dyad` place takes the
    // value's own type, which nothing says yet.
    if place != read::Read::Container(types.dyad_) {
        flow::land_unwritten(types, &mut landed, ty);
    }
    let mut read_at_run = false;
    flow::rewrite_given(types, &mut landed, &mut |leaf| {
        let leaf = land_leaf(store, types, leaf, ty, place, how)?;
        read_at_run |= dyad_place::read_at_run(types, leaf);
        Ok(leaf)
    })?;
    if read_at_run {
        drop_model::settle(store, types, &mut landed)?;
    }
    read::value_type(types, landed)?;
    Ok(landed)
}

/// [`land`] at one position that gives the value.
///
/// # Safety
/// `value` must be a reduced dyad from the store; `ty` a type identity and `place` its layout.
unsafe fn land_leaf(
    store: &mut Store,
    types: &Core,
    value: DyadPtr,
    ty: DyadPtr,
    place: read::Read,
    how: Landing,
) -> Result<DyadPtr, ParseError> {
    let lossy = how.lossy || gate::is_lossy(types, value);
    if let Some(read) = dyad_place::read_through(store, types, value, ty, lossy) {
        return land_leaf(store, types, read, ty, place, Landing { lossy, ..how });
    }
    // A comptime name used here is its binding; the literal folds through it.
    let plain = types.through(value);
    let plain_number = dyad::ty(plain) == types.rational;
    let from = read::output_type(types, value);
    let fits = match place {
        read::Read::Scalar(nt) if plain_number => {
            // `bool` shares `i32`'s machine form, so the type decides.
            if !is_numtype_node(types, ty) {
                return Err(ParseError::UncomputableLiteral);
            }
            let bits =
                if lossy { rational::cast_to(plain, nt) } else { rational::mold_to(plain, nt) }
                    .ok_or(ParseError::UncomputableLiteral)?;
            return Ok(store.alloc_blob(ty, &bits.to_ne_bytes()[..nt.bytes()]));
        }
        read::Read::Scalar(_) => {
            let number = is_numtype_node(types, from) || from == types.rational;
            let converts = subset::includes(types, from, ty) == Some(true)
                || lossy && number && is_numtype_node(types, ty);
            if from != ty && converts {
                // The written conversion gives `ty!` here, which a place of `ty` cannot hold
                // (›A type's `parse` decides what converts into it; unwritten, a value converts
                // only into a type that holds it exactly‹ [[R155]]). Refused on a `try`'s right
                // too, where the `try` would read the `ty!`: stand-in for #159.
                if !how.at_run && convert::may_fail(types, from, ty) {
                    let place = message_type_name(types, gate::under(ty));
                    return Err(ParseError::UnwrittenWholeNumber(Box::new(place)));
                }
                return convert::build_convert(store, types, value, from, ty)
                    .map_err(ParseError::Run);
            }
            if from != ty && number && is_numtype_node(types, ty) {
                return Err(ParseError::NumberMayLose);
            }
            from == ty
        }
        read::Read::Pointer(_) => {
            let lands = subset::includes(types, from, ty) == Some(true);
            // Landed, the value is known by the place's type, so only this sees that its own type
            // owns no block an owner could copy or free.
            let owns = |t| drop_model::teardown_of_type(types, t) != drop_model::Teardown::Nothing;
            if lands && owns(ty) && !owns(from) {
                return Err(ParseError::NonOwningIntoOwning);
            }
            lands
        }
        read::Read::Container(t) if t == types.type_ => {
            // The box takes the node a `dyad` holds, which its line has only when it runs
            // (›A `type ?` place is a box, written any number of times‹ [[R291]]).
            if dyad_place::known_only_at_run(types, value) {
                return Err(ParseError::WaitsForRun(None));
            }
            if !assign::box_takes(types, t, value) {
                return Err(ParseError::BadDeclaredType);
            }
            true
        }
        read::Read::Container(t) if t == types.dyad_ => {
            return dyad_place::land(store, types, value, how.holder);
        }
        read::Read::Container(t) => node_value_output(types, value)
            .is_some_and(|out| out == t || subset::includes(types, out, t) == Some(true)),
        read::Read::Rational => plain_number || rational::is_rational_value(types, value),
        read::Read::Aggregate | read::Read::Behind(_) => from == ty,
        _ => false,
    };
    if !fits {
        let of_place = place == read::Read::Pointer(types.dyad_)
            && numtype::is_pointer_type(from)
            && pointer::is_dyad_place_type(types, gate::under(numtype::gated_pointee_of(from)));
        return Err(if of_place { ParseError::PlaceOfDyad } else { ParseError::TypeMismatch });
    }
    // Landed, the value is the place's type's, so a gate a gate word gave it has had its say:
    // `f64 lossy (x)` of an `f64` is a plain `f64`.
    Ok(gate::value_under(value))
}

/// # Safety
/// `node` must be null or a valid dyad from the store.
pub(crate) unsafe fn is_numtype_node(types: &Core, node: DyadPtr) -> bool {
    // ›A type's attributes are one relation node, its type: `x := mut i32 5`; the binding holds
    // none‹ [[R381]]: `mut i32` reads as `i32`.
    let node = gate::under(types.through(node));
    types.numtypes.iter().any(|&t| !t.is_null() && t == node)
}

/// Type identities are interned, so pointer identity is type identity.
///
/// # Safety
/// `node` must be null or a valid dyad from the store.
pub(crate) unsafe fn is_type_value(types: &Core, node: DyadPtr) -> bool {
    type_identity_of(types, node).is_some()
}

/// The type identity `node` is, or `None`. A place holding a type is not one:
/// what it holds is known only when the program runs.
///
/// # Safety
/// `node` must be null or a valid dyad from the store.
pub(crate) unsafe fn type_identity_of(types: &Core, node: DyadPtr) -> Option<DyadPtr> {
    let at = types.denoted(node);
    (read::denoted_kind(types, at) == read::Read::Identity).then_some(at.node)
}

/// The type of nodes a Logos `parse` builds that `node` gives back, a hole's excepted: a hole
/// is no value.
///
/// # Safety
/// `node` must be a valid dyad from the store.
pub(crate) unsafe fn node_output(types: &Core, node: DyadPtr) -> Option<DyadPtr> {
    if types.is_hole(types.through(node)) {
        return None;
    }
    let t = read::output_type(types, node);
    meta::is_node_valued(t).then_some(t)
}

/// The type `node` gives back when a value of it is its node's address, text included, a hole's
/// excepted.
///
/// # Safety
/// `node` must be a valid dyad from the store.
pub(crate) unsafe fn node_value_output(types: &Core, node: DyadPtr) -> Option<DyadPtr> {
    if types.is_hole(types.through(node)) {
        return None;
    }
    let t = read::output_type(types, node);
    meta::value_is_node(t).then_some(t)
}

/// A `-> type` call's argument the pass can run now: a type, a literal, or [`no_value`].
///
/// # Safety
/// `node` must be a valid dyad from the store.
pub(crate) unsafe fn is_comptime_arg(types: &Core, node: DyadPtr) -> bool {
    is_type_value(types, node)
        || matches!(operand_of(types, node), Operand::Literal)
        || is_no_value(types, node)
}

/// What a `static` function's call works on where it has no value: through the type (`t.k()`),
/// by another name, or bare from a parse (›A bare call of a `static` function works on the value
/// the calling body is about‹ [[R238]]).
pub(crate) fn no_value(store: &mut Store, types: &Core) -> DyadPtr {
    store.alloc_head(types.dyad_, std::ptr::null_mut())
}

/// # Safety
/// `node` must be a valid dyad from the store.
pub(crate) unsafe fn is_no_value(types: &Core, node: DyadPtr) -> bool {
    dyad::ty(node) == types.dyad_ && dyad::head(node).is_null()
}

/// The display spelling of a type value; a type with no spelling of its own shows as `type`.
///
/// # Safety
/// `node` must be a type identity.
unsafe fn type_name(types: &Core, node: DyadPtr) -> String {
    if let Some(words) = gate::written(types, node) {
        return format!("{words} {}", type_name(types, gate::under(node)));
    }
    if node == types.type_ {
        return "type".to_string();
    }
    if node == types.bool_ {
        return "bool".to_string();
    }
    if node == types.direction {
        return "direction".to_string();
    }
    if node == types.binding_ {
        return "binding".to_string();
    }
    if node == types.relation {
        return "relation".to_string();
    }
    match meta::kind_of(node) {
        Some(t) if t <= NumType::F64 as u8 => NumType::from_tag(t).spelling().to_string(),
        Some(numtype::VOID_TAG) => "void".to_string(),
        _ => "type".to_string(),
    }
}

/// A type as an error message names it: a pointer type as it is written, `@` or `own @` before its
/// pointee with the pointee's gates, and `string` and `regex` by name, which the echo leaves to the
/// type's `print` slot (›A value is shown as the text its type's `print` slot gives back‹
/// [[R305]]); any other type as [`type_name`] spells it.
///
/// # Safety
/// `node` must be a type identity.
pub(crate) unsafe fn message_type_name(types: &Core, node: DyadPtr) -> String {
    if let Some(words) = gate::written(types, node) {
        return format!("{words} {}", message_type_name(types, gate::under(node)));
    }
    if numtype::is_pointer_type(node) {
        let own = if drop_model::owning_pointee(node).is_some() { "own " } else { "" };
        return format!("{own}@{}", message_type_name(types, numtype::gated_pointee_of(node)));
    }
    // These two by name: stand-in for #588.
    if node == types.string_ {
        return "string".to_string();
    }
    if node == types.regex_ {
        return "regex".to_string();
    }
    type_name(types, node)
}

/// [`message_type_name`] of `node`; `None` where the type, or what it points to, has no name a
/// message can give.
///
/// # Safety
/// As [`message_type_name`].
pub(crate) unsafe fn message_name(types: &Core, node: DyadPtr) -> Option<String> {
    let mut named = gate::under(node);
    while numtype::is_pointer_type(named) {
        named = gate::under(numtype::pointee_of(named));
    }
    (named == types.type_ || message_type_name(types, named) != "type")
        .then(|| message_type_name(types, node))
}

/// The place type and byte width a value is copied into, by a declaration or `alloc`: the type
/// of what it gives at that type's width, a pointer as a plain `@pointee` place, the borrow,
/// whatever the value's own pointer type, the gates under it kept. `None` for a value no place
/// holds whole, and for a
/// plain number, which stays the literal it is until a typed place molds it.
///
/// # Safety
/// `value` must be a reduced dyad from the store.
pub(crate) unsafe fn copy_place(
    store: &mut Store,
    types: &Core,
    value: DyadPtr,
) -> Result<Option<(DyadPtr, usize)>, crate::run::RunError> {
    if matches!(operand_of(types, value), Operand::Literal) {
        return Ok(None);
    }
    let t = read::output_type(types, value);
    if read::carry_of(types, t).is_none() {
        return Ok(None);
    }
    let width = by_copy::place_width(types, t);
    if numtype::is_pointer_type(t) {
        let pointee = numtype::gated_pointee_of(t);
        return Ok(Some((pointer::make_pointer_type(store, types, pointee)?, width)));
    }
    Ok(Some((t, width)))
}

/// The initializing store of a declaration, the node `=` builds, past `=`'s gates: the
/// declaration writes its own storage once, whatever the name's gates.
pub(crate) fn build_init(
    store: &mut Store,
    types: &Core,
    place: DyadPtr,
    value: DyadPtr,
) -> Result<DyadPtr, ParseError> {
    assign::build_store(store, types, types.assign, place, value)
}

/// Same type, not same node: an owning `@T` and the plain `@T` name one pointee, gates and all.
///
/// # Safety
/// `a`/`b` must be null or type nodes from the store.
pub(crate) unsafe fn same_type(a: DyadPtr, b: DyadPtr) -> bool {
    a == b
        || (numtype::is_pointer_type(a)
            && numtype::is_pointer_type(b)
            && same_type(numtype::gated_pointee_of(a), numtype::gated_pointee_of(b)))
}

/// Render a run result through `node`'s static type, so `5.5` and `true` print as such. A record
/// is shown through its fields, never whole, as a record kept in its bytes is never read whole.
///
/// # Safety
/// `node` must be a valid dyad from the store, the expression whose value `bits` is.
pub unsafe fn display_value(
    types: &Core,
    node: DyadPtr,
    bits: i64,
) -> Result<String, crate::run::RunError> {
    // A block's value is given by one of its lines, each of one type; render the first.
    let node = types.through(flow::first_given(types, node));
    let ty = read::output_type(types, node);
    if matches!(read::place_layout(types, ty), Some((read::Read::Behind(_), _))) {
        return Err(crate::run::RunError::NoWholeRead);
    }
    Ok(shown(types, node, bits))
}

/// # Safety
/// As [`display_value`], `node` read through.
unsafe fn shown(types: &Core, node: DyadPtr, bits: i64) -> String {
    if let Some(word) = named_value(types, read::output_type(types, node), bits) {
        return word.to_string();
    }
    // A rational value's bits are the address of its sixteen bytes.
    if read::output_type(types, node) == types.rational {
        let p = bits as usize as *const u8;
        if !p.is_null() {
            return rational::spell_at(p);
        }
    }
    let kind = read::read_kind(types, node);
    // The bits are a node's address: what a box holds, or a value of a type a place keeps as the
    // address of its node.
    let gives_node = !types.is_hole(node)
        && matches!(
            read::place_layout(types, read::output_type(types, node)),
            Some((read::Read::Container(_), _))
        );
    if matches!(kind, read::Read::Container(_) | read::Read::Node) || gives_node {
        let ty = types.type_of(node);
        return if ty.is_null() { bits.to_string() } else { display_held(types, ty, bits) };
    }
    match kind {
        read::Read::Identity => type_name(types, node),
        read::Read::Address => "dyad".to_string(),
        read::Read::Scalar(nt) => format_scalar(nt, bits),
        read::Read::Pointer(_) => format_scalar(NumType::U64, bits),
        _ => match operand_of(types, node) {
            Operand::Concrete(nt) => format_scalar(nt, bits),
            _ => bits.to_string(),
        },
    }
}

/// What a box of type `ty` shows, its bits the held node's address: the node read through, a
/// number or a rational by its value. Rendering any other node would mean running it, and
/// display has no runtime, so it shows as `dyad`.
///
/// # Safety
/// `ty` must be a type node and `bits` 0 or the address of a live node.
unsafe fn display_held(types: &Core, ty: DyadPtr, bits: i64) -> String {
    let held = bits as usize as DyadPtr;
    if held.is_null() || dyad::is_unknown(types, held) {
        return if ty == types.type_ { "type ?" } else { "dyad ?" }.to_string();
    }
    if let Some(held) = type_identity_of(types, held) {
        return type_name(types, held);
    }
    let of = dyad::ty(held);
    // stand-in for #174: text shows as the text it holds.
    if of == types.string_ {
        return String::from_utf8_lossy(string::text(held)).into_owned();
    }
    let at = dyad::value(held);
    match read::place_layout(types, of) {
        Some((read::Read::Scalar(nt), _)) => {
            let bits = numtype::read_scalar_nt(nt, at);
            named_value(types, of, bits).map_or_else(|| format_scalar(nt, bits), str::to_string)
        }
        Some((read::Read::Rational, _)) => rational::spell_at(at),
        _ => "dyad".to_string(),
    }
}

/// The word a value of `ty` shows as where the seed names its values, `bool`'s and `direction`'s;
/// stand-in for #174.
fn named_value(types: &Core, ty: DyadPtr, bits: i64) -> Option<&'static str> {
    if ty == types.bool_ {
        return Some(if bits != 0 { "true" } else { "false" });
    }
    if ty == types.direction {
        return ["left", "right"].get(usize::try_from(bits).ok()?).copied();
    }
    None
}

/// The container is already sign-extended, so signed integers print as-is.
fn format_scalar(nt: NumType, bits: i64) -> String {
    use NumType::*;
    match nt {
        I8 => (bits as i8).to_string(),
        I16 => (bits as i16).to_string(),
        I32 => (bits as i32).to_string(),
        I64 => bits.to_string(),
        U8 => (bits as u8).to_string(),
        U16 => (bits as u16).to_string(),
        U32 => (bits as u32).to_string(),
        U64 => (bits as u64).to_string(),
        // `{:?}` always shows a decimal point, so a float never reads as an integer.
        F32 => format!("{:?}", f32::from_bits(bits as u32)),
        F64 => format!("{:?}", f64::from_bits(bits as u64)),
    }
}

/// Like `resolve_binary` over a `for` range's parts; all-literal parts default to i32.
///
/// # Safety
/// `parts` must be reduced dyads from the store.
pub(crate) unsafe fn resolve_loop_parts(
    store: &mut Store,
    types: &Core,
    parts: &mut [DyadPtr],
) -> Result<DyadPtr, ParseError> {
    let mut nt: Option<NumType> = None;
    for &p in parts.iter() {
        land_untyped(store, types, p)?;
        match operand_of(types, p) {
            Operand::Concrete(c) => nt = Some(nt.map_or(Ok(c), |n| joint(types, n, c))?),
            Operand::Literal => {}
            Operand::Pointer(_) | Operand::NonNumeric => {
                return Err(ParseError::UnsupportedOperands)
            }
        }
    }
    let nt = nt.unwrap_or(NumType::I32);
    let logos = types.numtypes[nt as usize];
    for p in parts.iter_mut() {
        *p = land(store, types, *p, logos)?;
    }
    Ok(logos)
}

/// Land a call's arguments in their parameters' types, so `f(3000000000)` is exact for an `i64`
/// parameter. Extra arguments are left for the arity check.
///
/// # Safety
/// `callee` and `args` must be valid dyads from the store.
pub(crate) unsafe fn commit_call_args(
    store: &mut Store,
    types: &Core,
    callee: DyadPtr,
    args: &mut [DyadPtr],
) -> Result<(), ParseError> {
    let params = match fn_mod::call_parts(types, callee) {
        Some((input, _)) => array::items(meta::record_fields_of(input)),
        None => &[],
    };
    for (i, arg) in args.iter_mut().enumerate() {
        // A bracket parameter accepts any dyad.
        let pty = params.get(i).map_or(std::ptr::null_mut(), |&p| hole::type_in(p));
        if pty.is_null() {
            read::value_type(types, *arg)?;
        } else {
            *arg = land_held(store, types, *arg, pty, param_holder(types, callee, i))?;
        }
    }
    Ok(())
}

/// Who ends what parameter `i` of the `fn` `callee` takes: the call, for a parameter that is
/// neither `mut` nor its receiver; nobody for any other (›Holding is decided at the binding site,
/// parameters included‹ [[R61]]).
///
/// # Safety
/// `callee` must be a dyad from the store, a `fn` node's input a record.
pub(crate) unsafe fn param_holder(types: &Core, callee: DyadPtr, i: usize) -> dyad_place::Holder {
    if drop_model::param_holds(types, callee, i) && !is_receiver(callee, i) {
        dyad_place::Holder::Call
    } else {
        dyad_place::Holder::Nobody
    }
}

/// Whether parameter `i` of the `fn` `callee` is its receiver: the value a `static` function is
/// reached through, which the call reads and writes where it stands. A call through a place
/// reaches its function through no value.
///
/// # Safety
/// `callee` must be a dyad from the store, a `fn` node's input a record.
pub(crate) unsafe fn is_receiver(callee: DyadPtr, i: usize) -> bool {
    if !meta::is_function(callee) {
        return false;
    }
    let input = *(dyad::value(callee) as *const DyadPtr).add(crate::parse::FN_INPUT);
    array::items(meta::record_field_bindings_of(input))
        .get(i)
        .is_some_and(|&b| !b.is_null() && !binding::Binding::read(b).receiver.is_null())
}

/// The scope of the body the function `f` is written in, a type's or a `{ … }`'s, whose values it
/// works on.
///
/// # Safety
/// `f` must be a function node from the store whose parameter 0 [`is_receiver`].
pub(crate) unsafe fn receiver_body(f: DyadPtr) -> DyadPtr {
    let input = *(dyad::value(f) as *const DyadPtr).add(crate::parse::FN_INPUT);
    binding::Binding::read(array::items(meta::record_field_bindings_of(input))[0]).receiver
}

/// `value`, which a call gives, landed in `ty`: its caller holds it. What a `dyad` gives is of a
/// type of its own only once it has landed, so its copy is taken here.
///
/// # Safety
/// As [`land`].
pub(crate) unsafe fn land_given(
    store: &mut Store,
    types: &Core,
    value: DyadPtr,
    ty: DyadPtr,
) -> Result<DyadPtr, ParseError> {
    let landed = land_held(store, types, value, ty, dyad_place::Holder::Owner)?;
    dyad_place::take_read(types, landed);
    if read::output_type(types, value) != types.dyad_ || numtype::is_pointer_type(ty) {
        return Ok(landed);
    }
    copy::taken(store, types, landed).map_err(ParseError::Run)
}

/// Land every value a body gives, each of its lines' that give one, or a `return`'s, in the
/// declared output type; a body that can end without one is refused (›A scope's value is what
/// it evaluates to, and `return` is an optional early exit from the enclosing function‹
/// [[R207]]).
///
/// # Safety
/// `body`/`output` are valid dyads from the store.
pub(crate) unsafe fn commit_fn_body(
    store: &mut Store,
    types: &Core,
    body: DyadPtr,
    output: DyadPtr,
) -> Result<DyadPtr, ParseError> {
    if read::place_layout(types, output).is_none() {
        return Ok(body);
    }
    let mut body = body;
    let slot = if dyad::ty(body) == types.return_ {
        dyad::value(body) as *mut DyadPtr
    } else {
        &mut body as *mut DyadPtr
    };
    waiting::lands_in(types, *slot, output);
    // A record result is handed back as the address of its bytes, which the call copies.
    let by_bytes = read::carry_of(types, output).and_then(read::Carry::bytes).is_some();
    // What a call gives is its caller's, so a value the body only borrows is handed back as its
    // copy (›A last value moves out‹ [[R66]]). A pointer's type says itself whether it owns.
    let flow = flow::rewrite_given(types, slot, &mut |leaf| {
        // A line held for the run lands in the result when it runs; an `out` already hands back
        // its bytes.
        let out = by_bytes && dyad::ty(leaf) == types.by_copy.out;
        if out || dyad::ty(leaf) == types.waiting.line {
            return Ok(leaf);
        }
        let from = read::output_type(types, leaf);
        let leaf = if numtype::is_pointer_type(from) {
            leaf
        } else {
            copy::taken(store, types, leaf).map_err(ParseError::Run)?
        };
        let leaf = union::filled(store, types, output, leaf)?;
        let landed = land_given(store, types, leaf, output)?;
        if by_bytes {
            return Ok(by_copy::build_out(store, types, landed));
        }
        Ok(landed)
    })?;
    match flow {
        flow::Flow { falls: false, .. } => Ok(body),
        flow::Flow { gives: true, .. } => Err(ParseError::EndsWithoutValue),
        flow::Flow { gives: false, .. } => Err(ParseError::StatementAsValue),
    }
}

/// The written `T(value)`, or `T lossy (value)` with `lossy`, checked as an unwritten value
/// landing in `T` is. Over a line a check narrowed to `T`, the conversion stays a node, since
/// the line it places may be of another type (›A tape read checked against a number type reads
/// as that number‹ [[R229]]).
///
/// # Safety
/// `target` is a numeric type node; `args` are valid dyads from the store.
pub(crate) unsafe fn build_cast(
    store: &mut Store,
    types: &Core,
    target: DyadPtr,
    args: &[DyadPtr],
    lossy: bool,
) -> Result<DyadPtr, ParseError> {
    let [operand] = args else {
        return Err(ParseError::BadCast);
    };
    if tape::checked_type(types, *operand) == Some(target) {
        return convert::build_convert(store, types, *operand, target, target)
            .map_err(ParseError::Run);
    }
    land_as(store, types, *operand, target, lossy)
}

#[cfg(test)]
#[allow(clippy::undocumented_unsafe_blocks)] // a test reads the nodes it built a line above
mod tests;
