// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! What Rust keeps beside a text that identities/scope.logos reads, for the words on it whose
//! `parse` is still Rust's: the scope each `(` opened, whose lines run before a point that needs
//! them, and the call that runs one such `parse` over the word and its neighbours (›An identity
//! whose work is still done in Rust is written in Logos and calls Rust over the C ABI‹ [[R410]]).

use super::*;
use crate::dyad;
use crate::run::RunError;

/// What identities/scope.logos asks of Rust.
#[derive(Clone, Copy)]
pub(crate) enum LogosStep {
    /// `scope` starts to read the listed text `number` at `byte`.
    Opens { scope: DyadPtr, number: u32, byte: u32 },
    /// The innermost scope has finished `line`.
    Line(DyadPtr),
    /// `scope` has read its last line.
    Ends(DyadPtr),
    /// `scope` is left, whether or not it read its last line.
    Leaves(DyadPtr),
    /// `word` has its turn.
    Word { word: DyadPtr, beside: *mut Beside },
    /// Whether this dyad is no place of type `type` or `dyad` that holds nothing yet, once the
    /// lines before it have run.
    Holds(DyadPtr),
    /// Whether this dyad, no type, is or gives a value whose type fills `parse`.
    Wakes(DyadPtr),
    /// What this dyad gives where it is a bracket whose value wakes a `parse`, else `void`.
    BracketWakes(DyadPtr),
}

const NO_SCOPE: ParseError = ParseError::Run(RunError::NoLogosScope);

/// How many words on each side of its own a `parse` is handed.
const SIDE: usize = 2;

/// `_beside` of identities/parse_tape.logos, field for field: the words beside the one whose turn
/// it is, the nearer first and a dyad of type `void` where none stands, and what its `parse` made of them.
#[repr(C)]
pub(crate) struct Beside {
    left: [DyadPtr; SIDE],
    right: [DyadPtr; SIDE],
    /// Where the text goes on after them, -1 where the line has been read to its end. The `parse`
    /// moves it past what it read there.
    byte: i64,
    node: DyadPtr,
    /// Whether the word still stands on the tape, and whether it is parsed.
    stands: u64,
    parsed: u64,
    took_left: u64,
    took_right: u64,
}

/// A text identities/scope.logos reads.
pub(super) struct LogosText<'a> {
    /// The parse of the text, `None` while a step of it runs; its scopes stand on those of the
    /// parse that runs the reader, so a word read there finds their names.
    cx: Option<Context<'a>>,
    number: u32,
    /// The scopes open in it, innermost last.
    open: Vec<LogosScope>,
    /// The byte its words are checked up to ([`Parser::check_words`]).
    checked: usize,
    /// Each node Rust built in it, and each scope read in it.
    built: HashMap<DyadPtr, BuiltCell>,
}

/// A cell of a [`LogosText`] as Rust left it, for the word or the line that takes it.
struct BuiltCell {
    cell: Cell,
    /// What the bracket it closed held back for the line it stands in, as [`Context`] has it: a word
    /// whose `parse` is written in Logos takes a bracket as data, so nothing of it is refused there.
    held_back: Vec<(DyadPtr, usize, ParseError)>,
    held_unknown: Vec<bodies::UnknownLine>,
}

impl From<Cell> for BuiltCell {
    fn from(cell: Cell) -> Self {
        BuiltCell { cell, held_back: Vec::new(), held_unknown: Vec::new() }
    }
}

/// An open scope of a [`LogosText`].
struct LogosScope {
    /// The dyad identities/scope.logos reads it into, and the scope node Rust keeps its lines in.
    scope: DyadPtr,
    block: DyadPtr,
    line: LogosLine,
    tail: Option<Cell>,
}

/// The line a [`LogosScope`] reads.
struct LogosLine {
    /// Where its text begins, and what the parse held back before it.
    from: usize,
    held: (usize, usize),
    /// Between which bytes the words stand that have not had their turn, by their identity: of
    /// several of one identity the driver picks the first, or the last where they group `right`.
    turns: HashMap<DyadPtr, (usize, usize)>,
}

impl LogosLine {
    fn new(cx: &Context, from: usize) -> Self {
        let held = (cx.held_back.len(), cx.held_unknown.len());
        LogosLine { from, held, turns: HashMap::new() }
    }
}

