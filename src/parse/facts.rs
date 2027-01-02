// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! What a call takes from the function it calls: its facts (the outer names it reads, the `?` a
//! call of it may reach, its effect, how it uses the value it works on, the memory it may end).
//! Each is handed on as it is read, so a function whose body has ended holds what every function
//! it reaches does, as far as those have been read, also where functions call each other. Its facts
//! stand, and grow no more, once the body of the first opened of those has ended.

use super::in_use::{Hands, LetThrough, Moves, UseAt};
use super::*;
use crate::dyad;

/// The callee's names are read where the caller's text stands: [`FN_OUTER`].
pub(super) const NAMES: u8 = 1;
/// The caller may reach the `?` the callee may: [`FN_UNKNOWN`].
const UNWRITTEN: u8 = 2;
/// The caller reads what the callee does.
pub(super) const READS: u8 = NAMES | UNWRITTEN;
/// The caller does what the callee does: [`FN_EFFECT`].
pub(super) const EFFECT: u8 = 4;
/// The callee works on the caller's own value: [`FN_RECEIVER`].
const RECEIVER: u8 = 8;
/// The caller may end the memory the callee may, as each [`Hands`] of its calls shows it:
/// [`FN_MOVES`].
pub(super) const MOVES: u8 = 16;

#[cfg(test)]
thread_local! {
    /// How many steps this thread took to find what a function awaits, to end the wait of each that
    /// did, and to hand on facts, each look at a name one of them.
    pub(crate) static FACT_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn count_step() {
    #[cfg(test)]
    FACT_STEPS.with(|n| n.set(n.get() + 1));
}

/// One fact of a function.
#[derive(Clone, Copy)]
pub(super) enum Fact {
    /// It reads this outer name.
    Name(DyadPtr),
    /// A call of it may reach this `?`.
    Unwritten(DyadPtr),
    /// Bits of its [`FN_EFFECT`].
    Effect(u64),
    /// Bits of its [`FN_RECEIVER`].
    Receiver(u64),
    /// It may end this memory.
    Moves(Moves),
}

/// A use of a function that is refused where the function comes to use its value as the bits
/// `uses` say.
#[derive(Clone)]
struct Refusal<'a> {
    uses: u64,
    spot: bodies::Spot<'a>,
    error: ParseError,
}

/// A function that takes facts of another.
struct Taker {
    caller: DyadPtr,
    takes: u8,
    /// How many of the outer names it was given.
    names: usize,
    /// How many of the [`Moves`] it was given, each through every one of `hands`.
    moves: usize,
    /// What its calls give the function's parameters.
    hands: Vec<Hands>,
}

/// What is known of a function whose facts do not stand yet.
pub(super) struct Facts<'a> {
    /// How many functions were opened before it.
    opened: usize,
    /// Its body has ended: its node's slots hold what is known, and are given what comes after.
    ended: bool,
    /// The outer names it reads, first-read order.
    outer: Vec<DyadPtr>,
    /// The outer names it reads, and those of its own a function inside it reads, which is no
    /// read of its own where another function hands it on.
    seen: HashSet<DyadPtr>,
    /// The first `?` a call of it may reach, or null.
    unknown: DyadPtr,
    effect: u64,
    receiver: u64,
    /// The memory it may end, each once.
    moves: Vec<Moves>,
    moves_seen: HashSet<Moves>,
    /// Each function it was given the [`Moves`] of through hands that no one call has: another
    /// call of it through those gives nothing new.
    moves_given: HashSet<(DyadPtr, Hands)>,
    /// The functions that take facts of it, each once.
    callers: Vec<Taker>,
    /// Where each stands in `callers`.
    listed: HashMap<DyadPtr, usize>,
    /// While its body is read, of the functions opened before it whose facts it takes, the first;
    /// then the function it stands no sooner than, whose body may have ended since: the last of
    /// them is being read.
    awaits: Option<DyadPtr>,
    /// The functions whose bodies ended while they awaited it.
    waiting: Vec<DyadPtr>,
    refusals: Vec<Refusal<'a>>,
    /// The calls that are refused where it comes to end the memory their value lies in.
    in_use: Vec<UseAt<'a>>,
}

