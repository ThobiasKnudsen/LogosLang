// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The start graph the seed carries inside its binary: the store, the name index and the core a
//! start builds, every address written as an offset and fixed up at load (›The seed carries its
//! start graph inside its binary‹ [[R386]]). Which words hold an address, the one walk from the
//! start's roots finds; every arena byte it does not reach is written as zero.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::mem::{offset_of, size_of, MaybeUninit};
use std::ptr::NonNull;

use crate::compile::{LowerFn, LowerTable};
use crate::dyad::DyadPtr;
use crate::identities::callable;
use crate::parse::{Assoc, HeldLine, ParsingTape};
use crate::regex_trie::RegexTrie;
use crate::start_walk::{Entries, Reach, Walk};
use crate::store::{Rebuilt, Sides, Store};
use crate::Core;

const MAGIC: &[u8; 8] = b"logos-sg";
const VERSION: u32 = 2;
/// What the build script hashed this build from: its sources, the files it carries, its
/// toolchain and its settings. A graph another build wrote is never read.
const KEY: &str = env!("LOGOS_BUILD_KEY");

/// A null pointer, and the targets an address can lie in: the arena, the binary's code, and each
/// object the store keeps outside its arena, numbered from `OBJECT` on.
const NULL: u32 = u32::MAX;
const ARENA: u32 = 0;
const NATIVE: u32 = 1;
const OBJECT: u32 = 2;

/// The code address a native entry is written relative to.
#[inline(never)]
fn anchor() -> usize {
    anchor as fn() -> usize as usize
}

/// The store, the name index and the core one start leaves.
pub type Start = (Store, RegexTrie, Core);

/// The start `carried` holds, or a start built from source where it holds none or one another
/// build wrote; `true` with a carried one. Only the binary that wrote `carried` may hand it
/// here: its natives are offsets into that binary's code.
pub fn start(carried: &[u8]) -> (Start, bool) {
    match load(carried) {
        Some(start) => (start, true),
        None => (build(), false),
    }
}

/// A start built from source: the core, then each file the seed carries.
pub fn build() -> Start {
    let mut store = Store::new();
    let mut trie = RegexTrie::new();
    let core = Core::build(&mut store, &mut trie);
    (store, trie, core)
}

/// The graph this binary carries: a start built from source.
pub fn write_built() -> Result<Vec<u8>, String> {
    write(&build())
}

/// The graph `start` leaves: what the walk from its roots reaches, each address it finds written
/// as its target and its offset there.
pub fn write(start: &Start) -> Result<Vec<u8>, String> {
    let (store, _, core) = start;
    let sides = store.sides()?;
    let targets = Targets::of(store, &sides);
    let whole = whole(start, &sides, &targets)?;
    let reach = reach(start, &sides, &whole)?;

    let mut out = Out::new(&targets);
    out.buf.extend_from_slice(MAGIC);
    out.u32(VERSION);
    out.bytes(KEY.as_bytes());

    let mut arena = store.arena_bytes().to_vec();
    for (byte, &reached) in arena.iter_mut().zip(&reach.arena) {
        if !reached {
            *byte = 0;
        }
    }
    let sites = targets.offsets(&mut arena, targets.arena, &reach.sites)?;
    out.bytes(&arena);
    sites.carry(&mut out);
    let s = &sides;
    for count in [s.nodes, s.node_bytes, s.hung, s.tables.len(), s.tapes.len(), s.lines.len()] {
        out.usize(count);
    }

    #[cfg(test)]
    let nodes: Vec<DyadPtr> = sides
        .node_list
        .iter()
        .copied()
        .filter(|&p| reach.arena[p as usize - targets.arena])
        .collect();
    #[cfg(not(test))]
    let nodes = Vec::<DyadPtr>::new();
    out.usize(nodes.len());
    nodes.iter().for_each(|&p| out.ptr(p as usize));
    tables(&mut out, &sides, &reach)?;
    out.buf.extend_from_slice(&whole.buf);

    let mut core_bytes = core_bytes(core);
    let sites = targets.offsets(&mut core_bytes, core as *const Core as usize, &reach.sites)?;
    out.bytes(&core_bytes);
    sites.carry(&mut out);
    Ok(out.buf)
}

