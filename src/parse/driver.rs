// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The segment driver: lex a segment whole, construct it highest parse_rank first, and
//! hand out the items; which constructor a cell wakes and how a Logos constructor runs.

use super::*;
use crate::dyad;
use crate::identities::gate::Gates;

/// Where a segment stopped, none consumed by the lexing step.
pub(crate) enum Boundary {
    Comma,
    Close,
    Eof,
    /// Where a right-side read stops: its caller's bracket, or the start of
    /// an `if`'s bare branch.
    Open,
    /// The `else` that ends an `if`'s bare branch.
    Else,
}

/// What a right-side read is for, which decides whose a `(` inside it is.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RightSide {
    /// `for`'s range: a bracket after a pending identity is that identity's.
    Range,
    /// The first bracket is the body, and an identity that reads its own
    /// bracket is not woken.
    ReturnType,
    /// `if`'s and `while`'s: ends at the first complete expression; see `condition_ends`.
    Condition,
}

/// A constructor edits the tape in place; `Placed` reports only that it did, and `Gave` that its
/// cell holds the value an expression gives, a call's result or what a member holds, which the
/// driver may hand on as a name holding it. `Decline` is "not mine": nothing consumed, nothing
/// touched, and the driver leaves the identity standing as its own value.
pub enum Constructed {
    Placed,
    Gave,
    Decline,
}

/// A segment constructed: its items in order, and the comments lifted out of it, each list in
/// the order lifted: `before` stood left of every cell, `after` the rest.
pub(super) struct Built {
    pub(super) items: Vec<(Cell, usize)>,
    pub(super) before: Vec<DyadPtr>,
    pub(super) after: Vec<DyadPtr>,
}

/// Every identity's parse-time constructor: it reads its span from the
/// cursor cell, its context from `tape.at(-1)` and `tape.at(1)`, and edits
/// the tape in place. The driver decides only *when* constructors run.
pub type ConstructFn =
    fn(&mut Parser, DyadPtr, &mut ParsingTape) -> Result<Constructed, ParseError>;

/// The function in the identity's constructor slot, run over the tape.
fn logos_constructor(
    p: &mut Parser,
    id: DyadPtr,
    tape: &mut ParsingTape,
) -> Result<Constructed, ParseError> {
    if let Some(native) = p.types.native_of(id) {
        if let Some(outcome) = p.around_written(id, native, tape)? {
            return Ok(outcome);
        }
    }
    // SAFETY: `id` is a resolved dyad from the store; its record is the one `ctor_of` chose this
    // constructor from.
    let f = unsafe {
        let record = p.dispatch_record(id).expect("`ctor_of` chose this from the cell's record");
        crate::identities::meta::constructor_of(record)
    };
    p.build_waiting(f)?;
    // SAFETY: `f` is the fn the type's constructor slot holds, `id` the type.
    unsafe { p.run_logos_ctor(f, id, tape) }
}

/// The `parse` of the type of the value standing in the cell, run with
/// `tape[0]` that value (DESIGN ›A type body describes one level‹).
fn instances_constructor(
    p: &mut Parser,
    id: DyadPtr,
    tape: &mut ParsingTape,
) -> Result<Constructed, ParseError> {
    let Some(t) = p.awake_type(id) else {
        return Ok(Constructed::Decline);
    };
    // SAFETY: `awake_type` found the slot filled on this record type.
    let f = unsafe { crate::identities::meta::constructor_of(p.as_held(t)) };
    p.build_waiting(f)?;
    // An instance's parse runs over the instance, never over a type's fresh node.
    // SAFETY: `f` is the fn the type's parse slot holds, `id` a node its parse built or a place of
    // that type, which the cell's name holds where it names a `dyad` place.
    unsafe {
        let name = tape.at(0).filter(|c| !c.constructed).map(|c| (c.node(), c.identity(p.types)));
        let (instance, held) = match name {
            Some((_, place)) if place != id && p.is_dyad_place(place) => {
                let held = p.stood_on(id, place);
                (held, Some((held, p.through_place(place, held))))
            }
            _ => (id, None),
        };
        let outer = p.rt.swap_held_this(held);
        let ran = p.run_logos_body(f, instance, None, tape);
        p.rt.swap_held_this(outer);
        // A cell left holding the value stands for the place that holds it, as before the run.
        if let (Some((node, _)), Some((value, _)), Some(cell)) = (name, held, tape.at_mut(0)) {
            if cell.node() == value {
                cell.set_node(node);
            }
        }
        ran
    }
}

/// The constructor a function's signature gives its values, the call defaults' `parse`: a
/// function before a bracket is called with it (›`fn` is not a primitive: `fn (…) -> T` is a
/// function's type, and its body the value‹ [[R199]]). The signature standing there itself, read
/// as `f.input`, makes a value of its parameters, as a record type does.
pub(crate) fn call_parse(
    p: &mut Parser,
    id: DyadPtr,
    tape: &mut ParsingTape,
) -> Result<Constructed, ParseError> {
    // SAFETY: `id` is a resolved dyad from the store.
    let build = match unsafe { p.identity_head(id) } {
        Some(_) => Parser::build_instance,
        None => Parser::build_fn_call,
    };
    p.construct_application(id, tape, build)
}

/// The constructor `type` gives a record type whose body fills no `parse`: `T (…)` makes a value
/// of `T` from the bracket's values, positional in order (›`X (…)` is one spelling, and X's
/// constructor decides what the bracket is‹ [[R270]], ›Plain data and hand-written types are one
/// identity, `type`‹ [[R209]]).
pub(crate) fn derived_parse(
    p: &mut Parser,
    id: DyadPtr,
    tape: &mut ParsingTape,
) -> Result<Constructed, ParseError> {
    p.construct_application(id, tape, Parser::build_instance)
}

/// The error of a `parse` written in Logos whose run ended in `e`.
pub(super) fn failed(e: &crate::run::RunError) -> ParseError {
    ParseError::ConstructorFailed(Box::new(crate::report::run_message(e)))
}

impl<'a> Parser<'a> {
    /// Every cell up to the next `,`, `)`, or the end of input, none consumed,
    /// constructing at discovery each cell whose identity sits at or above `(`
    /// on the axis (DESIGN ›The scope's constructor is the driver‹).
    pub(super) fn lex_segment(&mut self, tape: &mut ParsingTape) -> Result<Boundary, ParseError> {
        self.lex_segment_until(tape, None)
    }

    /// `lex_segment`, optionally stopping before a `(` that follows at least
    /// one cell: the right side an identity reads up to its body bracket. The
    /// mode is kept on the parser for the lazy reads a constructor makes meanwhile.
    fn lex_segment_until(
        &mut self,
        tape: &mut ParsingTape,
        stop_at_open: Option<RightSide>,
    ) -> Result<Boundary, ParseError> {
        let was = std::mem::replace(&mut self.cx.lex_mode, stop_at_open);
        if tape.segment.from.is_none() {
            let open = self.cx.open.last().expect("a segment is read in an open scope");
            tape.segment.from = Some((self.cx.pos, open.prose_mark()));
            tape.segment.plain = stop_at_open.is_none();
        }
        let result = loop {
            let lexed = self.lex_next(tape, false);
            if let (Ok(None), Some(end)) = (&lexed, tape.segment.held_to) {
                self.cx.pos = end;
                tape.sealed = true;
                tape.segment.ends_at = Some(end);
                break self.boundary_at(end);
            }
            match lexed {
                Ok(None) => {}
                Ok(Some(boundary)) => {
                    tape.sealed = true;
                    tape.segment.ends_at = Some(self.cx.pos);
                    break Ok(boundary);
                }
                Err(e) => break Err(e),
            }
        };
        self.cx.lex_mode = was;
        result
    }

    /// One step of the scope's loop (DESIGN ›The scope's constructor is the
    /// driver‹): a boundary token is left unconsumed and returned. A cell lexed
    /// `lazy`, for a constructor's read, arrives unbuilt for that reader to decide,
    /// unless building it is lexing it: a bracket, a literal, raw text.
    fn lex_next(
        &mut self,
        tape: &mut ParsingTape,
        lazy: bool,
    ) -> Result<Option<Boundary>, ParseError> {
        let Some((mut cell, start)) = self.lex_cell(tape)? else {
            return Ok(Some(Boundary::Eof));
        };
        if !cell.constructed && !self.after_tight_read(tape) {
            if self.reads_result_place(&cell) {
                cell.set_node(self.result_place(start)?);
            } else {
                let next = self.peek_token().map(|(id, _)| id);
                let field = self.own_field(&cell, next);
                if field.is_err() {
                    self.cx.pos = start;
                }
                if field? {
                    // Left unbuilt, as a name is, so a value whose type has a parse wakes it:
                    // `items[1]`.
                    let name = cell.spelling().trim_start_matches('.');
                    cell.set_node(self.this_field(name, start)?);
                }
            }
        }
        let id = self.cell_identity(&cell);
        if !cell.constructed {
            self.check_unwritten(&cell)?;
            if let Some(boundary) = self.boundary_of(id) {
                self.cx.pos = start;
                return Ok(Some(boundary));
            }
            // A return type takes no bracket, so there the first `(` is the body.
            if self.cx.lex_mode == Some(RightSide::ReturnType)
                && id == self.types.open_
                && !tape.is_empty()
            {
                self.cx.pos = start;
                return Ok(Some(Boundary::Open));
            }
        }
        if self.reads_first_node() && self.condition_ends(tape, Some(&cell)) {
            self.cx.pos = start;
            return Ok(Some(Boundary::Open));
        }
        if !cell.constructed && self.waits_for_named_type(tape, &cell)? {
            return Ok(None);
        }
        tape.push(cell);
        tape.segment.last_lexed = Some(cell.start);
        if !cell.constructed && id == self.types.try_.try_ {
            self.open_try(cell.start);
        }
        if !cell.constructed {
            if let Some(construct) = self.ctor_of(id) {
                let prec = self.precedence_of_cell(id);
                // A right-side read stops before its caller's bracket, so an
                // identity that reads its own bracket (`if`, `scope`) is not woken
                // there; a reader followed by a tight read never wakes (DESIGN ›Text is the quote‹).
                let reader = prec == crate::identities::meta::prec::READER
                    || prec == crate::identities::meta::prec::DECLARE;
                let asleep = (self.cx.lex_mode == Some(RightSide::ReturnType) && reader)
                    || self.cx.member_asleep
                    || self.tight_read_takes(id)
                    || self.waits_for_reads(id, tape.at(1), tape.at(2).is_some())
                    || self.declared_name(&cell, tape.at(1));
                if prec >= crate::identities::meta::prec::OPEN
                    && !asleep
                    && (!lazy || crate::identities::meta::prec::built_as_lexed(prec))
                {
                    let opener = self.is_opener(id);
                    if opener && !lazy && !self.reads_element(tape) {
                        self.skip_bracket(id)?;
                        let signature = tape.iter_back().nth(1).is_some_and(|c| {
                            !c.constructed && self.cell_identity(c) == self.types.fn_type
                        });
                        self.skip_return_and_body(signature)?;
                        tape.at_mut(0).expect("pushed above").held = Some(self.cx.pos);
                    } else {
                        if opener {
                            self.cut_at(tape, cell.start)?;
                        }
                        self.run_ctor(construct, id, tape, true)?;
                    }
                }
            }
        }
        if !lazy {
            self.discover_pending(tape)?;
        }
        Ok(None)
    }

    /// The boundary an unbuilt token ends its segment at: a `,`, a closer, or the `else` that ends
    /// an `if`'s bare branch.
    pub(super) fn boundary_of(&self, id: DyadPtr) -> Option<Boundary> {
        if id == self.types.sep_ {
            Some(Boundary::Comma)
        } else if self.is_closer(id) {
            Some(Boundary::Close)
        } else if id == self.types.else_ && self.in_bare_branch() {
            Some(Boundary::Else)
        } else {
            None
        }
    }

