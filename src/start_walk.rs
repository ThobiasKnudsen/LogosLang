// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The one walk from a start's roots down: every byte a holder reaches, and every word among them
//! that holds an address (›A start's addresses are found by one walk from the root; each holder's
//! type places what it holds‹ [[R404]]). Where only Rust lays a step out, that layout says which
//! of its words are addresses, marked as a stand-in for the Logos file that will describe it.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::mem::{offset_of, size_of};

use crate::binding::Binding;
use crate::compile::LowerTable;
use crate::dyad::{self, DyadPtr};
use crate::identities::drop_model::{self, Teardown};
use crate::identities::numtype::{ADDR_TAG, COMMENT_TAG, STRING_TAG, VOID_TAG};
use crate::identities::read::{self, Read};
use crate::identities::{
    array, by_copy, callable, gate, hashmap, held_type, instance, meta, numtype, run_body, scope,
    this, type_mod, union, waiting,
};
use crate::store::{Sides, Store};
use crate::Core;

const WORD: usize = size_of::<usize>();

/// Whether a table's keys, and its values, are addresses; any other is a number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Entries {
    pub(crate) keys: bool,
    pub(crate) values: bool,
}

/// What one walk found.
pub(crate) struct Reach {
    /// Whether the walk reached each byte of the arena.
    pub(crate) arena: Vec<bool>,
    /// Each heap block the walk reached, by its address, and whether it reached each of its bytes.
    pub(crate) blocks: BTreeMap<usize, Vec<bool>>,
    /// Each word that holds an address, by its own address, in the arena, a block or the core.
    pub(crate) sites: BTreeSet<usize>,
    /// Each table the walk reached, by its address.
    pub(crate) tables: HashMap<usize, Entries>,
}

#[derive(Clone, Copy)]
enum Step {
    Node(DyadPtr),
    /// A place of this type at this address.
    Place(DyadPtr, usize),
    /// A `u64` node whose value is the address of what [`Held`] says.
    Handle(DyadPtr, Held),
}

#[derive(Clone, Copy)]
enum Held {
    Tape,
    Line,
    Node,
}

/// What one entry of a table holds, as its map's key or value type places it.
#[derive(Clone, Copy)]
enum Entry {
    Number,
    Node,
    /// The address of eight arena bytes holding a map of this type.
    Map(DyadPtr),
}

/// A walk over one store and the core built over it.
pub(crate) struct Walk<'a> {
    types: &'a Core,
    base: usize,
    core: usize,
    natives: HashSet<usize>,
    tables: HashSet<usize>,
    tapes: HashSet<usize>,
    lines: HashSet<usize>,
    todo: Vec<Step>,
    nodes: HashSet<usize>,
    places: HashSet<(usize, usize)>,
    reach: Reach,
}

/// The word at `at`.
///
/// # Safety
/// `at` must be valid for eight bytes.
unsafe fn word(at: usize) -> usize {
    std::ptr::read_unaligned(at as *const usize)
}

fn stray(at: usize, v: usize) -> String {
    format!("the word at {at:#x} holds {v:#x}, an address in no part of the start")
}

/// Whether a word of the pointer type `t` owns the block it addresses.
///
/// # Safety
/// `t` must be a type node of the store.
unsafe fn owns_block(types: &Core, t: DyadPtr) -> bool {
    matches!(drop_model::teardown_of_type(types, t), Teardown::Block(_))
}

/// Whether a place of the type `t` owns the node it holds where the store does not.
///
/// # Safety
/// `t` must be a type node of the store.
unsafe fn owns_node(types: &Core, t: DyadPtr) -> bool {
    matches!(drop_model::teardown_of_type(types, t), Teardown::Dyad)
}

impl<'a> Walk<'a> {
    pub(crate) fn new(store: &Store, types: &'a Core, sides: &Sides) -> Self {
        let addresses = |all: &[usize]| all.iter().copied().collect::<HashSet<usize>>();
        let tables: Vec<usize> =
            sides.tables.iter().map(|&t| t as *const HashMap<i64, i64> as usize).collect();
        let tapes: Vec<usize> = sides.tapes.iter().map(|&t| t as *const _ as usize).collect();
        let lines: Vec<usize> = sides.lines.iter().map(|&l| l as *const _ as usize).collect();
        Walk {
            types,
            base: store.arena_base() as usize,
            core: types as *const Core as usize,
            // SAFETY: each is a callable leaf the store minted.
            natives: sides
                .natives
                .iter()
                .map(|&leaf| unsafe { callable::entry_of(leaf) })
                .collect(),
            tables: addresses(&tables),
            tapes: addresses(&tapes),
            lines: addresses(&lines),
            todo: Vec::new(),
            nodes: HashSet::new(),
            places: HashSet::new(),
            reach: Reach {
                arena: vec![false; store.arena_bytes().len()],
                blocks: BTreeMap::new(),
                sites: BTreeSet::new(),
                tables: HashMap::new(),
            },
        }
    }