/// The functions whose facts do not stand yet.
#[derive(Default)]
pub(super) struct Unfinished<'a> {
    facts: HashMap<DyadPtr, Facts<'a>>,
    opened: usize,
    /// The first use of a function that came to be refused.
    refused: Option<Refusal<'a>>,
    /// The uses let through in each function being read that may give a parameter such a value.
    let_through: HashMap<DyadPtr, Vec<LetThrough<'a>>>,
}

impl<'a> Parser<'a> {
    /// Whether `f` may yet be given facts it does not have.
    pub(super) fn is_unfinished(&self, f: DyadPtr) -> bool {
        self.unfinished.facts.contains_key(&f)
    }

    /// The body of `f` is about to be read. The function around it reads the names it does.
    pub(super) fn open_facts(&mut self, f: DyadPtr) {
        self.unfinished.open(f);
        self.await_facts(f, NAMES);
    }

    /// The innermost open function, which does what the code being read does. One reopened for a
    /// line held in it hears nothing the line reads.
    pub(super) fn hearing(&self) -> Option<DyadPtr> {
        self.cx.frames.last().filter(|open| open.below > 0).map(|open| open.frame)
    }

    /// The code being read does `fact`.
    pub(super) fn note_fact(&mut self, fact: Fact) {
        self.note_facts([fact]);
    }

    /// The code being read does `facts`.
    pub(super) fn note_facts(&mut self, facts: impl IntoIterator<Item = Fact>) {
        if let Some(f) = self.hearing() {
            if self.take_in(f, facts) {
                self.hand_on(vec![f]);
            }
        } else if self.line_ends.is_some() {
            for fact in facts {
                if let Fact::Moves(moves) = fact {
                    self.note_line_ends(moves);
                }
            }
        }
    }

    /// The code being read reads `binding`, which the open function `owner` declares, or none where
    /// null: no function hands it on to that one.
    pub(super) fn note_own_name(&mut self, owner: DyadPtr, binding: DyadPtr) {
        if let Some(own) = self.unfinished.facts.get_mut(&owner) {
            own.seen.insert(binding);
        }
    }

    /// The code being read takes `facts` from `callee`: where they may yet grow, the innermost open
    /// function is given those known so far, and each later one as it is read. Whether it is.
    pub(super) fn await_facts(&mut self, callee: DyadPtr, facts: u8) -> bool {
        let Some(caller) = self.hearing() else { return false };
        let Some((at, new)) = self.unfinished.take(caller, callee, facts) else { return false };
        if new {
            let mut learned = Vec::new();
            self.give(callee, at..at + 1, &mut learned);
            self.hand_on(learned);
        }
        true
    }

    /// The code being read may end the memory `callee` may, called with `hands`.
    ///
    /// # Safety
    /// `callee` must be null or a resolved dyad from the store, and a call in `hands` a call of it.
    pub(super) unsafe fn note_call_moves(&mut self, callee: DyadPtr, hands: Hands) {
        let awaited = self.await_facts(callee, MOVES);
        // SAFETY: as this function's.
        unsafe { self.note_moves_through(callee, hands, awaited) };
    }

    /// [`Self::note_call_moves`], where `awaited` says whether [`MOVES`] of `callee` are awaited.
    ///
    /// # Safety
    /// As `note_call_moves`.
    pub(super) unsafe fn note_moves_through(
        &mut self,
        callee: DyadPtr,
        hands: Hands,
        awaited: bool,
    ) {
        let deeds = self.cx.lists.deeds();
        let (hands, call) = match hands {
            // SAFETY: as this function's.
            Hands::Call(call) if unsafe { *(dyad::value(call) as *const DyadPtr) }.is_null() => {
                (Hands::Nothing, call)
            }
            hands => (hands, std::ptr::null_mut()),
        };
        // SAFETY: as this function's.
        unsafe { self.note_argument_calls(callee, hands) };
        self.cx.lists.done_by(deeds, call);
        match self.hearing() {
            Some(caller) => {
                let Some(own) = self.unfinished.facts.get_mut(&caller) else { return };
                if !matches!(hands, Hands::Call(_)) && !own.moves_given.insert((callee, hands)) {
                    return;
                }
                if awaited {
                    self.unfinished.hand(caller, callee, hands);
                }
            }
            None if self.line_ends.is_none() => return,
            None => {}
        }
        // SAFETY: as this function's.
        let known = unsafe { self.moves_of(callee) };
        for moves in known {
            // SAFETY: as this function's.
            let seen = unsafe { self.moves_through(callee, &[hands], moves) };
            self.note_facts(seen.into_iter().map(Fact::Moves));
        }
    }

