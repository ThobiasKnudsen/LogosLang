// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! A segment whose parse needs a type known only when it runs, parsed where it is written as far
//! as it can be, what it built kept, and from there each time it runs, over the nodes and types
//! such values hold then (`identities::waiting`, ›A `dyad ?` place is transparent: a placeholder
//! for a new node of any type‹ [[R293]], ›A type known only when the program runs still works;
//! what needs it is parsed when its line runs‹ [[R377]]). The parse finds where such a type, or
//! the node a `dyad` holds, is needed ([`ParseError::WaitsForRun`]). A `while` condition that
//! reads a bare `-> dyad` call, found by a scan before it is lexed, is held whole, parsed again
//! on each pass.

use super::fields::Scanned;
use super::*;
use crate::identities::meta::prec;
use crate::identities::read::{read_kind, Read};
use crate::start_graph::{Carry, In, Out};

#[cfg(test)]
thread_local! {
    /// How many words [`Parser::scan_level`] looked at in texts identities/scope.logos reads, on
    /// this thread.
    pub(crate) static WORDS_SCANNED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// What the scan of a line found where the pass runs it.
#[derive(Default)]
struct Found {
    /// How many reads of what a call that gives a `dyad` gives the scan has met, at any depth.
    call_reads: usize,
    /// How many other points where the parse needs a value the scan has met, at any depth
    /// ([`Parser::needs_value`]).
    needs: usize,
    /// Where each bracket that holds such a read or another point opens, at any depth.
    cuts: Vec<usize>,
}

/// The part of a line parsed before the cut: its cells, and the comments lifted out of it.
#[derive(Default, Clone)]
pub(super) struct Kept {
    cells: Vec<Cell>,
    prose: Vec<DyadPtr>,
}

/// The type written first on the line of a field's default ([`Parser::written_first`]): which cells
/// of the line it is, where its text ends, and the type.
struct WrittenType {
    cells: std::ops::Range<usize>,
    after: usize,
    gives: DyadPtr,
}

/// A line held for the run, as [`Parser::hold_text`] left it: every cell of its text, lexed
/// against the scopes open where it is written, the part before `cut` parsed there, what a
/// bare field or call there needs to reach the value its body is about: the type
/// definitions open there and a `run` body's fields, whether the line ends with the `?` of a
/// `T ?`, which lays out a new node of `T`, and whether it is a `:=`'s whole right side, read as
/// the pass reads one ([`Parser::declared_place`]). With them, each identity whose record
/// was written after the line was held, first by the first write, beside a node of that record as
/// it stood where the line was held, or null where it had none, and the types the named bodies
/// open there were building, whose records were written after it: what its parse dispatches by. Then
/// what it uses of the code around it ([`HeldLine::uses`]), and last why a value the line gives
/// there is refused, where a scope a value passing out of it reaches gives none. And two that only
/// a run sets: the bracket pairs the last one walked, taken out while a run walks, and what
/// [`HeldLine::beside`] gives.
#[derive(Default)]
pub(crate) struct HeldLine {
    cells: ParsingTape,
    cut: usize,
    kept: Kept,
    definitions: Vec<OpenType>,
    run_fields: Option<(DyadPtr, Vec<DyadPtr>, DyadPtr)>,
    lays_out: bool,
    right_side: bool,
    as_held: Vec<(DyadPtr, DyadPtr)>,
    building: Vec<DyadPtr>,
    uses: Vec<DyadPtr>,
    refused: Option<String>,
    pairs: std::cell::Cell<Option<KeptPairs>>,
    beside: std::cell::Cell<Option<DyadPtr>>,
}

impl HeldLine {
    pub(crate) fn cells(&self) -> &ParsingTape {
        &self.cells
    }

    /// Each name its text reads, and each node of its part built before its parse cuts it.
    pub(crate) fn uses(&self) -> &[DyadPtr] {
        &self.uses
    }

    /// The value of the parse's own a node this line stands in reads, while that node runs once
    /// for a line that keeps what it gives: null where no name holds it.
    pub(crate) fn beside(&self) -> &std::cell::Cell<Option<DyadPtr>> {
        &self.beside
    }

    /// The pairs a run of the line walks its `text` with: those the last run walked
    /// (›Reading a program takes time in step with its size; no walk runs once per path‹
    /// [[R170]]). A run inside a run of the same line starts with none.
    pub(super) fn take_pairs<'a>(&self, text: &'a str) -> Pairs<'a> {
        KeptPairs::pairs_for(self.pairs.take(), text)
    }

    /// Keeps the pairs a run that began under the stamp `began` walked over the line's `text` for
    /// the next run, as [`KeptPairs::keep`] allows.
    ///
    /// # Safety
    /// `text` must live as long as the line.
    pub(super) unsafe fn keep_pairs(&self, pairs: Pairs<'_>, text: &str, began: Option<u64>) {
        // SAFETY: the caller keeps `text` alive as long as the line, which holds what is kept.
        self.pairs.set(unsafe { KeptPairs::keep(pairs, text, began) });
    }

    /// Why a value the line gives is refused where it stands, as the parse words it.
    pub(crate) fn value_refused(&self) -> Option<&str> {
        self.refused.as_deref()
    }
}

/// The parse where the outermost constructor on a segment's tape in a body starts
/// ([`Parser::ctor_start`]), the tape's cells kept at a checkpoint: the constructor's cell, the
/// cursor, the depths of what a constructor pushes, and what it sets while it reads.
pub(super) struct CtorStart {
    own: usize,
    pos: usize,
    reach: [usize; 18],
    line: [usize; 9],
    lex_mode: Option<super::driver::RightSide>,
    prose: usize,
    runs: usize,
    flags: Flags,
}

/// What a constructor sets while it reads and puts back once it is built.
struct Flags {
    discovering: bool,
    reader: DyadPtr,
    member_asleep: bool,
    member_root: DyadPtr,
    member_path: Vec<DyadPtr>,
    member_reached: (DyadPtr, Reached),
    field_hole: Option<super::types::FieldList>,
    type_position: bool,
    each_pass: bool,
    each_pass_read: bool,
    pending_binding: DyadPtr,
    lists: super::in_use::ListsMark,
    member_fn_depth: Option<usize>,
    next_passes_out: bool,
    next_block: super::bodies::BlockValue,
    next_fenced: bool,
    narrow_next: Option<(CellKey, DyadPtr)>,
    last_write: super::LastWrite,
    held: DyadPtr,
    cuts: Vec<usize>,
    cuts_end: usize,
}

impl Carry for Kept {
    fn carry(&self, out: &mut Out) {
        let Kept { cells, prose } = self;
        cells.carry(out);
        prose.carry(out);
    }

    fn uncarry(inp: &mut In) -> Self {
        let cells = Carry::uncarry(inp);
        Kept { cells, prose: Carry::uncarry(inp) }
    }
}

impl Carry for HeldLine {
    fn carry(&self, out: &mut Out) {
        let HeldLine {
            cells,
            cut,
            kept,
            definitions,
            run_fields,
            lays_out,
            right_side,
            as_held,
            building,
            uses,
            refused,
            pairs: _,
            beside: _,
        } = self;
        cells.carry(out);
        cut.carry(out);
        kept.carry(out);
        definitions.carry(out);
        run_fields.carry(out);
        lays_out.carry(out);
        right_side.carry(out);
        as_held.carry(out);
        building.carry(out);
        uses.carry(out);
        refused.carry(out);
    }

    fn uncarry(inp: &mut In) -> Self {
        let cells = Carry::uncarry(inp);
        let cut = Carry::uncarry(inp);
        let kept = Carry::uncarry(inp);
        let definitions = Carry::uncarry(inp);
        let run_fields = Carry::uncarry(inp);
        let lays_out = Carry::uncarry(inp);
        let right_side = Carry::uncarry(inp);
        let as_held = Carry::uncarry(inp);
        let building = Carry::uncarry(inp);
        let uses = Carry::uncarry(inp);
        HeldLine {
            cells,
            cut,
            kept,
            definitions,
            run_fields,
            lays_out,
            right_side,
            as_held,
            building,
            uses,
            refused: Carry::uncarry(inp),
            pairs: std::cell::Cell::default(),
            beside: std::cell::Cell::default(),
        }
    }
}

#[cfg(test)]
impl HeldLine {
    /// How many cells were lexed for the line where it was held.
    pub(crate) fn lexed(&self) -> usize {
        self.cells.len() + self.cells.inner.len()
    }
}

impl<'a> Parser<'a> {
    /// Where the line at the cursor reads what a call that gives a `dyad` gives, or holds another
    /// point where the parse needs a value ([`Self::needs_value`]), inside a bracket, where the
    /// pass does so as it parses it: each bracket that holds such a point, at any depth, before
    /// whose parse what stands before it in its line runs ([`Self::cut_at`]). A line a scan
    /// already covered keeps its cuts. The cursor stays.
    pub(super) fn note_cuts(&mut self) {
        if !self.in_pass_order() || self.cx.pos < self.cx.cuts_end {
            return;
        }
        let start = self.cx.pos;
        let mut found = Found::default();
        let scanned = self.scan_level(0, &mut found);
        self.cx.cuts_end = self.cx.pos.max(start + 1);
        self.cx.pos = start;
        // A line that does not scan is left to the parse to report where it fails.
        self.cx.cuts = if scanned.is_ok() { found.cuts } else { Vec::new() };
    }