    /// The core's words: each a node's address, but its lowerings, which are written as entries,
    /// and the word the map identities keep, the address of eight bytes holding a map.
    /// stand-in for identities/core.logos.
    pub(crate) fn core(&mut self) -> Result<(), String> {
        let lower = offset_of!(Core, lower);
        let held = offset_of!(Core, hashmap) + offset_of!(hashmap::HashmapIds, unknown_bytes);
        for off in (0..size_of::<Core>()).step_by(WORD) {
            let at = self.core + off;
            // SAFETY: `at` is a word of the core, which outlives the walk.
            unsafe {
                if (lower..lower + size_of::<LowerTable>()).contains(&off) {
                    continue;
                } else if off == held {
                    let holder = word(at);
                    if !self.in_arena(holder, WORD) {
                        return Err(stray(at, holder));
                    }
                    self.site(at)?;
                    self.map(holder, None)?;
                } else {
                    self.node_word(at)?;
                }
            }
        }
        Ok(())
    }

    /// A node a part outside the arena holds.
    pub(crate) fn root(&mut self, p: DyadPtr) -> Result<(), String> {
        if !p.is_null() {
            if !self.in_arena(p as usize, WORD) {
                return Err(format!("a part of the start holds {p:p}, a node in no part of it"));
            }
            self.todo.push(Step::Node(p));
        }
        Ok(())
    }

    /// `len` bytes at `at` a part outside the arena points into.
    pub(crate) fn bytes(&mut self, at: usize, len: usize) -> Result<(), String> {
        self.data(at, len)
    }

    /// Walks from every root given down to the last thing they reach.
    pub(crate) fn finish(mut self) -> Result<Reach, String> {
        while let Some(step) = self.todo.pop() {
            // SAFETY: each step is a node, a place or a handle a holder the walk read placed, in
            // the arena or the core it checked.
            unsafe {
                match step {
                    Step::Node(p) => self.node(p)?,
                    Step::Place(t, at) => self.place(t, at)?,
                    Step::Handle(h, held) => self.handle(h, held)?,
                }
            }
        }
        Ok(self.reach)
    }

    fn in_arena(&self, at: usize, len: usize) -> bool {
        at.checked_sub(self.base).is_some_and(|off| off + len <= self.reach.arena.len())
    }

    /// `len` bytes at `at` that hold no address.
    fn data(&mut self, at: usize, len: usize) -> Result<(), String> {
        if let Some(off) =
            at.checked_sub(self.base).filter(|&off| off + len <= self.reach.arena.len())
        {
            self.reach.arena[off..off + len].fill(true);
            return Ok(());
        }
        if at >= self.core && at + len <= self.core + size_of::<Core>() {
            return Ok(());
        }
        if let Some((&base, reached)) = self.reach.blocks.range_mut(..=at).next_back() {
            let off = at - base;
            if off + len <= reached.len() {
                reached[off..off + len].fill(true);
                return Ok(());
            }
        }
        Err(format!("the walk reached {len} bytes at {at:#x}, in no part of the start"))
    }

    /// The word at `at` holds an address the caller checked.
    fn site(&mut self, at: usize) -> Result<(), String> {
        self.data(at, WORD)?;
        self.reach.sites.insert(at);
        Ok(())
    }

    /// The word at `at` holds a node's address, or null.
    ///
    /// # Safety
    /// `at` must be valid for eight bytes.
    unsafe fn node_word(&mut self, at: usize) -> Result<(), String> {
        let v = word(at);
        if v == 0 {
            return self.data(at, WORD);
        }
        if !self.in_arena(v, WORD) {
            return Err(stray(at, v));
        }
        self.site(at)?;
        self.todo.push(Step::Node(v as DyadPtr));
        Ok(())
    }