/// The parts carried whole, each node they hold a root of the walk: the texts, the tapes, the
/// held lines, the natives, the name index and the lowerings.
fn whole<'a>(start: &Start, sides: &Sides, targets: &'a Targets) -> Result<Out<'a>, String> {
    let mut out = Out::new(targets);
    out.usize(sides.texts.len());
    for &(text, node) in &sides.texts {
        out.bytes(text);
        node.carry(&mut out);
    }
    out.placed("the texts")?;
    sides.tapes.iter().for_each(|tape| tape.carry(&mut out));
    out.placed("the tapes")?;
    sides.lines.iter().for_each(|line| line.carry(&mut out));
    out.placed("the held lines")?;
    sides.natives.to_vec().carry(&mut out);
    out.placed("the natives")?;
    start.1.carry(&mut out);
    out.placed("the name index")?;
    let mut lower: Vec<(DyadPtr, usize)> =
        start.2.lower.iter().map(|(&id, &f)| (id, f as usize)).collect();
    lower.sort_unstable_by_key(|&(id, _)| id as usize);
    out.usize(lower.len());
    for (id, entry) in lower {
        id.carry(&mut out);
        out.usize(entry.wrapping_sub(targets.anchor));
    }
    out.placed("the lowerings")?;
    Ok(out)
}

/// What the walk reaches from the core and from every node and text the parts carried whole hold.
fn reach(start: &Start, sides: &Sides, whole: &Out) -> Result<Reach, String> {
    let mut walk = Walk::new(&start.0, &start.2, sides);
    walk.core()?;
    whole.nodes.iter().try_for_each(|&p| walk.root(p))?;
    whole.spans.iter().try_for_each(|&(at, len)| walk.bytes(at, len))?;
    walk.finish()
}

/// Each table: whether its keys and its values are addresses, as the walk read them off the
/// types of the maps that hold it, then its entries in order. A table no map the walk reached
/// holds is carried empty.
fn tables(out: &mut Out, sides: &Sides, reach: &Reach) -> Result<(), String> {
    for &table in &sides.tables {
        let entries = reach.tables.get(&(table as *const HashMap<i64, i64> as usize)).copied();
        let Entries { keys, values } = entries.unwrap_or_default();
        (keys, values).carry(out);
        let mut written = Vec::new();
        for (&key, &value) in table.iter().filter(|_| entries.is_some()) {
            let mut entry = Out::new(out.targets);
            entry.word(key, keys);
            entry.word(value, values);
            if let Some(addr) = entry.unplaced {
                return Err(format!(
                    "a table holds an address no part of the start holds: {addr:#x}"
                ));
            }
            written.push(entry.buf);
        }
        written.sort_unstable();
        out.usize(written.len());
        written.iter().for_each(|entry| out.buf.extend_from_slice(entry));
    }
    Ok(())
}