    /// Before the bracket at `at` is parsed into `tape`, where the line's scan found it holds a
    /// point where the parse needs a value: what stands before it runs, in order (›The
    /// pass runs only as far as it must, in order, and never twice‹ [[R288]]). Where something
    /// before it cannot run first, nothing does, and the read refuses.
    pub(super) fn cut_at(&mut self, tape: &mut ParsingTape, at: usize) -> Result<(), ParseError> {
        if !self.runs_line_first() {
            return Ok(());
        }
        self.note_cuts_in_logos();
        let Some(k) = self.cx.cuts.iter().position(|&c| c == at) else { return Ok(()) };
        self.cx.cuts.swap_remove(k);
        self.run_before(tape, at).map(|_| ())
    }

    /// The `while` condition at the cursor, where it reads what a call that gives a `dyad` gives:
    /// where it ends, before its body's `(`. Such a condition is held before it is parsed, so the
    /// call runs only when the condition does (›The pass runs only as far as it must, in order,
    /// and never twice‹ [[R288]]). The scan sees a call written bare, inside a bracket too, not
    /// one read through a bracket around it or a member. The cursor stays.
    pub(super) fn condition_reads_call(&mut self) -> Option<usize> {
        let start = self.cx.pos;
        let end = self.scan_condition();
        self.cx.pos = start;
        end.ok().flatten()
    }

    /// [`Self::condition_reads_call`], the cursor left where the scan stopped.
    fn scan_condition(&mut self) -> Result<Option<usize>, ParseError> {
        let types = self.types;
        let mut found = Found::default();
        let mut prev: Option<DyadPtr> = None;
        let (mut callee, mut after_call): (Option<bool>, bool) = (None, false);
        loop {
            self.skip_whitespace();
            let at = self.cx.pos;
            if at >= self.cx.source.len() {
                return Ok(None);
            }
            let r = self.token_at(at, true)?;
            let id = self.stands_for(r.binding, r.identity);
            if id == types.sep_ || self.is_closer(id) || id == types.else_ {
                return Ok(None);
            }
            self.cx.pos = at + r.matched;
            if self.is_opener(id) {
                if id == types.open_ && self.opens_body(prev) {
                    return Ok((found.call_reads > 0).then_some(at));
                }
                self.scan_level(1, &mut found)?;
                let call_operand = callee.take();
                after_call = call_operand == Some(false);
                if call_operand == Some(true) {
                    found.call_reads += 1;
                }
                prev = Some(types.open_);
                continue;
            }
            if std::mem::take(&mut after_call)
                && (self.is_value_infix(id) || types.reads_member(Some(id)))
            {
                found.call_reads += 1;
            }
            // SAFETY: a resolved token's identity is a dyad from the store.
            callee = (!types.reads_member(prev) && unsafe { self.gives_dyad(id) })
                .then(|| prev.is_some_and(|p| self.is_value_infix(p)));
            prev = Some(id);
        }
    }

    /// Whether a `(` after `prev` in a condition opens its body: not where the condition is still
    /// owed a value, after an operator or at its start, nor after a function, whose call it is.
    fn opens_body(&self, prev: Option<DyadPtr>) -> bool {
        let Some(prev) = prev else { return false };
        if prev == self.types.open_ {
            return true;
        }
        // SAFETY: a resolved token's identity is a dyad from the store.
        let function = unsafe { crate::identities::meta::is_function(prev) };
        let rank = self.precedence_of_cell(prev);
        let operator =
            self.ctor_of(prev).is_some() && (rank < prec::OPEN || prec::waits_for_reads(rank));
        !function && !operator
    }

    /// Whether a `(` after `id` is applied to it: to a function or a type that reads its fields
    /// there, to a value or a place, or to what a bracket gave. After any other word, `:=`, `->`
    /// or `mut`, it starts a value of its own.
    fn takes_bracket(&self, id: DyadPtr) -> bool {
        id == self.types.open_
            || self.precedence_of_cell(id) == prec::APPLY
            || (self.ctor_of(id).is_none() && !self.is_delimiter(id))
    }

    /// One level of the line: at the top the line itself, up to its boundary, left unconsumed;
    /// below it the lines of a bracket, up to its closer, consumed. Counts each point where the
    /// parse needs a value, and notes each bracket that holds one. Gives what the path of names
    /// reaches where a bracket holds that path alone.
    fn scan_level(
        &mut self,
        depth: usize,
        found: &mut Found,
    ) -> Result<Option<Scanned>, ParseError> {
        self.check_stack()?;
        let types = self.types;
        let top = depth == 0;
        let bare_branch = top && self.in_bare_branch();
        // The identity before the cursor, and what the path of names that ends there reaches.
        let (mut prev, mut path): (Option<DyadPtr>, Option<Scanned>) = (None, None);
        // Whether the level holds that path alone.
        let mut lone = true;
        // After a `fn` or `type`, not a member's name, the rest of the level is a body read where
        // it is built, and skipped. A function's head is scanned, its parameters' bracket and its
        // result type; so is its body where the result type's last word takes no bracket, as `i32`
        // takes none.
        let (mut skipping, mut params, mut result_type) = (false, false, false);
        // A `-> dyad` function just scanned, with whether an infix stands before it; and whether
        // the bracket just closed was its call's.
        let (mut callee, mut after_call): (Option<bool>, bool) = (None, false);
        // A member just scanned whose call is a call for a type.
        let mut type_member = false;
        loop {
            self.skip_whitespace();
            let at = self.cx.pos;
            let ends_here = at >= self.cx.source.len();
            let r = if ends_here { None } else { Some(self.token_at(at, true)?) };
            #[cfg(test)]
            if self.cx.in_logos.is_some() {
                WORDS_SCANNED.set(WORDS_SCANNED.get() + 1);
            }
            let id = r.as_ref().map(|r| self.stands_for(r.binding, r.identity));
            let boundary = ends_here
                || id.is_some_and(|id| {
                    id == types.sep_ || self.is_closer(id) || (bare_branch && id == types.else_)
                });
            if boundary {
                if top {
                    return Ok(None);
                }
                let (Some(r), Some(id)) = (r, id) else { return Err(ParseError::UnclosedBracket) };
                self.cx.pos = at + r.matched;
                if self.is_closer(id) {
                    return Ok(path.filter(|_| lone));
                }
                (prev, path, lone) = (None, None, false);
                (skipping, params, result_type) = (false, false, false);
                (callee, after_call, type_member) = (None, false, false);
                continue;
            }
            let (Some(r), Some(id)) = (r, id) else { unreachable!("a boundary at the end") };
            self.cx.pos = at + r.matched;
            let member_call = std::mem::take(&mut type_member);
            if self.is_opener(id) {
                if member_call && id == types.open_ {
                    found.needs += 1;
                }
                let reads_before = found.call_reads + found.needs;
                let called = prev.is_some_and(|p| self.takes_bracket(p));
                if result_type && called {
                    (skipping, result_type) = (true, false);
                }
                let inner = if skipping {
                    self.skip_bracket(id)?;
                    None
                } else {
                    self.scan_level(depth + 1, found)?
                };
                if found.call_reads + found.needs > reads_before {
                    found.cuts.push(at);
                }
                let call_operand = callee.take();
                after_call = call_operand == Some(false);
                if call_operand == Some(true) {
                    found.call_reads += 1;
                }
                skipping |= std::mem::take(&mut params);
                path = inner.filter(|_| id == types.open_ && !called);
                lone &= prev.is_none() && path.is_some();
                prev = Some(types.open_);
                continue;
            }
            if skipping {
                if id == types.arrow_ {
                    (skipping, result_type) = (false, true);
                    (prev, path) = (Some(id), None);
                }
                continue;
            }
            if (id == types.fn_type || id == types.type_) && !types.reads_member(prev) {
                // SAFETY: a resolved token's identity is a dyad from the store.
                found.needs += usize::from(unsafe { self.needs_value(id) });
                (params, skipping) = (id == types.fn_type, id == types.type_);
                (prev, path, lone) = (Some(id), None, false);
                continue;
            }
            // `logos file «…»` reads the file as Logos where it is written.
            if id == types.logos
                && !types.reads_member(prev)
                && self.next_identity() == Some(types.file)
            {
                found.needs += 1;
                (prev, path) = (Some(id), None);
                continue;
            }
            // A call that gives a `dyad`, read by an infix on either side or a `.` or `:` after it.
            if std::mem::take(&mut after_call)
                && (self.is_value_infix(id) || types.reads_member(Some(id)))
            {
                found.call_reads += 1;
            }
            // SAFETY: a resolved token's identity is a dyad from the store.
            callee = (!types.reads_member(prev) && unsafe { self.gives_dyad(id) })
                .then(|| prev.is_some_and(|p| self.is_value_infix(p)));
            // SAFETY: a resolved token's identity and binding are dyads from the store, and so is
            // what the path before the `.` reaches.
            unsafe {
                if prev == Some(types.dot_) {
                    path = path.and_then(|owner| self.scanned_member(owner, at, r.matched));
                    type_member = path.is_some_and(|member| self.returns_type(member.node));
                    found.needs += usize::from(path.is_some_and(|m| self.scans_type_box(m)));
                } else if types.reads_member(prev) {
                    path = None;
                } else {
                    found.needs += usize::from(self.needs_value(id));
                    if id != types.dot_ {
                        path = Some(Scanned { node: id, root: r.binding });
                        lone &= prev.is_none();
                    }
                }
            }
            prev = Some(id);
        }
    }

