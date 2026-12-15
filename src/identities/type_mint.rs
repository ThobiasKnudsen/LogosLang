// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! `type_mint`, the one keeper of every mint, written in Logos: the seed carries
//! identities/type_mint.logos and reads it before any program, its `pub` name set in the root, so
//! the name stands wherever a type mints. The formers written in the seed ask it through [`Keeper`],
//! which calls its functions as a program does. ›Every type is minted by its contents through
//! `type_mint`; the name that holds a `type ( … )` gives it its identity‹ [[R383]]

use super::{carried, meta};
use crate::dyad::{self, DyadPtr};
use crate::regex_trie::RegexTrie;
use crate::run::{RunError, Runtime};
use crate::store::Store;
use crate::Core;

const FILE: &carried::File = &carried::TYPE_MINT;
const NAME: &str = "type_mint";

/// `type_mint`'s functions, which the formers written in the seed call, and the type itself.
#[derive(Debug, Clone, Copy)]
pub struct Members {
    pub(crate) identity: DyadPtr,
    step: DyadPtr,
    step_name: DyadPtr,
    step_word: DyadPtr,
    kept: DyadPtr,
    keep: DyadPtr,
}

impl Members {
    /// What a core holds until the file is read.
    pub(super) const fn unread() -> Self {
        let null = std::ptr::null_mut();
        Self {
            identity: null,
            step: null,
            step_name: null,
            step_word: null,
            kept: null,
            keep: null,
        }
    }

    pub(crate) fn is_read(&self) -> bool {
        !self.step.is_null()
    }
}

/// The member `type_mint.contents_key(at, b)`, which the seed answers itself: the place in
/// `type_mint` a type body `b` a Logos parse is handed reaches from the place `at` by its contents,
/// read as the seed reads a body it builds; stand-in for #668.
pub(crate) const CONTENTS_KEY: &str = "contents_key";

/// The member `type_mint.named(found, line)`, which the seed answers itself: what the line a Logos
/// parse builds at `line`, a read of its tape's cell, gives where its contents are the mint
/// `found`: for the name the line is declared into, the name's own dyad over `found`'s record,
/// never the line's node itself, and `found` itself where no name holds the line, as the seed's
/// own `type` gives it;
/// stand-in for #902.
pub(crate) const NAMED: &str = "named";

/// The nodes of the members the seed answers, each `(identity, leaf)`: `contents_key`'s, `[at,
/// body, op, output_type]`, `at` a `u64` and `body` a read of the tape node the body is; and
/// `named`'s, `[found, line, op, output_type]`, `found` a type and `line` a read of a tape's cell.
pub(super) fn register(
    cx: &mut super::Cx,
    cs: &super::callable::Callables,
) -> [(DyadPtr, DyadPtr); 2] {
    let mut member = |operands: [&str; 2], run: crate::run::RunFn| {
        let record = meta::operand_record(
            cx,
            meta::TUPLE_TAG,
            meta::prec::INERT,
            crate::parse::Assoc::Left,
            &[operands[0], operands[1], "op", "output_type"],
            &operands,
        );
        let id = cx.store.alloc_head(cx.type_, record);
        let leaf = super::callable::mint_native(cx.store, cs.callable, run, cs.seed_native);
        (id, leaf)
    };
    let nodes = [member(["at", "body"], run_contents_key), member(["found", "line"], run_named)];
    // It reads the cell its `tape[k]` names, which a placed operand no longer names.
    cx.placings.insert(nodes[1].0, super::place::run_now);
    nodes
}

fn run_contents_key(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: the parser builds the node over a `u64` value and a read the tape module names a
    // node of.
    unsafe {
        let operands = dyad::value(node) as *const DyadPtr;
        let at = rt.run(*operands)? as u64;
        let read = *operands.add(1);
        let body = super::tape::named_line(rt, read).expect("a read of a tape node names one")?;
        let cell = super::tape::slot_cell_of(rt, read).transpose()?;
        rt.contents_key(at, body, cell).map(|place| place as i64)
    }
}

fn run_named(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: the parser builds the node over a type and a read of a tape's cell.
    unsafe {
        let operands = dyad::value(node) as *const DyadPtr;
        let found = rt.run(*operands)? as DyadPtr;
        let cell =
            super::tape::slot_cell_of(rt, *operands.add(1)).expect("a read of a tape's cell")?;
        rt.named(found, cell).map(|named| named as i64)
    }
}

