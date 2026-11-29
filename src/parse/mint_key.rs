// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! A held `type ( … )`'s key in `type_mint`: the walk where it is written, which finds the reads its
//! construction makes that can change and its lines with an effect, and the key it is found by
//! where it is reached, its place and those reads' values (›Every type is minted by its contents
//! through `type_mint`; the name that holds a `type ( … )` gives it its identity‹ [[R383]]).

use std::collections::{HashMap, HashSet};

use super::*;
use crate::binding::Frame;
use crate::dyad;
use crate::identities::drop_model::{teardown_of_type, Teardown};
use crate::identities::held_type::Construction;
use crate::identities::read::{place_layout, Read};
use crate::identities::type_mint::{self, KeyPart};
use crate::identities::{gate, hole, is_type_value, meta};

/// What a held `type ( … )` reached again asks of its top body's build; stand-in for R383.
#[derive(Debug, Default)]
pub(super) enum PlaceKey {
    /// Built whole, with no key of its place.
    #[default]
    None,
    /// Once the lines that end at or before byte `stop` of the text have run, the `static`
    /// members they made join `key`, which then finds the mint or the place to keep the build at.
    Pending { stop: usize, key: Vec<KeyPart> },
    /// The mint kept for the key at this place, so the rest of the body is not built.
    Found(u64, DyadPtr),
    /// No mint is kept for the key: the build is kept at this place.
    Missed(u64),
}

/// What the walk where a held `type ( … )` is written found in the code that runs when it is
/// constructed: its lines at any depth and the bodies of the functions they call, but no body of a
/// `fn` written in it, which runs later.
pub(super) struct Walk {
    /// Every name declared outside the type that the code reads, directly or through a call.
    pub(super) outer: Vec<DyadPtr>,
    /// Those of them that can change, in the order the key reads them.
    reads: Vec<DyadPtr>,
    /// Where the last line with an effect ends in the text; none where no line has one.
    pub(super) effect_end: Option<usize>,
    /// The code does or reads what the walk does not know, so the body is built at every reach.
    pub(super) unseen: bool,
}

impl Walk {
    pub(super) fn construction(&self) -> Construction<'_> {
        if self.unseen {
            Construction::Unseen
        } else {
            Construction::Keyed { reads: &self.reads, effect_end: self.effect_end }
        }
    }
}

