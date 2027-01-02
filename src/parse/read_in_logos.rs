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
    /// `scope` starts to read the listed text `number` at `byte`. It stands at `place` on the tape
    /// `lines`, before whose place `ran` all has run already, and `side` reads the right side of a
    /// word there.
    Opens {
        scope: DyadPtr,
        number: u32,
        byte: u32,
        side: DyadPtr,
        lines: *mut (),
        place: i32,
        ran: *mut i32,
    },
    /// The innermost scope has finished `line`.
    Line(DyadPtr),
    /// The right side being read was built to this word, after those given before.
    SideWord(DyadPtr),
    /// `scope` has read its last line.
    Ends(DyadPtr),
    /// `scope` is left, whether or not it read its last line.
    Leaves(DyadPtr),
    /// `word` has its turn.
    Word { word: DyadPtr, beside: *mut Beside },
    /// Whether this dyad is no place of type `type` or `dyad` that holds nothing yet, once the
    /// lines before it have run.
    Holds(DyadPtr),
    /// What this dyad runs in its turn ([`Parser::run_by`]).
    RunBy(DyadPtr),
    /// What this dyad gives where it is a bracket whose value wakes a `parse`, else `void`.
    BracketWakes(DyadPtr),
    /// The next word of the line that stands for something else since the last `parse`.
    Stands(*mut Stands),
}

const NO_SCOPE: ParseError = ParseError::Run(RunError::NoLogosScope);

/// How many words on each side of its own a `parse` is handed.
const LEFT: usize = 2;
const RIGHT: usize = 3;

/// `_beside` of identities/parse_tape.logos, field for field: the words beside the one whose turn
/// it is, the nearer first and a dyad of type `void` where none stands, and what its `parse` made of them.
#[repr(C)]
pub(crate) struct Beside {
    left: [DyadPtr; LEFT],
    right: [DyadPtr; RIGHT],
    /// Where the text goes on after them, -1 where the line has been read to its end. The `parse`
    /// moves it past what it read there.
    byte: i64,
    node: DyadPtr,
    /// Whether the word still stands on the tape, and whether it is parsed.
    stands: u64,
    parsed: u64,
    took_left: u64,
    took_right: u64,
    /// The tape in Logos, and the places on it of the word and of those right of it.
    lines: *mut (),
    place: i32,
    right_places: [i32; RIGHT],
    /// Before which place all has run already.
    ran: i32,
    /// How many other words stand for something else now, each a [`Stands`].
    others: u64,
}

/// `_stands` of identities/parse_tape.logos, field for field: what the word at `place` stands for
/// now, and whether it is parsed.
#[repr(C)]
pub(crate) struct Stands {
    node: DyadPtr,
    place: i32,
    parsed: u32,
}

/// The word a `parse` runs for, or a scope opens at, on the line identities/scope.logos reads, for a
/// point where what stands before it runs first ([`Parser::run_before`]).
pub(super) struct WordOnLine<'a> {
    /// The tape in Rust that holds it, compared by address only.
    tape: *const ParsingTape,
    lines: *mut (),
    place: i32,
    ran: i32,
    /// The words beside it on its tape, the nearest left of it first, then those right of it.
    others: Vec<OnLine>,
    lefts: usize,
    /// Whether every word left of it that may still run stands on its tape.
    whole: bool,
    /// What its right side was built to, each cell with where it starts, once
    /// identities/scope.logos has read that.
    side: Option<Vec<(Cell, usize)>>,
    /// The text that holds it.
    text: LogosText<'a>,
}

impl WordOnLine<'_> {
    /// `others` as the field, the first `lefts` of them left of the word.
    fn new((lines, place, ran): (*mut (), i32, i32), others: Vec<OnLine>, lefts: usize) -> Self {
        let (tape, text) = (std::ptr::null(), LogosText::default());
        WordOnLine { tape, lines, place, ran, others, lefts, whole: false, side: None, text }
    }

    #[cfg(test)]
    pub(super) fn opens(&self, word: DyadPtr) -> bool {
        self.text.words.opener == Some(word)
    }
}

/// A word beside the one whose turn it is: its handle on the tape in Rust, its place on the one in
/// Logos once that is known, whether all it does ran before, and the cell it was given as.
struct OnLine {
    handle: usize,
    place: Option<i32>,
    ran: bool,
    given: Cell,
}

/// A text identities/scope.logos reads.
#[derive(Default)]
pub(super) struct LogosText<'a> {
    /// The parse of the text, `None` while a step of it runs; its scopes stand on those of the
    /// parse that runs the reader, so a word read there finds their names.
    cx: Option<Context<'a>>,
    /// The scopes open in it, innermost last.
    open: Vec<LogosScope>,
    /// The byte its words are checked up to ([`Parser::check_words`]).
    checked: usize,
    words: Words,
    /// What identities/scope.logos has still to write on its line, the last first.
    stands: Vec<Stands>,
    /// The function of identities/scope.logos that reads the right side of a word; `None` before
    /// the first scope opens.
    side: Option<DyadPtr>,
}