    /// The `static`, `run` or `free` body being read uses a field of its value, bare, as
    /// [`RECEIVER_READS`] and [`RECEIVER_WRITES`] in `bits` say (›A bare call of a `static` function
    /// works on the value the calling body is about‹ [[R238]]). A parse's node is no value it uses.
    ///
    /// # Errors
    /// A use of a function that is refused now that the function uses its value so.
    pub(super) fn note_receiver_use(&mut self, bits: u64) -> Result<(), ParseError> {
        if self.cx.definitions.last().is_some_and(|def| !def.in_parse) {
            self.note_fact(Fact::Receiver(bits));
        }
        self.check_refused()
    }

    /// The `static`, `run` or `free` body being read hands its value on to `f`, by a bare call, so
    /// it uses that value as `f` does.
    ///
    /// # Errors
    /// As [`Self::note_receiver_use`]'s.
    ///
    /// # Safety
    /// `f` must be a function node from the store.
    pub(super) unsafe fn note_receiver_call(&mut self, f: DyadPtr) -> Result<(), ParseError> {
        self.await_facts(f, RECEIVER);
        // SAFETY: as this function's.
        self.note_receiver_use(unsafe { fn_receiver(f) })
    }

    /// The code being read is refused with `error` where `f`, whose facts do not stand yet, uses its
    /// value as `uses` says, or comes to.
    ///
    /// # Errors
    /// `error`, where it does already.
    pub(super) fn refuse_if_uses(
        &mut self,
        f: DyadPtr,
        uses: u64,
        error: ParseError,
    ) -> Result<(), ParseError> {
        let spot = self.spot(self.cx.pos);
        let Some(own) = self.unfinished.facts.get_mut(&f) else { return Ok(()) };
        if own.receiver & uses != 0 {
            return Err(error);
        }
        own.refusals.push(Refusal { uses, spot, error });
        Ok(())
    }

    /// The first use of a function that came to be refused, where there is one.
    fn check_refused(&mut self) -> Result<(), ParseError> {
        let Some(Refusal { spot, error, .. }) = self.unfinished.refused.clone() else {
            return Ok(());
        };
        Err(self.fail_at_spot(&spot, error))
    }

    /// The code being read calls `callee`, whose [`FN_STATICS`] may hold something: the innermost
    /// open function lists the call itself, so no list is copied from function to function
    /// (›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]).
    pub(super) fn note_called(&mut self, callee: DyadPtr) {
        let Some(open) = self.cx.frames.last_mut().filter(|open| open.below > 0) else { return };
        let Some(own) = self.unfinished.facts.get_mut(&open.frame) else { return };
        if own.seen.insert(callee) {
            open.statics.push(callee);
        }
    }

    /// The body of `f` has ended, read as `read` says, its [`FN_STATICS`] as `statics` does: its
    /// slots hold what is known of it.
    ///
    /// # Safety
    /// `f` must be a function node of `FN_SLOTS` words, `read` what [`Unfinished::close`] took.
    pub(super) unsafe fn write_facts(&mut self, f: DyadPtr, read: Facts<'a>, statics: &[DyadPtr]) {
        let mut list = |items: &[DyadPtr]| match items {
            [] => std::ptr::null_mut(),
            items => crate::identities::array::build(self.rt.store, self.types.array_, items),
        };
        let (outer, statics) = (list(&read.outer), list(statics));
        let effect = self.effect_leaf(read.effect);
        let moves = if read.moves.is_empty() {
            std::ptr::null_mut()
        } else {
            let store = &mut *self.rt.store;
            let words: Vec<DyadPtr> =
                read.moves.iter().flat_map(|m| m.words(store, self.types)).collect();
            crate::identities::array::build(store, self.types.array_, &words)
        };
        // SAFETY: as this function's.
        unsafe {
            let slots = dyad::value(f) as *mut DyadPtr;
            *slots.add(FN_MOVES) = moves;
            *slots.add(FN_OUTER) = outer;
            *slots.add(FN_STATICS) = statics;
            *slots.add(FN_EFFECT) = effect;
            *slots.add(FN_UNKNOWN) = read.unknown;
        }
        self.unfinished.facts.insert(f, Facts { ended: true, ..read });
    }

