// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The lines a point where the parse needs a value stands inside: each bracket being read lends
//! the line it stands in, so the point runs what stands left of it there first, the outermost line
//! first (›The pass runs only as far as it must, in order, and never twice‹ [[R288]]).

use super::operands::Before;
use super::read_in_logos::WordOnLine;
use super::{ParseError, Parser, ParsingTape};

/// A line a bracket being read stands in.
pub(super) struct OuterLine<'a> {
    tape: LineTape,
    /// Where the bracket starts.
    at: usize,
    /// The index among the open scopes of the one the line stands in, and how many frames and
    /// what of a value made once were open there.
    depth: usize,
    frames: usize,
    once: (Option<usize>, usize),
    /// What the parse held of the line as the bracket opened.
    line_tape: *const ParsingTape,
    in_logos: Option<Box<WordOnLine<'a>>>,
    /// All that stands before the bracket on this line, and on those around it, has run.
    ran: bool,
}

enum LineTape {
    /// Lent by [`Parser::inside_line`], whose frame touches it again only once the line has left
    /// the list.
    Lent(*mut ParsingTape),
    /// The opener alone, where identities/scope.logos holds the line's own tape.
    Own(Box<ParsingTape>),
}

/// Takes the line [`Parser::inside_line`] lent off the list, by return or by unwinding, so the list
/// holds no tape its lender has again.
struct Lending<'p, 'a>(&'p mut Parser<'a>);

impl Drop for Lending<'_, '_> {
    fn drop(&mut self) {
        // None where the unwinding left a run of the list, which had taken it.
        if let Some(line) = self.0.cx.outer_lines.pop() {
            self.0.cx.in_logos = line.in_logos;
        }
    }
}

#[cfg(test)]
thread_local! {
    /// How many lines around a point [`Parser::run_outer_lines`] went to, on this thread, but for
    /// those of a held line, which is parsed each time it runs.
    pub(crate) static LINES_RUN: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl<'a> OuterLine<'a> {
    /// The line a scope identities/scope.logos reads stands on, as a point inside it left it.
    pub(super) fn left(self) -> Option<(ParsingTape, WordOnLine<'a>)> {
        match (self.tape, self.in_logos) {
            (LineTape::Own(tape), Some(word)) => Some((*tape, *word)),
            _ => None,
        }
    }
}

impl<'a> Parser<'a> {
    /// `read`, which reads the lines of the bracket at `tape`'s center: a point among them runs
    /// what stands before the bracket first.
    pub(crate) fn inside_line<T>(
        &mut self,
        tape: &mut ParsingTape,
        read: impl FnOnce(&mut Self) -> Result<T, ParseError>,
    ) -> Result<T, ParseError> {
        let Some(at) = tape.at(0).map(|c| c.start).filter(|_| self.runs_line_first()) else {
            return read(self);
        };
        let in_logos = self.cx.in_logos.take();
        let line_tape = self.cx.line_tape;
        self.push_line(LineTape::Lent(tape), at, line_tape, in_logos);
        let lending = Lending(self);
        read(&mut *lending.0)
    }

    /// The line `word` stands on opens a scope at `at`, which identities/scope.logos reads; `whole`
    /// where that line is no right side on another.
    pub(super) fn open_line(
        &mut self,
        tape: ParsingTape,
        at: usize,
        word: WordOnLine<'a>,
        whole: bool,
    ) {
        let tape = Box::new(tape);
        let held = std::ptr::from_ref(&*tape);
        let line_tape = if whole { held } else { self.cx.line_tape };
        self.push_line(LineTape::Own(tape), at, line_tape, Some(Box::new(word.on(held))));
    }

    fn push_line(
        &mut self,
        tape: LineTape,
        at: usize,
        line_tape: *const ParsingTape,
        in_logos: Option<Box<WordOnLine<'a>>>,
    ) {
        let cx = &mut self.cx;
        cx.outer_lines.push(OuterLine {
            tape,
            at,
            depth: cx.open.len() - 1,
            frames: cx.frames.len(),
            once: (cx.once_at, cx.once_open),
            line_tape,
            in_logos,
            ran: false,
        });
    }

    /// Whether a scope opened inside a line, what stands before it there not run yet, holds lines
    /// that have not run.
    pub(super) fn lines_wait_inside(&self) -> bool {
        let cx = &self.cx;
        let top = self.text_top();
        let line = cx.outer_lines.iter().rev().take_while(|l| !l.ran && l.depth >= top).last();
        line.is_some_and(|l| cx.open[l.depth + 1..].iter().any(|open| !open.unrun.is_empty()))
    }

    /// What stands before the bracket being read runs, on each line around it in the text read now,
    /// the outermost first, with the lines before that line: up to the first that holds something
    /// that runs and cannot run first, whose scope is given. Each line runs once: a later point
    /// starts from the first that has not run.
    pub(super) fn run_outer_lines(&mut self) -> Result<Before, ParseError> {
        let top = self.text_top();
        // The list is taken first, so a parse a run here makes finds nothing to run.
        let mut lines = std::mem::take(&mut self.cx.outer_lines);
        let from = lines.iter().rposition(|l| l.ran || l.depth < top).map_or(0, |i| i + 1);
        let mut ran = Ok(Before::Ran);
        for line in &mut lines[from..] {
            #[cfg(test)]
            LINES_RUN.set(LINES_RUN.get() + usize::from(self.held_line().is_none()));
            ran = self.run_outer_line(line);
            line.ran = matches!(ran, Ok(Before::Ran));
            if !line.ran {
                break;
            }
        }
        self.cx.outer_lines = lines;
        ran
    }

    fn run_outer_line(&mut self, line: &mut OuterLine<'a>) -> Result<Before, ParseError> {
        let cx = &mut self.cx;
        let (at, depth) = (line.at, line.depth);
        // The line is read as where the bracket opened: what is open inside it is set aside.
        let frames = cx.frames.split_off(line.frames);
        let once = std::mem::replace(&mut cx.once_at, line.once.0);
        let once_open = std::mem::replace(&mut cx.once_open, line.once.1);
        let line_tape = std::mem::replace(&mut cx.line_tape, line.line_tape);
        let in_logos = std::mem::replace(&mut cx.in_logos, line.in_logos.take());
        let pos = cx.pos;
        let mut own = None;
        let tape = match &mut line.tape {
            LineTape::Lent(tape) => *tape,
            LineTape::Own(tape) => {
                let tape = own.insert(std::mem::replace(tape, Box::new(ParsingTape::new())));
                std::ptr::from_mut(&mut **tape)
            }
        };
        // SAFETY: a lent tape is live until its line leaves the list, and the frame that lent it
        // touches it only then; the line's own is `own`, which nothing else reaches.
        let ran = self.run_line_before(unsafe { &mut *tape }, at, depth);
        let cx = &mut self.cx;
        cx.pos = pos;
        cx.frames.extend(frames);
        (cx.once_at, cx.once_open, cx.line_tape) = (once, once_open, line_tape);
        line.in_logos = std::mem::replace(&mut cx.in_logos, in_logos);
        if let Some(tape) = own {
            line.tape = LineTape::Own(tape);
        }
        ran
    }
}
