// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The start graph the seed carries inside its binary: the store, the name index and the core a
//! start builds, every address written as an offset and fixed up at load (›The seed carries its
//! start graph inside its binary‹ [[R386]]). Which words hold an address, the one walk from the
//! start's roots finds; every byte of the arena or of a heap block that it does not reach is written
//! as zero.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::mem::{offset_of, size_of, MaybeUninit};
use std::ptr::NonNull;

use crate::compile::{LowerFn, LowerTable};
use crate::dyad::DyadPtr;
use crate::identities::{callable, drop_model};
use crate::parse::{Assoc, HeldLine, ParsingTape};
use crate::regex_trie::RegexTrie;
use crate::start_walk::{Entries, Reach, Walk};
use crate::store::{Rebuilt, Sides, Store};
use crate::Core;

const MAGIC: &[u8; 8] = b"logos-sg";
const VERSION: u32 = 4;
/// What the build script hashed this build from: its sources, the files it carries, its
/// toolchain and its settings. A graph another build wrote is never read.
const KEY: &str = env!("LOGOS_BUILD_KEY");

/// A null pointer, and the targets an address can lie in: the arena, the binary's code, and each
/// object outside the arena, the store's and then the heap blocks, numbered from `OBJECT` on.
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
///
/// # Errors
/// As [`build`], where the start is built from source.
pub fn start(carried: &[u8]) -> Result<(Start, bool), String> {
    match load(carried) {
        Some(start) => Ok((start, true)),
        None => Ok((build()?, false)),
    }
}

/// A start built from source: the core, then each file the seed carries.
///
/// # Errors
/// The report of the first carried file the start refuses.
pub fn build() -> Result<Start, String> {
    let mut store = Store::new();
    let mut trie = RegexTrie::new();
    let core = Core::build(&mut store, &mut trie)?;
    Ok((store, trie, core))
}

/// The graph this binary carries: a start built from source.
pub fn write_built() -> Result<Vec<u8>, String> {
    write(&build()?)
}