    /// The boundary that stands at `at`, where a segment's scan stopped: the end of the text, or
    /// the token there ([`Self::boundary_of`]).
    pub(super) fn boundary_at(&mut self, at: usize) -> Result<Boundary, ParseError> {
        if at >= self.cx.source.len() {
            return Ok(Boundary::Eof);
        }
        let id = self.token_at(at, true)?.identity;
        Ok(self.boundary_of(id).unwrap_or(Boundary::Eof))
    }

    /// Construct at discovery what a lazy read lexed and its reader left on the
    /// tape, in tape order, before the loop lexes further; each runs with the
    /// center on its own cell.
    fn discover_pending(&mut self, tape: &mut ParsingTape) -> Result<(), ParseError> {
        let mark = tape.mark();
        loop {
            let mut found = None;
            let cells: Vec<(usize, Cell)> = tape.iter().map(|(n, c)| (n, *c)).collect();
            for (i, &(n, c)) in cells.iter().enumerate() {
                if c.constructed || c.held.is_some() {
                    continue;
                }
                let id = self.cell_identity(&c);
                let Some(construct) = self.ctor_of(id) else { continue };
                let prec = self.precedence_of_cell(id);
                if prec < crate::identities::meta::prec::OPEN {
                    continue;
                }
                let reader = prec == crate::identities::meta::prec::READER
                    || prec == crate::identities::meta::prec::DECLARE;
                let side = cells.get(i + 1).map(|(_, c)| c);
                let asleep = (self.cx.lex_mode == Some(RightSide::ReturnType) && reader)
                    || self.declared_name(&c, side)
                    || self.tight_read_takes(id)
                    || self.waits_for_reads(id, side, cells.len() > i + 2);
                if asleep {
                    continue;
                }
                found = Some((n, construct, id));
                break;
            }
            let Some((n, construct, id)) = found else { break };
            tape.center_on(n);
            if let Err(e) = self.run_ctor(construct, id, tape, true) {
                tape.restore(mark);
                return Err(e);
            }
        }
        tape.restore(mark);
        Ok(())
    }

    /// Whether `cell` is the spelling a `:=` right of it declares, in `side` or, where no cell
    /// stands there, the token after the cursor: a scope inside another may declare it again
    /// (›Name resolution: a bare name is the innermost declaration of its spelling, each leading
    /// dot skips one more outward, and a spelling is declared again only in another scope‹
    /// [[R335]]), so an outer function or type it names does not wake. A category wakes:
    /// `error`'s own parse reads the `.X := «…»` to its right (›Error values are in v0.1.0; an
    /// error names a category, which is a scoped name‹ [[R143]]).
    fn declared_name(&mut self, cell: &Cell, side: Option<&Cell>) -> bool {
        // SAFETY: a cell's binding is null or a binding dyad from the store.
        if unsafe { crate::identities::error::is_category(self.types, cell.binding(self.types)) } {
            return false;
        }
        match side {
            Some(c) => self.is_written_declare(c),
            None => self.peek_token().is_some_and(|(next, _)| next == self.types.declare_),
        }
    }

    /// Whether `id`, built at discovery below the reads after a node (`&`), waits there: until
    /// `side`, the cell to its right, is lexed and built and no read after a node follows it, a
    /// bracket or a word of their ranks, so `&p.x` takes `p.x` (›Every identity has a
    /// `parse_rank`, and `(` works in two steps‹ [[R259]]). `lexed_after`: a cell already stands
    /// after `side`. A held bracket or a word still to be built there it takes at the boundary.
    fn waits_for_reads(&mut self, id: DyadPtr, side: Option<&Cell>, lexed_after: bool) -> bool {
        use crate::identities::meta::prec;
        if !prec::waits_for_reads(self.precedence_of_cell(id)) {
            return false;
        }
        let Some(side) = side else { return true };
        if side.held.is_some() || !self.is_operand_cell(side) {
            return true;
        }
        !lexed_after
            && self.peek_token().is_some_and(|(n, _)| {
                self.is_opener(n)
                    || (self.ctor_of(n).is_some()
                        && prec::reads_after_node(self.precedence_of_cell(n)))
            })
    }

    /// The cell `offset` links right of the center, lexed on demand (DESIGN
    /// ›The scope's constructor is the driver‹): what lets `:`, `.` and `@`
    /// construct at discovery. `None` when a boundary comes first; negative offsets read the tape as it stands.
    /// A bracket held there is read as a value, built now.
    pub(crate) fn cell_at(
        &mut self,
        tape: &mut ParsingTape,
        offset: isize,
    ) -> Result<Option<Cell>, ParseError> {
        if offset <= 0 {
            return Ok(tape.at(offset).copied());
        }
        if tape.sealed {
            self.take_held(tape, offset)?;
            return Ok(tape.at(offset).copied());
        }
        let mark = tape.mark();
        let edits = tape.edits();
        // `lex_next` pushes at the end and moves the center there, so the
        // center is put back before each look at `offset`.
        while tape.at(offset).is_none() {
            match self.lex_next(tape, true) {
                Ok(None) => tape.restore(mark),
                Ok(Some(_)) => break,
                Err(e) => {
                    tape.restore(mark);
                    return Err(e);
                }
            }
        }
        tape.restore(mark);
        tape.lexed_on(edits);
        self.take_held(tape, offset)?;
        Ok(tape.at(offset).copied())
    }

    /// The cell built next: of the unconstructed ones that start before `before` and rank above
    /// `above`, the one of highest parse_rank, associativity breaking ties (›Every identity has a
    /// `parse_rank`, and `(` works in two steps‹ [[R259]]).
    fn next_to_build(
        &self,
        tape: &ParsingTape,
        before: usize,
        above: f64,
    ) -> Option<(usize, ConstructFn, DyadPtr)> {
        let mut best: Option<(usize, f64, ConstructFn, DyadPtr)> = None;
        for (n, c) in tape.iter() {
            if c.constructed || c.held.is_some() || c.start >= before {
                continue;
            }
            let id = self.cell_identity(c);
            let Some(construct) = self.ctor_of(id) else { continue };
            let prec = self.precedence_of_cell(id);
            if prec <= above {
                continue;
            }
            let right = self.assoc_of_cell(id) == Assoc::Right;
            let better = match best {
                None => true,
                Some((_, bp, _, _)) => prec > bp || (prec == bp && right),
            };
            if better {
                best = Some((n, prec, construct, id));
            }
        }
        best.map(|(n, _, construct, id)| (n, construct, id))
    }

    /// The words that start before `at` and rank above `above`, built now as the boundary builds
    /// them, for a word of that rank read as it is lexed, which takes the node they leave on its
    /// left. The center stays on that word's cell.
    pub(super) fn build_before(
        &mut self,
        tape: &mut ParsingTape,
        at: usize,
        above: f64,
    ) -> Result<(), ParseError> {
        let center = tape.mark();
        while let Some((n, construct, id)) = self.next_to_build(tape, at, above) {
            tape.center_on(n);
            let built = self.run_ctor(construct, id, tape, false);
            tape.restore(center);
            built?;
        }
        Ok(())
    }

    /// The word at the center, built now by its own constructor for a word to its left, the value it
    /// reads to its right built already.
    pub(crate) fn build_center(&mut self, tape: &mut ParsingTape) -> Result<(), ParseError> {
        let Some(id) = tape.at(0).map(|c| self.cell_identity(c)) else { return Ok(()) };
        match self.ctor_of(id) {
            Some(construct) => self.run_ctor(construct, id, tape, false),
            None => Ok(()),
        }
    }