    /// Whether the parse needs a value where `id` stands, outside a member read: a box read, a
    /// call for a type, a constructor written in Logos and an import (›The pass runs only as far
    /// as it must, in order, and never twice‹ [[R288]]).
    ///
    /// # Safety
    /// `id` must be null or a resolved dyad from the store.
    unsafe fn needs_value(&self, id: DyadPtr) -> bool {
        self.is_box(id)
            || self.returns_type(id)
            || self.is_logos_ctor(id)
            || id == self.types.import_
    }

    /// Whether `id`, after a type, reads that type: a value it takes, a `?`, or a `.` before a
    /// field, never an operator, a `=` or a `:=` (›A type known only when the program runs still
    /// works; what needs it is parsed when its line runs‹ [[R377]]).
    fn uses_type(&self, id: DyadPtr) -> bool {
        id == self.types.dot_
            || id == self.types.unknown
            || self.is_opener(id)
            || self.ctor_of(id).is_none()
            || self.ranked(id, prec::LITERAL)
    }

    /// Whether `id` has a constructor at parse_rank `rank`.
    fn ranked(&self, id: DyadPtr, rank: f64) -> bool {
        self.ctor_of(id).is_some() && self.precedence_of_cell(id) == rank
    }

    /// Whether `id` is a function whose result is a `dyad`, so the type of what its call gives
    /// is known only at run.
    ///
    /// # Safety
    /// `id` must be null or a dyad from the store.
    unsafe fn gives_dyad(&self, id: DyadPtr) -> bool {
        crate::identities::meta::is_function(id)
            && *(crate::dyad::value(id) as *const DyadPtr).add(FN_OUTPUT) == self.types.dyad_
    }

    /// Whether a part of a segment parsed here can wait for the run: inside a body, where the
    /// program's run reaches the line later.
    pub(super) fn waits_here(&self) -> bool {
        self.deferred()
    }

    /// Whether `cell` gives a type the pass does not know: a node whose output is a type and
    /// that is none, or a `type ?` box, which a body reads when it runs.
    pub(super) fn gives_type_at_run(&self, cell: &Cell) -> bool {
        let types = self.types;
        let d = self.settled_type(cell.value(types));
        if d.is_null() || cell.holds_type(types) {
            return false;
        }
        // SAFETY: a cell holds null or a resolved dyad from the store.
        unsafe {
            if read_kind(types, d) == Read::Container(types.type_) {
                return true;
            }
            cell.constructed && self.runs_for_type(d)
        }
    }

    /// Whether `cell` may stand for a type the pass does not know, so that a cell after it that
    /// uses a type needs it: one that gives such a type, or a `dyad` whose node, which may be a
    /// type, is known only when the program runs.
    fn may_give_type_at_run(&self, cell: &Cell) -> bool {
        let node = cell.value(self.types);
        // SAFETY: a cell holds null or a resolved dyad from the store.
        self.gives_type_at_run(cell)
            || (!node.is_null()
                && !cell.holds_type(self.types)
                && unsafe { crate::identities::dyad_place::known_only_at_run(self.types, node) })
    }

    /// Whether `node`, built, gives a type only by running.
    ///
    /// # Safety
    /// `node` must be a reduced dyad from the store.
    pub(super) unsafe fn runs_for_type(&self, node: DyadPtr) -> bool {
        let types = self.types;
        !types.is_storage(node)
            && !types.holds_nothing(node)
            && crate::identities::read::output_type(types, node) == types.type_
            && crate::identities::type_identity_of(types, node).is_none()
    }

    /// Whether `next`, after a type known only at run, uses it, so that what follows needs it
    /// while it is parsed (›A type known only when the program runs still works; what needs it
    /// is parsed when its line runs‹ [[R377]]).
    fn used_after(&self, prev: Option<DyadPtr>, next: Option<(DyadPtr, usize)>) -> bool {
        next.is_some_and(|(n, _)| {
            self.boundary_of(n).is_none() && !self.is_closer(n) && self.uses_type(n)
        }) && !self.takes_the_place(prev, next)
    }

    /// Whether what stands at `at`, with `next` after it, gives the type of a field or a part of
    /// it, on a line that may declare one ([`Self::on_field_line`]): `next` is no operator that
    /// takes it, as `==` and `.` do, but the value after it or the end of the line, and everything
    /// before it goes into the same type, as in `mut vec T` and `hashmap i32 -> T`.
    pub(super) fn is_field_type(
        &self,
        tape: &ParsingTape,
        at: usize,
        next: Option<DyadPtr>,
    ) -> bool {
        if !self.on_field_line() {
            return false;
        }
        let taken = next.is_none_or(|n| {
            n == self.types.unknown || self.is_opener(n) || !self.is_left_reader(n)
        });
        taken && self.leads_to_type(tape, at)
    }

    /// Whether each cell of `tape` before `at` is a gate word, a word that takes a type to its
    /// right, or what such a word takes first, the `32` of `offset 32 T`.
    fn leads_to_type(&self, tape: &ParsingTape, at: usize) -> bool {
        let mut takes = false;
        tape.iter().map(|(_, c)| c).filter(|c| c.start < at).all(|c| {
            let word = self.cell_identity(c);
            if self.is_comment_cell(c) || !c.constructed && self.is_gate_word(word) {
                return true;
            }
            let taken = std::mem::replace(&mut takes, !c.constructed && self.takes_type(word));
            taken || takes
        })
    }

    /// Whether the word `id` takes a type to its right: a word written for the parse alone, as
    /// `offset`, `@` and `->` are, or a type whose calls give one, as `vec` is.
    fn takes_type(&self, id: DyadPtr) -> bool {
        self.is_delimiter(id)
            // SAFETY: a word's identity is a resolved dyad from the store.
            || unsafe { crate::identities::meta::is_record_type(id) }
                // SAFETY: as above, a record type.
                && unsafe { self.output_field(id) }.is_some()
    }

    /// The identity after the cell at the center of `tape`, built or still to be read, and where
    /// it is written; nothing is consumed.
    pub(super) fn next_after(&mut self, tape: &ParsingTape) -> Option<(DyadPtr, usize)> {
        let end = self.cx.pos;
        let next = match tape.at(1) {
            Some(c) => Some((self.cell_identity(c), c.start)),
            None => self.next_identity().map(|n| (n, self.cx.pos)),
        };
        self.cx.pos = end;
        next
    }

    /// A segment at its end, a built node that gives a type known only at run standing before a
    /// cell that uses it, which that type would build (`T v`) at a parse_rank known only then, so
    /// the order the segment's cells are built in is too: the segment waits for the run, every
    /// cell kept as built, and is built on from them when it runs ([`Self::hold_segment`]).
    /// `false` where nothing waits.
    pub(super) fn waits_at_end(&mut self, tape: &mut ParsingTape) -> Result<bool, ParseError> {
        if !self.waits_here() || tape.segment.running != 0 || !tape.segment.plain {
            return Ok(false);
        }
        let Some(end) = tape.segment.ends_at.filter(|_| tape.sealed) else { return Ok(false) };
        let (mut two_back, mut one_back) = (None, None);
        let mut at = tape.handle_after(None);
        let waits = loop {
            let Some(n) = at else { break false };
            let id = |h| self.cell_identity(tape.cell_of(h));
            if one_back.is_some_and(|(_, gives)| gives)
                && self.used_after(two_back.map(id), Some((id(n), tape.cell_of(n).start)))
            {
                break true;
            }
            let gives = tape.may_give_type(n, |c| self.may_give_type_at_run(c));
            two_back = one_back.map(|(h, _)| h);
            one_back = Some((n, gives));
            at = tape.handle_after(Some(n));
        };
        if !waits {
            return Ok(false);
        }
        if tape.segment.part {
            return Err(ParseError::WaitsForRun(None));
        }
        let cells = tape.iter().map(|(_, c)| *c).collect();
        self.hold_segment(tape, (cells, 0), end, None)?;
        Ok(true)
    }

    /// `cell`, a name about to be pushed on `tape`, where it holds a type known only at run and
    /// what follows it uses that type: the segment waits from the name, which is read when the
    /// line runs. Inside a constructor's read, that constructor's segment waits instead
    /// ([`ParseError::WaitsForRun`]). `false` where nothing waits.
    pub(super) fn waits_for_named_type(
        &mut self,
        tape: &mut ParsingTape,
        cell: &Cell,
    ) -> Result<bool, ParseError> {
        if !self.waits_here() || self.after_tight_read(tape) || !self.may_give_type_at_run(cell) {
            return Ok(false);
        }
        let prev = tape.last().map(|c| self.cell_identity(c));
        // A read that stops before its caller's bracket ends at a `(`, which is no use of the name.
        let next = self
            .next_identity()
            .filter(|&n| self.cx.lex_mode.is_none() || !self.is_opener(n))
            .map(|n| (n, self.cx.pos));
        if !self.used_after(prev, next) {
            return Ok(false);
        }
        if tape.segment.running != 0 || !tape.segment.plain || tape.segment.part {
            self.cx.pos = cell.start;
            return Err(ParseError::WaitsForRun(None));
        }
        let kept = tape.iter().map(|(_, c)| *c).collect();
        self.hold_segment(tape, (kept, 0), cell.start, None)?;
        Ok(true)
    }