    /// The slots of `f` hold what is known of it: its facts stand, and those of each function that
    /// waits for it, where it awaits no function opened before it.
    ///
    /// # Errors
    /// As [`Self::note_receiver_use`]'s.
    pub(super) fn finish_facts(&mut self, f: DyadPtr) -> Result<(), ParseError> {
        let facts = &mut self.unfinished.facts;
        if let Some(outer) = facts[&f].awaits {
            facts.get_mut(&outer).expect("opened before `f`").waiting.push(f);
            self.await_facts(f, NAMES);
        } else {
            let mut stand = vec![f];
            while let Some(f) = stand.pop() {
                count_step();
                stand.extend(facts.remove(&f).into_iter().flat_map(|own| own.waiting));
            }
        }
        self.check_refused()
    }

    /// Each function that takes facts of one of `learned` is given what that one learned, and so
    /// is each that takes them from there.
    fn hand_on(&mut self, mut learned: Vec<DyadPtr>) {
        while let Some(f) = learned.pop() {
            self.give(f, .., &mut learned);
        }
    }

    /// The callers of `f` that stand at `to` are given what they take of its facts and do not
    /// have; each to which any of it is new joins `learned`.
    fn give(
        &mut self,
        f: DyadPtr,
        to: impl std::slice::SliceIndex<[Taker], Output = [Taker]> + Clone,
        learned: &mut Vec<DyadPtr>,
    ) {
        let Some(own) = self.unfinished.facts.get_mut(&f) else { return };
        let (outer, mut callers) =
            (std::mem::take(&mut own.outer), std::mem::take(&mut own.callers));
        let (unknown, effect, receiver) = (own.unknown, own.effect_seen(), own.receiver);
        let takers = callers[to.clone()].iter().filter(|taker| taker.takes & MOVES != 0);
        let from = takers.map(|taker| taker.moves).min().unwrap_or(own.moves.len());
        let new_moves = own.moves[from..].to_vec();
        for Taker { caller, takes, names, moves, hands } in &mut callers[to] {
            count_step();
            let takes = |facts: u8| *takes & facts != 0;
            let known =
                if takes(NAMES) { std::mem::replace(names, outer.len()) } else { outer.len() };
            let given = outer[known..].iter().inspect(|_| count_step()).copied().map(Fact::Name);
            let given = given
                .chain((takes(UNWRITTEN) && !unknown.is_null()).then_some(Fact::Unwritten(unknown)))
                .chain(takes(EFFECT).then_some(Fact::Effect(effect)))
                .chain(takes(RECEIVER).then_some(Fact::Receiver(receiver)));
            let mut any = self.take_in(*caller, given);
            if takes(MOVES) {
                let known = std::mem::replace(moves, from + new_moves.len());
                for &new in &new_moves[known - from..] {
                    count_step();
                    // SAFETY: `f` is a function node, and `hands` holds calls of it.
                    let seen = unsafe { self.moves_through(f, hands, new) };
                    any |= self.take_in(*caller, seen.into_iter().map(Fact::Moves));
                }
            }
            if any {
                learned.push(*caller);
            }
        }
        let own = self.unfinished.facts.get_mut(&f).expect("looked up above");
        (own.outer, own.callers) = (outer, callers);
    }

    /// `moves`, done in `f`, as a caller of `f` is told of it: what is done to a parameter given a
    /// value is done to what it was given.
    ///
    /// # Safety
    /// `f` must be a function node, and `moves` hold dyads from the store.
    pub(super) unsafe fn told_by(&self, f: DyadPtr, moves: Moves) -> Vec<Moves> {
        let roots = match self.kept.is_shared(moves.root) {
            true => self.kept.shares(moves.root),
            false => vec![moves.root],
        };
        let each = roots.into_iter().map(|root| Moves { root, ..moves });
        each.filter(|&moves| self.tells_callers(f, moves)).collect()
    }

