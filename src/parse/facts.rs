// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! What a call takes from a function whose body is still being read, as where two functions call
//! each other: its facts (the outer names it reads, its effect, how it uses the value it works on).
//! Functions that wait for each other so stand together, once the body of the first of them opened
//! has ended, and are given each other's facts there, once.

use super::*;
use crate::dyad;

/// The caller reads what the callee does: [`FN_OUTER`] and [`FN_UNKNOWN`].
pub(super) const READS: u8 = 1;
/// The caller does what the callee does: [`FN_EFFECT`].
pub(super) const EFFECT: u8 = 2;
/// The callee works on the caller's own value: [`FN_RECEIVER`].
pub(super) const RECEIVER: u8 = 4;

#[cfg(test)]
thread_local! {
    /// How many steps this thread took to find what a function awaits, to hand on the functions
    /// that wait, and to join facts, those a name read takes apart.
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
}

/// A function whose body has ended, until its facts stand.
struct Ended {
    /// The function it stands no sooner than, whose body may have ended since: the last of them is
    /// being read.
    awaits: DyadPtr,
    /// The functions its text lies in, which heard what its body reads.
    around: Vec<DyadPtr>,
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
    /// open function is given them once they do, and each one around it the names read.
    pub(super) fn await_facts(&mut self, callee: DyadPtr, facts: u8) {
        let Some(awaited) = self.unfinished.awaited(callee) else { return };
        let innermost = self.cx.frames.last().map(|open| open.frame);
        // Each function the text of `callee` lies in heard what its body reads.
        let around = self.cx.frames.iter().position(|open| open.frame == callee);
        for open in &self.cx.frames[around.map_or(0, |at| at + 1)..] {
            let takes = if Some(open.frame) == innermost { facts } else { facts & READS };
            self.unfinished.take(open.frame, callee, takes, awaited);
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
        let Reading { awaits, mut waiting, .. } = read;
        waiting.push(f);
        if let Some((_, outer)) = awaits {
            let around = self.cx.frames.iter().map(|open| open.frame).collect();
            self.unfinished.ended.insert(f, Ended { awaits: outer, around });
            let outer = self.unfinished.reading.get_mut(&outer).expect("opened before `f`");
            if outer.waiting.len() < waiting.len() {
                std::mem::swap(&mut outer.waiting, &mut waiting);
            }
            outer.waiting.extend(waiting.into_iter().inspect(|_| count_step()));
            return Ok(());
        }
        for f in &waiting {
            self.unfinished.ended.remove(f);
        }
        self.join_facts(&waiting);
        for f in waiting {
            let refusals = self.unfinished.refusals.remove(&f).unwrap_or_default();
            let uses = fn_receiver(f);
            if let Some(refused) = refusals.into_iter().find(|refusal| refusal.uses & uses != 0) {
                return Err(self.fail_at_spot(&refused.spot, refused.error));
            }
        }
        Ok(())
    }

    /// Gives each of `together` the facts it takes from the others and from those that stand.
    ///
    /// # Safety
    /// Each must be a function node of `FN_SLOTS` words.
    unsafe fn join_facts(&mut self, together: &[DyadPtr]) {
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
        // By caller, the names it reads and those of them it is given here.
        let mut given: HashMap<DyadPtr, (HashSet<DyadPtr>, Vec<DyadPtr>)> = HashMap::new();
        let mut next = 0;
        while let Some(&(callee, name)) = names.get(next) {
            next += 1;
            for &(caller, facts) in callers.get(&callee).into_iter().flatten() {
                if facts & READS == 0 {
                    continue;
                }
                let (reads, gained) = given
                    .entry(caller)
                    .or_insert_with(|| (fn_outer(caller).iter().copied().collect(), Vec::new()));
                if reads.insert(name) {
                    gained.push(name);
                    names.push((caller, name));
                }
            }
        }
        for &caller in together {
            let Some((_, gained)) = given.remove(&caller).filter(|(_, g)| !g.is_empty()) else {
                continue;
            };
            let outer = [fn_outer(caller), &gained].concat();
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
        if facts & READS != 0 && fn_unknown(caller).is_null() && !fn_unknown(from).is_null() {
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
        self.reading.insert(f, Reading { depth, awaits: None, waiting: Vec::new() });
    }

    /// The body of `f` has been read, or refused: what [`Parser::finish_facts`] takes.
    pub(super) fn close(&mut self, f: DyadPtr) -> Reading {
        self.reading.remove(&f).expect("opened as its frame was")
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

    /// `caller`, open here, takes `facts` from `callee`, which stands no sooner than `awaited`, a
    /// function being read.
    fn take(&mut self, caller: DyadPtr, callee: DyadPtr, facts: u8, awaited: DyadPtr) {
        let heard = self.ended.get(&callee).is_some_and(|ended| ended.around.contains(&caller));
        let facts = if heard { facts & !READS } else { facts };
        if facts == 0 || caller == callee {
            return;
        }
        let depth = self.reading[&awaited].depth;
        let being_read = self.reading.contains_key(&caller);
        // A line held in a function whose body has ended is read with that function open.
        let first = if being_read { Some(caller) } else { self.awaited(caller) };
        match first.and_then(|first| self.reading.get_mut(&first)) {
            Some(first) => {
                let outermost = first.awaits.map_or(first.depth, |(outermost, _)| outermost);
                if depth < outermost {
                    first.awaits = Some((depth, awaited));
                }
            }
            None => {
                self.ended.insert(caller, Ended { awaits: awaited, around: Vec::new() });
                let awaited = self.reading.get_mut(&awaited).expect("being read, as asked above");
                awaited.waiting.push(caller);
            }
        }
        let taken = self.takes.entry(caller).or_default();
        match taken.last_mut() {
            Some((last, has)) if *last == callee => *has |= facts,
            _ => taken.push((callee, facts)),
        }
    }
}