    /// Whether the text a hold of `tape`'s segment would take ends where the parse already knows:
    /// a plain segment's at its `,`, closer or the end of the text, and one that stops where a
    /// right side's read stops, a condition before its body, once it is lexed there (›A type known
    /// only when the program runs still works; what needs it is parsed when its line runs‹
    /// [[R377]]).
    fn end_known(tape: &ParsingTape) -> bool {
        tape.segment.plain || (tape.sealed && tape.segment.ends_at.is_some())
    }

    /// The parse where the outermost constructor on `tape`, at its center, starts, the brackets it
    /// reads before it built, where its segment may wait for the run: in a body, on a segment's
    /// tape. The tape keeps a checkpoint there, which the caller forgets once the constructor is
    /// built.
    pub(super) fn ctor_start(&self, tape: &mut ParsingTape) -> Option<CtorStart> {
        if !self.waits_here() || !Self::end_known(tape) || tape.segment.part {
            return None;
        }
        let own = tape.mark()?;
        let cx = &self.cx;
        let open = cx.open.last()?;
        tape.checkpoint();
        Some(CtorStart {
            own,
            pos: cx.pos,
            reach: self.ctor_reach(),
            line: open.line_reach(),
            lex_mode: cx.lex_mode,
            prose: open.prose_mark(),
            runs: open.runs.len(),
            flags: Flags {
                discovering: cx.discovering,
                reader: cx.reader,
                member_asleep: cx.member_asleep,
                member_root: cx.member_root,
                member_path: cx.member_path.clone(),
                member_reached: cx.member_reached,
                field_hole: cx.field_hole,
                type_position: cx.type_position,
                each_pass: cx.each_pass,
                each_pass_read: cx.each_pass_read,
                pending_binding: cx.pending_binding,
                lists: cx.lists.mark(),
                member_fn_depth: cx.member_fn_depth,
                next_passes_out: cx.next_passes_out,
                next_block: cx.next_block,
                next_fenced: cx.next_fenced,
                narrow_next: cx.narrow_next,
                last_write: cx.last_write,
                held: cx.held,
                cuts: cx.cuts.clone(),
                cuts_end: cx.cuts_end,
            },
        })
    }

    /// The depths of every stack a constructor pushes onto while it reads, and of the names it
    /// declares and ends.
    fn ctor_reach(&self) -> [usize; 18] {
        let cx = &self.cx;
        let at = |o: Option<usize>| o.map_or(0, |d| d + 1);
        [
            cx.open.len(),
            cx.frames.len(),
            cx.definitions.len(),
            cx.scopes.building_depth(),
            cx.deferring.len(),
            cx.scopes.depth(),
            cx.scopes.ends_mark(),
            cx.runtime_depth as usize,
            usize::from(cx.feed.is_some()),
            usize::from(cx.kept.is_some()),
            usize::from(cx.run_fields.is_some()),
            at(cx.else_ends),
            at(cx.once_at),
            cx.held_depth,
            cx.dropping,
            cx.ended_log.len(),
            cx.queued.len(),
            cx.held_back.len(),
        ]
    }

    /// The parse put back as `before` found it, where the constructor that failed left every
    /// stack and name as it found them: `false` where it did not, and the failure stands.
    fn back_to(&mut self, before: &mut CtorStart) -> bool {
        let same = self.ctor_reach() == before.reach
            && self.cx.lex_mode == before.lex_mode
            && self.cx.open.last().is_some_and(|o| o.line_reach() == before.line);
        if !same {
            return false;
        }
        let open = self.cx.open.last_mut().expect("compared above");
        open.prose_since(before.prose);
        open.runs.truncate(before.runs);
        let f = &mut before.flags;
        let cx = &mut self.cx;
        cx.pos = before.pos;
        cx.discovering = f.discovering;
        cx.reader = f.reader;
        cx.member_asleep = f.member_asleep;
        cx.member_root = f.member_root;
        cx.member_path = std::mem::take(&mut f.member_path);
        cx.member_reached = f.member_reached;
        cx.field_hole = f.field_hole;
        cx.type_position = f.type_position;
        cx.each_pass = f.each_pass;
        cx.each_pass_read = f.each_pass_read;
        cx.pending_binding = f.pending_binding;
        cx.lists.back_to(f.lists);
        cx.member_fn_depth = f.member_fn_depth;
        cx.next_passes_out = f.next_passes_out;
        cx.next_block = f.next_block;
        cx.next_fenced = f.next_fenced;
        cx.narrow_next = f.narrow_next;
        cx.last_write = f.last_write;
        cx.held = f.held;
        cx.cuts = std::mem::take(&mut f.cuts);
        cx.cuts_end = f.cuts_end;
        true
    }

    /// The constructor that `before` saw start on `tape` found that its segment waits for the run
    /// ([`ParseError::WaitsForRun`]): the segment is held from the tape as it stood then, from
    /// where that constructor's cell starts, keeping what stood before it, or, where it was built
    /// at the segment's end with nothing more to lex, from that end, keeping every cell. `place` is
    /// the place an `=` there writes. Where the constructor left the parse otherwise than it
    /// found it, the failure stands.
    pub(super) fn wait_from(
        &mut self,
        tape: &mut ParsingTape,
        mut before: CtorStart,
        discovery: bool,
        failed: ParseError,
    ) -> Result<(), ParseError> {
        let ParseError::WaitsForRun(place) = failed else {
            tape.forget_checkpoint();
            return Err(failed);
        };
        if !self.back_to(&mut before) {
            tape.forget_checkpoint();
            return Err(ParseError::WaitsForRun(place));
        }
        let reached = tape.reached();
        tape.back_to_checkpoint();
        let mut kept = tape.cells();
        let own = tape.iter().position(|(n, _)| n == before.own).expect("its cell stood then");
        let mut cut = match tape.segment.ends_at {
            Some(end) if !discovery && tape.sealed => end,
            _ => {
                kept.truncate(own);
                tape.cell_of(before.own).start
            }
        };
        // The place an `=` read stands as it read it here, where what reaches it is known, in
        // place of the cells it was read from.
        if let Some(place) = place.as_deref() {
            let at = kept.iter().position(|c| c.start >= place.start).unwrap_or(kept.len());
            kept.retain(|c| c.end() <= place.start || c.start >= place.end());
            kept.insert(at.min(kept.len()), *place);
        } else {
            // A `dyad` name, a bracket not built yet, or a part held for the run, a group's line
            // or a part of this segment held alone, that ends what was kept is read again from the
            // held text where the line runs, so it is read as one lexed there is: the parse of the
            // node it holds then included, what its line runs before a bracket run first, and the
            // gates a group's line gives.
            let types = self.types;
            // SAFETY: a lexed cell's identity, and a built cell's node, are dyads from the store.
            let read_again = |c: &Cell| unsafe {
                if c.held.is_some() {
                    true
                } else if c.constructed {
                    crate::dyad::ty(c.value(types)) == types.waiting.line
                } else {
                    crate::identities::read::read_kind(types, c.identity(types))
                        == crate::identities::read::Read::Container(types.dyad_)
                }
            };
            while let Some(last) = kept.last().filter(|c| read_again(c)) {
                cut = last.start;
                kept.pop();
            }
        }
        let left = &kept[..own.min(kept.len())];
        let stay = self.built_after(left, tape.cell_of(before.own), reached);
        self.hold_segment(tape, (kept, stay), cut, place.map(|p| *p))
    }

    /// How many of `before`, the cells kept before `own`, the constructor that waits, stand
    /// through the last word not built yet that is built after `own`, as a `return` before what it
    /// returns: such a word is built over what waits, and waits in its turn where it needs its
    /// type. A cell from `reached` on, where the first cell `own`'s build reached starts, is one
    /// `own` takes, whatever its rank, as `x is mut` asks `x` from `mut`, and waits with it.
    fn built_after(&self, before: &[Cell], own: &Cell, reached: usize) -> usize {
        use crate::identities::meta::prec::INERT;
        let rank = self.precedence_of_cell(self.cell_identity(own));
        let later = |c: &Cell| {
            let r = self.precedence_of_cell(self.cell_identity(c));
            c.start < reached && !c.constructed && INERT < r && r < rank
        };
        before.iter().rposition(later).map_or(0, |k| k + 1)
    }