/// The start `image` holds, its addresses fixed up where this run put its parts; `None` where it
/// is empty or another build wrote it.
pub fn load(image: &[u8]) -> Option<Start> {
    let mut inp = In { buf: image, at: 0, bases: &[] };
    if image.len() < MAGIC.len() || inp.take(MAGIC.len()) != MAGIC {
        return None;
    }
    if inp.u32() != VERSION || inp.bytes() != KEY.as_bytes() {
        return None;
    }
    let arena = inp.bytes();
    let arena_sites = Vec::<(u32, u32)>::uncarry(&mut inp);
    let [nodes, node_bytes, hung, tables, tapes, lines] = [(); 6].map(|_| inp.usize());

    let mut store = Store::new();
    let mut tables: Vec<Box<HashMap<i64, i64>>> = (0..tables).map(|_| Box::default()).collect();
    let mut tapes: Vec<Box<ParsingTape>> = (0..tapes).map(|_| Box::default()).collect();
    let mut lines: Vec<Box<HeldLine>> = (0..lines).map(|_| Box::default()).collect();
    let mut bases = vec![store.arena_base() as usize, anchor()];
    bases.extend(tables.iter().map(|t| &**t as *const HashMap<i64, i64> as usize));
    bases.extend(tapes.iter().map(|t| &**t as *const ParsingTape as usize));
    bases.extend(lines.iter().map(|l| &**l as *const HeldLine as usize));
    inp.bases = &bases;

    #[cfg(test)]
    let node_list = Vec::<DyadPtr>::uncarry(&mut inp);
    #[cfg(not(test))]
    Vec::<DyadPtr>::uncarry(&mut inp);
    for table in &mut tables {
        let (keys, values) = <(bool, bool)>::uncarry(&mut inp);
        let entries = inp.usize();
        table.reserve(entries);
        for _ in 0..entries {
            let key = inp.word(keys);
            table.insert(key, inp.word(values));
        }
    }
    let texts = Vec::<(Box<[u8]>, DyadPtr)>::uncarry(&mut inp);
    for tape in &mut tapes {
        **tape = ParsingTape::uncarry(&mut inp);
    }
    for line in &mut lines {
        **line = HeldLine::uncarry(&mut inp);
    }
    let natives = Vec::<DyadPtr>::uncarry(&mut inp);
    let trie = RegexTrie::uncarry(&mut inp);
    let lower = Vec::<(DyadPtr, usize)>::uncarry(&mut inp);

    let parts = Rebuilt {
        nodes,
        node_bytes,
        hung,
        #[cfg(test)]
        node_list,
        texts,
        natives,
    };
    store.install(arena, tables, tapes, lines, parts);
    let base = store.arena_base();
    for &(at, target) in &arena_sites {
        // SAFETY: each site is eight bytes inside the arena just installed.
        unsafe { fix(base.add(at as usize), bases[target as usize]) };
    }

    let core = inp.bytes();
    let core_sites = Vec::<(u32, u32)>::uncarry(&mut inp);
    if core.len() != size_of::<Core>() {
        return None;
    }
    let mut built = MaybeUninit::<Core>::uninit();
    let at = built.as_mut_ptr() as *mut u8;
    // SAFETY: `core` is the bytes of a `Core` this build wrote, its addresses fixed up below and
    // its `lower` table written whole before it is read.
    let core = unsafe {
        std::ptr::copy_nonoverlapping(core.as_ptr(), at, core.len());
        for &(site, target) in &core_sites {
            fix(at.add(site as usize), bases[target as usize]);
        }
        let lower: LowerTable = lower
            .into_iter()
            .map(|(id, offset)| {
                (id, std::mem::transmute::<usize, LowerFn>(anchor().wrapping_add(offset)))
            })
            .collect();
        std::ptr::addr_of_mut!((*built.as_mut_ptr()).lower).write(lower);
        built.assume_init()
    };
    Some((store, trie, core))
}

/// The eight bytes at `at` hold an offset into the target at `base`; they become its address.
///
/// # Safety
/// `at` must be valid for eight bytes.
unsafe fn fix(at: *mut u8, base: usize) {
    let offset = std::ptr::read_unaligned(at as *const usize);
    std::ptr::write_unaligned(at as *mut usize, base.wrapping_add(offset));
}

/// `Core`'s bytes, its `lower` table's left zero: that table is written as its entries. Every
/// other field of `Core` is a word, so it has no padding.
fn core_bytes(core: &Core) -> Vec<u8> {
    let mut bytes = vec![0u8; size_of::<Core>()];
    // SAFETY: `core` is a whole `Core`, and `bytes` as long.
    unsafe {
        std::ptr::copy_nonoverlapping(
            core as *const Core as *const u8,
            bytes.as_mut_ptr(),
            size_of::<Core>(),
        )
    };
    let lower = offset_of!(Core, lower);
    bytes[lower..lower + size_of::<LowerTable>()].fill(0);
    bytes
}

