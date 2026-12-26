// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! What a call takes from a function whose body is still being read, as where two functions call
//! each other: its facts (the outer names it reads, its effect, how it uses the value it works on).
//! Functions that wait for each other so stand together, once the body of the first of them opened
//! has ended, and are given each other's facts there, once.

use super::*;
use crate::dyad;

/// The callee's names are read where the caller's text stands: [`FN_OUTER`].
const NAMES: u8 = 1;
/// The caller reads what the callee does: [`FN_OUTER`] and [`FN_UNKNOWN`].
pub(super) const READS: u8 = NAMES | 2;
/// The caller does what the callee does: [`FN_EFFECT`].
pub(super) const EFFECT: u8 = 4;
/// The callee works on the caller's own value: [`FN_RECEIVER`].
pub(super) const RECEIVER: u8 = 8;

#[cfg(test)]
thread_local! {
    /// How many steps this thread took to find what a function awaits, to hand on the functions
    /// that wait, and to join facts, each look at a name one of them.
    pub(crate) static FACT_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn count_step() {
    #[cfg(test)]
    FACT_STEPS.with(|n| n.set(n.get() + 1));
}

/// A use of a function that is refused where the function comes to use its value as the bits
/// `uses` say.
struct Refusal<'a> {
    uses: u64,
    spot: bodies::Spot<'a>,
    error: ParseError,
}

/// A function whose body is being read.
pub(super) struct Reading {
    /// How many bodies were being read when it was opened.
    depth: usize,
    /// Of the functions opened before it whose facts it takes, the first, after its depth.
    awaits: Option<(usize, DyadPtr)>,
    /// The functions whose bodies have ended that stand no sooner than it does.
    waiting: Vec<DyadPtr>,
    /// Once it ends, [`OpenFn::seen`].
    seen: HashSet<DyadPtr>,
}

/// A function whose body has ended, until its facts stand.
struct Ended {
    /// The function it stands no sooner than, whose body may have ended since: the last of them is
    /// being read.
    awaits: DyadPtr,
    /// [`OpenFn::seen`].
    seen: HashSet<DyadPtr>,
}

/// What waits for the end of a body being read.
#[derive(Default)]
pub(super) struct Unfinished<'a> {
    reading: HashMap<DyadPtr, Reading>,
    ended: HashMap<DyadPtr, Ended>,
    /// By each function, those it takes facts of that did not stand, with which.
    takes: HashMap<DyadPtr, Vec<(DyadPtr, u8)>>,
    /// By the function each is a use of.
    refusals: HashMap<DyadPtr, Vec<Refusal<'a>>>,
}

impl<'a> Parser<'a> {
    /// Whether `f` may yet be given facts it does not have.
    pub(super) fn is_unfinished(&self, f: DyadPtr) -> bool {
        self.unfinished.reading.contains_key(&f) || self.unfinished.ended.contains_key(&f)
    }

    /// The code being read takes `facts` from `callee`: where they do not stand yet, the innermost
    /// open function is given them once they do, and the one around it the names, as that one ends.
    pub(super) fn await_facts(&mut self, callee: DyadPtr, facts: u8) {
        // One reopened for a line held in it hears nothing the line reads.
        let Some(open) = self.cx.frames.last().filter(|open| open.below > 0) else { return };
        if let Some(awaited) = self.unfinished.awaited(callee) {
            self.unfinished.take(open.frame, callee, facts, awaited);
        }
    }

    /// The code being read is refused with `error` where `f`, which is unfinished, comes to use
    /// its value as `uses` says.
    pub(super) fn refuse_if_uses(&mut self, f: DyadPtr, uses: u64, error: ParseError) {
        let spot = self.spot(self.cx.pos);
        self.unfinished.refusals.entry(f).or_default().push(Refusal { uses, spot, error });
    }

    /// The body of `f` has ended, read as `read` says: where `f` awaits no function opened before
    /// it, its facts and those of each function that waits for it are joined, and stand.
    ///
    /// # Errors
    /// A use of a function that is refused now that its facts stand.
    ///
    /// # Safety
    /// `f` must be a function node of `FN_SLOTS` words whose body was just built.
    pub(super) unsafe fn finish_facts(
        &mut self,
        f: DyadPtr,
        read: Reading,
    ) -> Result<(), ParseError> {
        let Reading { awaits, mut waiting, seen, .. } = read;
        waiting.push(f);
        if let Some((_, outer)) = awaits {
            self.unfinished.ended.insert(f, Ended { awaits: outer, seen });
            let outer = self.unfinished.reading.get_mut(&outer).expect("opened before `f`");
            if outer.waiting.len() < waiting.len() {
                std::mem::swap(&mut outer.waiting, &mut waiting);
            }
            outer.waiting.extend(waiting.into_iter().inspect(|_| count_step()));
            self.await_facts(f, NAMES);
            return Ok(());
        }
        let ended = |f| Some((f, self.unfinished.ended.remove(&f)?.seen));
        let mut seen: HashMap<_, _> = [(f, seen)].into_iter().collect();
        seen.extend(waiting.iter().copied().filter_map(ended));
        self.join_facts(&waiting, seen);
        for f in waiting {
            let refusals = self.unfinished.refusals.remove(&f).unwrap_or_default();
            let uses = fn_receiver(f);
            if let Some(refused) = refusals.into_iter().find(|refusal| refusal.uses & uses != 0) {
                return Err(self.fail_at_spot(&refused.spot, refused.error));
            }
        }
        Ok(())
    }