/// The walk over the cells of one held body, `( … )` with its brackets.
struct Walker<'w, 'a> {
    p: &'w Parser<'a>,
    cells: &'w [Cell],
    /// The name its declaration gives the type, which its lines read as the type itself.
    own_name: DyadPtr,
    /// Each cell's identity; null for a cell built already.
    ids: Vec<DyadPtr>,
    /// For a bracket's opener its closer, and for its closer its opener.
    pair: HashMap<usize, usize>,
    /// The opener of the innermost bracket each cell stands in.
    around: Vec<Option<usize>>,
    /// For each cell, how many bodies that run later, a `fn`'s, it stands in.
    later: Vec<u32>,
    /// Where each bracket declares each spelling, by the bracket's opener and the spelling: a
    /// type body's members among them, which are bare names in its own code.
    declared: HashMap<(usize, &'w str), usize>,
    /// The body of each `fn` line of a type body that no `mut` makes writable, by the body's
    /// opener and the line's name: what a bare call of that member in the type's code runs.
    siblings: HashMap<(usize, &'w str), (usize, usize)>,
    /// The `.` and member cells a read through a name the walk knows has read.
    consumed: HashSet<usize>,
    /// Each function folded in so far, with whether a call of it has an effect.
    folded: HashMap<DyadPtr, bool>,
    walk: Walk,
}

impl<'a> Parser<'a> {
    /// The walk where the held body `cells` is written, for `own_name`, the binding its declaration
    /// gives the type, or null.
    pub(super) fn walk_construction(&self, cells: &[Cell], own_name: DyadPtr) -> Walk {
        let mut walker = Walker::over(self, cells, own_name);
        walker.walk_lines();
        walker.walk
    }

    /// Whether a read of `binding` can give another value at another reach of a `type ( … )` that
    /// reads it from outside: a parameter, local or loop variable of an enclosing body, a `mut`
    /// name, or one not yet written.
    ///
    /// # Safety
    /// `binding` must be a binding dyad from the store.
    unsafe fn can_change(&self, binding: DyadPtr) -> bool {
        let types = self.types;
        let fields = Binding::read(binding);
        fields.unread
            || fields.unmade
            || gate::name_has(types, binding, types.mut_)
            || matches!(fields.storage(types), Some(Frame::Call(_)))
    }

    /// Whether a place of type `ty` holds no address, so a name that cannot change holds a value
    /// that cannot change: a number, a type, a text, or a record a `type ( … )` with no `parse`
    /// declares of such.
    ///
    /// # Safety
    /// `ty` must be null or a type node from the store.
    unsafe fn holds_no_address(&self, ty: DyadPtr) -> bool {
        let types = self.types;
        match place_layout(types, ty) {
            Some((Read::Scalar(_) | Read::Rational, _)) => true,
            Some((Read::Container(t), _)) => t == types.type_ || t == types.string_,
            Some((Read::Aggregate, _)) => {
                let fields = crate::identities::array::items(meta::record_fields_of(ty));
                meta::constructor_of(ty).is_null()
                    && fields.iter().all(|&field| self.holds_no_address(hole::type_in(field)))
            }
            _ => false,
        }
    }

    /// The key part of the value `binding` holds now: a number by its bits, a type or a function by
    /// its address; `None` for any other value. Stand-in for Question 306.
    ///
    /// # Safety
    /// `binding` must be a binding dyad from the store, its place readable by the innermost call.
    unsafe fn value_key(&self, binding: DyadPtr) -> Option<KeyPart> {
        let types = self.types;
        let held = types.through(Binding::read(binding).names(binding));
        if held.is_null() {
            return None;
        }
        if !types.is_storage(held) {
            let node = is_type_value(types, held) || dyad::ty(held) == types.fn_type;
            return node.then_some(KeyPart::Node(held));
        }
        let at = self.rt.place_addr(held)?;
        match place_layout(types, types.type_of(held))? {
            (Read::Scalar(nt), _) => {
                Some(KeyPart::Word(crate::identities::numtype::read_scalar_nt(nt, at) as u64))
            }
            (Read::Container(t), _) if t == types.type_ => {
                Some(KeyPart::Node(std::ptr::read_unaligned(at as *const DyadPtr)))
            }
            _ => None,
        }
    }

    /// The key of the reads that can change, by their values now; `None` where one holds a value
    /// with no key.
    ///
    /// # Safety
    /// As [`Self::value_key`], for each of `reads`.
    pub(super) unsafe fn read_key(&self, reads: &[DyadPtr]) -> Option<Vec<KeyPart>> {
        reads.iter().map(|&binding| self.value_key(binding)).collect()
    }

    /// The `static` members the open type body has made so far, each by its spelling and value, a
    /// function written in the body by nothing more, since each build writes it the same; `None`
    /// where one holds a value with no key.
    ///
    /// # Safety
    /// The open definition's statics must be binding dyads of the body being built.
    unsafe fn statics_key(&self) -> Option<Vec<KeyPart>> {
        let types = self.types;
        let def = self.cx.definitions.last()?;
        let mut key = Vec::new();
        for &binding in &def.statics {
            key.push(KeyPart::Name(Binding::spelling(binding)));
            let held = types.through(Binding::read(binding).names(binding));
            if !held.is_null() && dyad::ty(held) == types.fn_type && self.written_in(held, def) {
                continue;
            }
            key.push(self.value_key(binding)?);
        }
        Some(key)
    }

    /// Whether the function `f` is written in the type body `def` is reading.
    ///
    /// # Safety
    /// `f` must be a `fn` node from the store.
    pub(super) unsafe fn written_in(&self, f: DyadPtr, def: &OpenType) -> bool {
        let input = *(dyad::value(f) as *const DyadPtr).add(FN_INPUT);
        let mut at = meta::record_scope_of(input);
        while !at.is_null() && at != def.scope {
            at = crate::identities::scope::parent_of(at);
        }
        !at.is_null()
    }

    /// At a line boundary of a held build's top body past its last line with an effect: the lines
    /// read so far run, and the key their `static` members complete is looked up. True where it
    /// finds a mint and the build stops there, as it does outside a test, which builds the rest to
    /// compare it with the mint.
    pub(super) fn place_check(&mut self) -> Result<bool, ParseError> {
        let due = match self.cx.place_key {
            PlaceKey::Pending { stop, .. } => self.cx.pos >= stop,
            _ => false,
        };
        if !due || self.cx.definitions.len() != 1 {
            return Ok(false);
        }
        let PlaceKey::Pending { mut key, .. } = std::mem::take(&mut self.cx.place_key) else {
            return Ok(false);
        };
        self.drain_body()?;
        // SAFETY: the open definition is the held body being built; its statics are its own.
        let Some(statics) = (unsafe { self.statics_key() }) else {
            return Ok(false);
        };
        key.extend(statics);
        let types = self.types;
        // SAFETY: the held node's text is a string node; the key's nodes are dyads from the store.
        let (place, kept) = unsafe {
            let former = crate::identities::held_type::parts(self.cx.held).text;
            type_mint::find(self.rt.store, types, former, &key).map_err(ParseError::Run)?
        };
        self.cx.place_key = match kept {
            Some(kept) => PlaceKey::Found(place, kept),
            None => PlaceKey::Missed(place),
        };
        Ok(kept.is_some() && !cfg!(test))
    }

    /// The key a held `type ( … )` reached now is found by, from the walk where it is written: its
    /// place and the values of its reads that can change. With no effect it is looked up here;
    /// with one, the build completes it once the lines with the effect have run. Stand-in for R383.
    ///
    /// # Safety
    /// `node` must be a held type node from the store; the call it was written in must be the
    /// innermost activation.
    pub(super) unsafe fn reach_key(
        &mut self,
        node: DyadPtr,
    ) -> Result<PlaceKey, crate::run::RunError> {
        let held = crate::identities::held_type::parts(node);
        let Construction::Keyed { reads, effect_end } = held.construction else {
            return Ok(PlaceKey::None);
        };
        let Some(key) = self.read_key(reads) else {
            return Ok(PlaceKey::None);
        };
        if let Some(stop) = effect_end {
            return Ok(PlaceKey::Pending { stop, key });
        }
        let (place, kept) = type_mint::find(self.rt.store, self.types, held.text, &key)?;
        Ok(match kept {
            Some(kept) => PlaceKey::Found(place, kept),
            None => PlaceKey::Missed(place),
        })
    }

    /// What the held build that gave `built` gives once its key is settled: the mint its key
    /// found, or the build, kept at its place where the key is new. A test's build at a found mint
    /// is the type built again, whose contents must be the mint's as they were when it was kept.
    ///
    /// # Safety
    /// `built` must be the type node the held build's top body gave.
    pub(super) unsafe fn settle_key(
        &mut self,
        built: DyadPtr,
    ) -> Result<DyadPtr, crate::run::RunError> {
        #[cfg(test)]
        let contents = std::mem::take(&mut self.cx.built_contents);
        match std::mem::take(&mut self.cx.place_key) {
            PlaceKey::Found(_place, kept) => {
                #[cfg(test)]
                if let Some(kept_contents) = self.rt.store.kept_contents.get(&_place) {
                    assert_eq!(
                        &contents, kept_contents,
                        "a held `type ( … )` built again at its key's hit differs from its mint"
                    );
                }
                Ok(kept)
            }
            PlaceKey::Missed(place) => {
                type_mint::keep(self.rt.store, self.types, place, built)?;
                #[cfg(test)]
                self.rt.store.kept_contents.insert(place, contents);
                Ok(built)
            }
            PlaceKey::None | PlaceKey::Pending { .. } => Ok(built),
        }
    }
}

/// The members' `fn` lines a bare call has walked into on one line, by type body opener and name.
type Called<'w> = HashSet<(usize, &'w str)>;

impl<'w, 'a> Walker<'w, 'a> {
    fn over(p: &'w Parser<'a>, cells: &'w [Cell], own_name: DyadPtr) -> Self {
        let ids: Vec<DyadPtr> = cells
            .iter()
            .map(|c| if c.constructed { std::ptr::null_mut() } else { p.cell_identity(c) })
            .collect();
        let mut pair = HashMap::new();
        let mut around = Vec::with_capacity(cells.len());
        let mut open = Vec::new();
        for (k, &id) in ids.iter().enumerate() {
            if p.is_closer(id) {
                if let Some(opener) = open.pop() {
                    pair.insert(opener, k);
                    pair.insert(k, opener);
                }
            }
            around.push(open.last().copied());
            if p.is_opener(id) {
                open.push(k);
            }
        }
        let walk = Walk {
            outer: Vec::new(),
            reads: Vec::new(),
            effect_end: None,
            unseen: !open.is_empty() || !pair.contains_key(&0),
        };
        let mut walker = Walker {
            p,
            cells,
            own_name,
            ids,
            pair,
            around,
            later: vec![0; cells.len()],
            declared: HashMap::new(),
            siblings: HashMap::new(),
            consumed: HashSet::new(),
            folded: HashMap::new(),
            walk,
        };
        walker.find_bodies();
        walker.find_declarations();
        walker
    }