/// Where one start's parts lie: what an address is written against.
pub(crate) struct Targets {
    arena: usize,
    used: usize,
    anchor: usize,
    natives: HashSet<usize>,
    /// Each object the store keeps outside its arena, by its address.
    objects: HashMap<usize, u32>,
}

impl Targets {
    fn of(store: &Store, sides: &Sides) -> Targets {
        let tables = sides.tables.iter().map(|&t| t as *const HashMap<i64, i64> as usize);
        let tapes = sides.tapes.iter().map(|&t| t as *const ParsingTape as usize);
        let lines = sides.lines.iter().map(|&l| l as *const HeldLine as usize);
        let objects =
            tables.chain(tapes).chain(lines).enumerate().map(|(i, a)| (a, OBJECT + i as u32));
        Targets {
            arena: store.arena_base() as usize,
            used: store.arena_bytes().len(),
            anchor: anchor(),
            // SAFETY: each is a callable leaf the store minted.
            natives: sides
                .natives
                .iter()
                .map(|&leaf| unsafe { callable::entry_of(leaf) })
                .collect(),
            objects: objects.collect(),
        }
    }

    /// The target `addr` lies in and its offset there: a native's entry, which stays where the
    /// binary put it, a byte of the arena or its end, or an object.
    fn place(&self, addr: usize) -> Option<(u32, usize)> {
        if self.natives.contains(&addr) {
            return Some((NATIVE, addr.wrapping_sub(self.anchor)));
        }
        if addr.wrapping_sub(self.arena) <= self.used {
            return Some((ARENA, addr - self.arena));
        }
        self.objects.get(&addr).map(|&target| (target, 0))
    }

    /// The sites among `sites` that lie in `part`, the bytes of the part at `base`, each
    /// `(offset, target)`, its eight bytes in `part` rewritten as the offset into the target.
    fn offsets(
        &self,
        part: &mut [u8],
        base: usize,
        sites: &BTreeSet<usize>,
    ) -> Result<Vec<(u32, u32)>, String> {
        sites
            .range(base..base + part.len())
            .map(|&site| {
                let at = site - base;
                let word = usize::from_ne_bytes(part[at..at + 8].try_into().expect("eight bytes"));
                let (target, offset) = self.place(word).ok_or_else(|| {
                    format!(
                        "the word at {site:#x} holds {word:#x}, an address in no part of the start"
                    )
                })?;
                part[at..at + 8].copy_from_slice(&offset.to_ne_bytes());
                Ok((at as u32, target))
            })
            .collect()
    }
}

/// A part of a start written out, each address as its target and its offset there.
pub(crate) struct Out<'a> {
    buf: Vec<u8>,
    targets: &'a Targets,
    /// Each node the part holds, and each run of bytes it points into: where the walk starts.
    nodes: Vec<DyadPtr>,
    spans: Vec<(usize, usize)>,
    /// The first address that lies in no part of the start.
    unplaced: Option<usize>,
}

impl<'a> Out<'a> {
    fn new(targets: &'a Targets) -> Self {
        Out { buf: Vec::new(), targets, nodes: Vec::new(), spans: Vec::new(), unplaced: None }
    }

    pub(crate) fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    pub(crate) fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_ne_bytes());
    }

    pub(crate) fn usize(&mut self, v: usize) {
        self.buf.extend_from_slice(&(v as u64).to_ne_bytes());
    }

    pub(crate) fn bytes(&mut self, bytes: &[u8]) {
        self.usize(bytes.len());
        self.buf.extend_from_slice(bytes);
    }

    fn ptr(&mut self, addr: usize) {
        if addr == 0 {
            self.u32(NULL);
            return;
        }
        let Some((target, offset)) = self.targets.place(addr) else {
            self.unplaced.get_or_insert(addr);
            self.u32(NULL);
            return;
        };
        self.u32(target);
        self.usize(offset);
    }

    /// Refused, naming `part`, once an address written so far lay in no part of the start.
    fn placed(&self, part: &str) -> Result<(), String> {
        match self.unplaced {
            Some(addr) => {
                Err(format!("{part} hold an address no part of the start holds: {addr:#x}"))
            }
            None => Ok(()),
        }
    }

    /// A word of a table: an address where its map's type says so, else a number.
    fn word(&mut self, w: i64, address: bool) {
        if address {
            self.ptr(w as usize);
        } else {
            self.usize(w as usize);
        }
    }
}