    /// At the boundary: the unconstructed cells built highest parse_rank first,
    /// associativity breaking ties, no lookahead. Before each, the comment cells
    /// built so far are lifted out, one a constructor built here included; what
    /// remains is read as operands.
    pub(super) fn construct_segment(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Built, ParseError> {
        let (mut before, mut after) = (Vec::new(), Vec::new());
        loop {
            let mut leads = true;
            let mut prose = Vec::new();
            for (n, c) in tape.iter() {
                if self.is_comment_cell(c) {
                    prose.push((n, c.value(self.types), leads));
                } else {
                    leads = false;
                }
            }
            for (n, d, leads) in prose {
                if leads {
                    before.push(d);
                } else {
                    after.push(d);
                }
                tape.center_on(n);
                tape.remove(0);
            }
            if self.waits_at_end(tape)? {
                continue;
            }
            let Some((n, construct, id)) = self.next_to_build(tape, usize::MAX, f64::NEG_INFINITY)
            else {
                // A bracket no word took is built at the segment's end, in written order.
                if let Some(n) = tape.first_held(usize::MAX) {
                    tape.center_on(n);
                    self.take_held(tape, 0)?;
                    continue;
                }
                // A bracket no identity claimed, standing before another cell, gives its value
                // as any expression does, a type included.
                let last = tape.iter().last().map(|(n, _)| n);
                let woken = tape.iter().find(|&(n, c)| {
                    Some(n) != last && c.bracket && self.wakes(self.cell_identity(c), true)
                });
                let Some((n, _)) = woken else { break };
                tape.center_on(n);
                let Some(cell) = tape.at_mut(0) else { break };
                let value = cell.value(self.types);
                cell.set_node(value);
                cell.bracket = false;
                cell.constructed = false;
                continue;
            };
            tape.center_on(n);
            self.run_ctor(construct, id, tape, false)?;
        }
        let cells: Vec<Cell> = tape.iter().map(|(_, c)| *c).collect();
        let mut items = Vec::with_capacity(cells.len());
        for cell in cells {
            // The cell leaves the tape as the operand it reduces to, its facts with it.
            let mut reduced = cell;
            let (operand, held_name) = self.as_operand_named(cell)?;
            match self.under_try(operand, cell.start)? {
                read if read == operand => {
                    reduced.set_node(operand);
                    if let Some(name) = held_name {
                        reduced.read_name = (operand, name);
                    }
                }
                read => reduced.over(read),
            }
            reduced.constructed = true;
            items.push((reduced, cell.start));
        }
        Ok(Built { items, before, after })
    }

    /// A segment built inside a line hands its comments to that line: lines of the scope the
    /// line stands in, after it (›A scope's `dyads` fill as its lines complete, and hold
    /// everything‹ [[R272]]).
    pub(super) fn hand_to_line(&mut self, built: Built) -> Vec<(Cell, usize)> {
        let open = self.cx.open.last_mut().expect("a line is read in an open scope");
        open.prose.extend(built.before);
        open.prose.extend(built.after);
        built.items
    }

    /// The cells up to the next `(`, the right side an identity reads before
    /// its bracket: a range, a return type (DESIGN ›The scope's constructor is the driver‹).
    /// A `(` standing first is part of the read; a later one is the bracket.
    pub(super) fn drive_until_open(
        &mut self,
        mode: RightSide,
    ) -> Result<Vec<(Cell, usize)>, ParseError> {
        let built = self.drive_segment(mode)?;
        Ok(self.hand_to_line(built))
    }

    /// [`Self::drive_until_open`] with the segment's comments, for the reader whose lines they are.
    pub(super) fn drive_segment(&mut self, mode: RightSide) -> Result<Built, ParseError> {
        let mut tape = ParsingTape::new();
        self.lex_segment_until(&mut tape, Some(mode))?;
        self.construct_segment(&mut tape)
    }

    /// One segment, lexed to the next `,`, `)`, or end of input (left
    /// unconsumed) and constructed to exactly one cell: what a discovery-time
    /// constructor drives.
    pub fn parse_expression(&mut self) -> Result<DyadPtr, ParseError> {
        self.parse_expression_cell().map(|c| c.value(self.types))
    }

    /// [`Self::parse_expression`] with the cell's facts, for the reader that consumes them.
    pub(crate) fn parse_expression_cell(&mut self) -> Result<Cell, ParseError> {
        let mut tape = ParsingTape::new();
        let items = self.segment_items(&mut tape)?;
        self.one_of(items)
    }

    /// [`Self::parse_expression_cell`] over the right side of a write that places it
    /// (`place::build`).
    pub(crate) fn parse_placed_side(&mut self) -> Result<Cell, ParseError> {
        let side = self.cx.open.len() - 1;
        let was = self.cx.placed_side.replace(side);
        let value = self.parse_expression_cell();
        self.cx.placed_side = was;
        value
    }

    /// The segment at the cursor lexed onto `tape` and constructed: what its constructors left,
    /// in order, its comments handed to the line.
    pub(super) fn segment_items(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Vec<(Cell, usize)>, ParseError> {
        self.lex_segment(tape)?;
        let built = self.construct_segment(tape)?;
        Ok(self.hand_to_line(built))
    }

    /// None is an empty expression, more than one the leftover cell, reported
    /// at the second.
    pub(super) fn one_of(&mut self, items: Vec<(Cell, usize)>) -> Result<Cell, ParseError> {
        match items.len() {
            0 => Err(ParseError::Empty),
            1 => Ok(items[0].0),
            _ => {
                self.cx.pos = items[1].1;
                Err(self.leftover_error(items[0].0.value(self.types)))
            }
        }
    }

    /// Usually `Trailing`; where the first leftover names a type only running gives, the real
    /// reason is that it could not say which type it is, so `a 5` never juxtaposed; where it is a
    /// type's `free`, the operand after it was meant for the word that ends a value.
    pub(super) fn leftover_error(&mut self, first: DyadPtr) -> ParseError {
        // SAFETY: `first` is a cell's value, null or a dyad from the store.
        if unsafe { super::is_teardown(self.types.through(first)) } {
            return ParseError::TeardownUse;
        }
        match self.type_known_now(first) {
            Err(e) if e.type_given_by_running() => e,
            _ => ParseError::Trailing,
        }
    }

    /// `None` for an inert cell (a value, a delimiter): an identity's constructor slot, or the
    /// `parse` of the type of the value standing in the cell (›The constructors drive the tape‹
    /// [[R211]], ›No climbing: a type without a parse leaves its values inert‹ [[R214]]).
    pub(super) fn ctor_of(&self, id: DyadPtr) -> Option<ConstructFn> {
        if self.is_awake_instance(id) {
            return Some(instances_constructor);
        }
        // SAFETY: `id` is a resolved dyad from the store.
        self.construct_of(unsafe { self.dispatch_record(id) }?)
    }

    /// A gated type as the type its gates stand over and its gates, built by that type's
    /// constructor and standing with the gates, as a gate word over it leaves it (›Gates are type
    /// nodes: `x := mut i32 5`; the record holds no gates‹ [[R381]]); any other `id` as itself,
    /// with no gates.
    fn gated_type_parts(&self, id: DyadPtr) -> (DyadPtr, Gates) {
        use crate::identities::read::{read_kind, Read};
        // SAFETY: `id` is null or a resolved dyad from the store.
        unsafe {
            if read_kind(self.types, id) == Read::Identity {
                crate::identities::gate::parts(id)
            } else {
                (id, Gates::NONE)
            }
        }
    }

    /// The record whose slots decide a cell: an identity's own, as a held line saw it, or a
    /// function's signature.
    ///
    /// # Safety
    /// `id` must be null or a dyad from the store.
    unsafe fn dispatch_record(&self, id: DyadPtr) -> Option<DyadPtr> {
        match self.identity_head(id) {
            Some(head) => Some(self.as_held(head))
                .filter(|&was| !was.is_null() && crate::identities::meta::kind_of(was).is_some()),
            None => self.signature_of(id),
        }
    }

    /// The parameter record a call through `id` is read by, a function's or a place's signature's.
    ///
    /// # Safety
    /// `id` must be null or a dyad from the store.
    unsafe fn signature_of(&self, id: DyadPtr) -> Option<DyadPtr> {
        let (record, _) = crate::identities::fn_mod::call_parts(self.types, id)?;
        (!record.is_null()).then_some(record)
    }

    /// `id` when it is an identity carrying a record, the type under its gates for a gated type,
    /// or `None` for null, a value, an instance, a place: the one test the dispatch readers share.
    ///
    /// # Safety
    /// `id` must be null or a dyad from the store.
    pub(super) unsafe fn identity_head(&self, id: DyadPtr) -> Option<DyadPtr> {
        let (id, _) = self.gated_type_parts(id);
        if id.is_null() || crate::identities::meta::kind_of(id).is_none() {
            None
        } else {
            Some(id)
        }
    }

    /// Whether `value`, placed on the tape, stands unconstructed for the driver's next turn, as a
    /// name holding it does (›A name of a type with an instances' `parse` wakes it, as the
    /// instance does, and so does any expression of the type‹ [[R230]]): an instance whose type
    /// fills `parse`, or a type with a constructor that an expression `gave`.
    pub(super) fn wakes(&self, value: DyadPtr, gave: bool) -> bool {
        // SAFETY: `value` is null or a reduced dyad from the store, and so is what a name holds.
        let (named, head) = unsafe {
            let named = self.settled_type(self.types.through(value));
            (named, self.identity_head(named))
        };
        self.is_awake_instance(value) || (gave && head.is_some() && self.ctor_of(named).is_some())
    }

    /// A node its type's `parse` built, standing on the tape, or any expression known at
    /// parse to yield one (a name, a parameter, a call's result), whose type fills `parse`.
    /// DESIGN ›A type body describes one level‹.
    fn is_awake_instance(&self, id: DyadPtr) -> bool {
        self.awake_type(id).is_some()
    }

    /// The type whose `parse` the value in the cell wakes.
    fn awake_type(&self, id: DyadPtr) -> Option<DyadPtr> {
        use crate::identities::meta;
        // SAFETY: `id` is null or a resolved dyad from the store; the trio is read only on a record type.
        unsafe {
            if id.is_null() {
                return None;
            }
            let ty = dyad::ty(id);
            let wakes = |t: DyadPtr| {
                let t = self.as_held(t);
                meta::is_record_type(t)
                    && Some(meta::written_parse_of(t))
                        .is_some_and(|parse| !parse.is_null() && self.parse_runs(parse))
            };
            // A node of a type with a run stands for the value its run yields.
            if wakes(ty) && meta::run_body_of(self.as_held(ty)).is_null() {
                return Some(ty);
            }
            if meta::values_are_called(ty) || ty == self.types.type_ {
                return None;
            }
            crate::identities::node_output(self.types, id).filter(|&t| wakes(t))
        }
    }

    /// The place of `id` on the one axis, its record's `parse_rank`, or `prec::INERT` for a cell
    /// that wakes nothing.
    pub(super) fn precedence_of_cell(&self, id: DyadPtr) -> f64 {
        if let Some(t) = self.awake_type(id) {
            // SAFETY: `awake_type` found `t` a record type.
            return unsafe { crate::identities::meta::parse_rank_of(self.as_held(t)) };
        }
        // SAFETY: `id` is null or a resolved dyad from the store.
        unsafe {
            match self.dispatch_record(id) {
                Some(id) => crate::identities::meta::parse_rank_of(id),
                None => crate::identities::meta::prec::INERT,
            }
        }
    }

    /// Its record's, or its type's for a value running its type's parse.
    fn assoc_of_cell(&self, id: DyadPtr) -> Assoc {
        if let Some(t) = self.awake_type(id) {
            // SAFETY: `awake_type` found `t` a record type.
            return unsafe { crate::identities::meta::assoc_of(self.as_held(t)) };
        }
        // SAFETY: `id` is null or a resolved dyad from the store.
        unsafe {
            match self.dispatch_record(id) {
                Some(id) => crate::identities::meta::assoc_of(id),
                None => Assoc::Left,
            }
        }
    }

    /// Settle `construct`'s outcome on the cell at the cursor, judged by its
    /// handle whatever the center is after (DESIGN ›The scope's constructor is
    /// the driver‹): constructed, gone, handed on, standing as its value, or the checked error.
    pub(super) fn run_ctor(
        &mut self,
        construct: ConstructFn,
        id: DyadPtr,
        tape: &mut ParsingTape,
        discovery: bool,
    ) -> Result<(), ParseError> {
        let parts = self.gated_type_parts(id);
        let construct: ConstructFn = if self.holds_type_body(parts.0, tape) {
            |p, former, tape| p.hold_type(former, tape)
        } else {
            construct
        };
        let outermost = tape.segment.running == 0;
        tape.segment.running += 1;
        let logos = self.is_logos_ctor(parts.0);
        // A word built as it is lexed that takes the node before it reads what is written there, so
        // the brackets held there are built first, in order; at the boundary a word takes the
        // nearest node on each side, the bracket to its left built, the one to its right held until
        // it reads it.
        let held = if discovery && self.reads_left(id) {
            let at = tape.at(0).map_or(usize::MAX, |c| c.start);
            self.take_held_before(tape, at)
        } else {
            self.take_held(tape, -1)
        };
        let start = if held.is_ok() && outermost { self.ctor_start(tape) } else { None };
        let at = tape.at(0).map(|c| c.start);
        let outer = self.rt.store.swap_copies(Some(Vec::new()));
        let built =
            held.and_then(|()| self.construct_cell(construct, id, parts, logos, tape, discovery));
        let copies = self.rt.store.swap_copies(outer).unwrap_or_default();
        let built = built.and_then(|()| self.check_copies(copies, at));
        tape.segment.running -= 1;
        match (built, start) {
            (Err(e @ ParseError::WaitsForRun(_)), Some(start)) => {
                self.wait_from(tape, start, discovery, e)
            }
            (built, start) => {
                if start.is_some() {
                    tape.forget_checkpoint();
                }
                built
            }
        }
    }

    /// Each of `copies`, built while the constructor of the cell at `at` ran, is made there
    /// ([`Self::check_end_reads`]).
    fn check_copies(&mut self, copies: Vec<DyadPtr>, at: Option<usize>) -> Result<(), ParseError> {
        for copy in copies {
            if let Err(e) = self.check_end_reads(copy) {
                if let Some(at) = at {
                    self.cx.pos = at;
                }
                return Err(e);
            }
        }
        Ok(())
    }

    /// The constructor of the cell at the center of `tape`, run, and the driver's rule read off
    /// its outcome ([`Self::run_ctor`]): `id` built as the type its gates stand over, `logos`
    /// where that type's parse is written in Logos.
    fn construct_cell(
        &mut self,
        construct: ConstructFn,
        id: DyadPtr,
        (built_as, gates): (DyadPtr, Gates),
        logos: bool,
        tape: &mut ParsingTape,
        discovery: bool,
    ) -> Result<(), ParseError> {
        let own = tape.mark();
        let edits = tape.edits();
        let taken = tape.taken_mark();
        // An infix parse moves its cell's start to its left operand.
        let word = tape.at(0).and_then(|c| self.word_at(c));
        // Dispatching the cell's identity is the body's read of its name: a
        // callee, an operator, a keyword alike.
        let name = tape.at(0).map_or(std::ptr::null_mut(), |c| c.binding(self.types));
        self.note_outer_read(name);
        let was = std::mem::replace(&mut self.cx.discovering, discovery);
        let reader = std::mem::replace(&mut self.cx.reader, built_as);
        let asked = self.asked_of_each(construct, id, tape).transpose();
        let outcome = asked.unwrap_or_else(|| construct(self, built_as, tape));
        self.cx.reader = reader;
        self.cx.discovering = was;
        let outcome = outcome?;
        let taken = tape.taken_since(taken);
        // Removed itself: the splice is the outcome.
        let Some(mut cell) = tape.cell_at_mark(own).copied() else {
            return Ok(());
        };
        tape.restore(own);
        self.runs_moved_to(&taken, cell.start);
        // The driver's rule (DESIGN ›Execution is function application‹): flag
        // true, done; flag false and another identity, its turn; flag false and
        // the same identity, the checked error. Any constructor, built-in or written in Logos,
        // declines with `Decline` or an untouched frontier (›A constructor's outcome is read off
        // its own cell; no holding, no re-invocation‹ [[R261]]).
        let same = self.cell_identity(&cell) == id;
        if cell.constructed {
            let instance = same && self.is_awake_instance(built_as);
            if instance && !name.is_null() {
                // A parse that wrote its instance back leaves the name that holds it standing.
                cell.ran = name;
                tape.at_mut(0).expect("the cell stands at its mark").ran = name;
            }
            if same && !instance {
                // The flag set on the untouched cell: the identity stands as its own value, and a
                // `?` it left to its right makes its place (›`array` is a chooser‹ [[R223]]).
                let unknown =
                    tape.at(1).copied().filter(|c| c.constructed && self.is_bare_unknown(c));
                if let Some(right) = unknown {
                    let d = self.operand_dyad(cell)?;
                    let t = self.type_known_now(d)?;
                    self.takes_unknown(tape, &right, t)?;
                }
                return Ok(());
            }
            // A Logos-written constructor placed its node, or an instance's
            // parse let it stand: the node's run is the function built for its field-type set.
            // SAFETY: a constructed cell's dyad is null or a node from the store.
            let record = !cell.value(self.types).is_null()
                && unsafe {
                    crate::identities::meta::is_record_type(dyad::ty(cell.value(self.types)))
                };
            // A node a parse placed, of any type, as opposed to a name or a call's result.
            // SAFETY: `record` saw a node from the store.
            let built =
                logos && record && unsafe { !self.types.is_storage(cell.value(self.types)) };
            if logos && record && (instance || built) {
                let spelling = cell.spelling().to_string();
                let word = word.unwrap_or(self.cx.pos);
                // SAFETY: the node is the one `run_logos_ctor` minted for `id`, or its mint's.
                let folded = unsafe {
                    let node = cell.value(self.types);
                    self.resolve_specialization(node, cell.start, &spelling, word)?
                };
                if let Some(lit) = folded {
                    let lit = self.gate_built(gates, lit, cell.start)?;
                    tape.place(lit);
                    return Ok(());
                }
            }
            // A node that runs a function's body is a use of every outer name
            // that body reads, checked where the node comes to exist, whichever
            // constructor built it; the error points at the construct's own token.
            if !cell.value(self.types).is_null() {
                // SAFETY: a constructed cell holds a node from the store.
                let callee = unsafe { dyad::ty(cell.value(self.types)) };
                // SAFETY: `callee` is the resolved identity of the cell.
                if let Err(e) = unsafe { self.check_call_reads(callee) } {
                    self.cx.pos = cell.start;
                    return Err(e);
                }
                // SAFETY: as above.
                unsafe { self.note_call_effect(callee, Hands::Call(cell.value(self.types))) };
            }
            let ran = self.run_type_where_built(tape, false)?.is_some();
            if ran {
                cell = *tape.at(0).expect("the cell stands at its mark");
            }
            // A node a parse built runs, and is never parsed again, though the value its run
            // yields is read by its own type's parse; a bracket waits for the segment's end.
            let value = cell.value(self.types);
            // SAFETY: `built` saw a node from the store.
            let reparsed =
                !ran && built && self.awake_type(value) == Some(unsafe { dyad::ty(value) });
            let gave = ran || matches!(outcome, Constructed::Gave);
            if gave && !ran {
                self.reads_built_box(tape)?;
            }
            // A value a gate word read whole has had its turn, and so has a type held as a value.
            // SAFETY: a constructed cell's dyad is null or a node from the store.
            let gated =
                !gave && (!gates.is_none() || unsafe { crate::identities::gate::is_value(value) });
            let had_turn = gated || cell.holds_type(self.types);
            if !same && !reparsed && !had_turn && !cell.bracket && self.wakes(value, gave) {
                tape.set_constructed(0, false);
            }
            if let Err(e) = self.check_end_reads(value) {
                self.cx.pos = cell.start;
                return Err(e);
            }
            self.note_runs(&cell);
            if !gates.is_none() {
                let built = self.gate_built(gates, value, cell.start)?;
                tape.at_mut(0).expect("the cell stands at its mark").set_node(built);
            }
            return Ok(());
        }
        if !same {
            // Handed on to another identity, which the driver constructs as
            // its own or reads as the use of its name; a value that is no identity has no turn to take.
            let next = self.cell_identity(&cell);
            if self.is_identity_node(next) || self.is_awake_instance(next) {
                return Ok(());
            }
            self.cx.pos = cell.start;
            return Err(ParseError::CellLeftUnconstructed(Box::new(cell.spelling().to_string())));
        }
        let declined = matches!(outcome, Constructed::Decline) || tape.edits() == edits;
        if !declined {
            self.cx.pos = cell.start;
            return Err(ParseError::CellLeftUnconstructed(Box::new(cell.spelling().to_string())));
        }
        // Declined, its frontier untouched: the cell stands as it was, now constructed, so a name's
        // use stays its binding and a woken node keeps the path that reached it.
        tape.set_constructed(0, true);
        Ok(())
    }

    /// `built`, the node a gated type's constructor built, with that type's `gates`: `mut pt(1, 2)`
    /// gives the node `pt(1, 2)` built gated `mut`. No gate, or no node, gives `built` as it is.
    fn gate_built(
        &mut self,
        gates: Gates,
        built: DyadPtr,
        at: usize,
    ) -> Result<DyadPtr, ParseError> {
        if gates.is_none() || built.is_null() {
            return Ok(built);
        }
        // SAFETY: `built` is a reduced dyad a constructor placed.
        let gated =
            unsafe { crate::identities::gate::give(self.rt.store, self.types, gates, built) };
        gated.map_err(|e| self.fail_at(at, e))
    }

    /// The bracket held at `k` of `tape`, built as the word beside it takes it: its lines are read
    /// from after its opener, and the lexer goes on from where it stood. The bracket stood in the
    /// source already, so building it is no edit of the word that reads it.
    pub(super) fn take_held(&mut self, tape: &mut ParsingTape, k: isize) -> Result<(), ParseError> {
        let Some(&cell) = tape.at(k) else { return Ok(()) };
        if cell.held.is_none() {
            return Ok(());
        }
        let id = self.cell_identity(&cell);
        let construct: ConstructFn = if self.is_type_body(tape, k, id) {
            |p, open, tape| p.construct_type_body(open, tape)
        } else {
            self.ctor_of(id).expect("a held bracket's opener has a constructor")
        };
        let edits = tape.edits();
        let center = tape.mark();
        let handle = tape.handle_at(k).expect("read above");
        tape.at_mut(k).expect("read above").held = None;
        tape.center_on(handle);
        let frontier = std::mem::replace(&mut self.cx.pos, cell.end());
        self.cut_at(tape, cell.start)?;
        self.run_ctor(construct, id, tape, false)?;
        // A `-> T ( … )` held with the bracket is a function's, which only its `fn` reads.
        if Some(self.cx.pos) != cell.held {
            self.skip_whitespace();
            return Err(ParseError::Trailing);
        }
        self.ended_after(tape, cell.start)?;
        self.cx.pos = frontier;
        tape.restore(center);
        tape.lexed_on(edits);
        Ok(())
    }

    /// Whether the bracket held at `k` of `tape`, opened by `id`, stands right after `type`, so it
    /// is `type`'s own body and no block (›A `tape[k]` read past the lexed frontier lexes on demand
    /// for every constructor‹ [[R231]]).
    fn is_type_body(&self, tape: &ParsingTape, k: isize, id: DyadPtr) -> bool {
        id == self.types.open_
            && tape.at(k - 1).is_some_and(|word| self.cell_identity(word) == self.types.type_)
    }

    /// Whether the cell at the center, built as `id`, is `type` with its body right of it in a body
    /// that runs later, which holds it to build at each reach, whichever parse `type` has (›A
    /// `type (…)` inside a body is built again only where its key is new‹ [[R297]]).
    fn holds_type_body(&self, id: DyadPtr, tape: &ParsingTape) -> bool {
        id == self.types.type_ && self.cx.runtime_depth > 0 && self.own_bracket(tape).is_some()
    }

    /// The `( … )` held right of the center, as `type`'s body is a bracket that is the word's own
    /// and no value (›Every identity has a `parse_rank`, and `(` works in two steps‹ [[R259]]).
    pub(crate) fn own_bracket(&self, tape: &ParsingTape) -> Option<Cell> {
        let cell = tape.in_reach(1).copied()?;
        (cell.held.is_some() && self.cell_identity(&cell) == self.types.open_).then_some(cell)
    }

    /// `read` over `bracket`, the [`Self::own_bracket`] of the word at the center, from its
    /// opener; the bracket comes off the tape, and the lexer goes on from where it stood.
    pub(crate) fn read_own_bracket<T>(
        &mut self,
        tape: &mut ParsingTape,
        bracket: Cell,
        read: impl FnOnce(&mut Self) -> Result<T, ParseError>,
    ) -> Result<T, ParseError> {
        let frontier = std::mem::replace(&mut self.cx.pos, bracket.start);
        let built = read(self)?;
        self.cx.pos = frontier;
        tape.remove(1);
        Ok(built)
    }

    /// A name lexed on `tape` after `from`, where a bracket was built late: one the bracket moved
    /// or freed is dead there, as it would be had the bracket been built before it was lexed.
    fn ended_after(&mut self, tape: &ParsingTape, from: usize) -> Result<(), ParseError> {
        for (_, c) in tape.iter() {
            let binding = c.binding(self.types);
            // SAFETY: a lexed binding cell holds a binding dyad from the store.
            let ended = !binding.is_null()
                && c.start > from
                && unsafe { Binding::read(binding).is_dead() || Binding::has_ended_path(binding) };
            if ended {
                self.cx.pos = c.start;
                let name = c.spelling().to_string();
                return Err(ParseError::Resolve(ResolveError::Dead(name)));
            }
        }
        Ok(())
    }

    /// Every bracket held on `tape` that starts before `at`, built in written order.
    pub(super) fn take_held_before(
        &mut self,
        tape: &mut ParsingTape,
        at: usize,
    ) -> Result<(), ParseError> {
        let center = tape.mark();
        while let Some(n) = tape.first_held(at) {
            tape.center_on(n);
            let taken = self.take_held(tape, 0);
            tape.restore(center);
            taken?;
        }
        Ok(())
    }

    /// A `static` function of a type body, whose first parameter is the value it works on.
    ///
    /// # Safety
    /// `f` must be a resolved dyad from the store.
    pub(super) unsafe fn takes_this(&self, f: DyadPtr) -> bool {
        if !crate::identities::meta::is_function(f) {
            return false;
        }
        let input = *(dyad::value(f) as *const DyadPtr).add(super::FN_INPUT);
        !input.is_null()
            && crate::identities::meta::is_record_type(input)
            && crate::identities::is_receiver(f, 0)
    }

    /// A `fn` node in the constructor slot: judged by the slot alone, whatever the type's kind.
    pub(super) fn is_logos_ctor(&self, id: DyadPtr) -> bool {
        use crate::identities::meta;
        self.is_awake_instance(id)
            // SAFETY: `id` is null or a resolved dyad from the store; the slot is read only where a
            // record head exists.
            || unsafe {
                !id.is_null()
                    && meta::kind_of(id).is_some()
                    && !meta::written_parse_of(id).is_null()
            }
    }

    /// An identity a cell may be handed on to: a function value, or a type
    /// node with a record head.
    pub(super) fn is_identity_node(&self, d: DyadPtr) -> bool {
        // SAFETY: `d` is null or a resolved dyad from the store.
        unsafe {
            crate::identities::meta::is_function(d)
                || !d.is_null() && crate::identities::meta::kind_of(d).is_some()
        }
    }

    /// The one sequencing step, shared by `parse_sequence`, the drivers and a
    /// type body: a comment node or one expression, an optional `,` after it
    /// consumed. `None` at the sequence's end. Where parse order is run order the item is left pending.
    pub fn parse_next(&mut self) -> Option<Result<DyadPtr, ParseError>> {
        self.next_cell().map(|item| item.map(|c| c.value(self.types)))
    }

    /// Whether the cell at `tape`'s center starts the line being read: it stands on the line's own
    /// tape, with nothing but comments to its left.
    pub(crate) fn starts_line(&self, tape: &ParsingTape) -> bool {
        std::ptr::eq(tape, self.cx.line_tape)
            && (1..)
                .map_while(|k| tape.at(-k))
                // SAFETY: a cell on the tape holds a dyad from the store.
                .all(|c| unsafe {
                    crate::identities::numtype::is_comment_type(dyad::ty(c.value(self.types)))
                })
    }

    /// Whether what stands at `tape`'s center is read as an element type: right of a type whose
    /// `parse` is written in Logos and reads nothing to its left, as `vec` and `array` are, with
    /// nothing but gate words and brackets between (›`move` is the act, `own` the gate word,
    /// `free` the end‹ [[R58]]).
    pub(crate) fn is_element_type(&self, tape: &ParsingTape) -> bool {
        let mut left = (1..).map_while(|k| tape.at(-k));
        let word = left.find(|c| c.constructed || !self.is_gate_word(self.cell_identity(c)));
        let Some(word) = word else {
            return std::ptr::eq(tape, self.cx.line_tape)
                && self.cx.open.last().is_some_and(|o| o.element);
        };
        let id = self.cell_identity(word);
        // SAFETY: a cell on the tape holds a dyad from the store.
        let written = unsafe {
            self.identity_head(id).is_some_and(|t| {
                crate::identities::meta::is_record_type(t)
                    && !crate::identities::meta::written_parse_of(t).is_null()
            })
        };
        !word.constructed && written && !self.reads_left(id)
    }

    /// [`Self::parse_next`] as the cell, its facts with it.
    pub(super) fn next_cell(&mut self) -> Option<Result<Cell, ParseError>> {
        loop {
            // What the last segment yielded, its expression and the prose
            // lifted out of it, goes out first.
            if let Some(item) = self.cx.queued.pop_front() {
                self.pend_line(item.value(self.types));
                return Some(Ok(item));
            }
            self.skip_whitespace();
            let bare_branch = self.in_bare_branch();
            // A held line kept whole where it is written is built from what it kept.
            let ended = self.cx.pos >= self.cx.source.len()
                || self.at_close()
                || (bare_branch && self.at_branch_end());
            if ended && self.cx.kept.is_none() {
                return None;
            }
            self.note_cuts();
            let mut tape = ParsingTape::new();
            let own = self.cx.open.last().is_some_and(|o| o.own_lines());
            (tape.segment.line, tape.segment.part) = (own, !own);
            // A line is where a part of it that waits for the run is taken up: what reaches
            // here waits for nothing that runs it later. A line of an argument list, a `[…]` or a
            // quote is a part of the line that takes it, which waits in its place.
            let refused = |e: ParseError| if own { e.refused_now() } else { e };
            // The line's own tape from before its first word is lexed, since a word may be built
            // as it is lexed; a line read inside it puts back the tape it found.
            let outer = std::mem::replace(&mut self.cx.line_tape, std::ptr::from_ref(&tape));
            let built = self
                .start_from_kept(&mut tape)
                .and_then(|()| self.lex_segment(&mut tape))
                .and_then(|boundary| self.construct_segment(&mut tape).map(|b| (boundary, b)));
            self.cx.line_tape = outer;
            let (boundary, Built { items, before, after }) = match built {
                Ok(built) => built,
                Err(e) => return Some(Err(refused(e))),
            };
            // The `,` is consumed once the segment before it is constructed; a
            // `,` where nothing stands is purely for the reader.
            if matches!(boundary, Boundary::Comma) && !bare_branch {
                self.consume_separator();
            }
            if items.is_empty() {
                // A line its constructors took whole runs nothing.
                self.cx.open.last_mut().expect("a line is read in an open scope").runs.clear();
            }
            if items.len() > 1 {
                self.cx.pos = items[1].1;
                return Some(Err(self.leftover_error(items[0].0.value(self.types)).refused_now()));
            }
            if let Some(&(item, _)) = items.first() {
                // SAFETY: `item` is a reduced dyad just constructed.
                unsafe { self.fill_if_sibling_write(item.value(self.types)) };
            }
            let open = self.cx.open.last_mut().expect("a line is read in an open scope");
            let handed = std::mem::take(&mut open.prose);
            // SAFETY: a lifted comment cell holds a node from the store.
            let prose = |d: DyadPtr| unsafe { Cell::built(d) };
            self.cx.queued.extend(before.into_iter().map(prose));
            self.cx.queued.extend(items.into_iter().map(|(item, _)| item));
            self.cx.queued.extend(handed.into_iter().chain(after).map(prose));
        }
    }

    /// Where parse order is run order the line `item` is pending: it runs when the pass needs a
    /// value, or when its scope or the call that takes it runs. A loop's condition runs on every
    /// pass instead.
    pub(super) fn pend_line(&mut self, item: DyadPtr) {
        if self.cx.runtime_depth == 0 && !self.cx.each_pass {
            let open = self.cx.open.last_mut().expect("the root scope is open");
            open.unrun.push(UnrunLine::new(item, open.lines));
        }
    }

    /// The bracket to the right of `id`, read and handed to `build` with `id`: what a function
    /// value's call and a record type's derived constructor share (›`X (…)` is one spelling, and
    /// X's constructor decides what the bracket is‹ [[R270]]); without a `(` directly ahead the
    /// identity stands as its own value.
    pub(crate) fn construct_application(
        &mut self,
        id: DyadPtr,
        tape: &mut ParsingTape,
        build: unsafe fn(&mut Self, DyadPtr, &[DyadPtr]) -> Result<DyadPtr, ParseError>,
    ) -> Result<Constructed, ParseError> {
        // A type still being defined has no record yet: its name stands as itself, the
        // bracket to its right not in reach.
        // SAFETY: `id` is a reduced dyad from the store.
        let unfinished = unsafe {
            let node = self.types.through(id);
            dyad::ty(node) == self.types.type_ && dyad::head(node).is_null()
        };
        if unfinished {
            return Ok(Constructed::Decline);
        }
        // The bracket, lexed on demand: application runs at discovery.
        if let Some(scope) =
            self.read_arguments(tape, 1, Some(id))?.filter(|c| c.is_bracket()).map(|c| c.node())
        {
            // SAFETY: `scope` is the bracket's node from the store.
            let args = unsafe { self.args_of(scope) };
            let cell = *tape.at(0).expect("the callee's own cell");
            // A call of the function the pass knows a place holds now is still a call through the
            // place (›A call is a use of every outer name the callee's body reads‹ [[R71]]).
            let place = cell.binding(self.types);
            // SAFETY: `place` is null or the binding the cell was read through.
            let signed = unsafe { crate::identities::fn_mod::place_signature(self.types, place) };
            if place != id && signed.is_some() {
                // SAFETY: as above.
                unsafe { self.check_call_reads(place) }?;
            }
            let listed = args.len();
            // SAFETY: `id` is the resolved callee, a reduced dyad.
            let args = unsafe { self.with_receiver(id, &cell, args) }?;
            // SAFETY: `id` is the resolved callee.
            let called = unsafe { self.types.through(id) };
            let call = in_use::Calls {
                callee: if place != id && signed.is_some() { place } else { called },
                name: cell.spelling(),
                at: cell.start,
                receives: args.len() > listed,
            };
            // SAFETY: the callee and `args` are reduced dyads.
            let uses = unsafe { self.refuse_ended(&call, &args) }?;
            // A call for a type runs where it is built, so what stands before it runs first.
            // SAFETY: `id` is the resolved callee.
            if self.in_pass_order() && unsafe { self.returns_type(id) } {
                self.run_first(tape, cell.start)?;
            }
            let around = self.kept.about_to_call(uses);
            // SAFETY: `id` is the resolved callee and `args` reduced dyads.
            let node = unsafe { build(self, id, &args) };
            self.kept.about_to_call(around);
            tape.remove(1);
            tape.place(node?);
            return Ok(Constructed::Gave);
        }
        Ok(Constructed::Decline)
    }

    /// The scope's expressions in order (prose and teardown structure aside),
    /// a single expression standing alone as itself, an empty `()` as none
    /// (DESIGN ›A function's surface‹).
    ///
    /// # Safety
    /// `scope` must be a node from the store.
    pub(crate) unsafe fn args_of(&mut self, scope: DyadPtr) -> Vec<DyadPtr> {
        if dyad::ty(scope) != self.types.scope {
            return vec![scope];
        }
        let Some(items) = crate::identities::scope::exprs_of(scope) else {
            return vec![scope];
        };
        self.rt.note_lines_read(scope);
        items.iter().copied().filter(|&e| self.is_value_line(e)).collect()
    }

    /// Whether `e`, a line of a bracket, is one of the values [`Self::args_of`] hands on: no
    /// prose and no `defer`.
    ///
    /// # Safety
    /// `e` must be a dyad from the store.
    pub(super) unsafe fn is_value_line(&self, e: DyadPtr) -> bool {
        let ty = dyad::ty(e);
        !crate::identities::numtype::is_comment_type(ty) && ty != self.types.defer_
    }

    /// What the conversion `T (…)` converts: the bracket's lines, as [`Self::args_of`] gives
    /// them, but where the bracket holds only a `?` written in place of code, or only a bracket
    /// that does, that line, still code, which lands in `T` as it lands wherever a place says its
    /// type (›`undefined`, `?`, `@void` and `native`‹ [[R135]]). The conversion stands as the
    /// line, as `T (4)` stands as the number, never as a bracket, whose lines a later parse would
    /// take.
    ///
    /// # Safety
    /// `bracket` must be a node from the store.
    pub(crate) unsafe fn converted_of(&mut self, bracket: DyadPtr) -> Vec<DyadPtr> {
        match crate::identities::unwritten::line_of(self.types, bracket) {
            Some(line) => vec![line],
            None => self.args_of(bracket),
        }
    }

    /// `id`'s constructor over a fresh single-token tape, for a construct
    /// invoked from inside another constructor. `Ok(None)` when `id` has no
    /// constructor or it declined.
    pub(super) fn construct_leaf(
        &mut self,
        id: DyadPtr,
        start: usize,
        len: usize,
    ) -> Result<Option<DyadPtr>, ParseError> {
        // SAFETY: `self.cx.source` outlives the parse; `id` came from the index.
        self.construct_alone(id, unsafe { Cell::lexed(id, self.cx.source, start, len) })
    }

    /// `id`'s constructor over a fresh tape that holds only `cell`, as [`Self::construct_leaf`]
    /// runs it.
    fn construct_alone(&mut self, id: DyadPtr, cell: Cell) -> Result<Option<DyadPtr>, ParseError> {
        let Some(construct) = self.construct_of(id) else {
            return Ok(None);
        };
        let mut tape = ParsingTape::new();
        tape.push(cell);
        Ok(self.constructed_cell(construct, id, &mut tape)?.map(|c| c.value(self.types)))
    }

    /// The node of `cell`, a word lexed on its own: one its own parse in Rust makes from its text
    /// alone, a quote, a comment or a plain number, is that node; any other is what it lexed to.
    fn word_node(&mut self, cell: Cell) -> Result<DyadPtr, ParseError> {
        use crate::identities::meta;
        let (id, binding) = (cell.identity(self.types), cell.binding(self.types));
        // SAFETY: a lexed cell's identity and binding are null or dyads from the store; `kind_of`
        // turns away an identity that carries no record.
        let from_text = unsafe {
            let literal = || {
                !binding.is_null()
                    && Binding::read(binding).pattern
                    && meta::kind_of(id).is_some()
                    && meta::parse_rank_of(id) == meta::prec::LITERAL
                    && meta::written_parse_of(id).is_null()
            };
            meta::extent_reader(id).is_some() || literal()
        };
        let node = if from_text { self.construct_alone(id, cell)? } else { None };
        Ok(node.unwrap_or_else(|| cell.node()))
    }

    /// `id`'s constructor over the bracket a reader already read after `id`'s spelling, on a fresh
    /// tape of the two: `cell` holds `id` as written, `start` and `len` its spelling. `Ok(None)`
    /// where `id` has no constructor or it declined.
    pub(super) fn construct_applied(
        &mut self,
        id: DyadPtr,
        cell: DyadPtr,
        (start, len): (usize, usize),
        bracket: Cell,
    ) -> Result<Option<Cell>, ParseError> {
        let Some(construct) = self.ctor_of(id) else {
            return Ok(None);
        };
        let mut tape = ParsingTape::new();
        // SAFETY: `self.cx.source` outlives the parse; `cell` is a dyad from the store.
        tape.push(unsafe { Cell::lexed(cell, self.cx.source, start, len) });
        let own = tape.mark();
        tape.push(bracket);
        tape.restore(own);
        self.constructed_cell(construct, id, &mut tape)
    }

    /// The cell `construct` leaves at `tape`'s center, with the facts it gave the cell; `Ok(None)`
    /// where it declined.
    fn constructed_cell(
        &mut self,
        construct: ConstructFn,
        id: DyadPtr,
        tape: &mut ParsingTape,
    ) -> Result<Option<Cell>, ParseError> {
        match construct(self, id, tape)? {
            Constructed::Placed | Constructed::Gave => {
                Ok(tape.cell(0).filter(|c| c.constructed).copied())
            }
            Constructed::Decline => Ok(None),
        }
    }

    /// Decoded from the constructor-slot leaf: dispatch flows through the
    /// graph, no table anywhere. `None` for an undefined constructor.
    fn construct_of(&self, id: DyadPtr) -> Option<ConstructFn> {
        // SAFETY: a constructor leaf is minted from a `ConstructFn` under `seed-parse`, checked before the transmute.
        unsafe {
            let leaf = crate::identities::meta::constructor_of(id);
            if leaf.is_null() {
                return None;
            }
            if crate::identities::meta::is_function(leaf) {
                return self.parse_runs(leaf).then_some(logos_constructor);
            }
            // A leaf under another convention would be jumped to with the wrong signature.
            assert_eq!(
                crate::identities::callable::convention_of(leaf),
                self.types.conv_seed_parse,
                "a constructor leaf must carry the seed-parse convention"
            );
            let entry = crate::identities::callable::entry_of(leaf);
            Some(std::mem::transmute::<usize, ConstructFn>(entry))
        }
    }

    /// An appearance of X runs X's constructor field (DESIGN ›The constructor
    /// is a field‹): the function takes the tape by value, its handle, so the
    /// argument is the driver's own tape; a run error is `ConstructorFailed`.
    ///
    /// # Safety
    /// `f` must be a `fn` node and `owner` a type node, both from the store;
    /// the tape's cells must hold dyads from the store.
    pub(crate) unsafe fn run_logos_ctor(
        &mut self,
        f: DyadPtr,
        owner: DyadPtr,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        use crate::identities::this::{empty_node, fresh_node};
        // `type`, whose `parse` a start file may write, starts from a new type, as
        // `tape[0].type = type` makes one.
        // SAFETY: `owner` is the type whose slot holds `f`: `type`, or a record type.
        let this = unsafe {
            fresh_node(self.rt.store, self.types, owner)
                .unwrap_or_else(|| empty_node(self.rt.store, owner))
        };
        // SAFETY: as this function's own contract; the node was just built.
        unsafe { self.run_logos_body(f, this, Some(this), tape) }
    }

    /// What the operation `written`, written in Logos, has the seed do around its parse, where
    /// both its operands stand built: over an `and` or `or` group it applies to each member and
    /// the results join (›A conjecture states a boolean, and calling it yields the other side of a
    /// fact‹ [[R31]]). `native`, the version it replaced, builds the step of a pointer to its left,
    /// and an `==` or `!=` whose sides are no pair of numbers (stand-in for #462). `None` where its
    /// own parse runs.
    fn around_written(
        &mut self,
        written: DyadPtr,
        native: DyadPtr,
        tape: &mut ParsingTape,
    ) -> Result<Option<Constructed>, ParseError> {
        use crate::identities::{group, operand_of, Operand};
        let types = self.types;
        let equality = native == types.eq || native == types.ne;
        // `== ?` asks nothing of its other side's type.
        let unknown = equality && [-1, 1].into_iter().any(|k| self.is_unknown_at(tape, k));
        let sides = if unknown {
            None
        } else {
            self.side_at(tape, -1)?;
            // Its parse reads the left side's type first, which in a body waits for the run where
            // that side's type is known only then, before the right side is built.
            if !self.in_pass_order() {
                self.read_tape(tape, -1, TapeRead::Type)?;
            }
            self.side_at(tape, 1)?;
            self.operand_now(tape, -1).zip(self.operand_now(tape, 1))
        };
        let native_takes = match sides {
            None => unknown,
            Some(sides) if equality => !self.compares_numbers(tape, sides),
            // SAFETY: a built cell holds a reduced dyad from the store.
            Some((l, _)) => matches!(unsafe { operand_of(types, l) }, Operand::Pointer(_)),
        };
        if native_takes {
            let construct = self.construct_of(native).expect("a native version has a constructor");
            return construct(self, native, tape).map(Some);
        }
        let Some((l, r)) = sides else {
            return Ok(None);
        };
        for (k, side) in [(-1, l), (1, r)] {
            // SAFETY: as above.
            let Some((connective, a, b)) = (unsafe { group::members(types, side) }) else {
                continue;
            };
            let none = std::ptr::null_mut();
            let (a, _) =
                self.over_member(logos_constructor, written, tape, -1..=1, k, (a, none))?;
            let (b, _) =
                self.over_member(logos_constructor, written, tape, -1..=1, k, (b, none))?;
            let joined = group::join(self.rt.store, types, connective, a, b)?;
            tape.reduce_here(joined);
            return Ok(Some(Constructed::Placed));
        }
        Ok(None)
    }

    /// Whether `l` and `r`, the sides of the `==` or `!=` at the center of `tape`, are numbers, or
    /// groups, whose members are asked one by one; two sides that each stand for a node compare the
    /// nodes, whatever they give (›Reading a path runs nothing‹ [[R273]]).
    fn compares_numbers(&mut self, tape: &ParsingTape, (l, r): (DyadPtr, DyadPtr)) -> bool {
        use crate::identities::{group, operand_of, rational, Operand};
        let types = self.types;
        let mut nodes = true;
        for (k, side) in [(-1, l), (1, r)] {
            // SAFETY: a built cell holds a reduced dyad from the store.
            let number = unsafe {
                matches!(operand_of(types, side), Operand::Concrete(_) | Operand::Literal)
                    || rational::is_rational_value(types, side)
                    || group::members(types, side).is_some()
            };
            if !number {
                return false;
            }
            nodes &= tape.at(k).copied().is_some_and(|cell| self.node_side(&cell, side).is_some());
        }
        !nodes
    }

    /// `x is c` where `x` is a group: what `c` builds asked of each member, the answers joined
    /// (›`and`/`or` on non-booleans build a group; every operator on a group applies to each
    /// member‹ [[R37]]). `None` where no group stands left of an unbuilt `is`.
    fn asked_of_each(
        &mut self,
        construct: ConstructFn,
        id: DyadPtr,
        tape: &mut ParsingTape,
    ) -> Result<Option<Constructed>, ParseError> {
        use crate::identities::{gate, group};
        if !gate::asked_by_is(self, tape) {
            return Ok(None);
        }
        self.take_held(tape, -2)?;
        let Some(value) = self.operand_now(tape, -2) else {
            return Ok(None);
        };
        // SAFETY: a built cell holds a reduced dyad from the store.
        let Some((connective, a, b)) = (unsafe { group::members(self.types, value) }) else {
            return Ok(None);
        };
        // Each member's own node where the pass ran the group, which an attribute asks of.
        let ran = tape.at(-2).map_or(std::ptr::null_mut(), |c| c.ran);
        // SAFETY: a cell's `ran` is null or a reduced dyad from the store.
        let ran = (!ran.is_null()).then(|| unsafe { group::members(self.types, ran) }).flatten();
        let ran = ran.map_or([std::ptr::null_mut(); 2], |(_, a, b)| [a, b]);
        let mut asked = [a, b];
        for (member, ran) in asked.iter_mut().zip(ran) {
            let (built, standing) =
                self.over_member(construct, id, tape, -2..=0, -2, (*member, ran))?;
            // A word that took no `is` asked nothing, as over one value.
            if standing > 1 {
                let right = tape.at(0).map_or(self.cx.pos, |c| c.start);
                return Err(self.fail_at(right, ParseError::IsNotTaken));
            }
            *member = built;
        }
        let joined = group::join(self.rt.store, self.types, connective, asked[0], asked[1])?;
        tape.reduce_left(2, joined);
        Ok(Some(Constructed::Placed))
    }

    /// What the operand at `k` gives as an infix reads it, a name its binding, read without the
    /// checks the read makes; `None` where no operand stands there.
    fn operand_now(&self, tape: &ParsingTape, k: isize) -> Option<DyadPtr> {
        let cell = tape.at(k)?;
        if cell.constructed {
            return Some(cell.value(self.types));
        }
        if !self.is_operand_cell(cell) || cell.is_fresh(self.types) {
            return None;
        }
        let binding = cell.binding(self.types);
        Some(if binding.is_null() { self.cell_identity(cell) } else { binding })
    }

    /// The node `construct` builds for `id` over the cells `window` of `tape` around the center,
    /// the one at `k` replaced by `member`, one member of a group there with the node the pass ran
    /// for it or null ([`Cell::ran`]), and how many of the window's cells stand after it, its own
    /// among them.
    fn over_member(
        &mut self,
        construct: ConstructFn,
        id: DyadPtr,
        tape: &mut ParsingTape,
        window: std::ops::RangeInclusive<isize>,
        k: isize,
        (member, ran): (DyadPtr, DyadPtr),
    ) -> Result<(DyadPtr, usize), ParseError> {
        // The window is cut off from its line, so what stands before it runs first here, where
        // a parse written in Logos over the window would need it to: stand-in for #670.
        let mut ran_before = None;
        if self.is_logos_ctor(self.gated_type_parts(id).0) {
            let from = tape.at(*window.start()).map_or(self.cx.pos, |c| c.start);
            if let super::operands::Before::Ran = self.ran_first(tape, from)? {
                ran_before = Some(from);
            }
        }
        let mut over = ParsingTape::new();
        let center = -*window.start();
        for i in window {
            let mut cell = *tape.at(i).expect("an operation stands between its operands");
            if i == k {
                cell.over(member);
                cell.ran = ran;
            }
            over.push(cell);
        }
        over.set_cursor(center as usize);
        let start = over.at(0).map_or(self.cx.pos, |c| c.start);
        // What runs in the node built here runs in the one `tape`'s cell becomes, which the line
        // notes once that is built.
        let runs = self.cx.open.last().map(|o| o.runs.clone());
        // The member stands where the group did, so what the line noted there is not noted here,
        // nor what stands before the window once that ran first.
        let from = tape.at(k).map_or(usize::MAX, |c| c.start);
        let to = tape.at(k + 1).map_or(usize::MAX, |c| c.start);
        let window_from = ran_before.unwrap_or(0);
        if let Some(open) = self.cx.open.last_mut() {
            open.runs.retain(|&s| s >= window_from && !(from <= s && s < to));
        }
        self.run_ctor(construct, id, &mut over, self.cx.discovering)?;
        if let (Some(runs), Some(open)) = (runs, self.cx.open.last_mut()) {
            open.runs = runs;
        }
        match over.at(0) {
            Some(c) if c.constructed => Ok((c.value(self.types), over.len())),
            _ => {
                self.cx.pos = start;
                Err(ParseError::CellLeftUnconstructed(Box::new(
                    tape.spelling(0).unwrap_or("").to_string(),
                )))
            }
        }
    }

    /// A `parse` body run over the tape with `this` as its node, `tape[0]`, and `fresh` the new
    /// node its call builds, if any; what of the line runs before the call keeps the line's own.
    ///
    /// # Safety
    /// `f` must be a `parse` slot's `fn`, over its node and its `tape`, and `this` a node from the
    /// store; the tape's cells must hold dyads from the store.
    unsafe fn run_logos_body(
        &mut self,
        f: DyadPtr,
        this: DyadPtr,
        fresh: Option<DyadPtr>,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        // A constructor runs now, by nature, so what stands before it runs first, but its left
        // operand, which it reads as written (›How a Logos constructor builds its node‹ [[R362]]).
        let from = tape.at(-1).or(tape.at(0)).map_or(self.cx.pos, |c| c.start);
        self.run_first(tape, from)?;
        let word = tape.at(0).and_then(|c| self.word_at(c));
        // Its run is a call here: a use of every outer name its body reads.
        if let Err(e) = self.check_reads_now(f) {
            return Err(self.fail_at(word.unwrap_or(self.cx.pos), e));
        }
        let handle = self.scalar_value(
            crate::identities::numtype::NumType::U64,
            tape as *mut ParsingTape as usize as i64,
        );
        let this_arg =
            self.scalar_value(crate::identities::numtype::NumType::U64, this as usize as i64);
        let call = build_call(self.rt.store, f, &[this_arg, handle]);
        // A `parse` gives `void!`, whose value lands in `given` (›Target: a constructor returns
        // `void!`, so a user's syntax error is a recoverable value‹ [[R142]]).
        // SAFETY: `f` is a `fn` node, its signature written.
        let output = unsafe { *(dyad::value(f) as *const DyadPtr).add(super::FN_OUTPUT) };
        // SAFETY: `output` is a type node from the store.
        let fallible = unsafe { crate::identities::union::void_value_of(self.types, output) };
        let width = fallible.map_or(0, |_| {
            // SAFETY: as above; `void!` is a union, laid out.
            unsafe { crate::identities::meta::size_bytes_of(output) as usize }
        });
        let mut given = vec![0u64; width.div_ceil(8)];
        let own = tape.handle_at(0);
        let outer_word = std::mem::replace(&mut self.cx.word, word);
        // Inside the call, `caller.scope` reads the pass's position.
        let outer = self.rt.enter_constructor(tape);
        let outer_fresh = self.rt.set_fresh_this(fresh);
        let outer_written = self.rt.swap_written_lines(Vec::new());
        self.tape_hosts
            .push(super::Handed { outer: self.outer.len(), frames: self.rt.frame_depth() });
        // SAFETY: `call` was just built into the store; the tape and the store are reached only
        // through the natives until `run` returns; `given` holds a value of `output`.
        let out = unsafe {
            match fallible {
                Some(_) => self.run_on_pass_into(f, call, given.as_mut_ptr().cast()),
                None => self.run_on_pass(call),
            }
        };
        self.tape_hosts.pop();
        let written = self.rt.swap_written_lines(outer_written);
        let inner_fresh = self.rt.restore_fresh_this(outer_fresh);
        self.rt.leave_constructor(outer);
        self.cx.word = outer_word;
        // The tape lives for the call alone: once it returns, the handle names none, so the
        // store keeps no address of the parser's stack.
        // SAFETY: `handle` is the `u64` node just built, its value eight bytes.
        unsafe { std::ptr::write_unaligned(crate::dyad::value(handle) as *mut u64, 0) };
        let ended = match out {
            Err(crate::run::RunError::OnTape(e)) => Err(*e),
            out => {
                // A report stands at the parser's position: what has no place of its own, at the word.
                let end = self.cx.pos;
                self.cx.pos = word.unwrap_or(end);
                let ended = match out {
                    // SAFETY: `given` holds the `void!` the call gave.
                    Ok(_) if fallible.is_some() => unsafe {
                        self.read_given(output, given.as_ptr().cast())
                    },
                    Ok(_) => Ok(Constructed::Placed),
                    Err(crate::run::RunError::Parse(e)) => Err(*e),
                    Err(e) => Err(failed(&e)),
                };
                let settled = ended.and_then(|constructed| {
                    // SAFETY: the tape's cells hold dyads from the store.
                    if unsafe { self.wrote_untaken(tape, own, &written) } {
                        return Err(ParseError::LineOfUntakenBracket);
                    }
                    if let Some(fresh) = inner_fresh {
                        // SAFETY: the parse that stamped `fresh` has just returned.
                        unsafe { self.settle_type(fresh) }?;
                    }
                    Ok(constructed)
                });
                if settled.is_ok() {
                    self.cx.pos = end;
                }
                settled
            }
        };
        if let (Err(_), Some(fresh)) = (&ended, inner_fresh) {
            // SAFETY: the fresh node is a dyad from the store.
            unsafe { fresh.give_up(self.types) };
        }
        ended
    }

    /// Where the word `cell` stands in the text being parsed: where it was lexed, or, for a cell
    /// written into the tape or built at run, which has no place in that text, where the word
    /// whose parse runs around it stands.
    pub(super) fn word_at(&self, cell: &Cell) -> Option<usize> {
        cell.span_in(self.cx.source).map(|(start, _)| start).or(self.cx.word)
    }

    /// Whether a line in `written` is a line of a bracket still on the tape, but in the parse's
    /// own cell `own`: a bracket the parse wrote into and did not take (›Fields start writable by
    /// the type's own code‹ [[R126]]).
    ///
    /// # Safety
    /// The tape's cells must hold null or dyads from the store.
    unsafe fn wrote_untaken(
        &self,
        tape: &ParsingTape,
        own: Option<usize>,
        written: &[DyadPtr],
    ) -> bool {
        let types = self.types;
        !written.is_empty()
            && tape.iter().filter(|&(n, _)| Some(n) != own).any(|(_, c)| {
                let node = if c.node().is_null() { c.node() } else { self.rt.through(c.node()) };
                let bracket = !node.is_null()
                    && (dyad::ty(node) == types.scope || dyad::ty(node) == types.square_brackets);
                let lines = if bracket { crate::identities::scope::exprs_of(node) } else { None };
                lines.is_some_and(|lines| lines.iter().any(|l| written.contains(l)))
            })
    }

    /// The `void!` a `parse` gave at `at`: its error, the diagnostic the driver records, shown as
    /// a raise nobody handles is, then ended as error.logos's `hops`.
    ///
    /// # Safety
    /// `at` must hold a value of `fallible`, a `void!`.
    unsafe fn read_given(
        &mut self,
        fallible: DyadPtr,
        at: *const u8,
    ) -> Result<Constructed, ParseError> {
        use crate::identities::{error, union};
        let types = self.types;
        let (_, err) = union::fallible_members(types, fallible).expect("a `void!` is a `T!`");
        let held = union::held_member(fallible, at);
        let Some((_, room)) = held.filter(|&(m, _)| m == err) else {
            return Ok(Constructed::Placed);
        };
        let value = std::ptr::read_unaligned(room as *const i64);
        let shown: Result<_, crate::run::RunError> = self.hosted(|rt| {
            let shown = error::handed_on(rt, value as DyadPtr);
            crate::identities::drop_model::end_of_type(rt, types.error.get().value, value)?;
            shown
        });
        Err(failed(&shown.unwrap_or_else(|e| e)))
    }

    /// A Logos constructor's read past the frontier: the driver lexes on, as for a
    /// built-in reader (DESIGN ›The scope's constructor is the driver‹).
    ///
    /// # Safety
    /// `parser` must be the parser hosting the run, and `tape` the tape it handed the
    /// running constructor; both outlive the constructor's run, which is the only caller.
    unsafe fn lex_on(parser: *mut (), tape: *mut ParsingTape, k: isize) -> Result<(), ParseError> {
        // SAFETY: as this function's own contract.
        let (parser, tape) = unsafe { (&mut *(parser as *mut Self), &mut *tape) };
        parser.on_tape_host(|p| p.cell_at(tape, k).map(|_| ()))
    }

    /// Whether a cell a Logos constructor's tape holds unbuilt reads as built, as the Rust readers
    /// take it ([`Parser::reads_built`]).
    ///
    /// # Safety
    /// As `lex_on`.
    unsafe fn reads_built_host(parser: *mut (), cell: Cell) -> bool {
        // SAFETY: as this function's own contract.
        let parser = unsafe { &mut *(parser as *mut Self) };
        parser.on_tape_host(|p| p.reads_built(&cell))
    }

    /// A Logos constructor's `tape[k]`, `tape[k]:type` or `tape[k]:gives` ([`Parser::read_tape`]).
    ///
    /// # Safety
    /// As `lex_on`.
    unsafe fn read_tape_host(
        parser: *mut (),
        tape: *mut ParsingTape,
        k: isize,
        read: TapeRead,
    ) -> Result<i64, crate::run::RunError> {
        // SAFETY: as this function's own contract.
        let (parser, tape) = unsafe { (&mut *(parser as *mut Self), &mut *tape) };
        let node = parser.on_tape_host(|p| p.read_tape(tape, k, read));
        node.map(|d| d as i64).map_err(|e| crate::run::RunError::OnTape(Box::new(e)))
    }

    /// A node a Logos constructor places where a type is checked ([`Parser::read_to_land`]).
    ///
    /// # Safety
    /// As `lex_on`; `node` a reduced dyad from the store.
    unsafe fn read_to_land_host(
        parser: *mut (),
        node: DyadPtr,
    ) -> Result<DyadPtr, crate::run::RunError> {
        // SAFETY: as this function's own contract.
        let parser = unsafe { &mut *(parser as *mut Self) };
        let read = parser.on_tape_host(|p| p.read_to_land(node));
        read.map_err(|e| crate::run::RunError::Parse(Box::new(e)))
    }

    /// `f` in the sub-parse and the frame the running constructor's tape was handed out in: a
    /// read made while a line of the constructor is parsed as it runs reads the tape's source,
    /// not that line's, and a place of the tape's line, a local of the call it runs in, is read
    /// in that call's frame, not the constructor's.
    fn on_tape_host<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        match self.tape_hosts.last().copied() {
            Some(handed) => f(&mut *TapeHost::new(self, handed).parser),
            None => f(self),
        }
    }

    /// `f` over the runtime with this parser as its host: the lexer is attached, so a
    /// `lex «…»` inside what runs resolves against the scopes open now and the index (DESIGN
    /// ›Text is the quote‹), and what runs reaches the parser for a held `type (…)`, a
    /// constructor, a waiting line and a read of a constructor's tape. The parser reads neither
    /// while the runtime runs.
    pub(super) fn hosted<R>(&mut self, f: impl FnOnce(&mut crate::run::Runtime) -> R) -> R {
        let host = crate::run::Host {
            parser: (self as *mut Self).cast(),
            lex_on: Self::lex_on,
            reads_built: Self::reads_built_host,
            mint: Self::mint_host,
            construct: Self::construct_host,
            parse_waiting: Self::parse_waiting_host,
            read_tape: Self::read_tape_host,
            read_to_land: Self::read_to_land_host,
            construct_tape: Self::construct_tape_host,
            contents_key: Self::contents_key_host,
            empty_type: Self::empty_type_host,
            own_type: Self::own_type_host,
            word: Self::word_host,
            named: Self::named_host,
            fn_step: Self::fn_step_host,
            reaches: Self::reaches_host,
        };
        self.rt.hosting(&self.cx.scopes, self.trie, Some(host), f)
    }

    /// `node` run on the pass, hosted ([`Parser::hosted`]).
    ///
    /// # Safety
    /// `node` must be a valid dyad this parser built into its store.
    pub(super) unsafe fn run_on_pass(
        &mut self,
        node: DyadPtr,
    ) -> Result<i64, crate::run::RunError> {
        self.refuse_line_ends()?;
        // SAFETY: `node` is a valid dyad in the store (the caller's contract).
        self.hosted(|rt| unsafe { rt.run(node) })
    }

    /// [`Parser::run_on_pass`] for a line of a scope: the value it gives the scope, `None`
    /// where it goes on without one.
    ///
    /// # Safety
    /// As [`Parser::run_on_pass`].
    pub(super) unsafe fn run_line_on_pass(
        &mut self,
        node: DyadPtr,
    ) -> Result<Option<i64>, crate::run::RunError> {
        self.refuse_line_ends()?;
        // SAFETY: `node` is a valid dyad in the store (the caller's contract).
        self.hosted(|rt| unsafe { rt.run_line(node) })
    }

    /// [`Parser::run_on_pass`] for a call whose record result is copied into `dest`.
    ///
    /// # Safety
    /// `f` must be a `fn` node and `node` an application of it, both from the store;
    /// `dest` a place of the result's width.
    pub(super) unsafe fn run_on_pass_into(
        &mut self,
        f: DyadPtr,
        node: DyadPtr,
        dest: *mut u8,
    ) -> Result<i64, crate::run::RunError> {
        self.refuse_line_ends()?;
        // SAFETY: the caller's contract.
        self.hosted(|rt| unsafe { rt.apply_into(f, node, Some(dest)) })
    }

    /// The runtime's way back into the parser running it: build a held `type (…)`.
    ///
    /// # Safety
    /// `parser` is the `Parser` whose `run_on_pass` is on the stack, its runtime
    /// inside the run that reached `node`, a held type node; the runtime is not
    /// read through the run's own reference until this returns.
    unsafe fn mint_host(parser: *mut (), node: DyadPtr) -> Result<i64, crate::run::RunError> {
        let p = &mut *parser.cast::<Self>();
        p.construct_held_type(node).map(|ty| ty as i64)
    }

    /// The runtime's way back into the parser running it: the place a type body reaches in
    /// `type_mint` by its contents from the place `at`, the bracket in `cell` written where the
    /// tape's text is.
    ///
    /// # Safety
    /// As `mint_host`; `at` a place `type_mint` gave, `body` a dyad from the store.
    unsafe fn contents_key_host(
        parser: *mut (),
        at: u64,
        body: DyadPtr,
        cell: Option<Cell>,
    ) -> Result<u64, crate::run::RunError> {
        let p = &mut *parser.cast::<Self>();
        let written =
            cell.and_then(|cell| p.on_tape_host(|p| p.written_at(cell.span_in(p.cx.source)?.0)));
        p.body_key(at, body, written)
    }

    /// The runtime's way back into the parser running it: the new type a stamp makes over the
    /// bracket `body`.
    ///
    /// # Safety
    /// As `mint_host`; `body` a scope from the store.
    unsafe fn empty_type_host(
        parser: *mut (),
        body: DyadPtr,
    ) -> Result<DyadPtr, crate::run::RunError> {
        let p = &mut *parser.cast::<Self>();
        p.empty_type(body).map_err(|e| crate::run::RunError::Parse(Box::new(e)))
    }

    /// The runtime's way back into the parser running it: the node a stamp of `type` makes for
    /// the line in `cell` before the body right of it is read, read in the parse the running
    /// constructor's tape belongs to.
    ///
    /// # Safety
    /// As `mint_host`.
    unsafe fn own_type_host(parser: *mut (), cell: Cell) -> DyadPtr {
        let p = &mut *parser.cast::<Self>();
        p.on_tape_host(|p| p.line_own_type(cell))
    }

    /// The runtime's way back into the parser running it: the node of a word lexed on its own.
    ///
    /// # Safety
    /// As `mint_host`; `cell` lexed from a text that outlives this call.
    unsafe fn word_host(parser: *mut (), cell: Cell) -> Result<DyadPtr, crate::run::RunError> {
        let p = &mut *parser.cast::<Self>();
        p.word_node(cell).map_err(|e| crate::run::RunError::Parse(Box::new(e)))
    }

    /// The runtime's way back into the parser running it:
    /// [`crate::identities::type_mint::NAMED`], read in the parse the running constructor's tape
    /// belongs to.
    ///
    /// # Safety
    /// As `mint_host`; `found` a type node carrying a record.
    unsafe fn named_host(
        parser: *mut (),
        found: DyadPtr,
        cell: Cell,
    ) -> Result<DyadPtr, crate::run::RunError> {
        let p = &mut *parser.cast::<Self>();
        let named = p.on_tape_host(|p| p.named_line_type(found, cell));
        named.map_err(|e| crate::run::RunError::Parse(Box::new(e)))
    }

    /// The runtime's way back into the parser running it: what the running parse of `fn` leaves to
    /// Rust, done in the parse its tape belongs to.
    ///
    /// # Safety
    /// As `mint_host`; a tape of `step` the running constructor's, and its nodes from the store.
    unsafe fn fn_step_host(parser: *mut (), step: FnStep) -> Result<i64, crate::run::RunError> {
        let p = &mut *parser.cast::<Self>();
        let done = p.on_tape_host(|p| match step {
            FnStep::Head(tape) => p.fn_head(&mut *tape).map(i64::from),
            FnStep::Signature(tape) => p.fn_signature(&*tape).map(|signature| signature as i64),
            FnStep::Body { tape, signature } => p.fn_body(&mut *tape, signature).map(i64::from),
        });
        done.map_err(|e| crate::run::RunError::OnTape(Box::new(e)))
    }

    /// The runtime's way back into the parser running it: whether a line of the parse the running
    /// constructor's tape belongs to may read the place `node`.
    ///
    /// # Safety
    /// As `mint_host`; `node` a dyad from the store.
    unsafe fn reaches_host(parser: *mut (), node: DyadPtr) -> bool {
        let p = &mut *parser.cast::<Self>();
        p.on_tape_host(|p| p.check_capture(node).is_ok())
    }

    /// The runtime's way back into the parser running it: parse what waits for the run.
    ///
    /// # Safety
    /// As `mint_host`; `node` a node `identities::waiting` built.
    unsafe fn parse_waiting_host(
        parser: *mut (),
        node: DyadPtr,
        placed: bool,
        stood: &mut Vec<DyadPtr>,
    ) -> Result<i64, crate::run::RunError> {
        let p = &mut *parser.cast::<Self>();
        p.parse_waiting(node, placed, stood).map(|d| d as i64)
    }

    /// The runtime's way back into the parser running it: construct `ty` applied to `value`
    /// on a tape of their two cells, as the driver constructs a segment (DESIGN ›The
    /// scope's constructor is the driver‹).
    ///
    /// # Safety
    /// As `mint_host`; `ty` a type node and `value` a dyad from the store.
    unsafe fn construct_host(
        parser: *mut (),
        ty: DyadPtr,
        value: DyadPtr,
    ) -> Result<i64, crate::run::RunError> {
        let p = &mut *parser.cast::<Self>();
        let types = p.types;
        let bracket = dyad::ty(value) == types.scope || dyad::ty(value) == types.square_brackets;
        let builds = bracket
            && crate::identities::meta::is_record_type(ty)
            && !crate::identities::meta::bracket_builder_of(ty).is_null();
        let built = if builds {
            p.bracket_node(ty, value)
        } else {
            let mut head = Cell::built(ty);
            head.constructed = false;
            let mut arg = Cell::built(value);
            arg.bracket = bracket;
            p.construct_cells(vec![head, arg])
        };
        built.map(|d| d as i64).map_err(|e| crate::run::RunError::Parse(Box::new(e)))
    }

    fn construct_cells(&mut self, cells: Vec<Cell>) -> Result<DyadPtr, ParseError> {
        // These cells stand on no line: what they run, the node that asked for them runs.
        let depth = self.cx.open.len() - 1;
        let runs = std::mem::take(&mut self.cx.open[depth].runs);
        let built = self.construct_line(cells);
        if let Some(open) = self.cx.open.get_mut(depth) {
            open.runs = runs;
        }
        built.map(|c| c.value(self.types))
    }

    /// `cells` built as one line that ends after them, as the driver builds a segment: the one
    /// node they give, or the error a line giving none or more than one is.
    pub(super) fn construct_line(&mut self, cells: Vec<Cell>) -> Result<Cell, ParseError> {
        let mut tape = ParsingTape::new();
        for cell in cells {
            tape.push(cell);
        }
        tape.center = tape.head;
        tape.sealed = true;
        let built = self.construct_segment(&mut tape)?;
        let items = self.hand_to_line(built);
        self.one_of(items)
    }

    /// A Logos constructor's `tape.construct(from, to)` ([`Parser::construct_range`]).
    ///
    /// # Safety
    /// As `lex_on`.
    unsafe fn construct_tape_host(
        parser: *mut (),
        tape: *mut ParsingTape,
        from: isize,
        to: isize,
    ) -> Result<(), crate::run::RunError> {
        // SAFETY: as this function's own contract.
        let (parser, tape) = unsafe { (&mut *(parser as *mut Self), &mut *tape) };
        let built = parser.on_tape_host(|p| p.construct_range(tape, from, to));
        built.map_err(|e| crate::run::RunError::OnTape(Box::new(e)))
    }

    /// The nodes `from` up to, not including, `to` right of `tape`'s center, lexed already, built
    /// as one line that ends there, each by its own constructor; the one node they give stands
    /// at `from` (›A `tape[k]` read past the lexed frontier lexes on demand for every
    /// constructor‹ [[R231]]). They stand on the line being parsed, so what they run, it runs.
    pub(super) fn construct_range(
        &mut self,
        tape: &mut ParsingTape,
        from: isize,
        to: isize,
    ) -> Result<(), ParseError> {
        let cells: Vec<Cell> = (from..to).map_while(|k| tape.in_reach(k).copied()).collect();
        let taken = cells.len();
        let built = self.construct_line(cells)?;
        for _ in 1..taken {
            tape.remove(from + 1);
        }
        let placed = tape.set_cell(from, built);
        debug_assert!(placed, "a line of at least one node began at `from`");
        Ok(())
    }

    /// A square bracket taken into a place of a type of node values: the node of the run
    /// type that builds one, over the bracket; any other right side as it stands;
    /// stand-in for #462.
    ///
    /// # Safety
    /// `target` and `value` must be reduced dyads from the store.
    pub(crate) unsafe fn bracket_into(
        &mut self,
        target: DyadPtr,
        value: DyadPtr,
    ) -> Result<DyadPtr, ParseError> {
        use crate::identities::read::{read_kind, Read};
        let types = self.types;
        if dyad::ty(types.through(value)) != types.square_brackets {
            return Ok(value);
        }
        match read_kind(types, types.through(target)) {
            Read::Container(t)
                if crate::identities::meta::is_record_type(t)
                    && !crate::identities::meta::bracket_builder_of(t).is_null() =>
            {
                self.bracket_node(t, types.through(value))
            }
            _ => Ok(value),
        }
    }

    /// stand-in for #462
    ///
    /// # Safety
    /// `ty` must be a record type with a bracket builder installed and `bracket` a bracket
    /// node from the store.
    unsafe fn bracket_node(
        &mut self,
        ty: DyadPtr,
        bracket: DyadPtr,
    ) -> Result<DyadPtr, ParseError> {
        let builder = crate::identities::meta::bracket_builder_of(ty);
        let element = self.bracket_element_type(ty).ok_or(ParseError::BadDeclaredType)?;
        let mut head = Cell::built(builder);
        head.constructed = false;
        let mut arg = Cell::built(bracket);
        arg.bracket = true;
        self.construct_cells(vec![head, Cell::built(element), arg])
    }
}