    fn id(&self, k: usize) -> DyadPtr {
        self.ids.get(k).copied().unwrap_or(std::ptr::null_mut())
    }

    fn tight(&self, k: usize) -> bool {
        self.cells.get(k).is_some_and(|c| self.p.is_unbuilt_tight_read(c))
    }

    /// Whether the bracket opened at `opener` is a type body, whose lines declare members.
    fn type_body(&self, opener: usize) -> bool {
        let types = self.p.types;
        opener == 0
            || self.id(opener) == types.open_
                && [types.type_, types.union.union].contains(&self.id(opener - 1))
    }

    /// Marks each `fn`'s body as one that runs later, and notes the `fn` lines of each type body
    /// that no `mut` makes writable.
    fn find_bodies(&mut self) {
        let types = self.p.types;
        for k in 0..self.cells.len() {
            if self.id(k) != types.fn_type {
                continue;
            }
            let Some(&params_close) =
                self.pair.get(&(k + 1)).filter(|_| self.id(k + 1) == types.open_)
            else {
                continue;
            };
            // The result type is read up to the first `(` beside the `fn`, the body's.
            let body = (params_close + 1..self.cells.len())
                .take_while(|&j| self.around[j] == self.around[k] && self.id(j) != types.sep_)
                .find(|&j| self.id(j) == types.open_);
            let Some((open, close)) = body.and_then(|j| Some((j, *self.pair.get(&j)?))) else {
                continue;
            };
            for later in &mut self.later[open..=close] {
                *later += 1;
            }
            if let Some(at) = self.around[k].filter(|&at| self.type_body(at)) {
                let line = self.line_start(k);
                let fixed = (line..k).all(|j| self.id(j) != types.mut_);
                if self.id(line + 1) == types.declare_tok && fixed {
                    self.siblings.insert((at, self.cells[line].spelling()), (open, close));
                }
            }
        }
    }