/// A part of a start read back, each address fixed up against `bases`, one per target.
pub(crate) struct In<'a> {
    buf: &'a [u8],
    at: usize,
    bases: &'a [usize],
}

impl<'a> In<'a> {
    fn take(&mut self, n: usize) -> &'a [u8] {
        let bytes = &self.buf[self.at..self.at + n];
        self.at += n;
        bytes
    }

    pub(crate) fn u8(&mut self) -> u8 {
        self.take(1)[0]
    }

    pub(crate) fn u32(&mut self) -> u32 {
        u32::from_ne_bytes(self.take(4).try_into().unwrap())
    }

    pub(crate) fn usize(&mut self) -> usize {
        u64::from_ne_bytes(self.take(8).try_into().unwrap()) as usize
    }

    pub(crate) fn bytes(&mut self) -> &'a [u8] {
        let n = self.usize();
        self.take(n)
    }

    fn ptr(&mut self) -> usize {
        let target = self.u32();
        if target == NULL {
            return 0;
        }
        self.bases[target as usize].wrapping_add(self.usize())
    }

    fn word(&mut self, address: bool) -> i64 {
        if address {
            self.ptr() as i64
        } else {
            self.usize() as i64
        }
    }
}

/// A value a start graph carries: written with its addresses as offsets, read back fixed up.
pub(crate) trait Carry: Sized {
    fn carry(&self, out: &mut Out);
    fn uncarry(inp: &mut In) -> Self;
}

impl Carry for DyadPtr {
    fn carry(&self, out: &mut Out) {
        if !self.is_null() {
            out.nodes.push(*self);
        }
        out.ptr(*self as usize);
    }

    fn uncarry(inp: &mut In) -> Self {
        inp.ptr() as DyadPtr
    }
}

/// Text the arena holds, by where it starts and its length.
impl Carry for NonNull<str> {
    fn carry(&self, out: &mut Out) {
        let (at, len) = (self.as_ptr() as *const u8 as usize, (self.as_ptr() as *const [u8]).len());
        out.spans.push((at, len));
        out.ptr(at);
        out.usize(len);
    }

    fn uncarry(inp: &mut In) -> Self {
        let at = inp.ptr() as *mut u8;
        let text = std::ptr::slice_from_raw_parts_mut(at, inp.usize()) as *mut str;
        NonNull::new(text).expect("a start graph's text lies in its arena")
    }
}

impl Carry for bool {
    fn carry(&self, out: &mut Out) {
        out.u8(*self as u8);
    }

    fn uncarry(inp: &mut In) -> Self {
        inp.u8() != 0
    }
}

impl Carry for u8 {
    fn carry(&self, out: &mut Out) {
        out.u8(*self);
    }

    fn uncarry(inp: &mut In) -> Self {
        inp.u8()
    }
}

impl Carry for u32 {
    fn carry(&self, out: &mut Out) {
        out.u32(*self);
    }

    fn uncarry(inp: &mut In) -> Self {
        inp.u32()
    }
}

impl Carry for u64 {
    fn carry(&self, out: &mut Out) {
        out.usize(*self as usize);
    }

    fn uncarry(inp: &mut In) -> Self {
        inp.usize() as u64
    }
}

impl Carry for usize {
    fn carry(&self, out: &mut Out) {
        out.usize(*self);
    }

    fn uncarry(inp: &mut In) -> Self {
        inp.usize()
    }
}

impl Carry for f64 {
    fn carry(&self, out: &mut Out) {
        out.usize(self.to_bits() as usize);
    }

    fn uncarry(inp: &mut In) -> Self {
        f64::from_bits(inp.usize() as u64)
    }
}

impl Carry for String {
    fn carry(&self, out: &mut Out) {
        out.bytes(self.as_bytes());
    }