    /// `f` does `facts`: whether any of them is new.
    fn take_in(&mut self, f: DyadPtr, facts: impl IntoIterator<Item = Fact>) -> bool {
        let facts: Vec<Fact> = facts
            .into_iter()
            .flat_map(|fact| match fact {
                Fact::Moves(moves) => {
                    // SAFETY: `f` is a function node, and a [`Moves`] holds dyads from the store.
                    unsafe { self.told_by(f, moves) }.into_iter().map(Fact::Moves).collect()
                }
                fact => vec![fact],
            })
            .collect();
        if facts.is_empty() {
            return false;
        }
        let known = self.unfinished.moves(f).map_or(0, <[Moves]>::len);
        let learned = self.add_facts(f, facts);
        let Some(own) = self.unfinished.facts.get(&f) else { return learned };
        if own.moves.len() > known && !own.in_use.is_empty() && self.unfinished.refused.is_none() {
            let (uses, moves) = (own.in_use.clone(), own.moves[known..].to_vec());
            let refused = self.refused_in_use(f, &uses, &moves);
            self.unfinished.refused = refused.map(|(spot, error)| Refusal { uses: 0, spot, error });
        }
        learned
    }

    /// Adds `facts` to those of `f`: whether any of them is new. The one way a fact is added.
    fn add_facts(&mut self, f: DyadPtr, facts: Vec<Fact>) -> bool {
        let Some(own) = self.unfinished.facts.get_mut(&f) else { return false };
        let (names, effect, receiver) = (own.outer.len(), own.effect, own.receiver);
        let moves = own.moves.len();
        let mut learned = false;
        for fact in facts {
            learned |= own.add(fact);
        }
        let (new_effect, new_receiver) = (own.effect & !effect, own.receiver & !receiver);
        if new_receiver != 0 && self.unfinished.refused.is_none() {
            self.unfinished.refused =
                own.refusals.iter().find(|r| r.uses & new_receiver != 0).cloned();
        }
        if !learned || !own.ended {
            return learned;
        }
        let (effect, receiver) = (own.effect, own.receiver);
        // SAFETY: a function whose body has ended is a node of `FN_SLOTS` words, its input a
        // record, its `FN_OUTER` null or an array [`Self::write_facts`] built.
        unsafe {
            let slots = dyad::value(f) as *mut DyadPtr;
            let outer = slots.add(FN_OUTER);
            let store = &mut *self.rt.store;
            if (*outer).is_null() && !own.outer.is_empty() {
                *outer = crate::identities::array::build(store, self.types.array_, &own.outer);
            } else {
                for &name in &own.outer[names..] {
                    crate::identities::array::push(store, *outer, name);
                }
            }
            *slots.add(FN_UNKNOWN) = own.unknown;
            let new = own.moves[moves..].iter();
            let words: Vec<DyadPtr> = new.flat_map(|m| m.words(store, self.types)).collect();
            let kept = slots.add(FN_MOVES);
            if (*kept).is_null() && !words.is_empty() {
                *kept = crate::identities::array::build(store, self.types.array_, &words);
            } else {
                for word in words {
                    crate::identities::array::push(store, *kept, word);
                }
            }
            if new_effect != 0 {
                *slots.add(FN_EFFECT) = self.effect_leaf(effect);
            }
            if new_receiver != 0 {
                self.note_takes_value(f, receiver);
            }
        }
        true
    }
}

impl Facts<'_> {
    /// Adds `fact`: whether it is new.
    fn add(&mut self, fact: Fact) -> bool {
        let new_bits = |known: &mut u64, bits: u64| {
            let new = bits & !*known != 0;
            *known |= bits;
            new
        };
        match fact {
            Fact::Name(name) => {
                let new = self.seen.insert(name);
                if new {
                    self.outer.push(name);
                }
                new
            }
            Fact::Unwritten(node) => {
                let new = self.unknown.is_null();
                if new {
                    self.unknown = node;
                }
                new
            }
            Fact::Effect(bits) => new_bits(&mut self.effect, bits),
            Fact::Receiver(bits) => new_bits(&mut self.receiver, bits),
            Fact::Moves(moves) => {
                let new = self.moves_seen.insert(moves);
                if new {
                    self.moves.push(moves);
                }
                new
            }
        }
    }

    /// Its effect as a caller sees it, as [`fn_effect`] gives it.
    fn effect_seen(&self) -> u64 {
        self.effect | if self.receiver & RECEIVER_WRITES != 0 { EFFECT_RUNS } else { 0 }
    }
}