    /// Gives each of `together` the facts it takes from the others and from those that stand, of
    /// their names those not in its `seen`.
    ///
    /// # Safety
    /// Each must be a function node of `FN_SLOTS` words.
    unsafe fn join_facts(
        &mut self,
        together: &[DyadPtr],
        mut seen: HashMap<DyadPtr, HashSet<DyadPtr>>,
    ) {
        let mut callers: HashMap<DyadPtr, Vec<(DyadPtr, u8)>> = HashMap::new();
        let mut callees = Vec::new();
        for &caller in together {
            for (callee, facts) in self.unfinished.takes.remove(&caller).unwrap_or_default() {
                let of = callers.entry(callee).or_default();
                if of.is_empty() {
                    callees.push(callee);
                }
                of.push((caller, facts));
            }
        }
        let mut names = Vec::new();
        for &callee in &callees {
            names.extend(fn_outer(callee).iter().map(|&name| (callee, name)));
        }
        let mut changed = callees;
        while let Some(callee) = changed.pop() {
            for &(caller, facts) in callers.get(&callee).into_iter().flatten() {
                count_step();
                if self.give_words(caller, callee, facts) {
                    changed.push(caller);
                }
            }
        }
        let mut given: HashMap<DyadPtr, Vec<DyadPtr>> = HashMap::new();
        let mut next = 0;
        while let Some(&(callee, name)) = names.get(next) {
            next += 1;
            for &(caller, facts) in callers.get(&callee).into_iter().flatten() {
                if facts & NAMES == 0 {
                    continue;
                }
                count_step();
                if seen.get_mut(&caller).expect("one of `together`").insert(name) {
                    given.entry(caller).or_default().push(name);
                    names.push((caller, name));
                }
            }
        }
        for &caller in together {
            let Some(given) = given.remove(&caller) else { continue };
            let outer = [fn_outer(caller), &given].concat();
            *(dyad::value(caller) as *mut DyadPtr).add(FN_OUTER) =
                crate::identities::array::build(self.rt.store, self.types.array_, &outer);
        }
    }

    /// Joins the `facts` of `from` into those of `caller`, all but the names it reads: whether
    /// that changed one.
    ///
    /// # Safety
    /// Both must be function nodes of `FN_SLOTS` words.
    unsafe fn give_words(&mut self, caller: DyadPtr, from: DyadPtr, facts: u8) -> bool {
        let slots = dyad::value(caller) as *mut DyadPtr;
        let mut changed = false;
        if facts & READS == READS && fn_unknown(caller).is_null() && !fn_unknown(from).is_null() {
            *slots.add(FN_UNKNOWN) = fn_unknown(from);
            changed = true;
        }
        if facts & EFFECT != 0 && fn_effect(from) & !fn_effect(caller) != 0 {
            *slots.add(FN_EFFECT) = self.effect_leaf(fn_effect(caller) | fn_effect(from));
            changed = true;
        }
        if facts & RECEIVER != 0
            && takes_value(caller)
            && fn_receiver(from) & !fn_receiver(caller) != 0
        {
            self.note_takes_value(caller, fn_receiver(caller) | fn_receiver(from));
            changed = true;
        }
        changed
    }
}

impl Unfinished<'_> {
    /// The body of `f` is about to be read.
    pub(super) fn open(&mut self, f: DyadPtr) {
        let depth = self.reading.len();
        let seen = HashSet::new();
        self.reading.insert(f, Reading { depth, awaits: None, waiting: Vec::new(), seen });
    }

    /// The body of `f`, its frame's names `seen`, has been read, or refused: what
    /// [`Parser::finish_facts`] takes.
    pub(super) fn close(&mut self, f: DyadPtr, seen: HashSet<DyadPtr>) -> Reading {
        Reading { seen, ..self.reading.remove(&f).expect("opened as its frame was") }
    }

    /// The function being read that `f` stands no sooner than, itself while its own body is;
    /// `None` where the facts of `f` stand.
    fn awaited(&mut self, f: DyadPtr) -> Option<DyadPtr> {
        let mut last = f;
        while let Some(ended) = self.ended.get(&last) {
            count_step();
            last = ended.awaits;
        }
        // Each function passed points there at once from now on.
        let mut at = f;
        while let Some(ended) = self.ended.get_mut(&at) {
            at = std::mem::replace(&mut ended.awaits, last);
        }
        self.reading.contains_key(&last).then_some(last)
    }

    /// `caller` takes `facts` from `callee`, which stands no sooner than `awaited`, both `caller`
    /// and `awaited` functions being read.
    fn take(&mut self, caller: DyadPtr, callee: DyadPtr, facts: u8, awaited: DyadPtr) {
        if caller == callee {
            return;
        }
        let depth = self.reading[&awaited].depth;
        let caller_read = self.reading.get_mut(&caller).expect("being read");
        let outermost = caller_read.awaits.map_or(caller_read.depth, |(outermost, _)| outermost);
        if depth < outermost {
            caller_read.awaits = Some((depth, awaited));
        }
        let taken = self.takes.entry(caller).or_default();
        match taken.last_mut() {
            Some((last, has)) if *last == callee => *has |= facts,
            _ => taken.push((callee, facts)),
        }
    }
}