    fn uncarry(inp: &mut In) -> Self {
        String::from_utf8(inp.bytes().to_vec()).expect("a start graph's text is the text written")
    }
}

impl Carry for Box<[u8]> {
    fn carry(&self, out: &mut Out) {
        out.bytes(self);
    }

    fn uncarry(inp: &mut In) -> Self {
        inp.bytes().into()
    }
}

impl Carry for Assoc {
    fn carry(&self, out: &mut Out) {
        out.u8(matches!(self, Assoc::Right) as u8);
    }

    fn uncarry(inp: &mut In) -> Self {
        if inp.u8() == 0 {
            Assoc::Left
        } else {
            Assoc::Right
        }
    }
}

impl<T: Carry> Carry for Option<T> {
    fn carry(&self, out: &mut Out) {
        match self {
            Some(v) => {
                out.u8(1);
                v.carry(out);
            }
            None => out.u8(0),
        }
    }

    fn uncarry(inp: &mut In) -> Self {
        (inp.u8() != 0).then(|| T::uncarry(inp))
    }
}

impl<T: Carry> Carry for Box<T> {
    fn carry(&self, out: &mut Out) {
        (**self).carry(out);
    }

    fn uncarry(inp: &mut In) -> Self {
        Box::new(T::uncarry(inp))
    }
}

impl<T: Carry> Carry for Vec<T> {
    fn carry(&self, out: &mut Out) {
        out.usize(self.len());
        self.iter().for_each(|v| v.carry(out));
    }

    fn uncarry(inp: &mut In) -> Self {
        let n = inp.usize();
        (0..n).map(|_| T::uncarry(inp)).collect()
    }
}

impl<T: Carry, const N: usize> Carry for [T; N] {
    fn carry(&self, out: &mut Out) {
        self.iter().for_each(|v| v.carry(out));
    }

    fn uncarry(inp: &mut In) -> Self {
        std::array::from_fn(|_| T::uncarry(inp))
    }
}

impl<A: Carry, B: Carry> Carry for (A, B) {
    fn carry(&self, out: &mut Out) {
        self.0.carry(out);
        self.1.carry(out);
    }

    fn uncarry(inp: &mut In) -> Self {
        let a = A::uncarry(inp);
        (a, B::uncarry(inp))
    }
}

impl<A: Carry, B: Carry, C: Carry> Carry for (A, B, C) {
    fn carry(&self, out: &mut Out) {
        self.0.carry(out);
        self.1.carry(out);
        self.2.carry(out);
    }