/// The graph `start` leaves: what the walk from its roots reaches, each address it finds written
/// as its target and its offset there.
pub fn write(start: &Start) -> Result<Vec<u8>, String> {
    let (store, _, core) = start;
    let sides = store.sides()?;
    let mut targets = Targets::of(store, &sides);
    let Out { buf: parts, nodes, spans, .. } = whole(start, &sides, &targets)?;
    let reach = reach(start, &sides, &nodes, &spans)?;
    let tables = targets.tables(&sides, &reach);
    let blocks = targets.blocks(&reach, core as *const Core as usize)?;

    let mut out = Out::new(&targets);
    out.buf.extend_from_slice(MAGIC);
    out.u32(VERSION);
    out.bytes(KEY.as_bytes());

    let mut arena = reached(store.arena_bytes(), &reach.arena);
    let sites = targets.offsets(&mut arena, targets.arena, &reach.sites)?;
    out.bytes(&arena);
    out.sites(&sites);
    let s = &sides;
    for count in [s.nodes, s.node_bytes, s.hung, tables.len(), s.tapes.len(), s.lines.len()] {
        out.usize(count);
    }
    out.usize(blocks.len());
    for &block in &blocks {
        let walked = &reach.blocks[&block];
        // SAFETY: the walk read the block's header for its length, and it outlives the start.
        let bytes = unsafe { std::slice::from_raw_parts(block as *const u8, walked.len()) };
        let mut bytes = reached(bytes, walked);
        let sites = targets.offsets(&mut bytes, block, &reach.sites)?;
        out.bytes(&bytes);
        out.sites(&sites);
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
    write_tables(&mut out, &tables)?;
    out.buf.extend_from_slice(&parts);

    let mut core_bytes = core_bytes(core);
    let sites = targets.offsets(&mut core_bytes, core as *const Core as usize, &reach.sites)?;
    out.bytes(&core_bytes);
    out.sites(&sites);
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
fn reach(
    start: &Start,
    sides: &Sides,
    nodes: &[DyadPtr],
    spans: &[(usize, usize)],
) -> Result<Reach, String> {
    let mut walk = Walk::new(&start.0, &start.2, sides);
    walk.core()?;
    nodes.iter().try_for_each(|&p| walk.root(p))?;
    spans.iter().try_for_each(|&(at, len)| walk.bytes(at, len))?;
    walk.finish()
}

/// `bytes` with each byte the walk did not reach written as zero.
fn reached(bytes: &[u8], walked: &[bool]) -> Vec<u8> {
    bytes.iter().zip(walked).map(|(&byte, &reached)| if reached { byte } else { 0 }).collect()
}

/// Each table: whether its keys and its values are addresses, as the walk read them off the
/// types of the maps that hold it, then its entries in order.
fn write_tables(out: &mut Out, tables: &[(&HashMap<i64, i64>, Entries)]) -> Result<(), String> {
    for &(table, Entries { keys, values }) in tables {
        (keys, values).carry(out);
        let mut written = Vec::new();
        for (&key, &value) in table {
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
    let arena_sites = inp.sites();
    let [nodes, node_bytes, hung, tables, tapes, lines] = [(); 6].map(|_| inp.usize());
    let blocks = (0..inp.usize()).map(|_| (inp.bytes(), inp.sites())).collect::<Vec<_>>();

    let mut store = Store::new();
    let mut tables = vec![HashMap::<i64, i64>::new(); tables];
    let mut tapes: Vec<Box<ParsingTape>> = (0..tapes).map(|_| Box::default()).collect();
    let mut lines: Vec<Box<HeldLine>> = (0..lines).map(|_| Box::default()).collect();
    let mut made = Vec::with_capacity(blocks.len());
    for (bytes, _) in &blocks {
        // SAFETY: the word that addresses the block owns it, as it owned the one the start made.
        let block = unsafe { drop_model::heap_alloc(bytes.len()) };
        if block.is_null() {
            // SAFETY: each was just made, and nothing holds it yet.
            made.iter().for_each(|&b| unsafe { drop_model::heap_free(b) });
            return None;
        }
        // SAFETY: the block was just made `bytes.len()` long.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), block, bytes.len()) };
        made.push(block);
    }
    let mut bases = vec![store.arena_base() as usize, anchor()];
    bases.extend(tapes.iter().map(|t| &**t as *const ParsingTape as usize));
    bases.extend(lines.iter().map(|l| &**l as *const HeldLine as usize));
    bases.extend(tables.iter().map(|t| std::ptr::from_ref(t) as usize));
    bases.extend(made.iter().map(|&b| b as usize));
    for (&block, (_, sites)) in made.iter().zip(&blocks) {
        // SAFETY: the block is as long as the part `Targets::offsets` found the sites in, and the
        // key above says this build wrote them.
        unsafe { sites.fix(block, &bases) };
    }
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
    // SAFETY: the arena just installed is as long as the part `Targets::offsets` found the sites
    // in, and the key above says this build wrote them.
    unsafe { arena_sites.fix(store.arena_base(), &bases) };

    let core = inp.bytes();
    let core_sites = inp.sites();
    if core.len() != size_of::<Core>() {
        return None;
    }
    let mut built = MaybeUninit::<Core>::uninit();
    let at = built.as_mut_ptr() as *mut u8;
    // SAFETY: `core` is the bytes of a `Core` this build wrote, as long as one by the check above,
    // so each site `Targets::offsets` found in it lies in `built`; its `lower` table is written
    // whole before it is read.
    let core = unsafe {
        std::ptr::copy_nonoverlapping(core.as_ptr(), at, core.len());
        core_sites.fix(at, &bases);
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

/// The words of one part that hold an address, read where the image holds them: the offset of each
/// that points into the arena, then the offset and the target of each other.
struct Sites<'a> {
    arena: &'a [[u8; 4]],
    others: &'a [[u8; 8]],
}

impl Sites<'_> {
    /// Each word of the part at `part` that holds an address, fixed up against `bases`.
    ///
    /// # Safety
    /// `part` must hold the whole part `Targets::offsets` found the sites in: each is the offset
    /// of eight bytes inside it.
    unsafe fn fix(&self, part: *mut u8, bases: &[usize]) {
        let arena = bases[ARENA as usize];
        for &at in self.arena {
            fix(part.add(u32::from_ne_bytes(at) as usize), arena);
        }
        for &[a, b, c, d, target @ ..] in self.others {
            let at = u32::from_ne_bytes([a, b, c, d]) as usize;
            fix(part.add(at), bases[u32::from_ne_bytes(target) as usize]);
        }
    }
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
    /// Each object outside the arena, by its address.
    objects: HashMap<usize, u32>,
}

impl Targets {
    fn of(store: &Store, sides: &Sides) -> Targets {
        let tapes = sides.tapes.iter().map(|&t| t as *const ParsingTape as usize);
        let lines = sides.lines.iter().map(|&l| l as *const HeldLine as usize);
        let objects = tapes.chain(lines).enumerate().map(|(i, a)| (a, OBJECT + i as u32));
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

    /// Each table a map the walk reached holds, made an object, in birth order. Any other lies in
    /// no part of the start, so a word holding its address is refused.
    fn tables<'s>(
        &mut self,
        sides: &Sides<'s>,
        reach: &Reach,
    ) -> Vec<(&'s HashMap<i64, i64>, Entries)> {
        let at = |table: &HashMap<i64, i64>| std::ptr::from_ref(table) as usize;
        let held: Vec<_> = sides
            .tables
            .iter()
            .filter_map(|&table| Some((table, *reach.tables.get(&at(table))?)))
            .collect();
        let first = OBJECT + self.objects.len() as u32;
        self.objects.extend(held.iter().enumerate().map(|(i, &(t, _))| (at(t), first + i as u32)));
        held
    }

    /// Each block the walk reached, made an object, in an order no address decides: those the core
    /// owns, then those the arena owns, each by where its owner lies, then those each block owns,
    /// in turn.
    fn blocks(&mut self, reach: &Reach, core: usize) -> Result<Vec<usize>, String> {
        let mut order: Vec<usize> = Vec::new();
        let mut seen = HashSet::new();
        let mut owned = |from: usize, len: usize, order: &mut Vec<usize>| {
            for &site in reach.sites.range(from..from + len) {
                // SAFETY: the walk read each site's word, in a part that outlives the start.
                let word = unsafe { std::ptr::read_unaligned(site as *const usize) };
                if reach.blocks.contains_key(&word) && seen.insert(word) {
                    order.push(word);
                }
            }
        };
        owned(core, size_of::<Core>(), &mut order);
        owned(self.arena, self.used, &mut order);
        let mut next = 0;
        while let Some(&block) = order.get(next) {
            owned(block, reach.blocks[&block].len(), &mut order);
            next += 1;
        }
        if order.len() != reach.blocks.len() {
            return Err("the walk reached a block no part of the start owns".into());
        }
        let first = OBJECT + self.objects.len() as u32;
        self.objects.extend(order.iter().enumerate().map(|(i, &b)| (b, first + i as u32)));
        Ok(order)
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

    /// The `(offset, target)` of each word of a part that holds an address, as [`Sites`] reads them.
    fn sites(&mut self, sites: &[(u32, u32)]) {
        let (arena, others): (Vec<_>, Vec<_>) =
            sites.iter().partition(|&&(_, target)| target == ARENA);
        self.usize(arena.len());
        arena.iter().for_each(|&(at, _)| self.u32(at));
        self.usize(others.len());
        others.iter().for_each(|&(at, target)| {
            self.u32(at);
            self.u32(target);
        });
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

    /// A count, then as many chunks of `N` bytes.
    fn chunks<const N: usize>(&mut self) -> &'a [[u8; N]] {
        let n = self.usize();
        self.take(n * N).as_chunks().0
    }

    fn sites(&mut self) -> Sites<'a> {
        Sites { arena: self.chunks(), others: self.chunks() }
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
        given(start, src).unwrap_or_else(|refused| panic!("{src}: {refused}"))
    }

    /// As [`shown`], or the report of the error that refuses `src`.
    fn given(start: &mut Start, src: &str) -> Result<String, String> {
        let report = |e| crate::report::parse_message(&e);
        let (store, trie, core) = start;
        let core = &*core;
        let mut scopes = ScopeStack::new();
        scopes.push(core.root_scope);
        // SAFETY: the root scope is a scope node from the store.
        unsafe { scopes.open_new(store, core.scope) };
        let mut p = Parser::new(src, store, trie, core, scopes).with_lower(&core.lower);
        p.read_lines(LinesEnd::TextEnd).map_err(report)?;
        let (node, bits) = p.finish().map_err(report)?.expect("it gives a value");
        // SAFETY: `node` is the dyad the parser built whose value `bits` is.
        let shown = unsafe { crate::identities::display_value(core, node, bits) };
        p.end_tail().map_err(report)?;
        p.exit().map_err(report)?;
        Ok(shown.expect("its value shows"))
    }

    /// `start` reads `source` as a file the start reads.
    fn read(start: &mut Start, source: String) {
        let (store, trie, core) = start;
        crate::identities::carried::read_text_after_start(store, trie, core, source.leak())
            .expect("the text reads");
    }

    /// A start built from source that has then read `source` as a file the start reads.
    fn reading(source: String) -> Start {
        let mut start = build().expect("the start reads every carried file");
        read(&mut start, source);
        start
    }

    const PROGRAMS: [&str; 7] = [
        "1 + 1",
        "a := i32 7, f := fn (n := i32) -> i32 ( n * a ), f.compile(), f(6)",
        "f := fn (a := i32, b := i32) -> i32 ( a / b ), f.compile(), \
         own := fn (rhs := dyad) -> cr.Value ( cr.iadd_imm(translate(rhs), 40) ), \
         i32.div.translations.set(cr, own), \
         g := fn (a := i32, b := i32) -> i32 ( a / b ), g.compile(), f(7, 2) * 100 + g(7, 2)",
        "error.too_big := «a number is too big», \
         half := fn (n := i32) -> i32! ( if n > 100 ( error.too_big «{n} is too big» ), n / 2 ), \
         r := half(300), «{r holds err} {r.err.size} {r.err[0].message}»",
        "point := type ( x := pub i32, y := pub i32 ), p := point(3, 4), p.x * p.y",
        "(vec == logos_v0_1_0.vec) and (type == logos_v0_1_0.type) and (i32 == logos_v0_1_0.i32)",
        "f := fn () -> i32 ( x := logos_v0_1_0.vec i32 [1, 2], x[1] ), f.compile(), f()",
    ];

    #[test]
    fn a_start_from_the_carried_graph_is_the_start_built_from_source() {
        let image = write_built().expect("a start writes its graph");
        let loaded = load(&image).expect("this build reads the graph it wrote");
        let again = write(&loaded).expect("a carried start writes its graph");
        assert!(again == image, "the carried start writes the graph it was read from");
    }

    /// The version's body is the root scope, which points back at it, so a walk from either meets
    /// the other: one node holds both ways, however often the graph is written.
    #[test]
    fn the_version_and_its_scope_are_one_pair_in_a_built_start_and_a_carried_one() {
        use crate::identities::{meta, scope};
        let holds = |start: &Start| {
            let core = &start.2;
            let mut names = ScopeStack::new();
            names.push(core.root_scope);
            let named = names.resolve(&start.1, "logos_v0_1_0").expect("the root names it");
            assert_eq!(named.identity, core.version);
            // SAFETY: the version carries a record and the root scope is a scope node.
            unsafe {
                assert_eq!(meta::body_of(core.version), core.root_scope);
                assert_eq!(scope::kept_as(core.root_scope), core.version);
            }
        };
        let built = build().expect("the start reads every carried file");
        holds(&built);
        let image = write(&built).expect("a start writes its graph");
        let first = load(&image).expect("this build reads the graph it wrote");
        holds(&first);
        let again = write(&first).expect("a carried start writes its graph");
        assert!(again == image, "the carried start writes the graph it was read from");
        holds(&load(&again).expect("this build reads the graph it wrote"));
    }

    /// The binding each line of the version's body holds, once a program has read the body.
    fn version_lines(start: &mut Start) -> Vec<DyadPtr> {
        use crate::identities::{declare, scope};
        let size = shown(start, "logos_v0_1_0.body.dyads.size");
        // SAFETY: the root scope is a scope node whose lines the program read, each a `:=` line.
        let lines: Vec<_> = unsafe {
            let lines = scope::exprs_of(start.2.root_scope).expect("the program read them");
            lines.iter().map(|&line| declare::binding_of(line)).collect()
        };
        assert_eq!(size, lines.len().to_string());
        lines
    }

    /// The names of the version, one for each of `lines`.
    fn spelled(lines: &[DyadPtr]) -> Vec<String> {
        // SAFETY: each is the binding a `:=` line holds.
        lines.iter().map(|&name| unsafe { crate::binding::Binding::spelling(name) }).collect()
    }

    /// The version's body holds its names as any type's does, Rust's and the core files' alike, in
    /// the order they were declared (›A type keeps its fields in its `body` …‹ [[R392]]).
    #[test]
    fn the_versions_body_has_one_line_for_each_name_it_holds() {
        let built = build().expect("the start reads every carried file");
        let image = write(&built).expect("a start writes its graph");
        let carried = load(&image).expect("this build reads the graph it wrote");
        let [names, again] = [built, carried].map(|mut start| {
            let lines = version_lines(&mut start);
            let once: std::collections::HashSet<_> = lines.iter().collect();
            assert_eq!(once.len(), lines.len(), "each name has one line");
            let names = spelled(&lines);
            // The word's parse needs the text a program writes, which a line has none of.
            let at = names.iter().position(|n| n == "«").expect("Rust declares it");
            let quote = format!("line := dyad logos_v0_1_0.body.dyads[{at}], line.rhs");
            let refused = given(&mut start, &quote).expect_err("no text is written there");
            assert!(refused.contains("this is not a valid literal"), "{refused}");
            names
        });
        assert_eq!(names, again, "a carried start gives the lines a built one does");
        let place = |name: &str| names.iter().position(|n| n == name).expect(name);
        assert!(["i32", "string", "type", "error", "vec", "+"].map(place).is_sorted(), "{names:?}");
        assert!(!names.iter().any(|n| n == "hops"), "a name without `pub` is its file's own");
    }

    #[test]
    fn the_versions_body_is_not_read_before_the_start_ends() {
        let (mut store, mut trie, core) = build().expect("the start reads every carried file");
        let read = "lines := logos_v0_1_0.body.dyads.size";
        let refused =
            crate::identities::carried::read_text_after_start(&mut store, &mut trie, &core, read)
                .expect_err("a later file may still add a name");
        assert!(refused.contains("nothing reads its `body`"), "{refused}");
    }

    /// The names of the version a program cannot compare bare, since their word needs more beside
    /// it (`free`), or is another value at each place (`here`).
    #[rustfmt::skip]
    const NOT_COMPARED: &[&str] = &[
        r"[0-9]+(?:\.[0-9]+)?", "«", "#", "=", "-", "-", "not", "else", "in", "..", "->", "(", ")", "return", ":=", ".:", ":", ",", "[A-Za-z_][A-Za-z0-9_]*", r"[^A-Za-z0-9_\s()\[\],«»#]+", ".", "[", "]", "{", "}", "@", "&", "of", "alloc", "move", "free", "hashmap", "holds", "!", "try", "here", "caller", "error.out_of_memory", "error.no_whole_number", "error.unreadable_word", "+", "*", "/", "%",
    ];

    /// Every name of the version is one identity, bare and through it, on both tiers, and its line
    /// of the version's body holds that identity (›A version of Logos is a type, `logos_v0_1_0`:
    /// the core files write its fields inside `logos_v0_1_0 ( … )` …‹ [[R408]]).
    #[test]
    fn each_name_of_the_version_is_one_identity_bare_and_through_it() {
        let mut start = build().expect("the start reads every carried file");
        let mut not_compared = Vec::new();
        for (at, name) in spelled(&version_lines(&mut start)).into_iter().enumerate() {
            let through = format!("logos_v0_1_0.{name}");
            let tiers = |sides: String| {
                let f = format!("f := fn () -> bool ( {sides} )");
                [format!("{f}, f()"), format!("{f}, f.compile(), f()")]
            };
            if tiers(format!("{name} == {name}"))
                .iter()
                .any(|src| given(&mut start, src).as_deref() != Ok("true"))
            {
                not_compared.push(name);
                continue;
            }
            for sides in [
                format!("{name} == {through}"),
                format!("{through} == {name}"),
                format!("{through} == {through}"),
            ] {
                for src in tiers(sides) {
                    assert_eq!(given(&mut start, &src).as_deref(), Ok("true"), "{src}");
                }
            }
            let line = format!("line := dyad logos_v0_1_0.body.dyads[{at}], line.rhs == {name}");
            assert_eq!(given(&mut start, &line).as_deref(), Ok("true"), "{line}");
        }
        assert_eq!(not_compared, NOT_COMPARED);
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
            let built = shown(&mut build().expect("the start reads every carried file"), program);
            // Two carried starts at once, each fixed up to its own arena.
            let mut first = load(&image).expect("this build reads the graph it wrote");
            let mut second = load(&image).expect("this build reads the graph it wrote");
            assert_eq!(shown(&mut first, program), built, "{program}");
            assert_eq!(shown(&mut second, program), built, "{program}");
        }
    }

    #[test]
    fn a_graph_another_build_wrote_is_not_read() {
        let image = write_built().expect("a start writes its graph");
        let (version, key) = (MAGIC.len(), MAGIC.len() + 4 + 8);
        for byte in [0, version, key, key + KEY.len() - 1] {
            let mut foreign = image.clone();
            foreign[byte] ^= 1;
            assert!(load(&foreign).is_none(), "byte {byte} is another's");
        }
        assert!(load(&[]).is_none());
    }

    /// How many tables `start`'s store holds.
    fn tables(start: &Start) -> usize {
        start.0.sides().expect("it holds no compiled code").tables.len()
    }

    #[test]
    fn a_table_no_map_holds_is_not_carried() {
        let mut start = reading("m := pub mut hashmap i32 -> i32, m.set(1, 2)".into());
        let image = write(&start).expect("a start writes its graph");
        let left = start.0.alloc_table();
        // SAFETY: the store just made the table and keeps it.
        unsafe { (*left).insert(7, left as i64) };
        assert!(write(&start).expect("it writes again") == image, "it is in the graph");
        let mut loaded = load(&image).expect("this build reads the graph it wrote");
        assert!(tables(&loaded) < tables(&start) - 1, "the start itself leaves some behind");
        assert_eq!(shown(&mut loaded, "m[1]"), "2");
    }

    /// A start whose last carried table is that of its map `kept`, and a program that makes the
    /// tables of `m0` to `m129` after it, then sets key 1000 of each to its number and of `kept`
    /// to 7.
    fn many_maps() -> (Start, String) {
        let start = reading("kept := pub mut hashmap i32 -> i32, kept.set(1, 2)".into());
        let image = write(&start).expect("a start writes its graph");
        let made = |i| format!("m{i} := mut hashmap i32 -> i32, m{i}.set({i}, 1), ");
        let later = |i| format!("m{i}.set(1000, {i}), ");
        let program = (0..130).map(made).chain((0..130).map(later)).collect::<String>();
        let loaded = load(&image).expect("this build reads the graph it wrote");
        (loaded, program + "kept.set(1000, 7), ")
    }

    /// The tables on either side of each chunk's end take a new key where they were made: the
    /// start's own last, which fills the first chunk, and the program's.
    #[test]
    fn a_map_s_table_stays_where_it_was_made() {
        let (mut start, program) = many_maps();
        let carried = tables(&start);
        let read = "kept[1] + kept[1000] + m0[1000] + m63[1000] + m64[1000]";
        assert_eq!(shown(&mut start, &(program + read)), "136");
        let tables = start.0.sides().expect("it holds no compiled code").tables;
        assert_eq!(*tables[carried - 1], HashMap::from([(1, 2), (1000, 7)]));
        for (i, table) in (0..130).zip(&tables[carried..]) {
            assert_eq!(**table, HashMap::from([(i, 1), (1000, i)]), "m{i}");
        }
    }

    #[test]
    fn a_compiled_function_writes_each_map_s_table_where_it_was_made() {
        let (mut start, program) = many_maps();
        let maps = ["kept", "m0", "m63", "m64", "m127", "m128"];
        let set = maps.map(|m| format!("{m}.set(n, n), ")).concat();
        let sum = maps.map(|m| format!("{m}[n] + {m}[1000]")).join(" + ");
        let f = format!("f := fn (n := i32) -> i32 ( {set}{sum} ), f.compile(), f(2000)");
        let numbers = 7 + 63 + 64 + 127 + 128;
        assert_eq!(shown(&mut start, &(program + &f)), (6 * 2000 + numbers).to_string());
    }

    /// The address of a table no map holds is in no part of the graph: a word that holds one is
    /// refused where the walk reads it, and where its part is written.
    #[test]
    fn the_address_of_a_table_no_map_holds_is_refused() {
        let mut start = build().expect("the start reads every carried file");
        let left = start.0.alloc_table();
        let last = start.2.carried.len() - 1;
        let section = start.2.carried[last].replace(left as DyadPtr);
        let refused = write(&start).expect_err("the walk refuses it");
        assert!(refused.contains("an address in no part of the start"), "{refused}");
        start.2.carried[last].set(section);

        let sides = start.0.sides().expect("it holds no compiled code");
        let mut targets = Targets::of(&start.0, &sides);
        let Out { nodes, spans, .. } = whole(&start, &sides, &targets).expect("the parts write");
        let reach = reach(&start, &sides, &nodes, &spans).expect("the walk ends");
        targets.tables(&sides, &reach);
        for &table in &sides.tables {
            let table = std::ptr::from_ref(table) as usize;
            let mut part = table.to_ne_bytes();
            let at = part.as_ptr() as usize;
            let written = targets.offsets(&mut part, at, &BTreeSet::from([at]));
            assert_eq!(written.is_ok(), reach.tables.contains_key(&table), "{written:?}");
        }
    }

    /// Texts between zero bytes, an address into the binary, one into the heap and one into the
    /// arena, each a `u64` and a key and a value of a `u64 -> u64` map: each is a number, as its
    /// holder's type says, whatever the memory map.
    #[test]
    fn a_number_or_a_text_is_carried_as_it_is_whatever_its_value() {
        static IN_THE_BINARY: u8 = 0;
        let on_the_heap = Box::new(0u8);
        let mut start = build().expect("the start reads every carried file");
        let in_the_arena = start.0.arena_base() as u64 + 8;
        let words = [
            u64::from_le_bytes(*b"\0below\0\0"),
            u64::from_le_bytes(*b"\0\0left\0\0"),
            &IN_THE_BINARY as *const u8 as u64,
            &*on_the_heap as *const u8 as u64,
            in_the_arena,
        ];
        let mut source = String::from("m := pub mut hashmap u64 -> u64");
        for (i, word) in words.iter().enumerate() {
            source += &format!(", w{i} := pub u64 {word}, m.set(u64 {word}, u64 {word})");
        }
        read(&mut start, source);
        let image = write(&start).expect("a number is carried as it is");
        let mut loaded = load(&image).expect("this build reads the graph it wrote");
        for (i, word) in words.iter().enumerate() {
            assert_eq!(shown(&mut loaded, &format!("w{i}")), word.to_string());
            assert_eq!(shown(&mut loaded, &format!("m[u64 {word}]")), word.to_string());
        }
    }

    /// A `vec` the start holds: its block is carried at its capacity, and reads, compiled code
    /// and a growth that frees it act over the carried start as over the built one.
    #[test]
    fn a_vec_the_start_holds_is_carried_with_its_block() {
        let source = "v := pub mut vec u64 [1, 2, 3], v.append(4)";
        let mut built = reading(source.into());
        let image = write(&built).expect("a block `alloc` made is carried");
        assert!(write(&reading(source.into())).expect("it writes again") == image);
        let mut loaded = load(&image).expect("this build reads the graph it wrote");
        let programs = [
            ("v.size", "4"),
            ("v.capacity", "6"),
            ("v.at(0) * 1000 + v.at(1) * 100 + v.at(2) * 10 + v.at(3)", "1234"),
            ("g := fn () -> u64 ( v.at(1) + v.at(3) ), g.compile(), g()", "6"),
            ("v.append(5), v.append(6), v.append(7), v.capacity", "12"),
            ("v.at(4) * 100 + v.at(5) * 10 + v.at(6)", "567"),
        ];
        for (program, shows) in programs {
            assert_eq!(shown(&mut built, program), shows, "{program}");
            assert_eq!(shown(&mut loaded, program), shows, "{program}");
        }
    }

    /// A type a start file names by its bits is made as the file is read, and the carried start holds
    /// that one: a program that names it reads the same type, and one no file names is made then.
    #[test]
    fn a_width_a_start_file_names_is_one_type_over_the_carried_graph() {
        let source = "kept := pub static type u30, most := pub u30 1073741823, \
                      add := pub fn (a := u30, b := u30) -> u30 ( a + b ), \
                      pair := pub type ( n := pub u5, on := pub bool1 )";
        let programs = [
            ("u30 == kept", "true"),
            ("most:type == u30", "true"),
            ("most + 2", "1"),
            ("add(most, 3)", "2"),
            ("f := fn (a := u30) -> u30 ( add(a, 1) * 2 ), f.compile(), f(most)", "0"),
            ("p := pair(31, true), p.n + 2", "1"),
            ("p := pair(31, true), p.on", "true"),
            ("u29 536870911 + 2", "1"),
            ("u29 == kept", "false"),
        ];
        assert_carried(source, &programs);
    }

    /// The start that read `source` is carried, and each program shows the same over it and over
    /// two starts loaded from its graph. Each program ends before the next one reads, so none may
    /// end what the start holds.
    fn assert_carried(source: &str, programs: &[(&str, &str)]) {
        let built = reading(source.into());
        let image = write(&built).expect("the graph is written");
        assert!(write(&reading(source.into())).expect("it writes again") == image);
        let mut starts = vec![built];
        for _ in 0..2 {
            let loaded = load(&image).expect("this build reads the graph it wrote");
            let again = write(&loaded).expect("a carried start writes its graph");
            assert!(again == image, "the carried start writes the graph it was read from");
            starts.push(loaded);
        }
        for (program, shows) in programs {
            for (at, start) in starts.iter_mut().enumerate() {
                assert_eq!(shown(start, program), *shows, "start {at}: {program}");
            }
        }
    }

    /// A node a `dyad` line made is carried with the `dyad` place that holds it, whatever type its
    /// value has.
    #[test]
    fn a_node_a_dyad_place_made_is_carried_with_its_place() {
        let source = "V := pub static dyad 5, narrow := pub static dyad (i32 7), \
                      kind := pub static dyad (type i32), \
                      pt := pub type ( x := pub i32, y := pub i64 ), \
                      record := pub static dyad (pt(3, 4)), \
                      none := pub type ( ), bare := pub static dyad (none ()), \
                      owner := pub static dyad (try alloc 1 of (dyad 9)), \
                      cells := pub mut vec dyad [dyad 5, dyad (i32 6)], \
                      at := pub fn () -> @ own @dyad ( &V ), \
                      count := pub fn () -> i64 ( n := static mut dyad 1, was := i64 n, \
                      n = dyad (was + 1), was ), \
                      M := pub mut dyad 5";
        let programs = [
            ("V + 1", "6"),
            ("narrow + 1", "8"),
            ("kind", "i32"),
            ("record.y * 10 + record.x", "43"),
            ("bare:type == none", "true"),
            ("owner@ + 1", "10"),
            ("cells.at(0) + cells.at(1)", "11"),
            ("at()@ + 1", "6"),
            ("f := fn () -> @ own @dyad ( at() ), f.compile(), f()@ + 1", "6"),
            ("f := fn () -> dyad ( V ), f.compile(), f() + 1", "6"),
            ("count()", "1"),
            ("count()", "2"),
            ("M = dyad (try alloc 1 of i32 3), M@", "3"),
            ("M@ + 1", "4"),
            ("M = dyad (type i64), M", "i64"),
            ("W := mut dyad V, W = dyad 9, W + V", "14"),
            ("V + 1", "6"),
        ];
        assert_carried(source, &programs);
    }

    /// A dyad that nothing but an `@dyad` reaches is carried whole with that address (›A start's
    /// addresses are found by one walk from the root; each holder's type places what it holds‹
    /// [[R404]]).
    #[test]
    fn a_dyad_is_carried_with_the_address_that_reaches_it() {
        let source = "mk := fn () -> @dyad ( here.scope ), at := pub static mk()";
        let programs = [("at@:type == scope", "true"), ("at.back@:type == scope", "true")];
        assert_carried(source, &programs);
    }

    /// A node written into a `vec`'s cell or a record's field while the start is read is carried
    /// with the place that holds it, after the name it was written from has ended.
    #[test]
    fn a_node_written_into_a_cell_or_a_field_is_carried_with_it() {
        let source = "cells := pub mut vec dyad [dyad 5], cells.append(dyad 6), \
                      r := pub type ( d := pub mut dyad ? ), \
                      mk := fn () -> r ( x := dyad 5, r (x) ), R := pub mut mk(), \
                      Y := pub static dyad 9";
        let programs = [
            ("cells.at(0) + 1", "6"),
            ("cells.at(1) + 1", "7"),
            ("R.d + 1", "6"),
            ("f := fn () -> dyad ( cells.at(1) ), f.compile(), f() + 1", "7"),
            ("cells.append(dyad 7), cells.at(1) + cells.at(2)", "13"),
            ("Y + 1", "10"),
        ];
        assert_carried(source, &programs);
    }

    /// A node that is its type word alone is carried as one node, told from any other by its
    /// address, wherever the place that holds it stands: at the top, in a type, in a function or
    /// in a `vec`'s cell.
    #[test]
    fn a_node_that_holds_nothing_is_carried_as_one_node() {
        let source = "mark := pub static dyad void, kept := pub static &mark, \
                      t := pub type ( V := static dyad void, W := static pub mut dyad 5, \
                      at := static pub fn () -> @ own @dyad ( &V ), \
                      is_v := static pub fn (p := @ own @dyad) -> bool ( p == &V ) ), \
                      once := pub fn () -> @ own @dyad ( S := static dyad void, &S ), \
                      cells := pub mut vec dyad [dyad void, dyad 5], \
                      M := pub static mut dyad void";
        let programs = [
            ("mark:type == void", "true"),
            ("p := &mark, p == &mark", "true"),
            ("kept == &mark", "true"),
            ("w := dyad void, p := &w, p == &mark", "false"),
            ("t.at()@:type == void", "true"),
            ("t.is_v(t.at())", "true"),
            ("t.is_v(&mark)", "false"),
            ("f := fn () -> bool ( t.is_v(t.at()) ), f.compile(), f()", "true"),
            ("t.at.compile(), t.is_v.compile(), t.is_v(t.at())", "true"),
            ("t.W + 1", "6"),
            ("t.W = dyad void, t.W:type == void", "true"),
            ("t.W:type == void", "true"),
            ("once() == once()", "true"),
            ("cells.at(0):type == void", "true"),
            ("cells.at(1) + 1", "6"),
            ("M = dyad 5, M + 1", "6"),
            ("M + 1", "6"),
            ("M = dyad void, M:type == void", "true"),
            ("M:type == void", "true"),
            ("mark:type == void", "true"),
        ];
        assert_carried(source, &programs);
    }

    /// A function whose body is Rust code is found again at that code's address in a carried
    /// start, however often the graph is written, and the word that declares one stays out of
    /// reach.
    #[test]
    fn an_extern_function_runs_over_the_carried_graph() {
        let source = "digits := pub extern «logos_test_digits» fn (a := i64, b := i64, c := i64) \
                      -> i64, seven := pub extern «logos_test_seven» fn () -> i64, \
                      holder := pub type ( n := pub i64, \
                      words := static pub extern «logos_test_words» fn (a := i64) -> i64 )";
        let through = "ap := fn (f := fn (a := i64) -> i64) -> i64 ( f(5) )";
        let place = "c := fn () -> i64 ( h := mut fn (a := i64) -> i64, h = holder.words, h(5) )";
        let same = "fn (a := i64, b := i64, c := i64) -> i64";
        let mut built = reading(source.into());
        let image = write(&built).expect("a start that read `extern` writes its graph");
        assert!(write(&reading(source.into())).expect("it writes again") == image);
        let mut loaded = load(&image).expect("this build reads the graph it wrote");
        let again = write(&loaded).expect("a carried start writes its graph");
        assert!(again == image, "the carried start writes the graph it was read from");
        for (program, shows) in [
            ("digits(1, 2, seven())", Ok("127")),
            ("g := fn () -> i64 ( digits(4, 5, 6) + seven() ), g.compile(), g()", Ok("463")),
            ("h := extern «logos_test_seven» fn () -> i64, h()", Err("unknown name `extern`")),
            (&format!("{through}, ap(holder.words)"), Ok("2")),
            (&format!("{through}, ap.compile(), ap(holder.words)"), Ok("2")),
            (&format!("{place}, c()"), Ok("2")),
            (&format!("{place}, c.compile(), c()"), Ok("2")),
            (&format!("digits:type == {same}"), Ok("true")),
            ("holder.words:type == fn (a := i64) -> i64", Ok("true")),
        ] {
            let shows = shows.map(String::from).map_err(String::from);
            assert_eq!(given(&mut built, program), shows, "{program}");
            assert_eq!(given(&mut loaded, program), shows, "{program}");
        }
    }

    /// A type the start holds is carried with the place entry its record keeps, so a place of it
    /// reads over the carried start as over the built one, at the top and in a compiled function:
    /// a number, a record, one kept behind a pointer for its `free`, and one a `parse` line
    /// builds, held as its node's address.
    #[test]
    fn a_place_of_a_carried_type_reads_as_over_the_built_start() {
        let source = "sc := pub i32 5, \
                      pt := pub type ( x := pub i32, y := pub i32 ), \
                      fr := pub type ( n := pub mut i32, free := static pub fn () -> void ( ) ), \
                      pr := pub type ( n := pub mut i32, parse := static fn (tape := \
                      parsing_tape) -> void! ( tape.is_constructed[0] = true ) )";
        let mut built = reading(source.into());
        let image = write(&built).expect("a start that read its types writes its graph");
        let mut loaded = load(&image).expect("this build reads the graph it wrote");
        let sum = "v := fr(5), p := pt(3, 4), v.n + p.x * p.y + sc";
        let programs = [
            (sum.to_string(), "22"),
            (format!("g := fn () -> i32 ( {sum} ), g.compile(), g()"), "22"),
            ("h := fn (q := pr) -> i32 ( i32 1 ), h.compile(), sc".into(), "5"),
        ];
        for (program, shows) in programs {
            assert_eq!(shown(&mut built, &program), shows, "{program}");
            assert_eq!(shown(&mut loaded, &program), shows, "{program}");
        }
    }

    /// A signature the start minted is carried with its parameter record, so a call through a
    /// parameter or a place of it reads its arguments over the carried start as over the built
    /// one, on both tiers.
    #[test]
    fn a_signature_the_start_minted_is_carried_with_its_parameters() {
        let image = write_built().expect("a start writes its graph");
        let mut loaded = load(&image).expect("this build reads the graph it wrote");
        let mut built = build().expect("the start reads every carried file");
        let programs = [
            (
                "k := fn () -> u64 ( 5 ), each := fn (f := fn () -> u64) -> u64 ( f() ), each(k)",
                "5",
            ),
            (
                "k := fn () -> void ( ), \
                 c := fn () -> i32 ( h := mut fn () -> void, h = k, h(), 1 ), c.compile(), c()",
                "1",
            ),
            (
                "t := type ( x := pub i32, n := pub static fn () -> u64 ( 3 ) ), \
                 c := fn () -> u64 ( h := mut fn () -> u64, h = t.n, h() ), c()",
                "3",
            ),
            (
                "a := fn (t := type) -> bool ( true ), \
                 ap := fn (f := fn (t := type) -> bool) -> bool ( f(i32) ), ap.compile(), ap(a)",
                "true",
            ),
        ];
        for (program, shows) in programs {
            assert_eq!(shown(&mut built, program), shows, "{program}");
            assert_eq!(shown(&mut loaded, program), shows, "{program}");
        }
    }

    /// identities/type.logos read by the start and carried with it: each name that holds a
    /// `type ( … )` holds a dyad of its own over the mint its contents share, read at the top and
    /// in a function on both tiers, over the carried start as over the built one (›Every type is
    /// minted by its contents through `type_mints`; the name that holds a `type ( … )` gives it
    /// its identity‹ [[R383]]).
    #[test]
    fn a_carried_type_logos_gives_each_name_a_dyad_of_its_own() {
        let source =
            std::fs::read_to_string("identities/type.logos").expect("the repository holds it");
        let mut built = reading(source);
        let image = write(&built).expect("a start that read type.logos writes its graph");
        let mut loaded = load(&image).expect("this build reads the graph it wrote");
        let mismatch = "these types do not match";
        let mut rows = Vec::new();
        for line in ["a := pub i32", "a := pub i32 5", "a := i32"] {
            let defs = format!("p := type ( {line} ), q := type ( {line} )");
            rows.push((defs.clone(), "p == q and &p != &q", Ok("true")));
            rows.push((defs, "v := p (3), w := mut q, w = v, true", Err(mismatch)));
        }
        let fields = "r1 := type ( x := pub i32 ), r2 := type ( x := pub i32 ), \
                      p := type ( a := pub r1 ), q := type ( a := pub r2 )";
        let alias = "p := type ( a := pub i32 ), t := type p";
        let landed = "v := p (3), w := mut t, w = v, &t == &p and w.a == 3";
        let written =
            "c1 := type ( n := static pub mut i32 0 ), c2 := type ( n := static pub mut i32 0 )";
        rows.extend([
            (fields.into(), "p == q", Ok("false")),
            (alias.into(), landed, Ok("true")),
            (written.into(), "c1.n = 1, c2.n == 0 and c1 != c2", Ok("true")),
        ]);
        for (defs, body, gives) in &rows {
            let g = format!("{defs}, g := fn () -> bool ( {body} )");
            let tiers =
                [format!("{defs}, {body}"), format!("{g}, g()"), format!("{g}, g.compile(), g()")];
            for program in &tiers {
                for start in [&mut built, &mut loaded] {
                    match (given(start, program), gives) {
                        (Ok(shown), Ok(gives)) => assert_eq!(shown, *gives, "{program}"),
                        (Err(refused), Err(gives)) => assert!(refused.contains(gives), "{refused}"),
                        (got, _) => panic!("{program}: gave {got:?}, not {gives:?}"),
                    }
                }
            }
        }
    }

    #[test]
    fn a_word_its_holder_types_as_an_address_of_no_part_of_the_start_is_refused() {
        let start = build().expect("the start reads every carried file");
        let last = start.2.carried.len() - 1;
        start.2.carried[last].set(crate::stack::here() as DyadPtr);
        let refused = write(&start).expect_err("an address of the stack is refused");
        assert!(refused.contains("an address in no part of the start"), "{refused}");
    }

    #[test]
    fn a_start_holding_compiled_code_is_refused() {
        let mut ran = build().expect("the start reads every carried file");
        shown(&mut ran, "f := fn (n := i32) -> i32 ( n + 1 ), f.compile(), f(1)");
        let refused = write(&ran).expect_err("compiled code is refused");
        assert!(refused.contains("compiled code"), "{refused}");
    }

    /// The body of a function of one `i32` that gives one more.
    const ONE_MORE: &str = "int := pub cr.I32,
    one_more := pub fn () -> void (
        b := cr.create_block(),
        cr.append_block_params_for_function_params(b),
        cr.switch_to_block(b),
        cr.return(array cr.Value [cr.iadd(cr.block_params(b)[0], cr.iconst(int, 1))])
    )";

    const BUILT: &str = "more := pub cr.function(fn (a := i32) -> i32, one_more)";

    #[test]
    fn a_start_holding_a_function_built_through_cr_is_refused() {
        let start = reading(format!("{ONE_MORE},\n{BUILT}"));
        let refused = write(&start).expect_err("a built function is refused");
        assert!(refused.contains("compiled code"), "{refused}");
    }

    #[test]
    fn a_start_that_only_names_what_cr_holds_is_carried() {
        let start = reading(ONE_MORE.to_string());
        let image = write(&start).expect("no function is built in it");
        for compiled in ["", "one_more.compile(), "] {
            let mut loaded = load(&image).expect("this build reads the graph it wrote");
            assert_eq!(shown(&mut loaded, &format!("{compiled}{BUILT}, more(3)")), "4");
        }
    }
}