    /// The first cell of the line `k` stands in, in the bracket around it.
    fn line_start(&self, k: usize) -> usize {
        let at = self.around[k];
        let mut j = k;
        while j > 0
            && Some(j - 1) != at
            && !(self.id(j - 1) == self.p.types.sep_ && self.around[j - 1] == at)
        {
            j -= 1;
        }
        j
    }

    /// Where each bracket declares each spelling: a name before `:=`, a member of a type body
    /// among them, a bare parameter, a `for`'s variable. A function's parameters are seen from
    /// its body.
    fn find_declarations(&mut self) {
        let types = self.p.types;
        let cells = self.cells;
        for k in 0..cells.len() {
            let Some(at) = self.around[k] else {
                continue;
            };
            if cells[k].constructed {
                continue;
            }
            let spelling = cells[k].spelling();
            let declares = self.id(k + 1) == types.declare_tok;
            let fn_params = at > 0 && self.id(at - 1) == types.fn_type;
            let bare_param = fn_params
                && [types.sep_, types.open_].contains(&self.id(k - 1))
                && (self.id(k + 1) == types.sep_ || self.p.is_closer(self.id(k + 1)));
            if declares || bare_param {
                self.declared.entry((at, spelling)).or_insert(k);
                if fn_params {
                    if let Some(body) = self.body_after(at) {
                        self.declared.entry((body, spelling)).or_insert(k);
                    }
                }
            }
            let loop_variable = self.id(k) == types.for_
                && cells.get(k + 1).is_some_and(|c| !c.constructed)
                && self.id(k + 2) == types.in_;
            if loop_variable {
                let body = (k + 3..cells.len())
                    .take_while(|&j| self.around[j] == Some(at) && self.id(j) != types.sep_)
                    .find(|&j| self.id(j) == types.open_);
                if let Some(body) = body {
                    self.declared.entry((body, cells[k + 1].spelling())).or_insert(k + 1);
                }
            }
        }
    }

