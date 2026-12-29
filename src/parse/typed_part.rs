// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The part of a segment that waits for the run where what is written there says its type, so that
//! only the part waits (›A type known only when the program runs still works; what needs it is
//! parsed when its line runs‹ [[R377]]).

use super::*;
use crate::identities::meta::{self, prec};

/// The text `start..end` of a segment, whose value is a `gives` whatever the run finds in it.
#[derive(Clone, Copy)]
pub(super) struct Part {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) gives: DyadPtr,
}

impl Parser<'_> {
    /// The smallest part of `tape`'s segment around `cells[own]`, which waits, that has a written
    /// type: a fact of a type, a call, a list after its type, what a number type takes, or a
    /// comparison. `until` is where the segment ends, once it is lexed there. Asked for a field's
    /// default alone, whose type every value's layout needs before it runs (›Two muts, and the
    /// storage partition‹ [[R129]]). The cursor stays.
    pub(super) fn typed_part(
        &mut self,
        tape: &ParsingTape,
        cells: &[Cell],
        own: usize,
        until: Option<usize>,
    ) -> Result<Option<Part>, ParseError> {
        if self.cx.each_value.is_none() {
            return Ok(None);
        }
        let pos = self.cx.pos;
        let mut part = self.part_around(cells, own, until.unwrap_or(self.cx.source.len()));
        if let Ok(Some(part)) = &mut part {
            // A built cell starts at its own word, not where its text does.
            let (from, _) = tape.segment.from.expect("a segment notes where it began");
            self.cx.pos = cells.iter().rfind(|c| c.start < part.start).map_or(from, Cell::end);
            self.skip_whitespace();
            part.start = self.cx.pos;
        }
        self.cx.pos = pos;
        part
    }

    fn part_around(
        &mut self,
        cells: &[Cell],
        own: usize,
        until: usize,
    ) -> Result<Option<Part>, ParseError> {
        if let Some(part) = self.fact_part(cells, own) {
            return Ok(Some(part));
        }
        if let Some(part) = self.called_part(cells, own)? {
            return Ok(Some(part));
        }
        if let Some(part) = self.listed_part(cells, own)? {
            return Ok(Some(part));
        }
        if let Some(part) = self.converted_part(cells, own, until)? {
            return Ok(Some(part));
        }
        self.compared_part(cells, own, until)
    }

    /// `f(d + 1)`, `v.m(d + 1)` or `T (d + 1)`: a call, from its first word, or the value a path to
    /// what it calls starts at, to its closing bracket.
    fn called_part(&mut self, cells: &[Cell], own: usize) -> Result<Option<Part>, ParseError> {
        let word = self.cell_identity(&cells[own]);
        self.cx.pos = cells[own].end();
        let (first, callee) = if word == self.types.dot_ {
            let Some(left) = own.checked_sub(1) else { return Ok(None) };
            let Some((start, len)) = self.lex_spelling() else { return Ok(None) };
            (left, self.member(&cells[left], &self.cx.source[start..start + len]))
        } else {
            (own, Some(word))
        };
        let gives = callee.and_then(|callee| self.call_gives(callee));
        let Some(gives) = gives.filter(|_| self.at_open()) else { return Ok(None) };
        self.skip_whitespace();
        self.cx.pos += 1;
        self.skip_bracket(self.types.open_)?;
        Ok(Some(Part { start: cells[first].start, end: self.cx.pos, gives }))
    }

    /// `c.size_bytes`, a number every type's own record holds, read from whatever type `c` gives,
    /// or `d:type`, a type whatever `d` holds.
    fn fact_part(&mut self, cells: &[Cell], own: usize) -> Option<Part> {
        let word = self.cell_identity(&cells[own]);
        let finds = word == self.types.finder_;
        let reads = finds || word == self.types.dot_;
        let of = cells[own.checked_sub(usize::from(reads))?];
        self.cx.pos = cells[own].end();
        if !finds && !self.gives_type_at_run(&of) {
            return None;
        }
        if !reads && !self.consume_token(self.types.dot_) {
            return None;
        }
        let (start, len) = self.lex_spelling()?;
        let end = start + len;
        let name = &self.cx.source[start..end];
        let gives = if finds {
            ["type", "gives"].contains(&name).then_some(self.types.type_)
        } else {
            let measure = meta::type_field(name).is_some_and(|(f, _)| f == meta::TypeField::U64);
            let u64 = crate::identities::numtype::NumType::U64 as usize;
            measure.then(|| self.types.numtypes[u64])
        };
        gives.map(|gives| Part { start: of.start, end, gives })
    }

    /// What `left.name` calls: a `pub` name of the file `left` is, or a `static` member of the
    /// type `left` is or gives.
    fn member(&self, left: &Cell, name: &str) -> Option<DyadPtr> {
        let types = self.types;
        let value = self.cell_identity(left);
        if let Some(found) = self.file_member(value, name) {
            // SAFETY: `found` is a binding dyad from the store.
            return found.ok().map(|found| unsafe { types.through(found) });
        }
        // SAFETY: a cell's identity is null or a dyad from the store, and so is what it gives.
        unsafe {
            let of = crate::identities::type_identity_of(types, value)
                .unwrap_or_else(|| crate::identities::read::output_type(types, value));
            let (member, _) = self.static_member_of(of, name).ok()??;
            Some(self.settled_type(types.through(member)))
        }
    }

    /// The type of what a call through `callee` gives, where it is written: the one after a
    /// function's `->`, or the record type that is called.
    fn call_gives(&self, callee: DyadPtr) -> Option<DyadPtr> {
        if self.is_logos_ctor(callee) || self.precedence_of_cell(callee) != prec::APPLY {
            return None;
        }
        // SAFETY: `callee` has a call's record, so it is a function, a place of one, or a type.
        let gives = unsafe {
            let record = crate::identities::gate::under(callee);
            match crate::identities::fn_mod::call_parts(self.types, callee) {
                Some((_, output)) => output,
                None if meta::run_body_of(record).is_null() => record,
                None => self.declared_output_type(record)?,
            }
        };
        self.written_type(gives)
    }

    /// `node`, where it is itself a type whose values say no more of their type.
    fn written_type(&self, node: DyadPtr) -> Option<DyadPtr> {
        let types = self.types;
        // SAFETY: `node` is a dyad from the store.
        let gives = unsafe { crate::identities::type_identity_of(types, node) };
        gives.filter(|&t| ![types.dyad_, types.type_, types.void_].contains(&t))
    }

    /// `vec T […]`: a type whose `parse` takes a type and then a list, which gives the type it
    /// makes without the list. The word that waits is that type or a `T` that read the list first,
    /// as a record does.
    fn listed_part(&mut self, cells: &[Cell], own: usize) -> Result<Option<Part>, ParseError> {
        let types = self.types;
        let word =
            |c: &Cell| if c.constructed { std::ptr::null_mut() } else { self.cell_identity(c) };
        let makes = |c: &Cell| self.takes_type(word(c)) && !self.is_delimiter(word(c));
        let of_type = |c: &Cell| {
            // SAFETY: a cell's identity is null or a dyad from the store.
            let is_type = unsafe { crate::identities::type_identity_of(types, word(c)) }.is_some();
            is_type || makes(c) || self.is_gate_word(word(c))
        };
        let from = cells[..=own].iter().rposition(|c| !of_type(c)).map_or(0, |k| k + 1);
        let Some(first) = (from..=own).find(|&k| makes(&cells[k])) else { return Ok(None) };
        let list = cells[own..].iter().position(|c| self.cell_identity(c) == types.open_sq_);
        let list = list.map_or(cells.len(), |k| own + k);
        self.cx.pos = cells[list - 1].end();
        if !self.consume_token(types.open_sq_) {
            return Ok(None);
        }
        self.skip_bracket(types.open_sq_)?;
        let end = self.cx.pos;
        let Ok(built) = self.construct_cells(cells[first..list].to_vec()) else { return Ok(None) };
        let gives = self.written_type(built);
        Ok(gives.map(|gives| Part { start: cells[first].start, end, gives }))
    }

    /// `i32 lossy d`: a number type and the value it takes, which waits.
    fn converted_part(
        &mut self,
        cells: &[Cell],
        own: usize,
        until: usize,
    ) -> Result<Option<Part>, ParseError> {
        let lossy = |c: &Cell| !c.constructed && self.cell_identity(c) == self.types.lossy;
        let Some(into) = cells[..own].iter().rposition(|c| !lossy(c)) else { return Ok(None) };
        let gives = self.cell_identity(&cells[into]);
        // An operation of the type itself, as `i32 is c`, converts nothing.
        let taken = !lossy(&cells[own]) && self.is_left_reader(self.cell_identity(&cells[own]));
        // SAFETY: a cell's identity is null or a dyad from the store.
        if taken || !unsafe { crate::identities::is_numtype_node(self.types, gives) } {
            return Ok(None);
        }
        let from = if lossy(&cells[own]) { cells[own].end() } else { cells[own].start };
        let (end, _) = self.stretch(from, until, prec::ONE_RANK, false)?;
        // SAFETY: a number type is a dyad from the store.
        let gives = unsafe { crate::identities::gate::under(gives) };
        Ok((end > from).then_some(Part { start: cells[into].start, end, gives }))
    }

    /// `d == 5`: a comparison, or the `not` over one, whose value is a `bool` whatever it compares.
    fn compared_part(
        &mut self,
        cells: &[Cell],
        own: usize,
        until: usize,
    ) -> Result<Option<Part>, ParseError> {
        for rank in [prec::COMPARE, prec::NOT] {
            let below = |c: &Cell| !c.constructed && self.built_below(self.cell_identity(c), rank);
            let from = cells[..own].iter().rposition(below).map_or(0, |k| k + 1);
            let first = &cells[from];
            if !first.constructed && self.is_gate_word(self.cell_identity(first)) {
                continue;
            }
            let left = cells[from..own]
                .iter()
                .any(|c| !c.constructed && self.gives_bool(self.cell_identity(c), rank));
            let (end, right) = self.stretch(cells[own].start, until, rank, true)?;
            if (left || right) && end > cells[own].start {
                let gives = self.types.bool_;
                return Ok(Some(Part { start: first.start, end, gives }));
            }
        }
        Ok(None)
    }

    /// Whether `id` is a word built after every word of parse_rank `rank`.
    fn built_below(&self, id: DyadPtr, rank: f64) -> bool {
        let own = self.precedence_of_cell(id);
        prec::INERT < own && own < rank
    }

    /// Whether `id` is an operation of parse_rank `rank` that gives a `bool`, one written in Logos
    /// as it declares.
    fn gives_bool(&self, id: DyadPtr, rank: f64) -> bool {
        self.ctor_of(id).is_some()
            && self.precedence_of_cell(id) == rank
            && (!self.is_logos_ctor(id)
                // SAFETY: a word whose constructor is written in Logos is a record type.
                || unsafe { self.declared_output_type(id) } == Some(self.types.bool_))
    }

    /// Where the words from `from` on that are built before any of a parse_rank below `rank` end,
    /// at `until` at the latest, each bracket read whole, and whether an operation of `rank` that
    /// gives a `bool` stands among them, before any word that reads the condition after it, as
    /// `if` does. `operand` says a value stands before `from`, so an operation there reads it.
    fn stretch(
        &mut self,
        from: usize,
        until: usize,
        rank: f64,
        mut operand: bool,
    ) -> Result<(usize, bool), ParseError> {
        let (mut end, mut compares, mut condition) = (from, false, false);
        self.cx.pos = from;
        loop {
            self.skip_whitespace();
            let at = self.cx.pos;
            if at >= until {
                break;
            }
            let token = self.token_at(at, true)?;
            let id = token.identity;
            let ends = operand && self.is_left_reader(id) && self.built_below(id, rank);
            if ends || self.boundary_of(id).is_some() {
                break;
            }
            self.cx.pos += token.matched;
            if self.is_opener(id) {
                self.skip_bracket(id)?;
            }
            if id != self.types.comment_ {
                end = self.cx.pos;
            }
            condition |= self.precedence_of_cell(id) == prec::READER;
            compares |= !condition && self.gives_bool(id, rank);
            operand = true;
        }
        Ok((end, compares))
    }
}