    /// The segment on `tape`, held for the run from `cut` (›A `dyad ?` place is transparent: a
    /// placeholder for a new node of any type‹ [[R293]], its Q-61 line): `kept` is what it lexed
    /// and built before the cut, which runs when it runs, and the rest of its text, to its
    /// boundary, is parsed then. The comments lifted since the segment began go with it. A
    /// segment that is a whole line of its scope gives what that line gives; any other gives a
    /// `dyad`, as a `-> dyad` call does. The tape is left holding the held node alone, but for
    /// the first `stay` of `kept`, words built after what waits: where the line has lifted no
    /// comment and `kept` makes no value the line ends, they stay on the tape and are built here
    /// over the rest, held as a value, a `dyad`, since only the part that needs the type waits (›A
    /// type known only when the program runs still works; what needs it is parsed when its line
    /// runs‹ [[R377]]).
    fn hold_segment(
        &mut self,
        tape: &mut ParsingTape,
        (kept, mut stay): (Vec<Cell>, usize),
        cut: usize,
        place: Option<Cell>,
    ) -> Result<(), ParseError> {
        let types = self.types;
        let (from, mark) = tape.segment.from.expect("a segment notes where it began");
        let (boundary, hole) = match tape.segment.ends_at.filter(|_| !tape.segment.plain) {
            Some(end) => (end, false),
            None => self.segment_end(tape.segment.last_lexed.unwrap_or(from))?,
        };
        let end = from + self.cx.source[from..boundary].trim_end().len();
        let field = self.names_field_type();
        let first = if field { self.written_first(tape)? } else { None };
        if field && first.is_none() && stay > 0 {
            self.cx.pos = cut;
            let words = self.words_left()?;
            // No word that stays takes an operator after what waits: stand-in for #1261.
            if self.has_operator(&words) {
                stay = 0;
            }
        }
        let (kept, stay, cut) = match &first {
            // The type is read once, where it is written, so no run reads its words again.
            Some(ty) if kept.len() < ty.cells.end => {
                (tape.cells()[..ty.cells.end].to_vec(), ty.cells.start, ty.after)
            }
            Some(ty) => (kept, ty.cells.start, cut),
            None => (kept, stay, cut),
        };
        let lifted = self.cx.open.last().is_some_and(|o| o.prose_mark() != mark);
        // SAFETY: a built cell holds a reduced dyad from the store.
        let holds = |c: &Cell| unsafe {
            !crate::identities::drop_model::makes(types, c.value(types), false).is_empty()
        };
        let noted = lifted || kept.iter().any(|c| c.constructed && holds(c));
        let alone = stay > 0 && place.is_none() && !noted;
        let (from, kept) = match alone {
            true => {
                // A built cell starts at its own word, not where its text does, so the part held
                // alone starts after the last word that stays.
                self.cx.pos = kept[stay - 1].end();
                self.skip_whitespace();
                (self.cx.pos, kept[stay..].to_vec())
            }
            false => (from, kept),
        };
        self.cx.pos = cut;
        self.refuse_held_words(end, 0)?;
        let open = self.cx.open.last_mut().expect("a segment is read in an open scope");
        let prose = open.prose_since(mark);
        open.runs.retain(|&s| !(from..end).contains(&s));
        let gates = crate::identities::gate::Gates::NONE;
        let (mut start, mut cut, mut kept, mut gates) = (from, cut, kept, gates);
        let value = alone || !tape.segment.line;
        if value {
            // The gate words that open a value are not held: they gate the held value where it is
            // written, as a gate word gives what it reads.
            self.cx.pos = from;
            let (words, after) = self.gates_ahead();
            for gate in words {
                // SAFETY: `gate` is a gate word.
                let joined =
                    unsafe { crate::identities::gate::joined(self.rt.store, types, gates, gate) };
                gates = joined.map_err(ParseError::Run)?;
            }
            kept.retain(|c| c.start >= after);
            (start, cut) = (after, cut.max(after));
        }
        // What was lexed and not built is built when the line runs: a name in it is read here as
        // a use of it, and it holds no word the run cannot check where it is written.
        for cell in kept.iter().filter(|c| !c.constructed) {
            if cell.is_fresh(types) {
                self.as_operand(*cell)?;
            }
            self.cx.pos = cell.start;
            self.refuse_held_words(cell.end(), 0)?;
        }
        let kept = Kept { cells: kept, prose };
        let lays_out = value && hole && first.is_none();
        let mut held = self.hold_text(start, end, cut, kept, place, lays_out)?;
        if value {
            let line = held.value(types);
            // SAFETY: `held` holds the line `hold_text` just built, which has not run.
            let gated = unsafe {
                let into = first.map_or(types.dyad_, |ty| ty.gives);
                crate::identities::waiting::set_into(types, line, into);
                crate::identities::gate::give(self.rt.store, types, gates, line)
            };
            held.set_node(gated.map_err(|e| self.fail_at(from, e))?);
        }
        (held.start, held.len) = (from, end - from);
        tape.hold_from(if alone { from } else { 0 }, held);
        tape.segment.held_to = Some(boundary);
        self.cx.pos = boundary;
        Ok(())
    }

    /// The type written first on the line of a field's default on `tape`, which waits: the line
    /// gives a value of it (›Two muts, and the storage partition‹ [[R129]]). `None` where no type
    /// stands first, or where an operator takes what the type makes of the value after it, as a type
    /// and a gate word take no operation (›A gate word reads the nearest value to its right and gives
    /// it with its type gated‹ [[R102]]; stand-in for #1261), or any word does after the bracket of a
    /// type that takes one.
    fn written_first(&mut self, tape: &ParsingTape) -> Result<Option<WrittenType>, ParseError> {
        let types = self.types;
        let cells = tape.cells();
        // SAFETY: a cell's identity is null or a dyad from the store.
        let holds = |c: &Cell| unsafe {
            crate::identities::type_identity_of(types, self.cell_identity(c)).is_some_and(|t| {
                t != types.type_ && crate::identities::read::carry_of(types, t).is_some()
            })
        };
        let ends = |c: &Cell| holds(c) && self.leads_to_type(tape, c.start);
        let Some(last) = cells.iter().rposition(ends) else { return Ok(None) };
        let mut first = 0;
        while !cells[first].constructed || self.is_comment_cell(&cells[first]) {
            first += match self.cell_identity(&cells[first]) {
                w if w == types.offset => 2,
                w if self.is_gate_word(w) || cells[first].constructed => 1,
                _ => break,
            };
        }
        let gives = self.construct_cells(cells[first..=last].to_vec())?;
        // SAFETY: `gives` is a reduced dyad from the store.
        let gives = unsafe { crate::identities::type_identity_of(types, gives) }.unwrap_or(gives);
        let after = cells.get(last + 1).map_or(self.cx.pos, |c| c.start);
        self.cx.pos = after;
        let words = self.words_left()?;
        let bracket = self.precedence_of_cell(gives) == prec::APPLY;
        if self.has_operator(&words) || bracket && words.len() > 1 {
            return Ok(None);
        }
        Ok(Some(WrittenType { cells: first..last + 1, after, gives }))
    }

    /// Whether an operator stands among `words`, the end of a line, which takes what a type or a
    /// gate word before them makes: a word built after them, but for one whose record says it takes
    /// nothing to its left.
    fn has_operator(&self, words: &[Option<DyadPtr>]) -> bool {
        let takes = |&w: &DyadPtr| self.built_after_type(w) && self.takes_left(w) != Some(false);
        words.iter().flatten().any(takes)
    }

    /// Where the segment ends, read on from its word at `from`: at its `,`, the closer that
    /// ends it, the `else` that ends a bare branch, or the end of the text, brackets read whole;
    /// with whether its last word is `?`, so it makes a place with no value (›`?` is one value,
    /// the unknown; `key := T ?` declares without a value‹ [[R103]]).
    fn segment_end(&mut self, from: usize) -> Result<(usize, bool), ParseError> {
        let pos = std::mem::replace(&mut self.cx.pos, from);
        let mut hole = false;
        let end = loop {
            self.skip_whitespace();
            let at = self.cx.pos;
            if at >= self.cx.source.len() {
                break Ok((at, hole));
            }
            let r = match self.token_at(at, true) {
                Ok(r) => r,
                Err(e) => break Err(e),
            };
            if self.boundary_of(r.identity).is_some() {
                break Ok((at, hole));
            }
            hole = r.identity == self.types.unknown;
            self.cx.pos = at + r.matched;
            if self.is_opener(r.identity) {
                if let Err(e) = self.skip_bracket(r.identity) {
                    break Err(e);
                }
            }
        };
        self.cx.pos = pos;
        end
    }

    /// The part of a segment left to the run, from the cursor to `end` at the top (`depth` 0) or
    /// to its closer inside a bracket, refused where it returns or ends a name, or declares one
    /// at its top, which a part parsed only when it runs cannot do (›A type known only when the
    /// program runs still works; what needs it is parsed when its line runs‹ [[R377]]). A
    /// bracket's own lines declare in the bracket's scope, which ends with it. A `fn` or `type`
    /// body is read where it is built, so the rest of its level is not looked at.
    fn refuse_held_words(&mut self, end: usize, depth: usize) -> Result<(), ParseError> {
        self.check_stack()?;
        let types = self.types;
        let (mut prev, mut prev_at, mut skipping): (Option<DyadPtr>, usize, bool) =
            (None, 0, false);
        loop {
            self.skip_whitespace();
            let at = self.cx.pos;
            if (depth == 0 && at >= end) || at >= self.cx.source.len() {
                return Ok(());
            }
            let r = self.token_at(at, true)?;
            let id = r.identity;
            self.cx.pos = at + r.matched;
            if depth > 0 && self.is_closer(id) {
                return Ok(());
            }
            if id == types.sep_ {
                (prev, skipping) = (None, false);
                continue;
            }
            if self.is_opener(id) {
                if skipping {
                    self.skip_bracket(id)?;
                } else {
                    self.refuse_held_words(end, depth + 1)?;
                }
                prev = Some(types.open_);
                continue;
            }
            let member = prev == Some(types.dot_);
            if !member && (id == types.fn_type || id == types.type_) {
                skipping = true;
            }
            let ends = if member {
                self.calls_free_at(prev_at)
            } else {
                [types.return_, types.free_, types.move_].contains(&id)
            };
            let declares = !member && depth == 0 && id == types.declare_;
            if !skipping && (declares || ends) {
                self.cx.pos = at;
                let word = if member { ".free()" } else { &self.cx.source[at..at + r.matched] };
                let word = Box::new(word.to_string());
                return Err(ParseError::WaitingLineHolds { word, declares });
            }
            (prev, prev_at) = (Some(id), at);
        }
    }