    /// The opener of the body of the `fn` whose parameters open at `params`.
    fn body_after(&self, params: usize) -> Option<usize> {
        let close = *self.pair.get(&params)?;
        (close + 1..self.cells.len())
            .take_while(|&j| {
                self.around[j] == self.around[params] && self.id(j) != self.p.types.sep_
            })
            .find(|&j| self.id(j) == self.p.types.open_)
    }

    /// The innermost bracket around `k` that declares its spelling, by its opener, and the cell
    /// that declares it there. A bare name at `k` is that declaration where it stands before `k`;
    /// where it stands after, which declaration the name reads depends on written order, which
    /// the walk leaves to the parser.
    fn declaration(&self, k: usize) -> Option<(usize, usize)> {
        let spelling = self.cells[k].spelling();
        let mut at = self.around[k];
        while let Some(opener) = at {
            if let Some(&d) = self.declared.get(&(opener, spelling)) {
                return Some((opener, d));
            }
            at = self.around[opener];
        }
        None
    }

    /// Walks each line of the top body, noting where the last line with an effect ends.
    fn walk_lines(&mut self) {
        let Some(&end) = self.pair.get(&0) else {
            return;
        };
        let mut start = 1;
        for k in 1..=end {
            if k < end && !(self.id(k) == self.p.types.sep_ && self.around[k] == Some(0)) {
                continue;
            }
            let mut called = Called::new();
            if self.walk_cells(start, k, 0, &mut called) && k > start {
                self.walk.effect_end = Some(self.cells[k - 1].end());
            }
            start = k + 1;
        }
    }

    /// Walks the cells `from..to` that stand in `level` bodies that run later, and in no body
    /// inside those; true where one has an effect.
    fn walk_cells(&mut self, from: usize, to: usize, level: u32, called: &mut Called<'w>) -> bool {
        let mut effect = false;
        for k in from..to {
            if self.later[k] <= level && !self.cells[k].constructed {
                effect |= self.cell(k, called);
            }
        }
        effect
    }

    /// One cell of a line that runs where the type is built; true where it has an effect. A cell
    /// is no read and no effect only where the walk knows what it is; any other is unseen.
    fn cell(&mut self, k: usize, called: &mut Called<'w>) -> bool {
        let types = self.p.types;
        let id = self.id(k);
        if self.consumed.contains(&k) {
            return false;
        }
        if k > 0 && self.tight(k - 1) {
            self.walk.unseen = true;
            return false;
        }
        let structural = [types.sep_, types.declare_tok].contains(&id)
            || self.p.is_opener(id)
            || self.p.is_closer(id);
        let declares = self.id(k + 1) == types.declare_tok
            || k > 0 && self.id(k - 1) == types.for_ && self.id(k + 1) == types.in_;
        if structural || declares {
            return false;
        }
        if id == types.print.print || id == types.alloc_ {
            return true;
        }
        if id == types.assign {
            return self.write_seen(k);
        }
        if id == types.at_ {
            self.walk.unseen |= !self.type_after(k);
            return false;
        }
        if id == types.amp_ {
            self.walk.unseen |= !self.fixed_name(k + 1);
            return false;
        }
        let cell = self.cells[k];
        if skipping_dots(cell.spelling(), Left::Nothing) > 0 {
            // Which declaration a leading dot skips to is the parser's to find.
            self.walk.unseen = true;
            return false;
        }
        if let Some((at, d)) = self.declaration(k) {
            if d > k {
                self.walk.unseen = true;
                return false;
            }
            return self.declared_read(k, at, called);
        }
        let binding = cell.binding(types);
        if binding.is_null() {
            self.walk.unseen = true;
            return false;
        }
        if binding == self.own_name {
            return self.own_read(k, called);
        }
        if self.plain_word(id) {
            return false;
        }
        self.note(binding);
        if self.tight(k + 1) {
            return self.member_chain(k, binding);
        }
        // SAFETY: a lexed cell's binding is a binding dyad from the store.
        unsafe {
            if self.p.can_change(binding) {
                self.walk.unseen |= self.used_as_code(k, binding);
            }
            self.outer(binding, true)
        }
    }