    /// The word at `at`, a `dyad` place's, holds a node's address, or null; the place owns a node
    /// outside the arena, a heap block of its own: the type's address, then the bytes of a value
    /// of that type. stand-in for identities/dyad.logos.
    ///
    /// # Safety
    /// `at` must hold a value of `dyad`.
    unsafe fn owned_node(&mut self, at: usize) -> Result<(), String> {
        let v = word(at);
        if v == 0 || self.in_arena(v, WORD) {
            return self.node_word(at);
        }
        self.site(at)?;
        let Some(len) = self.heap_block(v) else {
            return Ok(());
        };
        self.node_word(v)?;
        if len > WORD {
            let node = v as DyadPtr;
            self.todo.push(Step::Place(dyad::ty(node), dyad::value(node) as usize));
        }
        Ok(())
    }

    /// # Safety
    /// As [`Self::node_word`], for each of the `n` words from `at`.
    unsafe fn node_words(&mut self, at: usize, n: usize) -> Result<(), String> {
        (0..n).try_for_each(|i| self.node_word(at + i * WORD))
    }

    /// Node words from `at` up to and with the first null.
    ///
    /// # Safety
    /// `at` must start a null-terminated run of node words.
    unsafe fn null_terminated(&mut self, at: usize) -> Result<(), String> {
        let n = crate::parse::null_terminated(at as *const DyadPtr).len();
        self.node_words(at, n + 1)
    }

    /// The word at `at` addresses a run of `room` words in the arena, the first `used` of them
    /// nodes; the rest is carried as zeros. stand-in for identities/array.logos.
    ///
    /// # Safety
    /// `at` must be valid for eight bytes.
    unsafe fn run(&mut self, at: usize, room: usize, used: usize) -> Result<(), String> {
        let v = word(at);
        if v == 0 && room == 0 {
            return self.data(at, WORD);
        }
        if !self.in_arena(v, room * WORD) || used > room {
            return Err(stray(at, v));
        }
        self.site(at)?;
        self.node_words(v, used)
    }

    /// # Safety
    /// `p` must be a node of the store.
    unsafe fn node(&mut self, p: DyadPtr) -> Result<(), String> {
        let at = p as usize;
        if !self.nodes.insert(at) {
            return Ok(());
        }
        // A node: its type's address, then its value's bytes. stand-in for identities/dyad.logos.
        self.node_word(at)?;
        let types = self.types;
        let t = dyad::ty(p);
        let v = dyad::value(p) as usize;
        if t.is_null() {
            return Err(format!("the node at {at:#x} has no type"));
        }
        // A hole: the type it stands for, then its default. stand-in for identities/hole.logos.
        if t == types.unknown {
            return self.node_words(v, 2);
        }
        // A call: its arguments, null-terminated. stand-in for identities/fn.logos.
        if meta::is_function(t) {
            return self.null_terminated(v);
        }
        // A value a relation node marks: the node it holds. stand-in for identities/relation.logos.
        if gate::is_node(t) {
            return self.node_word(v);
        }
        if t == types.binding_ {
            return self.binding(v);
        }
        let Some(kind) = meta::kind_of(t) else {
            return Err(format!("the node at {at:#x} is of no type the walk reads"));
        };
        match kind {
            meta::TYPEREC_TAG => self.record(p),
            meta::RELATION_TAG => self.relation(v),
            meta::RECORD_TAG if this::is_plain(t) => self.place(t, v),
            // A node of a Logos-written type that runs or that `parse` builds: a node per field,
            // then the run's tail. stand-in for identities/run_body.logos.
            meta::RECORD_TAG => {
                let fields = array::items(meta::record_fields_of(t)).len();
                self.node_words(v, fields + run_body::TAIL_LEN)
            }
            meta::TUPLE_TAG | meta::LIST_TAG | meta::TOKEN_TAG => self.operands(t, kind, v),
            k if k <= VOID_TAG => self.data(v, WORD),
            // stand-in for identities/rational_number.logos.
            meta::FRACTION_TAG => self.data(v, 2 * WORD),
            // stand-in for identities/string.logos.
            STRING_TAG => self.data(v, WORD + word(v)),
            // stand-in for identities/comment.logos.
            COMMENT_TAG => self.node_word(v),
            // stand-in for identities/convention.logos.
            meta::CONVENTION_TAG => self.node_word(v),
            // stand-in for identities/dyad.logos.
            meta::DYAD_TAG => self.node_word(v),
            ADDR_TAG => self.pointer(v, t),
            meta::ARRAY_TAG => self.array(v),
            meta::CALLABLE_TAG => self.callable(v),
            _ => Err(format!("the node at {at:#x} is of a kind the walk reads no layout of")),
        }
    }