impl<'a> Unfinished<'a> {
    fn open(&mut self, f: DyadPtr) {
        let read = Facts {
            opened: self.opened,
            ended: false,
            outer: Vec::new(),
            seen: HashSet::new(),
            unknown: std::ptr::null_mut(),
            effect: 0,
            receiver: 0,
            moves: Vec::new(),
            moves_seen: HashSet::new(),
            moves_given: HashSet::new(),
            callers: Vec::new(),
            listed: HashMap::new(),
            awaits: None,
            waiting: Vec::new(),
            refusals: Vec::new(),
            in_use: Vec::new(),
        };
        self.opened += 1;
        self.facts.insert(f, read);
    }

    /// The body of `f` has been read, or refused: what [`Parser::write_facts`] takes. A refused
    /// one hands on nothing more.
    pub(super) fn close(&mut self, f: DyadPtr) -> Facts<'a> {
        self.let_through.remove(&f);
        self.facts.remove(&f).expect("opened as its frame was")
    }

    /// How `f`, whose facts do not stand yet, uses the value it works on, as far as known.
    pub(super) fn receiver(&self, f: DyadPtr) -> u64 {
        self.facts.get(&f).map_or(0, |own| own.receiver)
    }

    /// The memory `f`, whose facts do not stand yet, may end, as far as known; `None` for any other.
    pub(super) fn moves(&self, f: DyadPtr) -> Option<&[Moves]> {
        self.facts.get(&f).map(|own| &own.moves[..])
    }

    /// `caller`, which takes [`MOVES`] of `callee`, takes them as `hands` shows them too.
    fn hand(&mut self, caller: DyadPtr, callee: DyadPtr, hands: Hands) {
        let own = self.facts.get_mut(&callee).expect("awaited");
        let taker = &mut own.callers[own.listed[&caller]];
        taker.hands.push(hands);
    }

    /// The call `in_use` is refused where `f`, whose facts do not stand yet, comes to end the
    /// memory its value lies in.
    pub(super) fn refuse_moves(&mut self, f: DyadPtr, in_use: UseAt<'a>) {
        if let Some(own) = self.facts.get_mut(&f) {
            own.in_use.push(in_use);
        }
    }

    /// `f`, being read, holds the use `through`, which is not refused as far as known.
    pub(super) fn let_by(&mut self, f: DyadPtr, through: LetThrough<'a>) {
        self.let_through.entry(f).or_default().push(through);
    }

    /// The uses `f`, being read, holds that were let through.
    pub(super) fn let_through(&self, f: DyadPtr) -> Vec<LetThrough<'a>> {
        self.let_through.get(&f).cloned().unwrap_or_default()
    }

    /// The function `f` stands no sooner than, where the body of `f` has ended and awaits one.
    fn outer(&self, f: DyadPtr) -> Option<DyadPtr> {
        self.facts.get(&f).filter(|own| own.ended)?.awaits
    }

    /// The function being read that `f` stands no sooner than, itself while its own body is;
    /// `None` where the facts of `f` stand.
    fn awaited(&mut self, f: DyadPtr) -> Option<DyadPtr> {
        let mut last = f;
        while let Some(outer) = self.outer(last) {
            count_step();
            last = outer;
        }
        // Each function passed points there at once from now on.
        let mut at = f;
        while let Some(outer) = self.outer(at) {
            self.facts.get_mut(&at).expect("it awaits one").awaits = Some(last);
            at = outer;
        }
        self.facts.get(&last).is_some_and(|own| !own.ended).then_some(last)
    }

    /// `caller`, whose body is being read, takes `facts` from `callee` from now on, where those may
    /// yet grow: where it stands in the callee's `callers`, and whether it took fewer before.
    fn take(&mut self, caller: DyadPtr, callee: DyadPtr, facts: u8) -> Option<(usize, bool)> {
        let awaited = self.awaited(callee)?;
        let opened = self.facts[&awaited].opened;
        let own = &self.facts[&caller];
        let outermost = own.awaits.map_or(own.opened, |outer| self.facts[&outer].opened);
        if opened < outermost {
            self.facts.get_mut(&caller).expect("being read").awaits = Some(awaited);
        }
        let Facts { callers, listed, .. } = self.facts.get_mut(&callee).expect("awaited above");
        let at = *listed.entry(caller).or_insert_with(|| {
            callers.push(Taker { caller, takes: 0, names: 0, moves: 0, hands: Vec::new() });
            callers.len() - 1
        });
        let takes = &mut callers[at].takes;
        let new = facts & !*takes != 0;
        *takes |= facts;
        Some((at, new))
    }
}