    /// The text from `start` to `end` held for the run as it is written, and parsed from `cut` each
    /// time it runs: `kept` is its part before `cut`, parsed here, and `place`, where one is given,
    /// the place its `=` writes. From its first cell `kept` did not build, it is lexed against the
    /// scopes open here and its names are checked as a use of them is; what was built before that
    /// was read where it was built. The cursor ends at `end`.
    fn hold_text(
        &mut self,
        start: usize,
        end: usize,
        cut: usize,
        kept: Kept,
        place: Option<Cell>,
        lays_out: bool,
    ) -> Result<Cell, ParseError> {
        let types = self.types;
        let text = crate::identities::string::build_text(
            self.rt.store,
            types.string_,
            &self.cx.source.as_bytes()[start..end],
        );
        // SAFETY: `text` is the string node just built; its bytes live for the store.
        let held = unsafe { crate::identities::string::text(text) };
        let held = std::str::from_utf8(held).expect("copied from the source text");
        // SAFETY: `held` is the store's copy of the line, which holds each kept cell's spelling
        // `start` bytes before the source did.
        let cells: Vec<Cell> =
            kept.cells.iter().map(|c| unsafe { c.moved_to(held, start) }).collect();
        let from = cells.iter().find(|c| !c.constructed).map_or(cut - start, |c| c.start);
        let from = from.min(cut - start);
        let built: Vec<Cell> = cells.iter().rev().filter(|c| c.start < from).copied().collect();
        let mut fragment =
            lex::lex_held(&self.cx.scopes, self.trie, self.rt.store, types, held, (from, &built))
                .map_err(|e| self.lex_error(start, e))?;
        fragment.origin = Some(self.origin_at(start));
        let held_cells = fragment.held_cells();
        let read = self.read_where_built(&held_cells);
        let mut uses: Vec<DyadPtr> = built.iter().map(|c| c.value(types)).collect();
        for (k, cell) in held_cells.iter().enumerate() {
            self.cx.pos = start + cell.start;
            let binding = cell.binding(types);
            if self.note_held_use(&held_cells, k)? {
                continue;
            }
            if read[k] {
                self.refuse_unbuilt(&held_cells, k)?;
            }
            if binding.is_null() {
                continue;
            }
            // SAFETY: a resolved cell's identity is a dyad from the store.
            unsafe { self.check_capture(cell.identity(types))? };
            self.check_made(binding)?;
            self.cx.pos = start + cell.end();
            self.check_held_read(binding, start + cell.start)?;
            self.note_outer_read(binding);
            uses.push(binding);
        }
        // What the line calls and does is known only once it is parsed where it runs.
        let deeds = self.cx.lists.deeds();
        self.note_unseen();
        self.cx.pos = end;
        let kept = Kept { cells, ..kept };
        let line = HeldLine {
            cells: fragment,
            cut: cut - start,
            kept,
            definitions: self.cx.definitions.clone(),
            run_fields: self.cx.run_fields.clone(),
            lays_out,
            right_side: false,
            as_held: self.held_view().to_vec(),
            building: self.building_here(),
            uses,
            refused: self.value_refused_here(),
            pairs: std::cell::Cell::default(),
            beside: std::cell::Cell::default(),
        };
        let line = self.rt.store.keep_line(line);
        let scope = self.cx.scopes.current().unwrap_or(std::ptr::null_mut());
        let frames: Vec<DyadPtr> = self.cx.frames.iter().map(|f| f.frame).collect();
        let node = crate::identities::waiting::build_line(
            self.rt.store,
            types,
            text,
            line,
            scope,
            &frames,
        );
        self.cx.lists.done_by(deeds, node);
        if let Some(place) = place {
            self.note_write(node, &place);
        }
        // SAFETY: `node` was just built in the store.
        Ok(unsafe { Cell::built(node) })
    }

    /// Whether each of a held line's cells, in source order, is read where the line is built: all
    /// but those in the `{…}` of a quote no `print`, `abort` or `error` raise stands before, which
    /// stay text (›`print «…»` is the output word‹ [[R304]], ›`error.X «…»` reads `{…}` exactly
    /// as `print «…»` does‹ [[R147]]). A quote's own cells follow it inside its extent:
    /// stand-in for #683.
    fn read_where_built(&self, cells: &[Cell]) -> Vec<bool> {
        let types = self.types;
        let id = |j: usize| self.cell_identity(&cells[j]);
        let holder: Vec<Option<usize>> = (0..cells.len())
            .map(|i| (0..i).rev().find(|&q| cells[q].end() > cells[i].start))
            .collect();
        // The `n`th cell before `cells[q]` in the same quote, or outside every quote.
        let before = |q: usize, n: usize| {
            (0..q).rev().filter(|&j| holder[j] == holder[q]).nth(n - 1).map(id)
        };
        let mut read = vec![true; cells.len()];
        for i in 0..cells.len() {
            let Some(q) = holder[i] else { continue };
            let word = before(q, 1);
            let category = types.error.get().error;
            let reads =
                [types.print.print, types.abort.abort, category].iter().any(|&w| word == Some(w));
            // `error .X «…»`, a category this held text declares.
            let raises = before(q, 2) == Some(types.dot_) && before(q, 3) == Some(category);
            read[i] = read[q] && (reads || raises);
        }
        read
    }

    /// `cells[k]`, a cell of a held line, refused as its line's build would refuse it, where past
    /// the line's own declarations of its spelling around it, it reads a declaration of the
    /// scopes open here that is still building its value, or a leading dot skips one with nothing
    /// further out (›Every name of a scope is seen from anywhere in it; written order counts in
    /// four cases only‹ [[R372]]). A cell is a declaration, and so no read, where
    /// [`Parser::takes_spelling`] says.
    fn refuse_unbuilt(&mut self, cells: &[Cell], k: usize) -> Result<(), ParseError> {
        let types = self.types;
        let id = |j: usize| cells.get(j).map(|c| self.cell_identity(c));
        if self.takes_spelling(k.checked_sub(1).and_then(id), id(k + 1)) {
            return Ok(());
        }
        let spelling = cells[k].spelling();
        let name = spelling.trim_start_matches('.');
        let dots = spelling.len() - name.len();
        // Each leading dot skips one declaration outward, the line's own around it first.
        let read = if dots == 0 {
            spelling
        } else {
            let Some(outward) = dots.checked_sub(self.declared_around(cells, k)) else {
                return Ok(());
            };
            &spelling[dots - outward..]
        };
        let refused = match self.cx.scopes.resolve_written(self.trie, read) {
            Err(e @ ResolveError::Unbuilt(_)) => e,
            Err(e @ ResolveError::NothingOutward(_)) => {
                let skipped = self.cx.scopes.declared(self.trie, name);
                // SAFETY: a resolved declaration's binding is a binding dyad from the store.
                let building =
                    skipped.is_ok_and(|r| unsafe { crate::binding::building(types, r.binding) });
                if !building {
                    return Ok(());
                }
                e
            }
            _ => return Ok(()),
        };
        if dots == 0 && self.declared_around(cells, k) > 0 {
            return Ok(());
        }
        Err(ParseError::Resolve(refused))
    }