    fn note(&mut self, binding: DyadPtr) {
        if !self.walk.outer.contains(&binding) {
            self.walk.outer.push(binding);
        }
    }

    fn read(&mut self, binding: DyadPtr) {
        if !self.walk.reads.contains(&binding) {
            self.walk.reads.push(binding);
        }
    }

    /// Whether the cell at `k` names a place declared outside the type that cannot change, which
    /// every reach finds at the same address.
    fn fixed_name(&self, k: usize) -> bool {
        let Some(cell) = self.cells.get(k) else {
            return false;
        };
        let types = self.p.types;
        let binding = cell.binding(types);
        let outside = self.declaration(k).is_none()
            && skipping_dots(cell.spelling(), Left::Nothing) == 0
            && !cell.constructed;
        // SAFETY: a lexed cell's binding is a binding dyad from the store.
        outside
            && !binding.is_null()
            && binding != self.own_name
            && unsafe { types.is_storage(binding) && !self.p.can_change(binding) }
    }

    /// The `.` at `k + 1` and the member after it, read by the walk.
    fn consume(&mut self, k: usize) {
        self.consumed.extend([k + 1, k + 2]);
    }

    /// The name the type's declaration gives it, read in its body: the type itself, or a member
    /// of the top body read as [`Self::declared_read`] reads one.
    fn own_read(&mut self, k: usize, called: &mut Called<'w>) -> bool {
        if !self.tight(k + 1) {
            return false;
        }
        if self.id(k + 1) == self.p.types.colon_ || k + 2 >= self.cells.len() {
            self.walk.unseen = true;
            return false;
        }
        self.consume(k);
        self.declared_read(k + 2, 0, called)
    }

    /// The name at `k` that the bracket opened at `at` declares, a member where that bracket is a
    /// type body: read bare, it holds what the walked code made; called, a member's `fn` line
    /// runs its body now, walked here. Any other call of it, and a read through it, runs what the
    /// walk does not follow.
    fn declared_read(&mut self, k: usize, at: usize, called: &mut Called<'w>) -> bool {
        if self.tight(k + 1) {
            self.walk.unseen = true;
            return false;
        }
        if self.id(k + 1) != self.p.types.open_ {
            return false;
        }
        let name = self.cells[k].spelling();
        let Some(&(open, close)) = self.siblings.get(&(at, name)) else {
            self.walk.unseen = true;
            return false;
        };
        if !called.insert((at, name)) {
            return false;
        }
        self.walk_cells(open + 1, close, self.later[open], called)
    }