/// Drives the parse of the text at the top of [`Parser::logos_texts`] as a sub-parse of the reader's,
/// in the program's frame, where its lines run: the reader's frames are set aside, and put back by
/// return or by unwinding.
struct TextHost<'p, 'a> {
    parser: &'p mut Parser<'a>,
    text: Option<LogosText<'a>>,
    /// How many texts were being read around this one.
    around: usize,
    frames: crate::run::SetAside,
}

impl<'p, 'a> TextHost<'p, 'a> {
    /// `None` where no text is being read.
    fn new(parser: &'p mut Parser<'a>) -> Option<Self> {
        let mut text = parser.logos_texts.pop()?;
        let mut cx = text.cx.take().expect("taken only while a step runs");
        std::mem::swap(&mut cx.scopes, &mut parser.cx.scopes);
        parser.outer.push(std::mem::replace(&mut parser.cx, cx));
        let around = parser.logos_texts.len();
        let frames = parser.rt.set_aside_frames(1);
        Some(TextHost { parser, text: Some(text), around, frames })
    }

    fn split(&mut self) -> (&mut Parser<'a>, &mut LogosText<'a>) {
        (self.parser, self.text.as_mut().expect("taken only by the drop"))
    }
}

impl Drop for TextHost<'_, '_> {
    fn drop(&mut self) {
        let parser = &mut *self.parser;
        parser.rt.restore_frames(&mut self.frames);
        let mut text = self.text.take().expect("set by `new`");
        let reader = parser.outer.pop().expect("pushed by `new`");
        let mut cx = std::mem::replace(&mut parser.cx, reader);
        std::mem::swap(&mut cx.scopes, &mut parser.cx.scopes);
        text.cx = Some(cx);
        parser.logos_texts.truncate(self.around);
        parser.logos_texts.push(text);
    }
}

impl<'a> Parser<'a> {
    /// The runtime's way back into the parser running it: a step of identities/scope.logos.
    ///
    /// # Safety
    /// As `mint_host`; the nodes of `step` must be dyads from the store, and its `beside` a live
    /// [`Beside`] of such nodes.
    pub(super) unsafe fn logos_step_host(
        parser: *mut (),
        step: LogosStep,
    ) -> Result<i64, RunError> {
        let refused = |e: ParseError| RunError::Parse(Box::new(e.refused_now()));
        // SAFETY: the caller's contract.
        let done = unsafe {
            let p = &mut *parser.cast::<Self>();
            match step {
                LogosStep::Opens { scope, number, byte } => {
                    p.open_in_logos(scope, number, byte as usize)
                }
                LogosStep::Line(line) => p.in_text(|p, text| p.line_in_logos(text, line)),
                LogosStep::Ends(scope) => p.end_in_logos(scope),
                LogosStep::Leaves(scope) => {
                    p.leave_in_logos(scope);
                    Ok(())
                }
                LogosStep::Word { word, beside } => {
                    // A place in a Logos frame is no more aligned than its fields ask.
                    let mut words = beside.read_unaligned();
                    let ran = p.in_text(|p, text| p.word_in_logos(text, word, &mut words));
                    beside.write_unaligned(words);
                    ran
                }
                // A word is asked about outside a text too, as a tape alone is read.
                LogosStep::Holds(d) => {
                    let holds = match p.logos_texts.is_empty() {
                        true => Ok(p.holds_now(d)),
                        false => p.in_text(|p, _| {
                            if p.is_box(p.types.through(d)) {
                                p.drain()?;
                            }
                            Ok(p.holds_now(d))
                        }),
                    };
                    return holds.map(i64::from).map_err(refused);
                }
                LogosStep::Wakes(d) => {
                    let wakes = match p.logos_texts.is_empty() {
                        true => Ok(p.value_wakes(d)),
                        false => p.in_text(|p, _| Ok(p.value_wakes(d))),
                    };
                    return wakes.map(i64::from).map_err(refused);
                }
                LogosStep::BracketWakes(d) => {
                    let value = p.in_text(|p, text| Ok(p.bracket_wakes(text, d)));
                    return value.map(|value| value as i64).map_err(refused);
                }
            }
        };
        done.map(|()| 0).map_err(refused)
    }