    /// The record a binding node holds; a name laid out in the root frame places its bytes there.
    /// stand-in for identities/binding.logos.
    ///
    /// # Safety
    /// `v` must hold a binding record.
    unsafe fn binding(&mut self, v: usize) -> Result<(), String> {
        self.data(v, size_of::<Binding>())?;
        for off in [
            offset_of!(Binding, dyad),
            offset_of!(Binding, scope),
            offset_of!(Binding, start),
            offset_of!(Binding, end),
            offset_of!(Binding, name),
            offset_of!(Binding, frame),
            offset_of!(Binding, unwritten),
            offset_of!(Binding, paths),
            offset_of!(Binding, origin),
            offset_of!(Binding, over),
            offset_of!(Binding, receiver),
        ] {
            self.node_word(v + off)?;
        }
        let own = &*(v as *const Binding);
        if own.frame == self.types.root_scope && !own.dyad.is_null() {
            self.todo.push(Step::Place(own.dyad, self.base + own.offset));
        }
        Ok(())
    }

    /// A type node's record. stand-in for identities/type.logos.
    ///
    /// # Safety
    /// `p` must be a node whose type's values are types.
    unsafe fn record(&mut self, p: DyadPtr) -> Result<(), String> {
        let v = dyad::value(p) as usize;
        let rec = word(v);
        if rec == 0 {
            return self.data(v, WORD);
        }
        let (len, words) = meta::record_words(p);
        if !self.in_arena(rec, len) {
            return Err(stray(v, rec));
        }
        self.site(v)?;
        self.data(rec, len)?;
        for (name, off) in meta::map_fields().filter(|&(_, off)| word(rec + off) != 0) {
            let Some(map) = type_mod::declared_field(self.types, self.types.type_, name) else {
                return Err(stray(rec + off, word(rec + off)));
            };
            self.todo.push(Step::Place(gate::under(map), rec + off));
        }
        words.into_iter().try_for_each(|off| self.node_word(rec + off))
    }

    /// A relation node's value: the type it marks, then its attributes as an array that never
    /// grows. stand-in for identities/relation.logos.
    ///
    /// # Safety
    /// `v` must be a relation node's value.
    unsafe fn relation(&mut self, v: usize) -> Result<(), String> {
        self.node_word(v + gate::MARKED * WORD)?;
        let attributes = v + gate::ATTRIBUTES * WORD;
        let size = attributes + gate::SIZE * WORD;
        self.data(size, WORD)?;
        let n = word(size);
        self.run(attributes + gate::POINTER * WORD, n, n)
    }

    /// A node of an operand record: as many node words as the record says, and a list's tail.
    /// What only Rust lays out:
    /// - the scope's numbers and an `offset`'s number, stand-in for identities/scope.logos;
    /// - a held type's handles, stand-in for identities/held_type.logos;
    /// - a held body's handle, stand-in for identities/run_body.logos;
    /// - a held line's handle, stand-in for identities/waiting.logos.
    ///
    /// # Safety
    /// `v` must be the value of a node of `t`, an operand record of `kind`.
    unsafe fn operands(&mut self, t: DyadPtr, kind: u8, v: usize) -> Result<(), String> {
        let types = self.types;
        if t == types.offset {
            return self.data(v, WORD);
        }
        let n = meta::node_words_of(t);
        let numbers: &[usize] =
            if t == types.scope || t == types.square_brackets { &scope::NUMBERS } else { &[] };
        let handles: &[(usize, Held)] = if t == types.held_type.held_type {
            &[(held_type::CELLS, Held::Line), (held_type::NAME, Held::Node)]
        } else if t == types.run_body.run_body {
            &[(run_body::CELLS, Held::Tape)]
        } else if t == types.waiting.line {
            &[(waiting::CELLS, Held::Line)]
        } else {
            &[]
        };
        let fixed = if kind == meta::LIST_TAG { meta::arity_of(t) } else { n };
        for i in 0..fixed {
            let at = v + i * WORD;
            if numbers.contains(&i) {
                self.data(at, WORD)?;
                continue;
            }
            self.node_word(at)?;
            if let Some(&(_, held)) = handles.iter().find(|&&(slot, _)| slot == i) {
                self.todo.push(Step::Handle(word(at) as DyadPtr, held));
            }
        }
        if kind == meta::LIST_TAG {
            self.null_terminated(v + fixed * WORD)?;
        }
        Ok(())
    }