    /// How many declarations of the spelling of `cells[k]` the held line makes in the scopes
    /// around it, which its build finds before any open here (›Name resolution: a bare name is
    /// the innermost declaration of its spelling, each leading dot skips one more outward, and a
    /// spelling is declared again only in another scope‹ [[R335]]): each written above the read,
    /// and a member of a type body written below it where the read stands in a function written
    /// in that body, which runs once the type is built; any other line below the read has not run
    /// when the read does (›Every name of a scope is seen from anywhere in it; written order
    /// counts in four cases only‹ [[R372]]). A type body is the bracket after `type`, after a
    /// closed bracket (a call that gives the former), or after a type the line declares. A
    /// declaration's scope is the bracket around it, the whole line at its top; a parameter's is
    /// its function's, which holds the body, the last bracket of the function's line; a `for`
    /// name's is its loop's body, the last bracket of its line: stand-in for #683.
    fn declared_around(&self, cells: &[Cell], k: usize) -> usize {
        let mut open = Vec::new();
        let mut inside = vec![None; cells.len()];
        let mut closed_at = vec![cells.len(); cells.len()];
        for (i, cell) in cells.iter().enumerate() {
            let id = self.cell_identity(cell);
            if self.is_closer(id) {
                if let Some(o) = open.pop() {
                    closed_at[o] = i;
                }
            }
            inside[i] = open.last().copied();
            if self.is_opener(id) {
                open.push(i);
            }
        }
        let types = self.types;
        let name = cells[k].spelling().trim_start_matches('.');
        let id = |j: usize| cells.get(j).map(|c| self.cell_identity(c));
        let holds = |o: usize| o < k && k < closed_at[o];
        // The last bracket at the level of `cells[from]`, from it to that line's end.
        let last_bracket = |from: usize| {
            let level = inside[from];
            let end = level.map_or(cells.len(), |o| closed_at[o]);
            (from..end)
                .take_while(|&i| inside[i] != level || id(i) != Some(types.sep_))
                .filter(|&i| inside[i] == level && id(i).is_some_and(|o| self.is_opener(o)))
                .last()
        };
        // Whether `cells[k]` stands in a function written inside the bracket opened at `open`.
        let in_function = |open: usize| {
            let mut at = inside[k];
            while let Some(b) = at {
                if b == open {
                    return false;
                }
                let level = inside[b];
                let from = level.map_or(0, |o| o + 1);
                let after_fn = (from..b)
                    .rev()
                    .take_while(|&i| inside[i] != level || id(i) != Some(types.sep_))
                    .any(|i| inside[i] == level && id(i) == Some(types.fn_type));
                if after_fn {
                    return true;
                }
                at = level;
            }
            false
        };
        // A spelling the line declares above `cells[f]` with a type as its value, as the former
        // `x` in `x := type type, m := x ( … )`, or whose value the former itself builds, as in
        // `type := .type ( … )`.
        let declared_above = |f: usize| {
            let spelling = cells[f].spelling().trim_start_matches('.');
            let value = |j: usize| {
                (j + 2..f).map(id).find(|&w| !w.is_some_and(|w| self.is_gate_word(w))).flatten()
            };
            (0..f).any(|j| {
                cells[j].spelling() == spelling
                    && self.takes_spelling(j.checked_sub(1).and_then(id), id(j + 1))
                    && value(j).is_none_or(|v| v == types.type_)
            })
        };
        (0..cells.len())
            .filter(|&j| j != k && cells[j].spelling() == name)
            .filter(|&j| {
                let prev = j.checked_sub(1).and_then(id);
                if !self.takes_spelling(prev, id(j + 1)) {
                    return false;
                }
                if prev == Some(types.for_) {
                    return j < k && last_bracket(j).is_some_and(holds);
                }
                let Some(open) = inside[j] else { return j < k };
                let before = open.checked_sub(1).and_then(id);
                let parameter = before == Some(types.fn_type);
                let member = before == Some(types.type_)
                    || before.is_some_and(|b| self.is_closer(b))
                    || open.checked_sub(1).is_some_and(declared_above);
                (j < k || (member && in_function(open)))
                    && (holds(open) || (parameter && last_bracket(open).is_some_and(holds)))
            })
            .count()
    }

    /// Whether `cells[k]`, a cell of a held line, is no outer name: a spelling after `.`, `:` or
    /// `.:`, or a field of the value its body is about. What the line's parse notes on the open
    /// definition is noted here, since the body's callers and its later lines read it before the
    /// line first runs: a field read, or written where `=` follows it, and a bare call of a
    /// `static` function that writes mark a `static` function's receiver (›A `static` function
    /// writes the value it is called on, and respects `mut`‹ [[R239]]); in a parse, a stamp,
    /// `.type =`, has the node's later fields read by name, since the type it stamps is known only
    /// at run. A field is refused where [`Parser::own_field`] refuses it.
    fn note_held_use(&mut self, cells: &[Cell], k: usize) -> Result<bool, ParseError> {
        let types = self.types;
        let cell = &cells[k];
        if cell.constructed {
            return Ok(false);
        }
        let next = cells.get(k + 1).map(|c| self.cell_identity(c));
        let in_parse = self.cx.definitions.last().is_some_and(|d| d.in_parse);
        if let Some(j) = k.checked_sub(1).filter(|&j| self.is_unbuilt_tight_read(&cells[j])) {
            let dotted = self.cell_identity(&cells[j]) == types.dot_;
            // stand-in for #910
            if in_parse && dotted && cell.spelling() == "type" && next == Some(types.assign) {
                let def = self.cx.definitions.last_mut().expect("a parse is open");
                def.note_stamp(std::ptr::null_mut());
            }
            return Ok(true);
        }
        let field = self.own_field(cell, next)?;
        if field {
            let writes = u64::from(next == Some(types.assign)) * RECEIVER_WRITES;
            self.note_receiver_use(RECEIVER_READS | writes)?;
        } else if next == Some(types.open_) {
            // SAFETY: a resolved cell's identity is null or a dyad from the store.
            unsafe {
                let f = types.through(self.cell_identity(cell));
                let own = |d: &OpenType| d.scope == crate::identities::receiver_body(f);
                if self.takes_this(f) && self.about_value().is_some_and(own) {
                    self.build_waiting(f)?;
                    self.note_receiver_call(f)?;
                }
            }
        }
        Ok(field)
    }

    /// A held line's first segment starts from the part parsed where it was written, whose nodes
    /// run when the line runs.
    pub(super) fn start_from_kept(&mut self, tape: &mut ParsingTape) -> Result<(), ParseError> {
        let Some(kept) = self.cx.kept.take() else { return Ok(()) };
        // A cell kept as it was lexed is read as the pass reads one lexed here.
        for mut cell in kept.cells {
            if !cell.constructed {
                self.read_where_lexed(tape, &mut cell)?;
            } else if let Some((name, gates)) =
                // SAFETY: a constructed cell holds a reduced dyad from the store.
                unsafe {
                    crate::identities::gate::value_parts(cell.value(self.types))
                }
            {
                // A gate word's value is the value it read, read here, then gated again (›A gate
                // word reads the nearest value to its right and gives it with its type gated‹
                // [[R102]]).
                let mut read = cell;
                read.set_node(name);
                read.constructed = false;
                self.read_where_lexed(tape, &mut read)?;
                if read.node() != name {
                    // SAFETY: `gates` came from this store, and `read`'s node is a reduced dyad.
                    let gated = unsafe {
                        crate::identities::gate::give(self.rt.store, self.types, gates, read.node())
                    };
                    cell.set_node(gated.map_err(|e| self.fail_at(cell.start, e))?);
                }
            }
            tape.push(cell);
        }
        let open = self.cx.open.last_mut().expect("a line is read in an open scope");
        open.prose.extend(kept.prose);
        // A kept node that gives a type runs where it stands, as where it is built
        // (›A type known only when the program runs still works; what needs it is parsed when
        // its line runs‹ [[R377]]).
        let built: Vec<usize> =
            tape.iter().filter(|(_, c)| c.constructed).map(|(n, _)| n).collect();
        let end = tape.mark();
        for n in built {
            tape.center_on(n);
            let gave =
                self.run_type_where_built(tape, true)?.is_some() || self.reads_built_box(tape)?;
            let cell = *tape.cell_of(n);
            // The type it gave reads the value after it with its parse.
            if gave && self.wakes(cell.value(self.types), true) {
                tape.set_constructed(0, false);
            }
            self.note_runs(&cell);
        }
        tape.restore(end);
        Ok(())
    }

    /// Where `node` is a part of a segment held for the run, which gives its type: whether it lays
    /// out a place when it runs, so a name it declares holds no value until a write fills it.
    ///
    /// # Safety
    /// `node` must be null or a reduced dyad from the store.
    pub(super) unsafe fn held_lays_out(&self, node: DyadPtr) -> Option<bool> {
        if node.is_null() || crate::dyad::ty(node) != self.types.waiting.line {
            return None;
        }
        let (_, line, _, _, into) = crate::identities::waiting::line_parts(node);
        (into.is_null() || into == self.types.dyad_).then(|| (*line).lays_out)
    }

    /// Marks `node`, a line held for the run that is a `:=`'s whole right side, so what it gives
    /// when it runs is read as the pass reads a right side: a type with nothing after it is the
    /// place `:=` makes of it (›A type known only when the program runs still works; what needs
    /// it is parsed when its line runs‹ [[R377]]).
    ///
    /// # Safety
    /// `node` must be a node `identities::waiting` built, which has not run.
    pub(super) unsafe fn hold_as_right_side(&self, node: DyadPtr) {
        let (_, line, _, _, _) = crate::identities::waiting::line_parts(node);
        (*line).right_side = true;
    }

    /// The value of a `:=`, `cell`, read from `start` to the cursor, where it gives a type known
    /// only when the program runs and nothing stands after it: the name is declared a place of
    /// that type (›`?` is one value, the unknown; `key := T ?` declares without a value‹
    /// [[R103]]), laid out when its line runs, so the value is held for the run, kept as built.
    /// `prose` is how many comments its line had lifted before it. `None` for any other value.
    pub(super) fn hold_bare_type(
        &mut self,
        start: usize,
        prose: usize,
        cell: Cell,
    ) -> Result<Option<Cell>, ParseError> {
        if !self.waits_here() || cell.hole || !self.gives_type_at_run(&cell) {
            return Ok(None);
        }
        let types = self.types;
        let at = self.cx.pos;
        let end = start + self.cx.source[start..at].trim_end().len();
        let open = self.cx.open.last_mut().expect("a value is read in an open scope");
        let prose = open.prose_since(prose);
        open.runs.retain(|&s| !(start..end).contains(&s));
        let kept = Kept { cells: vec![cell], prose };
        let mut held = self.hold_text(start, end, end, kept, None, false)?;
        // SAFETY: `held` holds the line `hold_text` just built, which has not run.
        unsafe { crate::identities::waiting::set_into(types, held.value(types), types.dyad_) };
        (held.start, held.len) = (start, end - start);
        self.cx.pos = at;
        Ok(Some(held))
    }