    fn uncarry(inp: &mut In) -> Self {
        let a = A::uncarry(inp);
        let b = B::uncarry(inp);
        (a, b, C::uncarry(inp))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::{LinesEnd, Parser, ScopeStack};

    /// What the value `src` gives shows, run over `start` as the command line runs it.
    fn shown(start: &mut Start, src: &str) -> String {
        let (store, trie, core) = start;
        let core = &*core;
        let mut scopes = ScopeStack::new();
        scopes.push(core.root_scope);
        // SAFETY: the root scope is a scope node from the store.
        unsafe { scopes.open_new(store, core.scope) };
        let mut p = Parser::new(src, store, trie, core, scopes).with_lower(&core.lower);
        p.read_lines(LinesEnd::TextEnd).expect("the program parses");
        let (node, bits) = p.finish().expect("the program runs").expect("it gives a value");
        // SAFETY: `node` is the dyad the parser built whose value `bits` is.
        let shown = unsafe { crate::identities::display_value(core, node, bits) };
        p.end_tail().expect("its last line ends");
        shown.expect("its value shows")
    }

    /// A start built from source that has then read `source` as a file the start reads.
    fn reading(source: String) -> Start {
        let (mut store, mut trie, mut core) = build();
        crate::identities::carried::read_text_after_start(
            &mut store,
            &mut trie,
            &mut core,
            source.leak(),
        )
        .expect("the text reads");
        (store, trie, core)
    }

    const PROGRAMS: [&str; 4] = [
        "1 + 1",
        "a := i32 7, f := fn (n := i32 ?) -> i32 ( n * a ), f.compile(), f(6)",
        "error.too_big := «a number is too big», \
         half := fn (n := i32 ?) -> i32! ( if n > 100 ( error.too_big «{n} is too big» ), n / 2 ), \
         r := half(300), «{r holds err} {r.err.size} {r.err[0].message}»",
        "point := type ( x := pub i32 ?, y := pub i32 ? ), p := point(3, 4), p.x * p.y",
    ];

    #[test]
    fn a_start_from_the_carried_graph_is_the_start_built_from_source() {
        let image = write_built().expect("a start writes its graph");
        let loaded = load(&image).expect("this build reads the graph it wrote");
        let again = write(&loaded).expect("a carried start writes its graph");
        assert!(again == image, "the carried start writes the graph it was read from");
    }

    #[test]
    fn two_starts_write_one_graph() {
        let first = write_built().expect("a start writes its graph");
        assert!(write_built().expect("a start writes its graph") == first);
    }

    #[test]
    fn a_program_runs_alike_over_the_carried_graph_and_the_built_one() {
        let image = write_built().expect("a start writes its graph");
        for program in PROGRAMS {
            let built = shown(&mut build(), program);
            // Two carried starts at once, each fixed up to its own arena.
            let mut first = load(&image).expect("this build reads the graph it wrote");
            let mut second = load(&image).expect("this build reads the graph it wrote");
            assert_eq!(shown(&mut first, program), built, "{program}");
            assert_eq!(shown(&mut second, program), built, "{program}");
        }
    }

    #[test]
    fn a_graph_another_build_wrote_is_not_read() {
        let mut image = write_built().expect("a start writes its graph");
        let key = MAGIC.len() + 4 + 8;
        image[key] ^= 1;
        assert!(load(&image).is_none());
        assert!(load(&[]).is_none());
    }

    /// Texts between zero bytes, an address into the binary, one into the heap and one into the
    /// arena, each a `u64` and a key and a value of a `u64 -> u64` map: each is a number, as its
    /// holder's type says, whatever the memory map.
    #[test]
    fn a_number_or_a_text_is_carried_as_it_is_whatever_its_value() {
        static IN_THE_BINARY: u8 = 0;
        let on_the_heap = Box::new(0u8);
        let in_the_arena = build().0.arena_base() as u64 + 8;
        let words = [
            u64::from_le_bytes(*b"\0below\0\0"),
            u64::from_le_bytes(*b"\0\0left\0\0"),
            &IN_THE_BINARY as *const u8 as u64,
            &*on_the_heap as *const u8 as u64,
            in_the_arena,
        ];
        let mut source = String::from("m := pub mut hashmap u64 -> u64");
        for (i, word) in words.iter().enumerate() {
            source += &format!(", w{i} := pub u64 {word}, m[u64 {word}] = u64 {word}");
        }
        let start = reading(source);
        let image = write(&start).expect("a number is carried as it is");
        let mut loaded = load(&image).expect("this build reads the graph it wrote");
        for (i, word) in words.iter().enumerate() {
            assert_eq!(shown(&mut loaded, &format!("w{i}")), word.to_string());
            assert_eq!(shown(&mut loaded, &format!("m[u64 {word}]")), word.to_string());
        }
    }

    #[test]
    fn a_word_its_holder_types_as_an_address_of_no_part_of_the_start_is_refused() {
        let mut start = build();
        let last = start.2.carried.len() - 1;
        start.2.carried[last] = crate::stack::here() as DyadPtr;
        let refused = write(&start).expect_err("an address of the stack is refused");
        assert!(refused.contains("an address in no part of the start"), "{refused}");
    }

    #[test]
    fn a_start_holding_compiled_code_is_refused() {
        let mut ran = build();
        shown(&mut ran, "f := fn (n := i32 ?) -> i32 ( n + 1 ), f.compile(), f(1)");
        let refused = write(&ran).expect_err("compiled code is refused");
        assert!(refused.contains("compiled code"), "{refused}");
    }
}