    /// A `u64` node whose value is the address of a tape, a held line or a node, or null.
    ///
    /// # Safety
    /// `h` must be null or a node of the store.
    unsafe fn handle(&mut self, h: DyadPtr, held: Held) -> Result<(), String> {
        if h.is_null() {
            return Ok(());
        }
        let at = dyad::value(h) as usize;
        let v = word(at);
        if v == 0 {
            return self.data(at, WORD);
        }
        let known = match held {
            Held::Tape => self.tapes.contains(&v),
            Held::Line => self.lines.contains(&v),
            Held::Node => self.in_arena(v, WORD),
        };
        if !known {
            return Err(stray(at, v));
        }
        self.site(at)?;
        if let Held::Node = held {
            self.todo.push(Step::Node(v as DyadPtr));
        }
        Ok(())
    }

    /// An array node's words: its run, its size and its room.
    /// stand-in for identities/array.logos.
    ///
    /// # Safety
    /// `v` must be an array node's value.
    unsafe fn array(&mut self, v: usize) -> Result<(), String> {
        self.data(v + array::SIZE, WORD)?;
        self.data(v + array::CAPACITY, WORD)?;
        let (size, room) = (word(v + array::SIZE), word(v + array::CAPACITY));
        self.run(v + array::PTR, room, size)
    }

    /// A callable leaf: its entry, one of the binary's natives, then its convention.
    /// stand-in for identities/fn.logos.
    ///
    /// # Safety
    /// `v` must be a callable leaf's value.
    unsafe fn callable(&mut self, v: usize) -> Result<(), String> {
        let at = v + callable::ENTRY_OFF;
        let entry = word(at);
        if entry == 0 {
            self.data(at, WORD)?;
        } else if self.natives.contains(&entry) {
            self.site(at)?;
        } else {
            return Err(stray(at, entry));
        }
        self.node_word(v + callable::CONVENTION_OFF)
    }

    /// The word at `at`, of the pointer type `t`, addresses a place of what `t` points at, a dyad
    /// where that is `dyad`, or is null; where `t` owns, outside the arena it addresses a block
    /// `alloc` made.
    ///
    /// # Safety
    /// `at` must be valid for eight bytes, and `t` a pointer type node of the store.
    unsafe fn pointer(&mut self, at: usize, t: DyadPtr) -> Result<(), String> {
        let pointee = numtype::pointee_of(t);
        if pointee == self.types.dyad_ {
            return self.node_word(at);
        }
        let v = word(at);
        if v == 0 {
            return self.data(at, WORD);
        }
        if self.in_arena(v, 0) {
            self.site(at)?;
            self.todo.push(Step::Place(pointee, v));
            return Ok(());
        }
        if !owns_block(self.types, t) {
            return Err(stray(at, v));
        }
        self.site(at)?;
        self.block(v, pointee)
    }

    /// The heap block at `v` is reached: its length, the one its header holds, or `None` where the
    /// walk had reached it.
    ///
    /// # Safety
    /// `v` must be a live block from `heap_alloc`.
    unsafe fn heap_block(&mut self, v: usize) -> Option<usize> {
        if self.reach.blocks.contains_key(&v) {
            return None;
        }
        let len = drop_model::block_size(v as *mut u8);
        self.reach.blocks.insert(v, vec![false; len]);
        Some(len)
    }

    /// The block `alloc` made at `v`: each cell is a `pointee`.
    /// stand-in for identities/alloc.logos.
    ///
    /// # Safety
    /// `v` must be a live block from `alloc` whose cells hold values of `pointee`.
    unsafe fn block(&mut self, v: usize, pointee: DyadPtr) -> Result<(), String> {
        let Some(len) = self.heap_block(v) else {
            return Ok(());
        };
        let width = match read::carry_of(self.types, pointee) {
            Some(_) => by_copy::place_width(self.types, pointee),
            None => 0,
        };
        if width == 0 || !len.is_multiple_of(width) {
            return Err(format!("the block at {v:#x} holds cells the walk reads no layout of"));
        }
        for cell in (v..v + len).step_by(width) {
            self.todo.push(Step::Place(pointee, cell));
        }
        Ok(())
    }

