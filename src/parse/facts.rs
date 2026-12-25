// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! What a call takes from a function whose body is still being read, as where two functions call
//! each other: its facts (the outer names it reads, its effect, how it uses the value it works on)
//! stand when that body ends, so the callers read before then are given them there.

use super::*;
use crate::dyad;

/// The caller reads what the callee does: [`FN_OUTER`] and [`FN_UNKNOWN`].
pub(super) const READS: u8 = 1;
/// The caller does what the callee does: [`FN_EFFECT`].
pub(super) const EFFECT: u8 = 2;
/// The callee works on the caller's own value: [`FN_RECEIVER`].
pub(super) const RECEIVER: u8 = 4;

/// A use of a function that is refused where the function comes to use its value as the bits
/// `uses` say.
struct Refusal<'a> {
    uses: u64,
    spot: bodies::Spot<'a>,
    error: ParseError,
}

/// What waits for the end of a body being read.
#[derive(Default)]
pub(super) struct Unfinished<'a> {
    /// By each function that has yet to take facts of functions being read, those with which.
    lacking: HashMap<DyadPtr, Vec<(DyadPtr, u8)>>,
    /// The functions `lacking` holds a function being read for, by that one.
    callers: HashMap<DyadPtr, Vec<DyadPtr>>,
    /// By the function each is a use of.
    refusals: HashMap<DyadPtr, Vec<Refusal<'a>>>,
}

impl<'a> Parser<'a> {
    /// The functions being read whose facts `f` lacks, with which: itself while its own body is.
    ///
    /// # Safety
    /// `f` must be null or a dyad from the store.
    unsafe fn lacks(&self, f: DyadPtr) -> Vec<(DyadPtr, u8)> {
        if f.is_null() || !crate::identities::meta::is_function(f) {
            return Vec::new();
        }
        if !fn_built(f) {
            let mut parses = self.outer.iter().chain([&self.cx]);
            let being_read = parses.any(|cx| cx.frames.iter().any(|open| open.frame == f));
            return if being_read { vec![(f, READS | EFFECT | RECEIVER)] } else { Vec::new() };
        }
        self.unfinished.lacking.get(&f).cloned().unwrap_or_default()
    }

    /// Whether `f` may yet be given facts it does not have.
    ///
    /// # Safety
    /// As [`Self::lacks`]'s.
    pub(super) unsafe fn is_unfinished(&self, f: DyadPtr) -> bool {
        !self.lacks(f).is_empty()
    }

    /// The code being read takes `facts` from `callee`: what `callee` lacks of them, the
    /// innermost open function lacks too, and each one around it lacks the names read.
    ///
    /// # Safety
    /// As [`Self::lacks`]'s.
    pub(super) unsafe fn await_facts(&mut self, callee: DyadPtr, facts: u8) {
        for (read, has) in self.lacks(callee) {
            let innermost = self.cx.frames.last().map(|open| open.frame);
            for open in &self.cx.frames {
                let takes = if Some(open.frame) == innermost { facts } else { facts & READS };
                self.unfinished.add(open.frame, read, takes & has);
            }
        }
    }

    /// The code being read is refused with `error` where `f`, which is unfinished, comes to use
    /// its value as `uses` says.
    pub(super) fn refuse_if_uses(&mut self, f: DyadPtr, uses: u64, error: ParseError) {
        let spot = self.spot(self.cx.pos);
        self.unfinished.refusals.entry(f).or_default().push(Refusal { uses, spot, error });
    }

    /// The body of `f` has ended and its facts stand: each function that lacks them is given
    /// them, and lacks from then on what `f` itself does.
    ///
    /// # Errors
    /// The first use of a function that is refused now that its facts stand.
    ///
    /// # Safety
    /// `f` must be a function node of `FN_SLOTS` words whose body was just built.
    pub(super) unsafe fn finish_facts(&mut self, f: DyadPtr) -> Result<(), ParseError> {
        let own = self.lacks(f);
        let mut changed = vec![f];
        for (caller, facts) in self.unfinished.take_callers(f) {
            // A function still being read here is one around `f`, which heard `f`'s body itself.
            if !fn_built(caller) {
                continue;
            }
            self.give_facts(caller, f, facts);
            for &(read, has) in &own {
                self.unfinished.add(caller, read, facts & has);
            }
            changed.push(caller);
        }
        for f in changed {
            let Some(refusals) = self.unfinished.refusals.remove(&f) else { continue };
            let uses = fn_receiver(f);
            let (refused, open): (Vec<_>, Vec<_>) =
                refusals.into_iter().partition(|refusal| refusal.uses & uses != 0);
            if let Some(Refusal { spot, error, .. }) = refused.into_iter().next() {
                return Err(self.fail_at_spot(&spot, error));
            }
            if self.is_unfinished(f) {
                self.unfinished.refusals.insert(f, open);
            }
        }
        Ok(())
    }

    /// Joins the `facts` of `from` into those of `caller`.
    ///
    /// # Safety
    /// Both must be function nodes of `FN_SLOTS` words whose bodies are built.
    unsafe fn give_facts(&mut self, caller: DyadPtr, from: DyadPtr, facts: u8) {
        let slots = dyad::value(caller) as *mut DyadPtr;
        if facts & READS != 0 {
            let own = fn_outer(caller);
            let mut seen: HashSet<DyadPtr> = own.iter().copied().collect();
            let mut outer = own.to_vec();
            outer.extend(fn_outer(from).iter().copied().filter(|&name| seen.insert(name)));
            if outer.len() > own.len() {
                *slots.add(FN_OUTER) =
                    crate::identities::array::build(self.rt.store, self.types.array_, &outer);
            }
            if fn_unknown(caller).is_null() {
                *slots.add(FN_UNKNOWN) = fn_unknown(from);
            }
        }
        if facts & EFFECT != 0 {
            *slots.add(FN_EFFECT) = self.effect_leaf(fn_effect(caller) | fn_effect(from));
        }
        if facts & RECEIVER != 0 && takes_value(caller) {
            self.note_takes_value(caller, fn_receiver(caller) | fn_receiver(from));
        }
    }
}

impl Unfinished<'_> {
    fn add(&mut self, caller: DyadPtr, read: DyadPtr, facts: u8) {
        if caller == read || facts == 0 {
            return;
        }
        let lacking = self.lacking.entry(caller).or_default();
        match lacking.iter_mut().find(|(r, _)| *r == read) {
            Some((_, has)) => *has |= facts,
            None => {
                lacking.push((read, facts));
                self.callers.entry(read).or_default().push(caller);
            }
        }
    }

    /// The functions that lack facts of `read`, with which, lacking them no more.
    fn take_callers(&mut self, read: DyadPtr) -> Vec<(DyadPtr, u8)> {
        let mut taken = Vec::new();
        for caller in self.callers.remove(&read).unwrap_or_default() {
            let Some(lacking) = self.lacking.get_mut(&caller) else { continue };
            let Some(at) = lacking.iter().position(|&(r, _)| r == read) else { continue };
            taken.push((caller, lacking.remove(at).1));
            if lacking.is_empty() {
                self.lacking.remove(&caller);
            }
        }
        taken
    }
}