    /// The `while` condition begun at `start` and ended at the cursor, which read a `dyad` name:
    /// the name stood for the node it held when the condition was parsed, so the condition is held
    /// as written and parsed again each time it runs, its value landing in `bool`. It is held in a
    /// fenced scope of its own, run each pass (›A call stays a call in a condition, and `while`
    /// reads as `if`‹ [[R266]]), which its parse at run reopens.
    pub(super) fn hold_condition(&mut self, start: usize) -> Result<DyadPtr, ParseError> {
        let at = self.cx.pos;
        let end = start + self.cx.source[start..at].trim_end().len();
        let scope = self.open_fenced_scope();
        let held = self.hold_text(start, end, start, Kept::default(), None, false);
        self.cx.scopes.pop();
        let line = held?.value(self.types);
        self.cx.pos = at;
        // SAFETY: `line` is the line `hold_text` just built, which has not run, and `scope` was
        // just minted, its one line this.
        unsafe {
            crate::identities::waiting::set_into(self.types, line, self.types.bool_);
            crate::identities::scope::set_dyads(self.rt.store, self.types.array_, scope, &[line]);
            crate::identities::scope::fill(self.types, scope);
        }
        Ok(scope)
    }

    /// Parse `node`, which waits for the run, inside the run that reached it: a held line over
    /// the scopes open where it was written, from its cut, its `dyad` names standing for the nodes
    /// they hold now. What it gives lands in its `into`; `placed`: a write keeps it. What it ran
    /// early is `stood`'s, for the running line, which the pass's own lines are not.
    ///
    /// # Safety
    /// `node` must be a node `identities::waiting` built; the call it was written in must be the
    /// innermost activation.
    pub(super) unsafe fn parse_waiting(
        &mut self,
        node: DyadPtr,
        placed: bool,
        stood: &mut Vec<DyadPtr>,
    ) -> Result<DyadPtr, crate::run::RunError> {
        let types = self.types;
        let (text, line, scope, open_fns, into) = crate::identities::waiting::line_parts(node);
        let bytes = crate::identities::string::text(text);
        let text: &'a str = std::str::from_utf8(bytes).expect("copied from the source text");
        let line = &*line;
        let (cells, origin) = (line.cells.held_cells(), line.cells.written_at());
        let mut chain = Vec::new();
        let mut at = scope;
        while !at.is_null() {
            chain.push(at);
            at = crate::identities::scope::parent_of(at);
        }
        let mut nested = ScopeStack::new();
        for &scope in chain.iter().rev() {
            nested.push(scope);
        }
        let base_depth = nested.depth();
        // One frame per function open where the line was written, so a read of their names is
        // no capture and a name declared in the line is laid out in the program frame.
        let depth = open_fns.len();
        let frames = open_fns.iter().map(|&f| OpenFn::reopened(f)).collect();
        let mut cx = Context {
            pos: line.cut,
            frames,
            held_depth: depth,
            held_line: line,
            feed: Some(Feed { cells, next: 0, base_depth, in_run_order: true }),
            kept: Some(line.kept.clone()),
            definitions: line.definitions.clone(),
            run_fields: line.run_fields.clone(),
            origin,
            pairs: line.take_pairs(text),
            ..Context::nested(&self.cx, text, nested)
        };
        cx.held_open = into.is_null().then_some(cx.open.len());
        cx.placed_side = placed.then_some(cx.open.len());
        let (lays_out, right_side) = (line.lays_out, line.right_side);
        let began = crate::regex_trie::cut_changes();
        let mut built_pos = 0;
        let built = self.parse_as_it_runs(in_use::LineEnds::of_line(text), |p| {
            let g = p.enter(cx);
            let built = g.0.parse_sequence_cell().and_then(|cell| {
                let value = cell.value(types);
                if !right_side {
                    return Ok(value);
                }
                // The gates of a type known only here grant nothing: the parse checked every write.
                Ok(g.0.declared_place(cell)?.map_or(value, |(place, _)| place))
            });
            built_pos = g.0.cx.pos;
            // SAFETY: the text is the line's own string node, which lives as long as the store, as
            // the line does.
            line.keep_pairs(std::mem::replace(&mut g.0.cx.pairs, Pairs::new("")), text, began);
            stood.extend(g.0.cx.open.iter_mut().flat_map(OpenScope::take_stood));
            built
        })?;
        let built = built.and_then(|line| {
            if into.is_null() {
                return Ok(line);
            }
            // A path to a place that holds nothing gives that node and declares no place.
            let made = crate::identities::binding::maker(types, line);
            if (lays_out || right_side) && types.is_hole(made) {
                return crate::identities::dyad_place::lay_out(self.rt.store, types, made);
            }
            crate::identities::commit_fn_body(self.rt.store, types, line, into)
        });
        built.map_err(|e| match e {
            // A part the parse ran first gives what the line's own run gives: a fault, or the
            // leave of a raise or `return` on its way to the call it leaves.
            ParseError::Run(e) => e,
            e => crate::run::RunError::WaitFailed(Box::new(crate::report::render(
                "held line",
                text,
                built_pos,
                &crate::report::parse_message(&e),
            ))),
        })
    }

    /// The identities written since the held line being parsed was held, each beside its record
    /// as it stood there; empty outside a held line.
    fn held_view(&self) -> &[(DyadPtr, DyadPtr)] {
        self.held_line().map_or(&[], |line| &line.as_held)
    }

    /// The held line being parsed, `None` outside one.
    fn held_line(&self) -> Option<&HeldLine> {
        // SAFETY: a held line lives as long as the store, and nothing writes one while it is
        // parsed (`Self::keep_as_held`).
        unsafe { self.cx.held_line.as_ref() }
    }

    /// The types being built here: those the held line being parsed saw being built, those being
    /// built where the file being parsed is first read, and the type of each named body open here
    /// that is inert: its layout does not stand yet, or its `parse` does not run
    /// ([`Self::parse_runs`]).
    pub(super) fn building_here(&self) -> Vec<DyadPtr> {
        let mut building = self.held_line().map_or(Vec::new(), |line| line.building.clone());
        let open = self.cx.definitions.iter().filter(|def| def.named).map(|def| def.self_type);
        // SAFETY: a definition's type is null or a type node from the store, which carries a record
        // once it is built.
        let inert = |t: DyadPtr| unsafe {
            t.is_null() || !crate::identities::read::is_built(t) || {
                let parse = crate::identities::meta::written_parse_of(t);
                !parse.is_null() && !self.parse_runs(parse)
            }
        };
        let open = open.filter(|&t| inert(t));
        for built in self.cx.building_at_read.iter().copied().chain(open) {
            if !building.contains(&built) {
                building.push(built);
            }
        }
        building
    }

    /// A held `type (…)`'s `cells`, one expression its run builds whole, held as a line is, so
    /// it is parsed with the records as they stood here.
    pub(super) fn hold_type_line(&mut self, cells: ParsingTape) -> *mut HeldLine {
        let as_held = self.held_view().to_vec();
        let building = self.building_here();
        self.rt.store.keep_line(HeldLine { cells, as_held, building, ..HeldLine::default() })
    }

    /// What the dispatch reads `id`'s slots from: in a held line, its record as it stood where
    /// the line was held, null where it had none, as for a type a body open there was building,
    /// since the line is parsed as the pass parsed it there (›A type known only when the
    /// program runs still works; what needs it is parsed when its line runs‹ [[R377]]); `id`
    /// itself otherwise.
    pub(super) fn as_held(&self, id: DyadPtr) -> DyadPtr {
        let Some(line) = self.held_line() else { return id };
        // SAFETY: a type kept as being built is a type node from the store, and `id` is null or a
        // dyad from the store.
        let built_there =
            |&built: &DyadPtr| !id.is_null() && unsafe { crate::dyad::shares_record(built, id) };
        if line.building.iter().any(built_there) {
            return std::ptr::null_mut();
        }
        line.as_held.iter().find(|&&(written, _)| written == id).map_or(id, |&(_, was)| was)
    }

    /// Each line held so far that does not keep `ids` yet keeps them as `was` makes them: their
    /// records as they stood where it was held, which change now. A line whose parse is under way
    /// keeps nothing, since a write its own parse makes counts as made. `was` runs only where a
    /// line keeps what it makes.
    pub(crate) fn keep_as_held(
        &mut self,
        ids: &[DyadPtr],
        was: impl FnOnce(&mut Store) -> DyadPtr,
    ) {
        let mut lines = self.rt.store.lines_held();
        if lines.is_empty() {
            return;
        }
        let parsing: Vec<*const HeldLine> =
            std::iter::once(&self.cx).chain(&self.outer).map(|cx| cx.held_line).collect();
        lines.retain(|&line| !parsing.contains(&line.cast_const()));
        let unkept = |line: *mut HeldLine, id: &DyadPtr| {
            // SAFETY: a held line lives as long as the store, and this one is not being parsed.
            unsafe { (*line).as_held.iter().all(|(kept, _)| kept != id) }
        };
        if !lines.iter().any(|&line| ids.iter().any(|id| unkept(line, id))) {
            return;
        }
        let was = was(self.rt.store);
        for line in lines {
            for id in ids.iter().filter(|id| unkept(line, id)) {
                // SAFETY: as above; no reference to the line is held while it is not parsed.
                unsafe { (*line).as_held.push((*id, was)) };
            }
        }
    }
}