    /// A place of `t` at `at`, laid out as the type says.
    ///
    /// # Safety
    /// `at` must hold a value of `t`.
    unsafe fn place(&mut self, t: DyadPtr, at: usize) -> Result<(), String> {
        if !self.places.insert((t as usize, at)) {
            return Ok(());
        }
        let types = self.types;
        let Some(t) = read::type_under(types, t) else {
            return Err(format!("the place at {at:#x} is of no type"));
        };
        if let Some(params) = hashmap::params_of(types, t) {
            return self.map(at, Some(params));
        }
        // The tag, then the held member's room. stand-in for identities/union.logos.
        if union::is_union(types, t) {
            self.data(at, union::TAG_BYTES)?;
            if let Some((member, room)) = union::held_member(t, at as *const u8) {
                self.todo
                    .push(Step::Place(crate::identities::hole::type_in(member), room as usize));
            }
            return Ok(());
        }
        match read::place_layout(types, t) {
            Some(_) if owns_node(types, t) => self.owned_node(at),
            Some((Read::Container(_), _)) => self.node_word(at),
            Some((Read::Scalar(_), n)) => self.data(at, n),
            // stand-in for identities/rational_number.logos.
            Some((Read::Rational, n)) => self.data(at, n),
            Some((Read::Pointer(_), _)) => self.pointer(at, t),
            Some((Read::Aggregate, _)) => {
                for (field, byte) in instance::field_offsets(t) {
                    let ty = crate::identities::hole::type_in(field);
                    self.todo.push(Step::Place(ty, at + byte));
                }
                Ok(())
            }
            Some((Read::Behind(_), _)) if word(at) == 0 => self.data(at, WORD),
            _ => Err(format!("the place at {at:#x} is of a type the walk reads no layout of")),
        }
    }

    /// What a table's entry holds where its map's key or value type is `t`.
    ///
    /// # Safety
    /// `t` must be a type node of the store.
    unsafe fn entry(&self, t: DyadPtr) -> Result<Entry, String> {
        let types = self.types;
        let t = read::type_under(types, t).unwrap_or(t);
        if hashmap::params_of(types, t).is_some() {
            return Ok(Entry::Map(t));
        }
        match read::place_layout(types, t) {
            Some((Read::Container(_), _)) => Ok(Entry::Node),
            Some((Read::Scalar(_), _)) => Ok(Entry::Number),
            _ => Err(format!("a map's entries are of a type the walk reads no layout of: {t:p}")),
        }
    }

    /// The eight bytes at `at` hold a map of the key and value types `params`: null, `?`'s
    /// address, or one of the store's tables, each entry placed by those types.
    /// stand-in for identities/collections.logos.
    ///
    /// # Safety
    /// `at` must be valid for eight bytes.
    unsafe fn map(&mut self, at: usize, params: Option<(DyadPtr, DyadPtr)>) -> Result<(), String> {
        let v = word(at);
        if v == 0 {
            return self.data(at, WORD);
        }
        if v == self.types.unknown as usize {
            return self.node_word(at);
        }
        let Some((k, val)) = params.filter(|_| self.tables.contains(&v)) else {
            return Err(stray(at, v));
        };
        self.site(at)?;
        let (key, value) = (self.entry(k)?, self.entry(val)?);
        let entries = Entries {
            keys: !matches!(key, Entry::Number),
            values: !matches!(value, Entry::Number),
        };
        match self.reach.tables.insert(v, entries) {
            Some(had) if had != entries => {
                return Err(format!("the table at {v:#x} is held by maps of two layouts"))
            }
            Some(_) => return Ok(()),
            None => {}
        }
        let table = &*(v as *const HashMap<i64, i64>);
        for (&k, &val) in table {
            for (word, entry) in [(k as usize, key), (val as usize, value)] {
                match entry {
                    Entry::Number => {}
                    Entry::Node => self.root(word as DyadPtr)?,
                    Entry::Map(t) => {
                        if !self.in_arena(word, WORD) {
                            return Err(format!("the table at {v:#x} holds {word:#x}, an address in no part of the start"));
                        }
                        self.todo.push(Step::Place(t, word));
                    }
                }
            }
        }
        Ok(())
    }
}