    /// `name.m.…` from a name declared outside the type that cannot change: each member a
    /// `static` of the type before it, the last read as a name declared outside is.
    fn member_chain(&mut self, k: usize, binding: DyadPtr) -> bool {
        let p = self.p;
        let types = p.types;
        // SAFETY: `binding` is a binding dyad from the store.
        if unsafe { p.can_change(binding) } {
            self.walk.unseen = true;
            return false;
        }
        // SAFETY: as above.
        let mut owner = unsafe { types.through(binding) };
        let mut j = k;
        loop {
            if self.id(j + 1) == types.colon_ || j + 2 >= self.cells.len() {
                self.walk.unseen = true;
                return false;
            }
            let name = self.cells[j + 2].spelling();
            // SAFETY: `owner` is a dyad from the store.
            let Some((member, member_binding)) = (unsafe { p.static_member_of(owner, name) })
            else {
                self.walk.unseen = true;
                return false;
            };
            self.note(member_binding);
            self.consume(j);
            j += 2;
            // SAFETY: a member's binding is a binding dyad from the store.
            unsafe {
                if !self.tight(j + 1) {
                    return self.outer(member_binding, true);
                }
                if p.can_change(member_binding) {
                    self.walk.unseen = true;
                    return false;
                }
            }
            owner = member;
        }
    }

    /// A name declared outside the type, read where the type is built (`built`) or in the body
    /// of a function a line calls: a read where it can change; where it cannot, a value with no
    /// address, a function whose body is folded in, or what [`Self::known`] knows. Anything else
    /// is unseen. True where it has an effect.
    ///
    /// # Safety
    /// `binding` must be a binding dyad from the store.
    unsafe fn outer(&mut self, binding: DyadPtr, built: bool) -> bool {
        let p = self.p;
        let types = p.types;
        if p.can_change(binding) {
            self.read(binding);
            return false;
        }
        if types.is_storage(binding) {
            self.walk.unseen |= !p.holds_no_address(types.type_of(binding));
            return false;
        }
        let held = types.through(binding);
        if !held.is_null() && dyad::ty(held) == types.fn_type {
            return self.fold(held);
        }
        self.walk.unseen |= !self.known(held, built);
        false
    }

    /// Whether the walk knows what `id`, held by a name that cannot change, does where it is read:
    /// a value with no address, a word that builds from what it is given alone, or a type whose
    /// values run no code written in Logos there. In a body a line calls (`!built`), a word whose
    /// effect the function's own slot holds is known, and so is a type with a `parse` or a `run`
    /// written in Logos: the `parse` ran when the body was read, and the `run` is a call the
    /// function's slots hold.
    ///
    /// # Safety
    /// `id` must be null or a dyad from the store.
    unsafe fn known(&self, id: DyadPtr, built: bool) -> bool {
        let types = self.p.types;
        if id.is_null() {
            return false;
        }
        if !is_type_value(types, id) {
            return self.p.holds_no_address(dyad::ty(id));
        }
        if self.p.is_gate_word(id) || self.plain_word(id) || !built && self.slot_word(id) {
            return true;
        }
        if !matches!(teardown_of_type(types, id), Teardown::Nothing | Teardown::Dyad) {
            return false;
        }
        let logos = meta::is_record_type(id)
            && (!meta::written_parse_of(id, types.fn_type).is_null()
                || !meta::run_body_of(id).is_null());
        if logos {
            return !built;
        }
        id == types.void_ || place_layout(types, id).is_some()
    }

    /// The words the walk knows build from what they are given alone, reading and writing
    /// nothing else, the machine instructions among them.
    fn plain_word(&self, id: DyadPtr) -> bool {
        let t = self.p.types;
        t.instructions.contains(id)
            || [
                t.open_,
                t.close_,
                t.open_sq_,
                t.close_sq_,
                t.open_curly_,
                t.close_curly_,
                t.sep_,
                t.declare_tok,
                t.declare_,
                t.dot_,
                t.unknown,
                t.arrow_,
                t.fn_type,
                t.union.union,
                t.own_,
                t.offset,
                t.if_,
                t.else_,
                t.while_,
                t.for_,
                t.in_,
                t.of_,
                t.dotdot_,
                t.return_,
                t.quote_,
                t.hash_,
                t.comment_,
                t.lt,
                t.gt,
                t.eq,
                t.le,
                t.ge,
                t.ne,
                t.and_,
                t.or_,
                t.not_,
                t.minus,
                t.negate,
                t.subset,
            ]
            .contains(&id)
    }