/// Finds in `section`, the file's, `type_mint` itself and the functions the formers written in the
/// seed call, then hands it the mints made before.
///
/// # Panics
/// Where the file the seed was built with lacks a function the seed calls: a defect of the seed.
pub(super) fn read(store: &mut Store, trie: &mut RegexTrie, core: &Core, section: DyadPtr) {
    let keeper = carried::name_in(trie, section, FILE, NAME);
    // SAFETY: the file declared `type_mint` as a type with a body.
    let body = unsafe { meta::record_body_of(keeper.identity) };
    let member = |name: &str| {
        let f = carried::name_in(trie, body, FILE, name).identity;
        // SAFETY: `f` is the dyad a name of the body holds.
        assert!(unsafe { dyad::ty(f) } == core.fn_type, "{}: `{name}` is no function", FILE.path);
        f
    };
    core.type_mint.set(Members {
        identity: keeper.identity,
        step: member("step"),
        step_name: member("step_name"),
        step_word: member("step_word"),
        kept: member("kept"),
        keep: member("keep"),
    });
    keep_early(store, core);
}

/// One argument of a mint's key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum KeyPart {
    /// A type, or another node that is one identity wherever it stands, by its address.
    Node(DyadPtr),
    /// A name, by its spelling.
    Name(String),
    /// A whole number: a rank, a whole value, a place in a text.
    Word(u64),
}

/// The place the key `former`, then `key`, reaches in `type_mint`, and the mint kept there;
/// [`RunError::TypeMintUnread`] before the start has read `type_mint`'s file, as a carried file
/// that mints without importing it would.
///
/// # Safety
/// `former` and each node of `key` must be dyads from the store.
pub(crate) unsafe fn find(
    store: &mut Store,
    types: &Core,
    former: DyadPtr,
    key: &[KeyPart],
) -> Result<(u64, Option<DyadPtr>), RunError> {
    let mut keeper = Keeper::over(store, types)?;
    let place = keeper.place(former, key)?;
    Ok((place, keeper.kept(place)?))
}

/// The place `key` reaches from the place `at`.
///
/// # Safety
/// `at` must be a place `type_mint` gave, and each node of `key` a dyad from the store.
pub(crate) unsafe fn walk(
    store: &mut Store,
    types: &Core,
    at: u64,
    key: &[KeyPart],
) -> Result<u64, RunError> {
    Keeper::over(store, types)?.walk(at, key)
}

/// Has `type_mint` keep `made` at `place`.
///
/// # Safety
/// `place` must be a place [`find`] gave, and `made` a type node from the store.
pub(crate) unsafe fn keep(
    store: &mut Store,
    types: &Core,
    place: u64,
    made: DyadPtr,
) -> Result<(), RunError> {
    Keeper::over(store, types)?.keep(place, made)
}

/// The mint under `former` and the nodes of `key`: the one kept, or the one `make` builds the
/// first time, kept from then on; `None` where `make` builds none. The error of `make`, or of
/// `type_mint`'s own functions, as a walk with too little stack left gives, is handed back.
///
/// # Safety
/// `former` and each node of `key` must be dyads from the store, or null, and `make` must give
/// a type node from the store.
pub(crate) unsafe fn mint_of(
    store: &mut Store,
    types: &Core,
    former: DyadPtr,
    key: &[DyadPtr],
    make: impl FnOnce(&mut Store) -> Result<Option<DyadPtr>, RunError>,
) -> Result<Option<DyadPtr>, RunError> {
    let parts: Vec<KeyPart> = key.iter().map(|&node| KeyPart::Node(node)).collect();
    mint_of_parts(store, types, former, &parts, make)
}

/// As [`mint_of`], under a key of any parts, a byte among them.
///
/// # Safety
/// As [`mint_of`], for each node of `key`.
pub(crate) unsafe fn mint_of_parts(
    store: &mut Store,
    types: &Core,
    former: DyadPtr,
    key: &[KeyPart],
    make: impl FnOnce(&mut Store) -> Result<Option<DyadPtr>, RunError>,
) -> Result<Option<DyadPtr>, RunError> {
    if !types.type_mint.get().is_read() {
        let former = if former == types.at_ { std::ptr::null_mut() } else { former };
        return early(store, former, key, make);
    }
    let (place, kept) = find(store, types, former, key)?;
    if kept.is_some() {
        return Ok(kept);
    }
    let Some(mint) = make(store)? else {
        return Ok(None);
    };
    keep(store, types, place, mint)?;
    Ok(Some(mint))
}