/// The words of a [`LogosText`].
#[derive(Default)]
struct Words {
    /// Which listed text holds them.
    number: u32,
    /// Each node Rust built in it, and each scope read in it, with each place it stands at.
    built: HashMap<DyadPtr, Vec<BuiltCell>>,
    /// The word that starts the text's outermost scope, which starts every other one that
    /// identities/scope.logos reads itself: stand-in for #1270.
    #[cfg(test)]
    opener: Option<DyadPtr>,
}

impl Words {
    fn keep(&mut self, node: DyadPtr, built: BuiltCell) {
        let places = self.built.entry(node).or_default();
        places.retain(|other| other.cell.start != built.cell.start);
        places.push(built);
    }

    /// `node` as it was built, where `near` says how far from the place asked about a cell stands,
    /// `None` for one that cannot be meant.
    fn built(
        &mut self,
        node: DyadPtr,
        near: impl Fn(&Cell) -> Option<usize>,
    ) -> Option<&mut BuiltCell> {
        let far = |built: &&mut BuiltCell| near(&built.cell).unwrap_or(usize::MAX);
        self.built.get_mut(&node)?.iter_mut().min_by_key(far)
    }
}

/// A cell of a [`LogosText`] as Rust left it, for the word or the line that takes it.
struct BuiltCell {
    cell: Cell,
    /// What the bracket it closed held back for the line it stands in, as [`Context`] has it: a word
    /// whose `parse` is written in Logos takes a bracket as data, so nothing of it is refused there.
    held_back: Vec<(DyadPtr, usize, ParseError)>,
}

impl From<Cell> for BuiltCell {
    fn from(cell: Cell) -> Self {
        BuiltCell { cell, held_back: Vec::new() }
    }
}

/// An open scope of a [`LogosText`].
struct LogosScope {
    /// The dyad identities/scope.logos reads it into, and the scope node Rust keeps its lines in.
    scope: DyadPtr,
    block: DyadPtr,
    opener: Cell,
    line: LogosLine,
    tail: Option<Cell>,
}

/// The line a [`LogosScope`] reads.
struct LogosLine {
    /// Where its text begins, and what the parse held back before it.
    from: usize,
    held: (usize, usize),
    /// How many comments stand before its first word.
    leads: usize,
    stretch: Stretch,
    /// Where the line begins, until its brackets are looked through ([`Parser::cut_at`]).
    cuts_from: Option<usize>,
}

/// The words that have their turns now: a line's, or those of a right side on it, which is built
/// to its end before the words left of it go on.
#[derive(Default)]
struct Stretch {
    /// Between which bytes they stand.
    bytes: (usize, usize),
    /// Between which bytes those stand that have not had their turn, by their identity: of
    /// several of one identity the driver picks the first, or the last where they group `right`.
    turns: HashMap<DyadPtr, (usize, usize)>,
    /// Between which bytes each scope read on it stands, in order: no word in one is the line's.
    scopes: Vec<(usize, usize)>,
    /// For a right side, what it was built to, each cell with where it starts.
    side: Option<Vec<(Cell, usize)>>,
}

impl Stretch {
    fn new(from: usize) -> Self {
        Stretch { bytes: (from, usize::MAX), ..Stretch::default() }
    }

    /// The word `word`, of the identity `id`, whose turn comes next: the last one where those of `id`
    /// group `from_right`, else the first.
    fn take_turn(
        &mut self,
        listed: &ListedText,
        (word, id): (DyadPtr, DyadPtr),
        from_right: bool,
    ) -> Option<Cell> {
        let scopes = &self.scopes;
        let turn = self.turns.entry(id).or_insert(self.bytes);
        let (from, to) = *turn;
        let around = scopes.partition_point(|&(_, end)| end <= from)
            ..=scopes.partition_point(|&(start, _)| start < to);
        let mut words = around.flat_map(|i| {
            let after = i.checked_sub(1).map_or(from, |before| scopes[before].1.max(from));
            let before = scopes.get(i).map_or(to, |&(start, _)| start.min(to));
            listed.between(after, before)
        });
        let same = |cell: &Cell| cell.node() == word;
        let cell = if from_right { words.rfind(same) } else { words.find(same) }?;
        *turn = if from_right { (from, cell.start) } else { (cell.end(), to) };
        Some(cell)
    }

    /// The words stand before the byte `end`, where a right side that has been built began.
    fn end_at(&mut self, end: usize) {
        self.bytes.1 = end;
        for turn in self.turns.values_mut() {
            turn.1 = turn.1.min(end);
        }
    }
}

impl LogosLine {
    fn new(cx: &Context, from: usize) -> Self {
        let held = (cx.held_back.len(), cx.held_unknown.len());
        LogosLine { from, held, leads: 0, stretch: Stretch::new(from), cuts_from: Some(from) }
    }
}

/// Drives the parse of the text at the top of [`Parser::logos_texts`] as a sub-parse of the reader's,
/// in the program's frame, where its lines run: the reader's frames are set aside, and put back by
/// return or by unwinding.
struct TextHost<'p, 'a> {
    parser: &'p mut Parser<'a>,
    text: Option<LogosText<'a>>,
    frames: crate::run::SetAside,
}

impl<'p, 'a> TextHost<'p, 'a> {
    /// `None` where no text is being read.
    fn new(parser: &'p mut Parser<'a>) -> Option<Self> {
        let text = parser.enter_text()?;
        let frames = parser.rt.set_aside_frames(1);
        Some(TextHost { parser, text: Some(text), frames })
    }