    /// `f` in the parse of the text being read.
    fn in_text<R>(
        &mut self,
        f: impl FnOnce(&mut Self, &mut LogosText<'a>) -> Result<R, ParseError>,
    ) -> Result<R, ParseError> {
        let mut host = TextHost::new(self).ok_or(NO_SCOPE)?;
        let (parser, text) = host.split();
        f(parser, text)
    }

    /// # Safety
    /// `scope` must be a dyad from the store.
    unsafe fn open_in_logos(
        &mut self,
        scope: DyadPtr,
        number: u32,
        byte: usize,
    ) -> Result<(), ParseError> {
        self.check_stack()?;
        if self.logos_texts.last().is_none_or(|text| text.number != number) {
            let listed = self.rt.store.listed.get(number as usize);
            let source: &'a str =
                listed.ok_or(ParseError::Run(RunError::NoSuchText(number)))?.text();
            let cx = Some(Context::nested(&self.cx, source, ScopeStack::new()));
            let (open, built) = (Vec::new(), HashMap::new());
            self.logos_texts.push(LogosText { cx, number, open, checked: byte, built });
        }
        self.in_text(|p, text| {
            p.check_words(text)?;
            let block = p.open_scope();
            p.cx.open.push(OpenScope::bracket(block));
            let line = LogosLine::new(&p.cx, byte);
            text.open.push(LogosScope { scope, block, line, tail: None });
            Ok(())
        })
    }

    /// # Safety
    /// `line` must be a dyad from the store.
    unsafe fn line_in_logos(
        &mut self,
        text: &mut LogosText<'a>,
        line: DyadPtr,
    ) -> Result<(), ParseError> {
        self.check_words(text)?;
        let read_to = self.listed(text).last_before(usize::MAX);
        self.cx.pos = read_to.map_or(self.cx.pos, |ended| ended.start);
        let mut lines = Vec::new();
        if line == self.types.void_ {
            // As the driver in Rust ends a line its words took whole.
            self.cx.open.last_mut().ok_or(NO_SCOPE)?.runs.clear();
        } else {
            // SAFETY: the caller's contract.
            let cell = unsafe { self.cell_in_logos(text, line, self.cx.pos) };
            let cell = self.reduced(cell)?;
            // SAFETY: as above.
            unsafe { self.fill_if_sibling_write(cell.value(self.types)) };
            lines.push(cell);
        }
        let prose = std::mem::take(&mut self.cx.open.last_mut().ok_or(NO_SCOPE)?.prose);
        // SAFETY: a comment a word read is a node from the store.
        lines.extend(prose.into_iter().map(|d| unsafe { Cell::built(d) }));
        let open = text.open.last_mut().ok_or(NO_SCOPE)?;
        for line in lines {
            self.pend_line(line.value(self.types));
            // SAFETY: as above.
            let read = unsafe { self.line_read(line, open.line.held, open.line.from) }?;
            open.tail = read.or(open.tail);
        }
        open.line = LogosLine::new(&self.cx, read_to.map_or(self.cx.pos, |ended| ended.end()));
        Ok(())
    }

    /// # Safety
    /// `scope` must be a dyad from the store.
    unsafe fn end_in_logos(&mut self, scope: DyadPtr) -> Result<(), ParseError> {
        let outermost = self.in_text(|p, text| {
            if text.open.last().is_none_or(|open| open.scope != scope) {
                return Err(NO_SCOPE);
            }
            p.check_fallible_names_read()?;
            let open = text.open.pop().expect("seen above");
            let held = (p.cx.held_back.len(), p.cx.held_unknown.len());
            // SAFETY: `block` is the innermost open block, and `tail` its last line.
            let (_, mut cell) =
                unsafe { p.end_block(open.block, bodies::BlockValue::Used, true, open.tail) }?;
            cell.bracket = true;
            let held_back = p.cx.held_back.split_off(held.0);
            let held_unknown = p.cx.held_unknown.split_off(held.1);
            #[cfg(test)]
            if text.open.is_empty() {
                let refused = held_back.first().map(|(_, _, e)| e.clone());
                LAST_READ.set(Some((cell.node(), refused)));
            }
            text.built.insert(scope, BuiltCell { cell, held_back, held_unknown });
            Ok(text.open.is_empty())
        })?;
        if outermost {
            self.end_logos_text();
        }
        Ok(())
    }

    /// Every scope open in `scope`, and `scope` itself, is left where it is still open, by an
    /// error: what its lines made ends.
    fn leave_in_logos(&mut self, scope: DyadPtr) {
        let left = self.in_text(|p, text| {
            if let Some(at) = text.open.iter().position(|open| open.scope == scope) {
                for _ in text.open.drain(at..) {
                    p.leave_block();
                }
            }
            Ok(text.open.is_empty())
        });
        if left.unwrap_or(false) {
            self.end_logos_text();
        }
    }

    /// The text being read has no open scope left: what its lines still stand for goes to the line
    /// that read it.
    fn end_logos_text(&mut self) {
        if let Some(cx) = self.logos_texts.pop().and_then(|text| text.cx) {
            self.leave_context(cx);
        }
    }

    /// Whether `d` is no place of type `type` or `dyad` that holds nothing now.
    ///
    /// # Safety
    /// `d` must be a dyad from the store.
    unsafe fn holds_now(&self, d: DyadPtr) -> bool {
        // SAFETY: the caller's contract.
        let named = unsafe { self.types.through(d) };
        !self.is_box(named) || self.settled_type(named) != named
    }

    /// Whether `d`, no type, has a turn as the driver built in Rust sees it: a value whose type
    /// fills `parse`, or a function.
    ///
    /// # Safety
    /// `d` must be a dyad from the store.
    unsafe fn value_wakes(&self, d: DyadPtr) -> bool {
        let id = self.word_identity(d);
        // SAFETY: the caller's contract.
        unsafe { self.identity_head(id) }.is_none() && self.ctor_of(id).is_some()
    }

    /// The value of `d`, a bracket nothing took, unbuilt again where it wakes a `parse`, as the end
    /// of a segment finds one in the driver built in Rust; `void` for any other dyad.
    ///
    /// # Safety
    /// `d` must be a dyad from the store.
    unsafe fn bracket_wakes(&mut self, text: &mut LogosText<'a>, d: DyadPtr) -> DyadPtr {
        let bracket = text.built.get(&d).map(|built| built.cell).filter(|cell| cell.bracket);
        let Some(mut cell) = bracket.filter(|cell| self.wakes(self.cell_identity(cell), true))
        else {
            return self.types.void_;
        };
        let value = cell.value(self.types);
        cell.set_node(value);
        cell.bracket = false;
        cell.constructed = false;
        text.built.insert(value, cell.into());
        value
    }

    /// What the driver dispatches on for the word `d`, as it stands on the tape.
    fn word_identity(&self, d: DyadPtr) -> DyadPtr {
        // SAFETY: `d` is a dyad from the store, and the source outlives the cell.
        self.cell_identity(&unsafe { Cell::lexed(d, self.cx.source, 0, 0) })
    }

    /// The `parse` of `word`, run over it and the words `beside` it on a tape of their own, which
    /// reads on in the text where it asks for more.
    ///
    /// # Safety
    /// `word` and the nodes of `beside` must be dyads from the store.
    unsafe fn word_in_logos(
        &mut self,
        text: &mut LogosText<'a>,
        word: DyadPtr,
        beside: &mut Beside,
    ) -> Result<(), ParseError> {
        use crate::identities::meta::prec;
        self.check_words(text)?;
        let types = self.types;
        let id = self.word_identity(word);
        let construct = self.ctor_of(id).ok_or(ParseError::Run(RunError::NoParser))?;
        // SAFETY: the caller's contract.
        let stands = |d: &&DyadPtr| unsafe { dyad::ty(**d) } != types.void_;
        let near = |side: &[DyadPtr; SIDE]| side.iter().take_while(stands).count();
        let (lefts, rights) = (near(&beside.left), near(&beside.right));
        let reads_on = usize::try_from(beside.byte).ok();

        let own = self.own_word(text, word, id, reads_on.filter(|_| rights == 0))?;
        let mut tape = ParsingTape::new();
        tape.origin = Some(self.cx.origin.clone());
        let (mut given_left, mut at) = (Vec::new(), own.start);
        for &d in &beside.left[..lefts] {
            // SAFETY: the caller's contract.
            let cell = unsafe { self.cell_before(text, d, at) };
            at = cell.start;
            given_left.push(cell);
        }
        for cell in given_left.into_iter().rev() {
            tape.push(cell);
        }
        tape.push(own);
        let center = tape.mark().expect("pushed above");
        let mut at = own.end();
        for &d in &beside.right[..rights] {
            // SAFETY: the caller's contract.
            let cell = unsafe { self.cell_after(text, d, at) };
            at = cell.end();
            tape.push(cell);
        }
        tape.center_on(center);
        let given: Vec<usize> = tape.iter().map(|(n, _)| n).collect();
        tape.sealed = reads_on.is_none();
        tape.segment.line = true;
        self.cx.pos = reads_on.unwrap_or_else(|| {
            let last = self.listed(text).last_before(usize::MAX);
            last.map_or(at, |ended| ended.start)
        });

        if self.declared_name(&own, tape.at(1)) {
            // It waits as it was lexed for the `:=` that declares its spelling again.
            (beside.stands, beside.parsed) = (1, 1);
            return Ok(());
        }
        if id == types.try_.try_ {
            self.open_try(own.start);
        }
        let discovery = self.precedence_of_cell(id) >= prec::OPEN;
        let outer = std::mem::replace(&mut self.cx.line_tape, std::ptr::from_ref(&tape));
        let built = self.run_ctor(construct, id, &mut tape, discovery);
        self.cx.line_tape = outer;
        built?;

        let left_on: Vec<usize> = tape.iter().map(|(n, _)| n).collect();
        let gone = |side: &[usize]| side.iter().filter(|n| !left_on.contains(n)).count() as u64;
        beside.took_left = gone(&given[..lefts]);
        beside.took_right = gone(&given[lefts + 1..]);
        // A word it read and left standing is read again where it stands.
        let unread = tape.iter().find(|(n, _)| !given.contains(n)).map(|(_, c)| c.start);
        let after = unread.unwrap_or(self.cx.pos);
        let cell = tape.cell_at_mark(Some(center)).copied();
        beside.stands = u64::from(cell.is_some());
        if let Some(cell) = cell {
            beside.node = cell.node();
            beside.parsed = u64::from(cell.constructed);
            if cell.node() != word {
                text.built.insert(cell.node(), cell.into());
            } else if cell.constructed && cell.len != 0 {
                // It stands as its own value, for the word beside it that takes it.
                self.rt.store.listed[text.number as usize].note_read(cell);
            }
        }
        #[cfg(test)]
        if let Some(from) = reads_on {
            READ_BY.with_borrow_mut(|read| {
                let words = |from: usize, to| self.cx.source[from..to].to_string();
                read.push((words(own.start, own.end()), words(from.min(after), after)));
            });
        }
        if reads_on.is_some() {
            beside.byte = after as i64;
            let stood = cell.or_else(|| tape.at(-1).copied());
            let listed = &mut self.rt.store.listed[text.number as usize];
            listed.goes_on(types, &own, stood.as_ref(), after);
        }
        Ok(())
    }

    /// What the driver built in Rust does with each word as it lexes it, done for those
    /// identities/scope.logos has lexed since the last step: a name is noted as read, and refused
    /// where it holds nothing yet.
    fn check_words(&mut self, text: &mut LogosText<'a>) -> Result<(), ParseError> {
        let before = self.listed(text).last_before(text.checked + 1);
        let words: Vec<Cell> = self.listed(text).between(text.checked, usize::MAX).collect();
        let Some(last) = words.last() else { return Ok(()) };
        text.checked = last.end();
        let at = self.cx.pos;
        let mut before = before;
        for cell in words {
            let left = before.replace(cell);
            if left.is_some_and(|left| left.reads_member(self.types)) {
                continue;
            }
            self.cx.pos = cell.end();
            let left = left.map(|left| self.cell_identity(&left));
            self.note_read(&cell, left);
            self.build_named(cell.identity(self.types))?;
            if !self.declares_next(left) {
                self.check_unwritten(&cell)?;
            }
        }
        self.cx.pos = at;
        Ok(())
    }

    fn listed(&self, text: &LogosText<'a>) -> &ListedText {
        &self.rt.store.listed[text.number as usize]
    }

    /// The cell of `word`, whose turn it is: the one that ends at `ends` where that is known, else
    /// the one of its identity `id` whose turn comes next on the line.
    fn own_word(
        &mut self,
        text: &mut LogosText<'a>,
        word: DyadPtr,
        id: DyadPtr,
        ends: Option<usize>,
    ) -> Result<Cell, ParseError> {
        let listed = self.listed(text);
        let same = |cell: &Cell| cell.node() == word;
        if let Some(cell) = ends.and_then(|end| listed.last_before(end + 1)) {
            if cell.end() == ends.unwrap_or(0) && same(&cell) {
                return Ok(cell);
            }
        }
        let open = text.open.last_mut().ok_or(NO_SCOPE)?;
        let turn = open.line.turns.entry(id).or_insert((open.line.from, usize::MAX));
        let from_right = self.assoc_of_cell(id) == Assoc::Right;
        let mut words = listed.between(turn.0, turn.1);
        let found = if from_right { words.rfind(same) } else { words.find(same) };
        let Some(cell) = found else {
            if let Some(built) = text.built.get(&word) {
                return Ok(built.cell);
            }
            let at = ends.unwrap_or(open.line.from);
            // Another word's `parse` put it here, so the text holds it nowhere.
            // SAFETY: `word` is a dyad from the store, and the source outlives the cell.
            return Ok(unsafe { Cell::lexed(word, self.cx.source, at, 0) });
        };
        *turn = if from_right { (turn.0, cell.start) } else { (cell.end(), turn.1) };
        Ok(cell)
    }

    /// The cell of `node`, which stands right before the byte `at`.
    ///
    /// # Safety
    /// `node` must be a dyad from the store.
    unsafe fn cell_before(&mut self, text: &mut LogosText<'a>, node: DyadPtr, at: usize) -> Cell {
        let lexed = self.listed(text).last_before(at + 1);
        match lexed.filter(|cell| cell.node() == node) {
            Some(cell) => cell,
            // SAFETY: the caller's contract.
            None => unsafe { self.cell_in_logos(text, node, at) },
        }
    }

    /// The cell of `node`, which stands right after the byte `at`.
    ///
    /// # Safety
    /// As [`Self::cell_before`].
    unsafe fn cell_after(&mut self, text: &mut LogosText<'a>, node: DyadPtr, at: usize) -> Cell {
        let lexed = self.listed(text).between(at, usize::MAX).next();
        match lexed.filter(|cell| cell.node() == node) {
            Some(cell) => cell,
            // SAFETY: the caller's contract.
            None => unsafe { self.cell_in_logos(text, node, at) },
        }
    }

    /// The cell of `node`, a node Rust built or a scope read in Logos where it is one, else one a
    /// `parse` written in Logos built, which stands at `at`.
    ///
    /// # Safety
    /// As [`Self::cell_before`].
    unsafe fn cell_in_logos(&mut self, text: &mut LogosText<'a>, node: DyadPtr, at: usize) -> Cell {
        if let Some(built) = text.built.get_mut(&node) {
            self.cx.held_back.append(&mut built.held_back);
            self.cx.held_unknown.append(&mut built.held_unknown);
            return built.cell;
        }
        // SAFETY: the caller's contract, and the source outlives the cell.
        unsafe {
            let binding = dyad::ty(node) == self.types.binding_;
            let mut cell = Cell::lexed(node, self.cx.source, at, 0);
            cell.constructed = !binding && dyad::ty(node) != self.types.unknown_name;
            cell
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Each word of a text identities/scope.logos reads whose `parse`, still Rust's, read on in it,
    /// and what it read there.
    pub(crate) static READ_BY: std::cell::RefCell<Vec<(String, String)>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// The scope node of the text identities/scope.logos last read to its end on this thread, with
    /// why it cannot run as a line of its own, where it cannot.
    pub(crate) static LAST_READ: std::cell::Cell<Option<(DyadPtr, Option<ParseError>)>> =
        const { std::cell::Cell::new(None) };
}