/// As [`mint_of_parts`] before `type_mint` stands, which is built from mints itself: the store
/// lists each one, and [`keep_early`] hands the list over. `former` is null for `@`, whose
/// identity is registered after the first pointer types are made: stand-in for #466.
///
/// # Safety
/// As [`mint_of_parts`].
pub(crate) unsafe fn early(
    store: &mut Store,
    former: DyadPtr,
    key: &[KeyPart],
    make: impl FnOnce(&mut Store) -> Result<Option<DyadPtr>, RunError>,
) -> Result<Option<DyadPtr>, RunError> {
    if let Some(mint) = store.early_mint(former, key) {
        return Ok(Some(mint));
    }
    let Some(mint) = make(store)? else {
        return Ok(None);
    };
    store.note_early_mint(former, key, mint);
    Ok(Some(mint))
}

/// Hands `type_mint`, once it stands, the mints the seed made before.
///
/// # Panics
/// Where `type_mint` does not stand yet, or its own functions fail, before any program runs: a
/// defect of the file the seed was built with, as [`read`] says.
pub(super) fn keep_early(store: &mut Store, types: &Core) {
    let early = store.take_early_mints();
    let mut keeper = Keeper::over(store, types).expect("`type_mint` stands once its file is read");
    for (former, key, mint) in early {
        let former = if former.is_null() { types.at_ } else { former };
        // SAFETY: `former`, the key's nodes and `mint` are what `early` noted.
        unsafe {
            let place = keeper.place(former, &key).expect("`type_mint` walks a key");
            keeper.keep(place, mint).expect("`type_mint` keeps a mint");
        }
    }
}

/// `type_mint` as the seed's formers call it, over a runtime of its own: its functions read and
/// write only the places of their own type, so they need nothing of the run that asks.
struct Keeper<'a> {
    rt: Runtime<'a>,
}

impl Drop for Keeper<'_> {
    fn drop(&mut self) {
        self.rt.leave_stack();
    }
}

impl<'a> Keeper<'a> {
    fn over(store: &'a mut Store, types: &'a Core) -> Result<Self, RunError> {
        if !types.type_mint.get().is_read() {
            return Err(RunError::TypeMintUnread(FILE.path));
        }
        Ok(Keeper { rt: Runtime::for_a_call(types, store) })
    }

    /// `f`, a function of `type_mint`, called through the type as `type_mint.f(…)` is: the value
    /// it works on is none, then `arguments`.
    ///
    /// # Safety
    /// `arguments` must be what `f`'s written parameters take, a word each.
    unsafe fn call(&mut self, f: DyadPtr, arguments: &[i64]) -> Result<i64, RunError> {
        let mut values = Vec::with_capacity(arguments.len() + 1);
        values.push(0);
        values.extend_from_slice(arguments);
        self.rt.apply_values(f, &values)
    }

    /// The place the key `former`, then `key`, reaches.
    ///
    /// # Safety
    /// `former` and each node of `key` must be dyads from the store.
    unsafe fn place(&mut self, former: DyadPtr, key: &[KeyPart]) -> Result<u64, RunError> {
        let first = self.call(self.rt.types().type_mint.get().step, &[0, former as i64])?;
        self.walk(first as u64, key)
    }

    /// The place `key` reaches from the place `at`.
    ///
    /// # Safety
    /// As [`walk`].
    unsafe fn walk(&mut self, at: u64, key: &[KeyPart]) -> Result<u64, RunError> {
        let members = self.rt.types().type_mint.get();
        let mut place = at as i64;
        for part in key {
            place = match part {
                KeyPart::Node(node) => self.call(members.step, &[place, *node as i64])?,
                KeyPart::Name(name) => {
                    let string = self.rt.types().string_;
                    let text = super::string::build_text(self.rt.store(), string, name.as_bytes());
                    self.call(members.step_name, &[place, text as i64])?
                }
                KeyPart::Word(word) => self.call(members.step_word, &[place, *word as i64])?,
            };
        }
        Ok(place as u64)
    }

    /// The mint kept at `place`.
    ///
    /// # Safety
    /// `place` must be a place [`Self::place`] gave.
    unsafe fn kept(&mut self, place: u64) -> Result<Option<DyadPtr>, RunError> {
        let (kept, unknown) = (self.rt.types().type_mint.get().kept, self.rt.types().unknown);
        let kept = self.call(kept, &[place as i64])? as usize as DyadPtr;
        Ok((!kept.is_null() && kept != unknown).then_some(kept))
    }

    /// Keeps `made` at `place`.
    ///
    /// # Safety
    /// As [`Self::kept`]; `made` must be a type node from the store.
    unsafe fn keep(&mut self, place: u64, made: DyadPtr) -> Result<(), RunError> {
        let keep = self.rt.types().type_mint.get().keep;
        self.call(keep, &[place as i64, made as i64]).map(|_| ())
    }
}