    fn split(&mut self) -> (&mut Parser<'a>, &mut LogosText<'a>) {
        (self.parser, self.text.as_mut().expect("taken only by the drop"))
    }
}

impl Drop for TextHost<'_, '_> {
    fn drop(&mut self) {
        let parser = &mut *self.parser;
        parser.rt.restore_frames(&mut self.frames);
        let text = self.text.take().expect("set by `new`");
        // A word still there was left by unwinding, and holds the text.
        let word = parser.cx.in_logos.take();
        parser.leave_text(word.map_or(text, |word| word.text));
    }
}

/// Hands the text back to identities/scope.logos, whose function builds the right side of the word
/// whose `parse` runs; the word and the text are taken again by return or by unwinding.
struct SideHost<'p, 'a> {
    parser: &'p mut Parser<'a>,
    word: Option<Box<WordOnLine<'a>>>,
    /// The words left of the right side, and how many scopes are open around them.
    left: Stretch,
    depth: usize,
}

impl<'p, 'a> SideHost<'p, 'a> {
    /// `None` where no word of a line identities/scope.logos reads has its turn.
    fn new(parser: &'p mut Parser<'a>) -> Option<Self> {
        let mut word = parser.cx.in_logos.take()?;
        let mut text = std::mem::take(&mut word.text);
        let depth = text.open.len();
        let side = Stretch { side: Some(Vec::new()), ..Stretch::new(parser.cx.pos) };
        let line = &mut text.open.last_mut().expect("a word stands in an open scope").line;
        let left = std::mem::replace(&mut line.stretch, side);
        parser.leave_text(text);
        Some(SideHost { parser, word: Some(word), left, depth })
    }
}

impl Drop for SideHost<'_, '_> {
    fn drop(&mut self) {
        let mut word = self.word.take().expect("set by `new`");
        let mut text = self.parser.enter_text().expect("its scopes around the word are open");
        let line = &mut text.open[self.depth - 1].line;
        let side = std::mem::replace(&mut line.stretch, std::mem::take(&mut self.left));
        line.stretch.end_at(side.bytes.0);
        (word.side, word.text) = (side.side, text);
        self.parser.cx.in_logos = Some(word);
    }
}