    /// The words whose effect a function's [`FN_EFFECT`] holds, or whose place a name the body
    /// reads gives.
    fn slot_word(&self, id: DyadPtr) -> bool {
        let t = self.p.types;
        [t.print.print, t.alloc_, t.assign, t.at_, t.amp_].contains(&id)
    }

    /// Whether the changing name at `k` is used as code, so what runs depends on its value: a
    /// type converting what follows it, or a function called.
    ///
    /// # Safety
    /// `binding` must be a binding dyad from the store.
    unsafe fn used_as_code(&self, k: usize, binding: DyadPtr) -> bool {
        let types = self.p.types;
        let next = self.id(k + 1);
        let ends = next.is_null() || next == types.sep_ || self.p.is_closer(next);
        if self.holds_fn(binding) {
            return next == types.open_;
        }
        let held = types.through(Binding::read(binding).names(binding));
        let typed = if types.is_storage(held) { types.type_of(held) } else { dyad::ty(held) };
        let a_type = typed == types.type_ || is_type_value(types, held);
        a_type && !ends && next != types.unknown
    }

    /// Whether `binding` holds a function, or is declared to.
    ///
    /// # Safety
    /// `binding` must be a binding dyad from the store.
    unsafe fn holds_fn(&self, binding: DyadPtr) -> bool {
        let types = self.p.types;
        let held = types.through(Binding::read(binding).names(binding));
        let typed = if types.is_storage(held) { types.type_of(held) } else { dyad::ty(held) };
        typed == types.fn_type || !held.is_null() && dyad::ty(held) == types.fn_type
    }

    /// Whether `@` at `k` forms a pointer type, `@i32` or `@ mut T`, rather than reading through
    /// a pointer, `p@`.
    fn type_after(&self, k: usize) -> bool {
        let p = self.p;
        let types = p.types;
        let Some(next) = self.cells.get(k + 1) else {
            return false;
        };
        if self.declaration(k + 1).is_some() {
            return false;
        }
        let id = self.id(k + 1);
        let binding = next.binding(types);
        // SAFETY: a cell's identity and binding are null or dyads from the store.
        unsafe {
            p.is_gate_word(id)
                || is_type_value(types, id)
                || !binding.is_null()
                    && (binding == self.own_name
                        || types.is_storage(binding) && types.type_of(binding) == types.type_)
        }
    }

    /// Whether the `=` at `k` writes a place a reader outside the type sees: one through a pointer
    /// or an index, or a name declared outside the type.
    fn write_seen(&self, k: usize) -> bool {
        let types = self.p.types;
        let mut j = k;
        loop {
            if j == 0 {
                return true;
            }
            j -= 1;
            let id = self.id(j);
            if self.p.is_closer(id) || id == types.at_ {
                return true;
            }
            if j > 0 && self.tight(j - 1) {
                j -= 1;
                continue;
            }
            if let Some((_, d)) = self.declaration(j) {
                return d > j;
            }
            let binding = self.cells[j].binding(types);
            return binding.is_null() || binding != self.own_name;
        }
    }

    /// A call of the function `f`: the outer names its body reads are the code's, each read as
    /// [`Self::outer`] reads one in a body a line calls, and its effect is the line's. A function
    /// whose body is still being read, or does or reads what no walk follows, is unseen, and so is
    /// a changing name it reads that holds a function, whose body is known only when it runs.
    ///
    /// # Safety
    /// `f` must be a `fn` node from the store.
    unsafe fn fold(&mut self, f: DyadPtr) -> bool {
        let p = self.p;
        let types = p.types;
        let bits = fn_effect(types, f);
        if p.cx.frames.iter().any(|open| open.frame == f) || bits & EFFECT_UNSEEN != 0 {
            self.walk.unseen = true;
            return false;
        }
        if let Some(&effect) = self.folded.get(&f) {
            return effect;
        }
        self.folded.insert(f, false);
        let mut effect = bits & EFFECT_RUNS != 0;
        for &binding in fn_outer(f) {
            self.note(binding);
            if p.can_change(binding) && self.holds_fn(binding) {
                self.walk.unseen = true;
            }
            effect |= self.outer(binding, false);
        }
        self.folded.insert(f, effect);
        effect
    }
}