impl<'a> Parser<'a> {
    /// The parse of the text at the top of [`Parser::logos_texts`] goes on, as a sub-parse of its
    /// reader's. `None` where no text is being read.
    fn enter_text(&mut self) -> Option<LogosText<'a>> {
        let mut text = self.logos_texts.pop()?;
        let mut cx = text.cx.take().expect("taken only while a step runs");
        std::mem::swap(&mut cx.scopes, &mut self.cx.scopes);
        self.outer.push(std::mem::replace(&mut self.cx, cx));
        Some(text)
    }

    /// The reader of `text`, whose parse runs now, goes on.
    fn leave_text(&mut self, mut text: LogosText<'a>) {
        let reader = self.outer.pop().expect("pushed by `enter_text`");
        let mut cx = std::mem::replace(&mut self.cx, reader);
        std::mem::swap(&mut cx.scopes, &mut self.cx.scopes);
        text.cx = Some(cx);
        self.logos_texts.push(text);
    }

    /// The runtime's way back into the parser running it: a step of identities/scope.logos.
    ///
    /// # Safety
    /// As `mint_host`; the nodes of `step` must be dyads from the store, and its `beside` a live
    /// [`Beside`] of such nodes.
    pub(super) unsafe fn logos_step_host(
        parser: *mut (),
        step: LogosStep,
    ) -> Result<i64, RunError> {
        let refused = |e: ParseError| RunError::Parse(Box::new(e));
        // SAFETY: the caller's contract.
        let done = unsafe {
            let p = &mut *parser.cast::<Self>();
            match step {
                LogosStep::Opens { scope, number, byte, side, lines, place, ran } => {
                    let mut on_line = (lines, place, ran.read_unaligned());
                    let text = (number, byte as usize, side);
                    let others = p.open_in_logos(scope, text, &mut on_line);
                    ran.write_unaligned(on_line.2);
                    return others.map(|others| others as i64).map_err(refused);
                }
                LogosStep::Line(line) => p.in_text(|p, text| p.line_in_logos(text, line)),
                LogosStep::SideWord(word) => p.in_text(|p, text| p.side_word(text, word)),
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
                LogosStep::RunBy(d) => return Ok(p.run_by(d) as i64),
                LogosStep::BracketWakes(d) => {
                    let value = p.in_text(|p, text| Ok(p.bracket_wakes(text, d)));
                    return value.map(|value| value as i64).map_err(refused);
                }
                LogosStep::Stands(stands) => {
                    let next = p.logos_texts.last_mut().and_then(|text| text.stands.pop());
                    next.map(|next| stands.write_unaligned(next)).ok_or(NO_SCOPE)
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

    /// `scope` opens, once what stands left of it has run where a point inside it needs that. Gives
    /// how many words there stand for something else now, each a [`Stands`]. The scope reads the
    /// listed text `number` at `byte`, where `side` reads the right side of a word. `on_line` holds
    /// the tape and the place `scope` stands at, and before which place all has run.
    ///
    /// # Safety
    /// `scope` must be a dyad from the store.
    unsafe fn open_in_logos(
        &mut self,
        scope: DyadPtr,
        (number, byte, side): (u32, usize, DyadPtr),
        on_line: &mut (*mut (), i32, i32),
    ) -> Result<usize, ParseError> {
        if self.logos_texts.last().is_none_or(|text| text.words.number != number) {
            let listed = self.rt.store.listed.get(number as usize);
            let source: &'a str =
                listed.ok_or(ParseError::Run(RunError::NoSuchText(number)))?.text();
            let cx = Some(Context::nested(&self.cx, source, ScopeStack::new()));
            let words = Words { number, ..Words::default() };
            let side = Some(side);
            let text = LogosText { cx, checked: byte, words, side, ..LogosText::default() };
            self.logos_texts.push(text);
        }
        self.in_text(|p, text| {
            p.check_words(text)?;
            let opener = p.listed(&text.words).last_before(byte + 1).ok_or(NO_SCOPE)?;
            #[cfg(test)]
            if text.open.is_empty() {
                text.words.opener = Some(p.cell_identity(&opener));
            }
            if !text.open.is_empty() {
                p.cx.pos = byte;
                p.run_left_of_scope(text, opener, on_line)?;
            }
            let block = p.open_scope();
            p.cx.open.push(OpenScope::bracket(block));
            let line = LogosLine::new(&p.cx, byte);
            text.open.push(LogosScope { scope, block, opener, line, tail: None });
            Ok(text.stands.len())
        })
    }

    /// What stands left of the scope `opener` starts runs where the scope holds a point where the
    /// parse needs a value, as before a bracket Rust reads ([`Self::cut_at`]).
    fn run_left_of_scope(
        &mut self,
        text: &mut LogosText<'a>,
        opener: Cell,
        on_line: &mut (*mut (), i32, i32),
    ) -> Result<(), ParseError> {
        let mut tape = ParsingTape::new();
        tape.push(opener);
        let word = WordOnLine::new(*on_line, Vec::new(), 0);
        let word =
            self.on_its_line(text, &mut tape, word, |p, tape| p.cut_at(tape, opener.start))?;
        on_line.2 = word.ran;
        text.stands = self.stand_now(&mut text.words, &tape, &word.others);
        Ok(())
    }

    /// `f` over `tape`, which holds `word` and some of the words beside it on the innermost open
    /// scope's line.
    fn on_its_line(
        &mut self,
        text: &mut LogosText<'a>,
        tape: &mut ParsingTape,
        mut word: WordOnLine<'a>,
        f: impl FnOnce(&mut Self, &mut ParsingTape) -> Result<(), ParseError>,
    ) -> Result<WordOnLine<'a>, ParseError> {
        // A word of a right side starts no line.
        let starts = text.open.last().ok_or(NO_SCOPE)?.line.stretch.side.is_none();
        word.tape = std::ptr::from_ref(&*tape);
        word.text = std::mem::take(text);
        let outer = self.cx.line_tape;
        if starts {
            self.cx.line_tape = word.tape;
        }
        self.cx.in_logos = Some(Box::new(word));
        let done = f(self, tape);
        self.cx.line_tape = outer;
        let mut word = *self.cx.in_logos.take().expect("a reader puts back what it takes");
        *text = std::mem::take(&mut word.text);
        done.map(|()| word)
    }

    /// # Safety
    /// `line` must be a dyad from the store.
    unsafe fn line_in_logos(
        &mut self,
        text: &mut LogosText<'a>,
        line: DyadPtr,
    ) -> Result<(), ParseError> {
        self.check_words(text)?;
        let read_to = self.listed(&text.words).last_before(usize::MAX);
        let line = if line == self.types.void_ {
            // As the driver in Rust ends a line its words took whole.
            self.cx.open.last_mut().ok_or(NO_SCOPE)?.runs.clear();
            None
        } else {
            // SAFETY: the caller's contract.
            let cell = unsafe {
                let at = self.cx.pos;
                self.cell_in_logos(&mut text.words, line, at, |cell| at.checked_sub(cell.end()))
            };
            let cell = self.taken_at_end(cell)?;
            let cell = self.reduced(cell)?;
            // SAFETY: as above.
            unsafe { self.fill_if_sibling_write(cell.value(self.types)) };
            Some(cell)
        };
        let open = text.open.last_mut().ok_or(NO_SCOPE)?;
        let prose = std::mem::take(&mut self.cx.open.last_mut().ok_or(NO_SCOPE)?.prose);
        // SAFETY: a comment is a node from the store.
        let mut prose = prose.into_iter().map(|d| unsafe { Cell::built(d) });
        let before: Vec<Cell> = prose.by_ref().take(open.line.leads).collect();
        let lines = before.into_iter().chain(line).chain(prose);
        for line in lines {
            self.pend_line(line.value(self.types));
            // SAFETY: as above.
            open.tail = unsafe { self.line_read(line, open.line.held, open.line.from) }?;
        }
        open.line = LogosLine::new(&self.cx, read_to.map_or(self.cx.pos, |ended| ended.end()));
        Ok(())
    }

    /// # Safety
    /// `scope` must be a dyad from the store.
    unsafe fn end_in_logos(&mut self, scope: DyadPtr) -> Result<(), ParseError> {
        let outermost = self.in_text(|p, text| {
            p.check_fallible_names_read()?;
            let open = text.open.pop().ok_or(NO_SCOPE)?;
            let held = p.cx.held_back.len();
            // SAFETY: `block` is the innermost open block, and `tail` its last line.
            let (_, cell) =
                unsafe { p.end_block(open.block, bodies::BlockValue::Used, true, open.tail) }?;
            let cell = open.opener.bracket_over(&cell);
            let closer = p.listed(&text.words).last_before(usize::MAX).ok_or(NO_SCOPE)?;
            if let Some(around) = text.open.last_mut() {
                around.line.stretch.scopes.push((cell.start, closer.end()));
                p.note_runs(&cell);
            }
            let held_back = p.cx.held_back.split_off(held);
            #[cfg(test)]
            if text.open.is_empty() {
                let refused = held_back.first().map(|(_, _, e)| e.clone());
                LAST_READ.set(Some((cell.node(), refused)));
            }
            text.words.keep(scope, BuiltCell { cell, held_back });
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
                #[cfg(test)]
                REFUSED_AT.set(REFUSED_AT.get().or(Some(p.cx.pos)));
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

    /// The comment `node`, just lexed in the listed text `number`, goes to the scope open there, so
    /// no word beside it meets it; `false` where none is open.
    pub(super) fn comment_in_logos(&mut self, number: u32, node: DyadPtr) -> bool {
        let text = self.logos_texts.last_mut().filter(|text| text.words.number == number);
        let Some(LogosText { cx: Some(cx), open, .. }) = text else { return false };
        let (Some(open), Some(scope)) = (open.last_mut(), cx.open.last_mut()) else { return false };
        scope.prose.push(node);
        let listed = &self.rt.store.listed[number as usize];
        if listed.between(open.line.from, usize::MAX).next().is_none() {
            open.line.leads = scope.prose.len();
        }
        true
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

    /// What the word `d` runs in its turn, as the driver built in Rust sees it: a function's
    /// signature, or the type of a value where that fills `parse`, and `d` for any other word.
    ///
    /// # Safety
    /// `d` must be a dyad from the store.
    unsafe fn run_by(&self, d: DyadPtr) -> DyadPtr {
        let id = self.word_identity(d);
        // SAFETY: the caller's contract.
        self.awake_type(id).or_else(|| unsafe { self.signature_of(id) }).unwrap_or(d)
    }

    /// The value of `d`, a bracket nothing took, unbuilt again where it wakes a `parse`, as the end
    /// of a segment finds one in the driver built in Rust; `void` for any other dyad.
    ///
    /// # Safety
    /// `d` must be a dyad from the store.
    unsafe fn bracket_wakes(&mut self, text: &mut LogosText<'a>, d: DyadPtr) -> DyadPtr {
        let built = text.words.built(d, |cell| Some(cell.start));
        let bracket = built.map(|built| built.cell).filter(|cell| cell.bracket);
        let Some(mut cell) = bracket.filter(|cell| self.wakes(self.cell_identity(cell), true))
        else {
            return self.types.void_;
        };
        let value = cell.value(self.types);
        cell.set_node(value);
        cell.bracket = false;
        cell.constructed = false;
        text.words.keep(value, cell.into());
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
        let near = |side: &[DyadPtr]| side.iter().take_while(stands).count();
        let (lefts, mut rights) = (near(&beside.left), near(&beside.right));
        let mut reads_on = usize::try_from(beside.byte).ok();

        let own = self.own_word(text, word, id)?;
        // A word that builds its right side itself finds none of it read.
        let side_read = rights > 0 && self.precedence_of_cell(id) == prec::DECLARE;
        if side_read {
            (rights, reads_on) = (0, Some(own.end()));
        }
        let mut tape = ParsingTape::new();
        let (mut given_left, mut at) = (Vec::new(), own.start);
        for &d in &beside.left[..lefts] {
            // SAFETY: the caller's contract.
            let cell = unsafe { self.cell_before(&mut text.words, d, at) };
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
            let cell = unsafe { self.cell_after(&mut text.words, d, at) };
            at = cell.end();
            tape.push(cell);
        }
        tape.center_on(center);
        let given: Vec<OnLine> = tape
            .iter()
            .map(|(handle, cell)| OnLine { handle, place: None, ran: false, given: *cell })
            .collect();
        self.cx.pos = reads_on.unwrap_or_else(|| {
            let last = self.listed(&text.words).last_before(usize::MAX);
            last.map_or(at, |ended| ended.start)
        });

        if self.declared_name(&own, tape.at(1)) {
            // It waits as it was lexed for the `:=` that declares its spelling again.
            (beside.stands, beside.parsed) = (1, 1);
            return Ok(());
        }
        let discovery = self.precedence_of_cell(id) >= prec::OPEN;
        let mut others = given;
        let mut rights = others.split_off(lefts);
        rights.remove(0);
        others.reverse();
        for (right, place) in rights.iter_mut().zip(beside.right_places) {
            right.place = Some(place);
        }
        others.append(&mut rights);
        let on_line = WordOnLine::new((beside.lines, beside.place, beside.ran), others, lefts);
        let on_line = self.on_its_line(text, &mut tape, on_line, |p, tape| {
            if p.is_opener(id) {
                if p.waits_for_its_word(tape)? {
                    return p.hold_bracket(tape, id);
                }
                p.cut_at(tape, own.start)?;
            }
            p.run_ctor(construct, id, tape, discovery)
        })?;
        let WordOnLine { ran, others, lefts, side, .. } = on_line;

        beside.ran = ran;
        let gone = |side: &[OnLine]| side.iter().filter(|o| !tape.holds(o.handle)).count() as u64;
        beside.took_left = gone(&others[..lefts]);
        beside.took_right = gone(&others[lefts..]);
        // A word it read and left standing is read again where it stands.
        let given = |n| n == center || others.iter().any(|o| o.handle == n);
        let unread = tape.iter().find(|&(n, _)| !given(n)).map(|(_, c)| c.start);
        text.stands = self.stand_now(&mut text.words, &tape, &others);
        beside.others = text.stands.len() as u64;
        let after = unread.unwrap_or(self.cx.pos);
        let cell = tape.cell_at_mark(Some(center)).copied();
        beside.stands = u64::from(cell.is_some());
        if let Some(cell) = cell {
            beside.node = cell.node();
            // A held bracket has had its turn: the word that takes it builds it.
            let stands = cell.constructed || cell.held.is_some();
            beside.parsed = u64::from(stands);
            if cell.node() != word || stands {
                self.keep_standing(&mut text.words, own, cell);
            }
        }
        if side.is_some() || side_read {
            // What follows it stands on the tape in Logos already.
            (beside.byte, reads_on) = (-1, None);
        }
        #[cfg(test)]
        if let Some(from) = reads_on.or(side.map(|_| after)) {
            READ_BY.with_borrow_mut(|read| {
                let words = |from: usize, to| self.cx.source[from..to].to_string();
                read.push((words(own.start, own.end()), words(from.min(after), after)));
            });
        }
        if reads_on.is_some() {
            beside.byte = after as i64;
            let stood = cell.or_else(|| tape.at(-1).copied());
            let listed = &mut self.rt.store.listed[text.words.number as usize];
            listed.goes_on(types, stood.as_ref(), after);
        }
        Ok(())
    }

    /// Whether the bracket at the center of `tape` stands right of a word of the one rank that has
    /// not had its turn, which takes it or leaves it to one further left. Only a word whose `parse`
    /// is still Rust's finds a bracket held: stand-in for #1270.
    fn waits_for_its_word(&mut self, tape: &ParsingTape) -> Result<bool, ParseError> {
        use crate::identities::meta::prec;
        let Some(left) = tape.at(-1).filter(|left| !left.constructed && left.held.is_none()) else {
            return Ok(false);
        };
        let id = self.cell_identity(left);
        if self.ctor_of(id).is_none() || self.precedence_of_cell(id) != prec::ONE_RANK {
            return Ok(false);
        }
        // SAFETY: a word with a constructor of its own rank is a type from the store.
        Ok(!unsafe { self.parses_in_logos(id) }?)
    }

    /// `cell` as it stands at the end of its line: a bracket no word took is built now.
    fn taken_at_end(&mut self, cell: Cell) -> Result<Cell, ParseError> {
        if cell.held.is_none() {
            return Ok(cell);
        }
        let mut tape = ParsingTape::new();
        tape.origin = Some(self.cx.origin.clone());
        tape.push(cell);
        self.take_held(&mut tape, 0)?;
        Ok(*tape.at(0).expect("a bracket lands a cell"))
    }

    /// [`Self::right_side`] of the word whose turn it is on a line identities/scope.logos reads.
    pub(super) fn right_side_in_logos(&mut self) -> Result<Cell, ParseError> {
        use crate::identities::by_copy;
        let host = SideHost::new(self).ok_or(NO_SCOPE)?;
        let word = host.word.as_deref().expect("set by `new`");
        let text = host.parser.logos_texts.last().expect("handed back by `new`");
        let side = text.side.ok_or(NO_SCOPE)?;
        // SAFETY: `_right_side` of identities/scope.logos is a function that gives `void!`.
        let (width, output) = unsafe {
            let width = by_copy::result_width(host.parser.types, side);
            (width, *(dyad::value(side) as *const DyadPtr).add(super::FN_OUTPUT))
        };
        let mut given = vec![0u64; width.expect("a `void!` is a union").div_ceil(8)];
        // A function a type holds takes the value it works on first; this one works on none.
        let value = 0;
        let asked = [given.as_mut_ptr() as i64, value, word.lines as i64, i64::from(word.place)];
        // SAFETY: it takes the tape the word stands on, live while its `parse` runs, and the word's
        // place on it, and `given` has room for what it gives.
        let ran = unsafe { host.parser.hosted(|rt| rt.apply_values(side, &asked)) };
        drop(host);
        ran.map_err(|e| match e {
            RunError::Parse(e) | RunError::OnTape(e) => *e,
            e => ParseError::Run(e),
        })?;
        // SAFETY: `given` holds the `void!` the call gave.
        unsafe { self.read_given(output, given.as_ptr().cast()) }?;
        let word = self.cx.in_logos.as_mut().expect("put back by the host");
        let cells = word.side.clone().unwrap_or_default();
        let listed = &self.rt.store.listed[word.text.words.number as usize];
        if let Some(ends) = listed.last_before(usize::MAX) {
            self.cx.pos = ends.start;
        }
        self.one_of(cells)
    }

    /// The right side being read was built to `word`, which stands after the cells it gave before.
    ///
    /// # Safety
    /// `word` must be a dyad from the store.
    unsafe fn side_word(
        &mut self,
        text: &mut LogosText<'a>,
        word: DyadPtr,
    ) -> Result<(), ParseError> {
        self.check_words(text)?;
        if let Some(ends) = self.listed(&text.words).last_before(usize::MAX) {
            self.cx.pos = ends.start;
        }
        let stretch = &text.open.last().ok_or(NO_SCOPE)?.line.stretch;
        let before = stretch.side.as_ref().and_then(|cells| cells.last());
        let at = before.map_or(stretch.bytes.0, |(cell, _)| cell.end());
        // SAFETY: the caller's contract.
        let cell = unsafe { self.cell_after(&mut text.words, word, at) };
        let cell = self.taken_at_end(cell)?;
        let cell = (self.reduced(cell)?, cell.start);
        let stretch = &mut text.open.last_mut().ok_or(NO_SCOPE)?.line.stretch;
        stretch.side.as_mut().ok_or(NO_SCOPE)?.push(cell);
        Ok(())
    }

    /// The words identities/scope.logos has lexed since the last step are lexed as any other
    /// ([`Self::word_lexed`]).
    fn check_words(&mut self, text: &mut LogosText<'a>) -> Result<(), ParseError> {
        let listed = self.listed(&text.words);
        let before = listed.last_before(text.checked + 1);
        let words: Vec<Cell> = listed.between(text.checked, usize::MAX).collect();
        text.checked = words.last().map_or(text.checked, Cell::end);
        let mut before = before;
        for cell in words {
            self.cx.pos = cell.end();
            self.word_lexed(cell, before.replace(cell), None)?;
        }
        Ok(())
    }

    fn listed(&self, words: &Words) -> &ListedText {
        &self.rt.store.listed[words.number as usize]
    }

    /// The other words of a line that a `parse` which ran on `tape` left standing for something
    /// else, each noted in `words` as it stands now.
    fn stand_now(
        &mut self,
        words: &mut Words,
        tape: &ParsingTape,
        others: &[OnLine],
    ) -> Vec<Stands> {
        let mut stand = Vec::new();
        for other in others.iter().filter(|o| tape.holds(o.handle)) {
            let (was, cell) = (other.given, *tape.cell_of(other.handle));
            let Some(place) = other.place else { continue };
            if (cell.node(), cell.constructed) == (was.node(), was.constructed) {
                continue;
            }
            self.keep_standing(words, was, cell);
            let parsed = u32::from(cell.constructed);
            stand.push(Stands { node: cell.node(), place, parsed });
        }
        stand
    }

    /// `cell`, which stands now where `was` did, for the word that takes it: in the place of the
    /// text's own word too, since another word of its node may stand unchanged elsewhere.
    fn keep_standing(&mut self, words: &mut Words, was: Cell, cell: Cell) {
        let listed = &mut self.rt.store.listed[words.number as usize];
        if listed.last_before(was.end() + 1) == Some(was) {
            listed.note_read(cell);
        }
        words.keep(cell.node(), cell.into());
    }

    /// The word of a line identities/scope.logos reads that `tape` holds, with those beside it.
    fn on_line(&self, tape: &ParsingTape) -> Option<&WordOnLine<'a>> {
        self.cx.in_logos.as_deref().filter(|word| std::ptr::eq(tape, word.tape))
    }

    pub(super) fn on_logos_line(&self, tape: &ParsingTape) -> bool {
        self.on_line(tape).is_some()
    }

    /// The words that stand left of those on `tape` on the line identities/scope.logos reads, put
    /// before them, up to the first one before which all has run: that one too, for what stands
    /// beside it.
    pub(super) fn read_line_before(&mut self, tape: &mut ParsingTape) -> Result<(), ParseError> {
        if self.on_line(tape).is_none_or(|word| word.whole) {
            return Ok(());
        }
        let mut word = self.cx.in_logos.take().expect("seen above");
        let read = self.read_left_of(&mut word, tape);
        word.whole = read.is_ok();
        self.cx.in_logos = Some(word);
        read
    }

    fn read_left_of(
        &mut self,
        word: &mut WordOnLine<'a>,
        tape: &mut ParsingTape,
    ) -> Result<(), ParseError> {
        let word_before = self.types.word_before.get();
        let mut place = word.place;
        let mut at = tape.iter().next().map_or(0, |(_, cell)| cell.start);
        let mut k = 0;
        loop {
            let asked = [word.lines as i64, std::ptr::from_mut(&mut place) as i64];
            // SAFETY: `_word_before` of identities/parse_tape.logos takes the tape the word stands
            // on, live while its `parse` runs, and a place on it.
            let node = unsafe { self.hosted(|rt| rt.apply_values(word_before, &asked)) };
            let node = node.map_err(ParseError::Run)? as DyadPtr;
            // SAFETY: a word on the tape is a dyad from the store.
            if unsafe { dyad::ty(node) } == self.types.void_ {
                return Ok(());
            }
            if k == word.lefts {
                // SAFETY: as above.
                let given = unsafe { self.cell_before(&mut word.text.words, node, at) };
                at = given.start;
                let handle = tape.push_first(given);
                word.others.insert(k, OnLine { handle, place: None, ran: false, given });
                word.lefts += 1;
            }
            let ran = place < word.ran;
            (word.others[k].place, word.others[k].ran) = (Some(place), ran);
            k += 1;
            if ran && k >= word.lefts {
                return Ok(());
            }
        }
    }

    /// Whether the cell `handle` names on `tape` is one all of which ran at an earlier point.
    pub(super) fn ran_before(&self, tape: &ParsingTape, handle: usize) -> bool {
        self.on_line(tape).is_some_and(|w| w.others.iter().any(|o| o.handle == handle && o.ran))
    }

    /// Everything on `tape` before `at` has run, so no later point of the line asks for it again. A
    /// group is asked for each time, for what comes to stand beside it.
    pub(super) fn line_ran_to(&mut self, tape: &ParsingTape, at: usize) {
        let Some(word) = self.on_line(tape) else { return };
        let first = tape.iter().find(|(_, c)| c.start >= at || self.holds_group(c));
        let left = &word.others[..word.lefts];
        let other = first.and_then(|(n, _)| left.iter().find(|o| o.handle == n));
        let place = other.map_or(Some(word.place), |o| o.place);
        if let (Some(place), Some(word)) = (place, self.cx.in_logos.as_mut()) {
            word.ran = word.ran.max(place);
        }
    }

    /// The brackets of the line identities/scope.logos reads, looked through as the driver built in
    /// Rust does before a line ([`Self::note_cuts`]), once one of them is met.
    pub(super) fn note_cuts_in_logos(&mut self) {
        let word = self.cx.in_logos.as_mut();
        let open = word.and_then(|word| word.text.open.last_mut());
        let Some(from) = open.and_then(|open| open.line.cuts_from.take()) else { return };
        let at = std::mem::replace(&mut self.cx.pos, from);
        self.note_cuts();
        self.cx.pos = at;
    }

    /// The cell of `word`, whose turn it is: the one of its identity `id` whose turn comes next on
    /// the line.
    fn own_word(
        &mut self,
        text: &mut LogosText<'a>,
        word: DyadPtr,
        id: DyadPtr,
    ) -> Result<Cell, ParseError> {
        let from_right = self.assoc_of_cell(id) == Assoc::Right;
        let line = &mut text.open.last_mut().ok_or(NO_SCOPE)?.line;
        let listed = self.listed(&text.words);
        if let Some(cell) = line.stretch.take_turn(listed, (word, id), from_right) {
            return Ok(cell);
        }
        let at = line.from;
        if let Some(built) = text.words.built(word, |cell| cell.start.checked_sub(at)) {
            return Ok(built.cell);
        }
        // Another word's `parse` put it here, so the text holds it nowhere.
        // SAFETY: `word` is a dyad from the store, and the source outlives the cell.
        Ok(unsafe { Cell::lexed(word, self.cx.source, at, 0) })
    }

    /// The cell of `node`, which stands right before the byte `at`.
    ///
    /// # Safety
    /// `node` must be a dyad from the store.
    unsafe fn cell_before(&mut self, words: &mut Words, node: DyadPtr, at: usize) -> Cell {
        let lexed = self.listed(words).last_before(at + 1);
        match lexed.filter(|cell| cell.node() == node) {
            Some(cell) => cell,
            // SAFETY: the caller's contract.
            None => unsafe {
                self.cell_in_logos(words, node, at, |cell| at.checked_sub(cell.end()))
            },
        }
    }

    /// The cell of `node`, which stands right after the byte `at`.
    ///
    /// # Safety
    /// As [`Self::cell_before`].
    unsafe fn cell_after(&mut self, words: &mut Words, node: DyadPtr, at: usize) -> Cell {
        let lexed = self.listed(words).between(at, usize::MAX).next();
        match lexed.filter(|cell| cell.node() == node) {
            Some(cell) => cell,
            // SAFETY: the caller's contract.
            None => unsafe {
                self.cell_in_logos(words, node, at, |cell| cell.start.checked_sub(at))
            },
        }
    }

    /// The cell of `node`, a node Rust built or a scope read in Logos where it is one, else one a
    /// `parse` written in Logos built, which stands at `at`; `near` is as [`Words::built`] takes it.
    ///
    /// # Safety
    /// As [`Self::cell_before`].
    unsafe fn cell_in_logos(
        &mut self,
        words: &mut Words,
        node: DyadPtr,
        at: usize,
        near: impl Fn(&Cell) -> Option<usize>,
    ) -> Cell {
        if let Some(built) = words.built(node, near) {
            self.cx.held_back.append(&mut built.held_back);
            return built.cell;
        }
        // SAFETY: the caller's contract.
        if unsafe { dyad::ty(node) } == self.types.unknown_name {
            // Each unknown name the text writes is a node of its own.
            let mut lexed = self.listed(words).between(0, usize::MAX);
            if let Some(cell) = lexed.rfind(|cell| cell.node() == node) {
                return cell;
            }
        }
        // SAFETY: as above, and the source outlives the cell.
        unsafe { Cell::lexed(node, self.cx.source, at, 0) }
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
    /// Where the innermost scope that an error left stood in its text, until it is taken.
    pub(crate) static REFUSED_AT: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
}
