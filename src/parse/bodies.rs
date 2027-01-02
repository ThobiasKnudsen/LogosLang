// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! Bodies: function bodies over a frame, run bodies, blocks and sequences, and the
//! control flow that reads a body; the fn record's slots and the analysis over a body.

use super::*;
use crate::dyad;
use crate::identities::drop_model::ExitItem;
use crate::identities::flow::{self, Flow};

/// One enclosing function body being parsed: parameters claim the frame's
/// first offsets, the body's locals continue after them (DESIGN ›Resolution
/// is one rule‹).
pub(super) struct OpenFn {
    /// The `fn` node whose call frame this is: what a local's binding names as its frame.
    pub(super) frame: DyadPtr,
    /// Bytes claimed so far by parameters and frame-relative locals.
    pub(super) size: usize,
    /// The depth of the function's parameter scope, its fence: a name declared
    /// below it is from outside the function.
    pub(super) below: usize,
    /// `open`'s length outside the body: the scopes a `return` leaves are the ones past it.
    pub(super) open_below: usize,
    /// Every `return` in the body, committed to the result type as the tail is.
    pub(super) returns: Vec<OpenReturn>,
    /// The result place, `return` read as a name: a binding laid out in the frame the first
    /// time the body reads it, null until then.
    pub(super) result: DyadPtr,
    /// Where the first of the body's lines that gives the body its value starts.
    pub(super) gives_at: Option<usize>,
    /// The writable `static`s declared in the body so far, a function's written in it among them:
    /// the function's `FN_STATICS` list.
    pub(super) statics: Vec<DyadPtr>,
}

/// What the parse of a `fn` written in Logos, identities/fn.logos, leaves to Rust (›An identity whose
/// work is still done in Rust is written in Logos and calls Rust over the C ABI‹ [[R410]]).
#[derive(Clone, Copy)]
pub(crate) enum FnStep {
    /// [`Parser::fn_head`].
    Head(*mut ParsingTape),
    /// [`Parser::fn_signature`].
    Signature(*mut ParsingTape),
    /// [`Parser::fn_body`].
    Body { tape: *mut ParsingTape, signature: DyadPtr },
}

/// The cells [`Parser::fn_head`] puts right of its `fn`: the parameters, the `->`, the output.
const FN_HEAD_CELLS: usize = 3;

/// A function's `( params ) -> ret` as read.
pub(super) struct FnHead<'a> {
    /// The binding of the declaration the function is the value of, or null.
    binding: DyadPtr,
    /// The `{ … }` the function is written in.
    kept: Option<OpenType>,
    /// Whether the function takes the value it is reached through as its first parameter.
    member: bool,
    /// The slot whose line the function stands on.
    slot: Option<SlotKind>,
    /// The record of every parameter, the value first where the function takes one.
    input: DyadPtr,
    /// The record of the parameters as written ([`Parser::parse_record_taking`]).
    written: DyadPtr,
    /// The bindings of `input`'s fields, in order.
    params: Vec<DyadPtr>,
    /// Where the `->` stands.
    arrow: usize,
    output: DyadPtr,
    /// Whether `ret` is a `run` line's `output_type`.
    output_type: bool,
    /// The source after `->`, as an error names the type, and where it starts.
    result: &'a str,
    result_at: usize,
    /// Where the head ends, and whether a body opens there.
    end: usize,
    open: bool,
}

/// A place in a program's text, kept to put an error at once the parse stands elsewhere.
#[derive(Clone)]
pub(super) struct Spot<'a> {
    source: &'a str,
    at: usize,
    /// Where the `macro`s that placed `source` stand ([`Context::placed_in`]).
    placed: Vec<(usize, &'a str)>,
}

/// A function of a type's body whose head is read and whose own body is not
/// ([`Parser::build_waiting`]).
pub(super) struct WaitingFn<'a> {
    head: FnHead<'a>,
    signature: DyadPtr,
    /// The block of the type body it is written in, and the brackets open inside that around it.
    scope: DyadPtr,
    inside: Vec<DyadPtr>,
    /// Where its head ends, and where that text was written.
    end: Spot<'a>,
    origin: crate::report::Origin,
    named_to: crate::report::Mark,
    /// How many `macro`s are open around it.
    macros: u32,
}

/// The first `count` of `list`, lent out until [`take_back`]; the rest stays in it.
fn lend<T>(list: &mut Vec<T>, count: usize) -> Vec<T> {
    let rest = list.split_off(count);
    std::mem::replace(list, rest)
}

/// Puts back before what stayed in `list` what [`lend`] gave.
fn take_back<T>(list: &mut Vec<T>, mut lent: Vec<T>) {
    lent.append(list);
    *list = lent;
}

impl OpenFn {
    /// The frame of `f`, open where a held body was written, as that body is parsed at its run:
    /// a read of `f`'s names is no capture, and nothing is claimed in it.
    pub(super) fn reopened(f: DyadPtr) -> Self {
        OpenFn::over(f, 0, 0)
    }

    /// The frame of `f`, whose code is read next inside `below` scopes, `open_below` of them of
    /// [`Context::open`].
    pub(super) fn over(f: DyadPtr, below: usize, open_below: usize) -> Self {
        OpenFn {
            frame: f,
            size: 0,
            below,
            open_below,
            returns: Vec::new(),
            result: std::ptr::null_mut(),
            gives_at: None,
            statics: Vec::new(),
        }
    }
}

/// A `return` in a function body being parsed. Its line may still end names after it, in a
/// part the `return` leaves before: the `return` frees those itself (DESIGN ›A value's
/// teardown runs where its life ends; the ending identity reads the type's `free` slot‹).
pub(super) struct OpenReturn {
    node: DyadPtr,
    /// Where its word stands, for an error the body's close finds in it.
    pub(super) at: usize,
    /// Whether its operand is made or borrowed, as `handed_ends` reads it.
    made: Option<bool>,
    /// The names the scopes it leaves hold at it, in declaration order; an `if` whose arm
    /// frees one on the `return`'s way out takes it off.
    pub(super) live: Vec<DyadPtr>,
    /// The names its line ended after it.
    ended: Vec<DyadPtr>,
    /// The values `&` landed before it in the line it leaves of a scope it leaves, or in an
    /// argument list around it: no scope's end runs them at the `return`, so it frees them.
    landed: Vec<DyadPtr>,
    /// The innermost scope it is still inside, whose line holding it is closed or not.
    level: usize,
    line_closed: bool,
    /// Where in `ended_log` its line at `level` goes on after it.
    cursor: usize,
}

/// A line parsed in pass order and not yet run.
pub(super) struct UnrunLine {
    pub(super) node: DyadPtr,
    /// Its index in its scope.
    line: usize,
    /// The names it ends that an enclosing scope or an earlier REPL line holds.
    ends: Vec<DyadPtr>,
    /// Where each node in it that runs starts.
    pub(super) runs: Vec<usize>,
    /// The values with an end of their own the pass ran early that stand in it.
    stood: Vec<DyadPtr>,
}

impl UnrunLine {
    pub(super) fn new(node: DyadPtr, line: usize) -> Self {
        UnrunLine { node, line, ends: Vec::new(), runs: Vec::new(), stood: Vec::new() }
    }
}

/// What the construct around a block does with the block's value (›A scope's value is what it
/// evaluates to, and `return` is an optional early exit from the enclosing function‹ [[R207]]).
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum BlockValue {
    /// The line the block stands in, which holds it to its end unless something takes it: a
    /// block's or an `if` arm's value passes out to it.
    #[default]
    Used,
    /// A loop's body: a value it gives ends the loop and passes out to the loop's line, and
    /// each pass ends what it made that nothing took.
    Body,
    /// A `-> void` function's body, none of whose lines may give a value.
    Void,
    /// A function's body, whose value the call hands to the line the call stands in.
    Returned,
    /// An `if` or `while` condition, read once each time it runs: a scope of its own even as
    /// one line, so it ends what it made once it has been read.
    Condition,
}

/// What a bracket's lines are to whatever reads the bracket.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Lines {
    /// Lines of their own, the scope valued by its last one.
    Own,
    /// A `[…]`'s items, which go whole to the call that takes them.
    List,
    /// A call's argument list, with its callee where the call knows it before it reads the list.
    Arguments(Option<DyadPtr>),
    /// A `{…}`'s lines, the scope itself the value: the record its names lay out, made by a line
    /// the parse keeps beside them (›`{ … }` outside text is a scope kept as a value, read with
    /// `.`‹ [[R374]]).
    Kept,
}

/// Where a scope's lines end.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LinesEnd {
    /// At a closer, which the bracket that opened the scope takes.
    Closer,
    /// At the end of the text: a root scope or a quote's `{…}`, where a closer closes nothing.
    TextEnd,
    /// Before the body of the `if` or `while` the scope is the condition of: its one line is
    /// the first complete expression, bracketed or not.
    Condition,
}

#[derive(Default)]
pub(super) struct OpenScope {
    /// What the scope's end runs, in line order: the names it holds, which no tail or
    /// `return` leaving the scope may hand out, and its `defer` lines.
    pub(super) exit: exit_list::ExitList,
    /// At the top level: what the `exit` items an imported file added hold or defer, which
    /// are the run's and not the line's.
    pub(super) imported: HashSet<DyadPtr>,
    /// The lines closed so far, so the index of the one being parsed.
    pub(super) lines: usize,
    /// Held names a `move` or `free` in the line being parsed ended; the line's close
    /// settles them.
    pub(super) ended: Vec<DyadPtr>,
    /// The comments segments built inside the line being parsed handed to it, in the order
    /// lifted: lines of this scope after that line.
    pub(super) prose: Vec<DyadPtr>,
    /// At the top level: owners a `move` or `free` ended that no open scope holds, which the
    /// top scope's exit does, from an earlier REPL line.
    pub(super) ended_earlier: Vec<DyadPtr>,
    /// Items parsed at depth 0 and not yet run. Where the scope's lines are lines of their own,
    /// `drain` runs them when the pass needs a value, the scope's own run otherwise; where they
    /// are parts of the line a call or a quote's word stands in, that call or word runs them, or
    /// a point where the pass needs a value runs them first.
    pub(super) unrun: Vec<UnrunLine>,
    /// Where the line being parsed builds something that runs only when the line runs, one start
    /// per node: what a call the pass runs while it parses must run first (›The pass runs only as
    /// far as it must, in order, and never twice‹ [[R288]]).
    pub(super) runs: Vec<usize>,
    /// The same for the closed lines `unrun` does not hold, such as a condition's.
    closed_runs: Vec<usize>,
    /// The `type ?` boxes read after a part of the line being parsed that runs and cannot run
    /// first, each with where it was read: until the line closes, each stands for itself
    /// (`Parser::unsettled_at`).
    pub(super) unsettled: Vec<(DyadPtr, usize)>,
    /// The last line the pass ran, or ran or read a part of, for what the parse of the line being
    /// parsed needed, where another run of it may give or do something else.
    pub(super) read_now: Option<usize>,
    /// The pass read the type a line of the scope gives the name it declares: no part of what the
    /// name's value is made by, but of the line the scope stands in.
    typed_now: bool,
    /// The nodes standing for values with an end of their own that the pass ran early in the
    /// line being parsed, or in a scope closed inside it: the line takes them when it closes,
    /// and what nothing took ends where it ends or faults.
    pub(super) stood: Vec<DyadPtr>,
    /// Where in `stood` what the run under way makes goes ([`Parser::run_held`]): nothing before
    /// it leaves the list until that run ends.
    pub(super) stood_from: usize,
    /// The lines the pass has run, up to which a fault's end ends what they hold.
    pub(super) ran: usize,
    /// Names this scope holds, or at the top level an earlier REPL line, whose ending line in
    /// a nested scope the pass has run: a fault's end frees them no more.
    reached: Vec<DyadPtr>,
    /// The block node whose `dyads` hold the items, when the scope runs as one
    /// later: a drain leaves its cursor on the frame. None at the top level and in a type body.
    pub(super) scope: Option<DyadPtr>,
    /// A `[…]`: its items go whole to the call that takes them, never pending
    /// (DESIGN ›A bracket goes to the call whole‹).
    pub(super) list: bool,
    /// A call's argument list, which is never the scope its lines stand in: at its close, what
    /// it holds for `&` goes to the scope the call stands in. It holds the callee where the call
    /// knows it before it reads the list, whose parameters say where each line lands.
    pub(super) arguments: Option<Option<DyadPtr>>,
    /// Its values read so far, where it is such a list.
    pub(super) parts: Vec<in_use::Part>,
    /// A quote's parts read so far, its text and its `{…}` alike, which are its lines: they go to
    /// the word that reads the quote, and one the pass ran first stands here for the value it
    /// gave.
    pub(super) quote: Option<Vec<DyadPtr>>,
    /// The names `exit` holds for `&`: values `&` landed here, and those an argument list
    /// read here handed on.
    address_holds: Vec<DyadPtr>,
    /// Where the callee starts whose argument list a call is reading, with the callee where the
    /// call knows it: a `(` right after it opens that list.
    arguments_after: Option<(usize, Option<DyadPtr>)>,
    /// The tape cells and lines a check in this scope has narrowed, each with the type
    /// its read yields.
    pub(super) narrowed: Vec<(CellKey, DyadPtr)>,
    /// A `-> void` function's body, or a `{ … }`, which gives the scope itself: a line that
    /// gives a value is refused, with this.
    gives_none: Option<ParseError>,
    /// The scope's value is the value of the line it stands in, its construct starting the line.
    passes_out: bool,
    /// Where the lines of a `( … )` that starts its line begin, until a name passing out through
    /// it asks whether what follows its closer takes its place ([`Parser::settle_passes_out`]).
    lines_at: Option<usize>,
    /// A name an enclosing scope holds was given out through the line being parsed: the line
    /// must give it on, so a reader that takes the construct the line starts with is refused.
    moves_through: bool,
    /// A line inside the line being parsed gave a name this scope holds, or its address, and
    /// it was not moved: the line may not give it as this scope's value.
    gives_held: bool,
    /// How the line that ended the scope ends, and that line, once one did: every line after it
    /// is refused.
    ended_by: Option<(Flow, Cell)>,
    /// A program's or an imported file's top level, which a line that gives a value ends.
    top: bool,
    /// The program's own scope, no sub-parse's, whose end is the program's.
    pub(super) program: bool,
    /// Once a line the pass ran gave the scope its value, that line's index: the lines after
    /// never run, nor do those of the scopes open inside it.
    given_at: Option<usize>,
    /// What the line that gave the program its value left over, kept past the line's run for its
    /// echo to read, until [`Self::end_left_over`]: where the runtime's values of it begin, and
    /// those the pass ran early that stand in it.
    tail: Option<(usize, Vec<DyadPtr>)>,
    /// A `( … )` a reader to its left may take as data, line by line, rather than as a scope.
    cell: bool,
    /// In such a cell, the first line refused as a line of a scope, with where it starts: the
    /// refusal stands once the cell's line closes, unless a reader took the lines as data.
    held_back: Option<(usize, ParseError)>,
    /// In such a cell, its lines that are `?` alone: code not written yet unless a reader takes
    /// the cell's lines as data before the line it stands in closes.
    unknown: Vec<UnknownLine>,
    /// A `{ … }`'s lines: the value they make.
    pub(super) kept: Option<KeptValue>,
    /// The names declared here that hold a `T!`: one nothing read is refused as the scope closes.
    pub(super) fallible_names: Vec<FallibleName>,
    /// Whether a line held for the run lands as a `catch`'s arm in it, or in a scope closed in it,
    /// so paths joined here may each say otherwise who owns the value ([`Parser::settle`]).
    settles: bool,
}

/// A name declared holding a `T!`, where it is written, and where a read first reached it, with
/// whether one reached it anywhere else too.
pub(super) struct FallibleName {
    pub(super) binding: DyadPtr,
    pub(super) at: usize,
    pub(super) read_at: Option<usize>,
    pub(super) read_again: bool,
}

/// Where a construct with arms, `if` or `catch`, stood as it read them: `depth`, the open scopes
/// around it; in the ended log, where its arms began and where its then arm ended; among the
/// returns, where its condition began, where its then arm began and where it ended.
pub(super) struct ArmMarks {
    pub(super) depth: usize,
    pub(super) log_start: usize,
    pub(super) log_then: usize,
    pub(super) returns_start: usize,
    pub(super) returns_then: usize,
    pub(super) returns_else: usize,
}

/// A line that is `?` alone, of a `( … )` a reader may yet take as data: the scope holding it,
/// its index there, and the code not written yet it stands as until a reader takes the lines.
#[derive(Clone, Copy)]
pub(super) struct UnknownLine {
    scope: DyadPtr,
    at: usize,
    node: DyadPtr,
    /// Where the `?` starts.
    start: usize,
}

/// The value a `{ … }` makes, while its lines are read: the record a `fn` written in it reads its
/// sibling names through, as a `static` function reads its value's fields (›A type body describes
/// one level‹ [[R222]]).
pub(super) struct KeptValue {
    /// The record type, made when a `fn` written here first needs it and laid out when the `}`
    /// closes it; null until then.
    pub(super) ty: DyadPtr,
    /// Each `fn` written here that reads the value, with the names it read them among, in
    /// field order: the record's first fields must still be those names when it is laid out.
    pub(super) readers: Vec<(DyadPtr, Vec<DyadPtr>)>,
    /// How many function frames and definitions are open around its own lines.
    pub(super) depth: (usize, usize),
    /// Its names lie in the program frame, which every call reaches.
    pub(super) in_program_frame: bool,
}

impl OpenScope {
    /// A program's or an imported file's top level (›A scope's value is what it evaluates to, and
    /// `return` is an optional early exit from the enclosing function‹ [[R207]]).
    pub(super) fn top_level() -> Self {
        OpenScope { top: true, ..OpenScope::default() }
    }

    /// The program's own top level.
    pub(super) fn program() -> Self {
        OpenScope { program: true, ..OpenScope::top_level() }
    }

    /// A block of lines of their own, held by the scope node `scope`.
    pub(super) fn block(scope: DyadPtr) -> Self {
        OpenScope { scope: Some(scope), ..OpenScope::default() }
    }

    /// The scope of a `( … )` that is a cell of the line it stands in.
    pub(super) fn bracket(scope: DyadPtr) -> Self {
        OpenScope { cell: true, ..OpenScope::block(scope) }
    }

    /// How many of the scope's lines completed when its end is reached, as
    /// [`ExitItem::held_at`] reads it: up to the line that gave it its value, else all.
    pub(super) fn reached_lines(&self) -> usize {
        self.given_at.map_or(self.lines, |at| at + 1)
    }

    /// A quote's parts, read by `print`, `abort` or a raise.
    pub(super) fn quote() -> Self {
        OpenScope { quote: Some(Vec::new()), ..OpenScope::default() }
    }

    /// Whether the scope's lines are lines of their own, which run where the scope runs; an
    /// argument list's and a `[…]`'s are parts of the line the call that takes them stands in
    /// (›A bracket goes to the call whole‹ [[R228]]), and a quote's of the line its word stands in.
    pub(super) fn own_lines(&self) -> bool {
        !self.list && self.arguments.is_none() && self.quote.is_none()
    }

    /// Line `line`, a part of the line being parsed that the pass ran first, stands for `value` in
    /// its place: among a quote's parts, or in the bracket's scope, which the call that takes it
    /// reads.
    ///
    /// # Safety
    /// `line` must be one of the scope's lines, and `value` a reduced dyad from the store.
    pub(super) unsafe fn stand(&mut self, line: usize, value: DyadPtr) {
        match &mut self.quote {
            Some(parts) => parts[line] = value,
            None => {
                let scope = self.scope.expect("a bracket's lines are lines of its block node");
                // SAFETY: the caller's contract; `scope` is the bracket's block node.
                unsafe { crate::identities::scope::set_item(scope, line, value) };
            }
        }
    }

    /// The closed lines of an argument list, a `[…]` or a quote, each part the pass ran first as
    /// the value it gave.
    pub(super) fn parts(&self) -> Vec<DyadPtr> {
        match &self.quote {
            Some(parts) => parts.clone(),
            // SAFETY: a bracket's block node holds its closed lines in its `dyads`.
            None => self
                .scope
                .and_then(|scope| unsafe { crate::identities::scope::exprs_of(scope) })
                .map_or_else(Vec::new, <[_]>::to_vec),
        }
    }

    /// The values the pass ran early that stand in the scope's lines, closed or not, taken out.
    pub(super) fn take_stood(&mut self) -> Vec<DyadPtr> {
        let mut stood = self.tail.as_mut().map_or_else(Vec::new, |(_, s)| std::mem::take(s));
        stood.extend(self.unrun.iter_mut().flat_map(|u| std::mem::take(&mut u.stood)));
        stood.append(&mut self.stood);
        stood
    }

    /// What the lines the pass ran made that nothing took ends: the line that gave the program
    /// its value first, then what stands in the scope's lines after it.
    fn end_left_over(&mut self, rt: &mut crate::run::Runtime) -> Result<(), crate::run::RunError> {
        use crate::identities::drop_model::{end_line, end_stood};
        // SAFETY: the values since `held` are the giving line's, live until now; each stood node
        // is one `ran_value` built, its value live until something takes it.
        unsafe {
            let ended = match self.tail.take() {
                Some((held, stood)) => end_line(rt, held, Ok(())).and(end_stood(rt, &stood)),
                None => Ok(()),
            };
            ended.and(end_stood(rt, &self.take_stood()))
        }
    }

    /// How far the line being parsed has gone in what it holds, ends, runs and gives, its
    /// comments and the values the pass ran early apart: a constructor that failed part-way left
    /// the line as it found it where this is unchanged.
    pub(super) fn line_reach(&self) -> [usize; 9] {
        [
            self.exit.len(),
            self.ended.len(),
            self.unrun.len(),
            self.address_holds.len(),
            self.narrowed.len(),
            self.unsettled.len(),
            self.closed_runs.len(),
            usize::from(self.moves_through),
            usize::from(self.gives_held),
        ]
    }

    /// How many comments were lifted out of the line being parsed so far.
    pub(super) fn prose_mark(&self) -> usize {
        self.prose.len()
    }

    /// The comments lifted since `mark`, taken off the line.
    pub(super) fn prose_since(&mut self, mark: usize) -> Vec<DyadPtr> {
        self.prose.split_off(mark.min(self.prose.len()))
    }
}

/// A function node's value record, in order: input `record`, return type,
/// body, compiled `callable` (null until compiled), frame size, outer names
/// (DESIGN ›Execution is function application‹).
pub const FN_INPUT: usize = 0;

pub const FN_OUTPUT: usize = 1;

pub const FN_BODY: usize = 2;

/// A `callable` node (`[entry: @exec, convention]`), null until compiled.
pub const FN_BCODE: usize = 3;

/// A `u64` leaf: the frame's byte size, parameters first, then the locals at
/// their offsets; null for none. Both tiers read it on entry.
pub const FN_FRAME: usize = 4;

/// An `array` of the bindings of the outer names the body reads, in
/// first-read order, or null; read at every call (DESIGN ›`move` and `free`
/// are static‹).
pub const FN_OUTER: usize = 5;

/// A `u64` leaf of [`RECEIVER_READS`] and [`RECEIVER_WRITES`] bits: whether a
/// `static` function's body reads or writes a field of its value; null for a function whose
/// first parameter is no such value ([`takes_value`]).
pub const FN_RECEIVER: usize = 6;

/// A `u64` leaf of [`EFFECT_RUNS`], [`EFFECT_UNSEEN`] and [`EFFECT_ENDS`] bits; null for none. The
/// seed's own slot, past [`FN_FIELDS`], so no program reads it.
pub const FN_EFFECT: usize = 7;

/// An `array` of the bindings of the writable `static`s the body declares, or null: what a call
/// reads besides its arguments and its outer names. The seed's own slot, as [`FN_EFFECT`] is.
pub const FN_STATICS: usize = 8;

/// The first `?` written in place of code that a call of the function may reach, in its body
/// or through a call it makes, an `unwritten` node; null for none. Read at every call. The
/// seed's own slot, as [`FN_EFFECT`] is.
pub const FN_UNKNOWN: usize = 9;

/// The type whose `free` line built the function, the node the line was read in; null for any
/// other function. The seed's own slot, as [`FN_EFFECT`] is.
pub const FN_TEARDOWN: usize = 10;

/// The function a finder is made of, a copy whose body gives the address the original's reads
/// through ([`crate::identities::read::call_place`]); null for any other function. The seed's own
/// slot, as [`FN_EFFECT`] is.
pub const FN_FINDS: usize = 11;

/// An `array` of the memory the body may end, each three words: the outer name or parameter it is
/// reached from, null through a pointer; the type of the place that owns it, both null for any
/// memory; and the last step to that place, a field's binding or an element's index as a literal,
/// null where it is not known. The type `fn` says instead that the body calls a function it was
/// handed while it uses something inside that parameter. Null for none. Read at every call. The
/// seed's own slot, as [`FN_EFFECT`] is.
pub const FN_MOVES: usize = 12;

pub const FN_SLOTS: usize = FN_MOVES + 1;

/// The fields a program reads, in slot order.
pub const FN_FIELDS: [&str; FN_EFFECT] =
    ["input", "output_type", "body", "bcode", "frame", "outer", "receiver"];

/// The body does what a caller sees besides its value: it prints, allocates, writes a place
/// outside its own frame, or calls a function that does.
pub const EFFECT_RUNS: u64 = 1;

/// The body does or reads what is known only when it runs: a line parsed only then, a
/// `type ( … )` built only then, or a call of a function that holds one.
pub const EFFECT_UNSEEN: u64 = 2;

/// The body makes a value whose end does what a caller sees, though it may hand that value on.
pub const EFFECT_ENDS: u64 = 4;

/// Refuses a value a function hands on through a pointer result, `made` as `handed_ends` reads
/// it, that the result does not say: a borrow under an owning `@T`, or, where the result is
/// written (`written`, the source after `->`), a value made under a plain one. The result is read
/// through its relations, and a `T!` result as its `T`. A result of any other type owns what it
/// gets either way (›A last value moves out‹ [[R66]]). No `written` is a `run`.
///
/// # Safety
/// `output` must be the result type node of the function whose body closes.
unsafe fn check_handed(
    types: &Core,
    output: DyadPtr,
    written: Option<&str>,
    made: Option<bool>,
) -> Result<(), ParseError> {
    let Some(result) = PointerResult::of(types, output) else {
        return Ok(());
    };
    let owns = !crate::identities::meta::destructor_of(result.pointer).is_null();
    match (made, written) {
        (Some(false), Some(_)) if owns => Err(ParseError::OwnResultBorrows),
        (Some(false), None) if owns => Err(ParseError::RunReturnBorrows),
        (Some(true), Some(text)) if !owns => Err(match result.rewritten(types, text) {
            Some(owning) => ParseError::HandsOnMade(owning),
            None => ParseError::HandsOnMadeNamed(result.written_out(types)),
        }),
        _ => Ok(()),
    }
}

/// A pointer result as its type is built: the gates of the relation over the whole, those of the
/// relation over the `T` of a `T!` whose `T` is the pointer, and the pointer under them.
struct PointerResult {
    outer: Vec<DyadPtr>,
    member: Option<Vec<DyadPtr>>,
    pointer: DyadPtr,
}

impl PointerResult {
    /// `output` read apart; `None` where it is no pointer and no `T!` of one.
    ///
    /// # Safety
    /// `output` must be null or a type node from the store.
    unsafe fn of(types: &Core, output: DyadPtr) -> Option<Self> {
        use crate::identities::{gate, hole, union};
        let top = crate::identities::type_identity_of(types, output).unwrap_or(output);
        let under = gate::under(top);
        let (member, pointer) = match union::fallible_members(types, under) {
            Some((value, _)) => {
                let t = hole::gated_type_in(value);
                let mut words = gate::set_of(t);
                // The union's parse gives `offset`; a written result never says it.
                words.retain(|&word| word != types.offset);
                (Some(words), gate::under(t))
            }
            None => (None, under),
        };
        crate::identities::numtype::is_pointer_type(pointer).then(|| Self {
            outer: gate::set_of(top),
            member,
            pointer,
        })
    }

    /// `written`, the source after `->`, with `own` right before the pointer, where its leading
    /// relation words are the type's own and so the rest spells the pointer, which alone `own`
    /// stands before (›Three fail-closed ownership rules, and `-> own @T`‹ [[R62]]). A relation
    /// over a `T!` is left off: a result's type ends at its first `(`, so nothing writes one over
    /// `(own @T)!`.
    fn rewritten(&self, types: &Core, written: &str) -> Option<String> {
        let (outer, rest) = after_gates(types, written, &self.outer)?;
        Some(match &self.member {
            None => with_words(outer, &format!("own {rest}")),
            Some(member) => {
                let (inner, pointer) = after_gates(types, rest.strip_suffix('!')?, member)?;
                format!("({})!", with_words(inner, &format!("own {pointer}")))
            }
        })
    }

    /// The result with its pointer type written out, `@T`, `own` right before it, as
    /// [`Self::rewritten`] writes it.
    fn written_out(&self, types: &Core) -> String {
        let spelled = |gates: &[DyadPtr]| {
            let words = crate::identities::gate::words(types);
            let spelled = gates.iter().filter_map(|&g| words.iter().find(|&&(id, _)| id == g));
            spelled.map(|&(_, word)| word).collect::<Vec<_>>().join(" ")
        };
        match &self.member {
            None => with_words(&spelled(&self.outer), "own @T"),
            Some(member) => format!("({})!", with_words(&spelled(member), "own @T")),
        }
    }
}

/// `text`, with brackets that enclose all of it taken off, split after its leading gate words
/// where those words are the gates `gates`: the words as written, and what follows them.
fn after_gates<'t>(types: &Core, text: &'t str, gates: &[DyadPtr]) -> Option<(&'t str, &'t str)> {
    let mut text = text.trim();
    while let Some(inner) = text.strip_prefix('(').and_then(|t| t.strip_suffix(')')) {
        let mut depth = 0usize;
        let enclosed = inner.chars().all(|c| {
            match c {
                '(' => depth += 1,
                ')' if depth == 0 => return false,
                ')' => depth -= 1,
                _ => {}
            }
            true
        });
        if !enclosed {
            break;
        }
        text = inner.trim();
    }
    let words = crate::identities::gate::words(types);
    let mut rest = text;
    let mut found = Vec::new();
    loop {
        let end = rest.find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(rest.len());
        let Some(&(gate, _)) = words.iter().find(|&&(_, word)| word == &rest[..end]) else {
            break;
        };
        found.push(gate);
        rest = rest[end..].trim_start();
    }
    let mut gates = gates.to_vec();
    found.sort_unstable();
    gates.sort_unstable();
    (found == gates).then(|| (text[..text.len() - rest.len()].trim_end(), rest))
}

fn with_words(words: &str, rest: &str) -> String {
    if words.is_empty() {
        rest.to_string()
    } else {
        format!("{words} {rest}")
    }
}

pub const RECEIVER_READS: u64 = 1;

pub const RECEIVER_WRITES: u64 = 2;

/// `0` when the slot is null (no parameters and no locals).
///
/// # Safety
/// `fn_node` must be a function node whose value is the `FN_SLOTS`-word record
/// `fn_over_body` builds.
pub unsafe fn fn_frame_size(fn_node: DyadPtr) -> usize {
    let frame = *(dyad::value(fn_node) as *const DyadPtr).add(FN_FRAME);
    if frame.is_null() {
        0
    } else {
        std::ptr::read_unaligned(dyad::value(frame) as *const u64) as usize
    }
}

/// Empty for a function that reads none, and for one whose body is still being parsed.
///
/// # Safety
/// `fn_node` must be a function node: the operands `fn_over_body` builds, the early
/// signature included.
pub unsafe fn fn_outer<'a>(fn_node: DyadPtr) -> &'a [DyadPtr] {
    let outer = *(dyad::value(fn_node) as *const DyadPtr).add(FN_OUTER);
    if outer.is_null() {
        &[]
    } else {
        crate::identities::array::items(outer)
    }
}

/// Empty for a function that declares none, and for one whose body is still being parsed.
///
/// # Safety
/// As [`fn_outer`].
pub unsafe fn fn_statics<'a>(fn_node: DyadPtr) -> &'a [DyadPtr] {
    let statics = *(dyad::value(fn_node) as *const DyadPtr).add(FN_STATICS);
    if statics.is_null() {
        &[]
    } else {
        crate::identities::array::items(statics)
    }
}

/// Whether the body of `f` has been read, so its other slots are filled.
///
/// # Safety
/// `f` must be a `fn` node from the store.
pub(crate) unsafe fn fn_built(f: DyadPtr) -> bool {
    let slots = dyad::value(f) as *const DyadPtr;
    !(*slots.add(FN_BODY)).is_null() || !(*slots.add(FN_BCODE)).is_null()
}

/// The [`FN_UNKNOWN`] node; null for anything but a built function node.
///
/// # Safety
/// `f` must be a resolved dyad from the store.
pub(crate) unsafe fn fn_unknown(f: DyadPtr) -> DyadPtr {
    if !crate::identities::meta::is_function(f) {
        return std::ptr::null_mut();
    }
    *(dyad::value(f) as *const DyadPtr).add(FN_UNKNOWN)
}

/// Whether `f` is a function a type's `free` line built ([`FN_TEARDOWN`]).
///
/// # Safety
/// `f` must be a resolved dyad from the store.
pub(crate) unsafe fn is_teardown(f: DyadPtr) -> bool {
    crate::identities::meta::is_function(f)
        && !(*(dyad::value(f) as *const DyadPtr).add(FN_TEARDOWN)).is_null()
}

/// Whether `f` is a finder ([`FN_FINDS`]).
///
/// # Safety
/// `f` must be a resolved dyad from the store.
pub(crate) unsafe fn is_finder(f: DyadPtr) -> bool {
    crate::identities::meta::is_function(f)
        && !(*(dyad::value(f) as *const DyadPtr).add(FN_FINDS)).is_null()
}

/// The function the finder `f` is made of ([`FN_FINDS`]).
///
/// # Safety
/// `f` must be a finder from the store.
pub(crate) unsafe fn found_by(f: DyadPtr) -> DyadPtr {
    *(dyad::value(f) as *const DyadPtr).add(FN_FINDS)
}

/// The [`FN_RECEIVER`] bits; `0` for anything but a built function node.
///
/// # Safety
/// `f` must be a resolved dyad from the store.
pub(crate) unsafe fn fn_receiver(f: DyadPtr) -> u64 {
    if !crate::identities::meta::is_function(f) {
        return 0;
    }
    let leaf = *(dyad::value(f) as *const DyadPtr).add(FN_RECEIVER);
    if leaf.is_null() {
        0
    } else {
        std::ptr::read_unaligned(dyad::value(leaf) as *const u64)
    }
}

/// Whether the built function `f` takes the value it works on as a first parameter the
/// signature leaves out, which a call through a place hands the no-value word: its
/// [`FN_RECEIVER`] leaf is set, as [`Parser::note_takes_value`] sets it.
///
/// # Safety
/// `f` must be a function node from the store.
pub(crate) unsafe fn takes_value(f: DyadPtr) -> bool {
    !(*(dyad::value(f) as *const DyadPtr).add(FN_RECEIVER)).is_null()
}

/// The [`FN_EFFECT`] bits, with [`EFFECT_RUNS`] where a `static` function writes its value;
/// `0` for anything but a built function node.
///
/// # Safety
/// `f` must be a resolved dyad from the store.
pub(crate) unsafe fn fn_effect(f: DyadPtr) -> u64 {
    if !crate::identities::meta::is_function(f) {
        return 0;
    }
    let leaf = *(dyad::value(f) as *const DyadPtr).add(FN_EFFECT);
    let bits =
        if leaf.is_null() { 0 } else { std::ptr::read_unaligned(dyad::value(leaf) as *const u64) };
    let writes = fn_receiver(f) & RECEIVER_WRITES != 0;
    bits | if writes { EFFECT_RUNS } else { 0 }
}

/// What [`FN_MOVES`] holds; none for anything but a built function node, and any memory for one
/// the parse has no body of, whose effect is not known.
///
/// # Safety
/// `f` must be null or a resolved dyad from the store.
pub(super) unsafe fn fn_moves(types: &Core, f: DyadPtr) -> Vec<in_use::Moves> {
    use in_use::Moves;
    if f.is_null() || !crate::identities::meta::is_function(f) {
        return Vec::new();
    }
    let slots = dyad::value(f) as *const DyadPtr;
    let moves = *slots.add(FN_MOVES);
    if !moves.is_null() {
        let (each, _) = crate::identities::array::items(moves).as_chunks();
        return each.iter().map(|words| Moves::of_words(types, words)).collect();
    }
    let unseen = (*slots.add(FN_BODY)).is_null() && fn_effect(f) & EFFECT_UNSEEN != 0;
    unseen.then(|| Moves::of_foreign(types)).into_iter().collect()
}

/// Whether `f` is a built function that, as far as is known, does nothing its caller answers for
/// but read the names of [`fn_outer`].
///
/// # Safety
/// As [`fn_moves`].
pub(crate) unsafe fn only_reads(types: &Core, f: DyadPtr) -> bool {
    crate::identities::meta::is_function(f)
        && fn_built(f)
        && fn_effect(f) == 0
        && fn_receiver(f) == 0
        && fn_unknown(f).is_null()
        && fn_statics(f).is_empty()
        && fn_moves(types, f).is_empty()
}

/// Deliberately no scope unwrapping: a sequence-valued condition may carry
/// effectful non-tail expressions a fold would silently drop.
///
/// # Safety
/// `node` must be a valid dyad from the store.
pub(crate) unsafe fn bool_literal_value(types: &Core, node: DyadPtr) -> Option<bool> {
    let node = types.through(node);
    if dyad::ty(node) != types.bool_ {
        return None;
    }
    Some(std::ptr::read_unaligned(dyad::value(node) as *const i32) != 0)
}

/// The line a condition's value is read from at parse: past each block whose other lines are
/// comments and that ends no name, a comment being void (›Text literals are plain values;
/// `#` is the one comment constructor‹ [[R160]]); a block with any other line stays itself, as
/// a fold would drop what that line runs.
///
/// # Safety
/// `cond` must be a reduced dyad from the store.
unsafe fn condition_value(types: &Core, mut cond: DyadPtr) -> DyadPtr {
    use crate::identities::{numtype::is_comment_type, scope};
    while dyad::ty(cond) == types.scope && scope::exit_items(cond).is_empty() {
        let mut values = scope::lines_run(cond).filter(|&l| !is_comment_type(dyad::ty(l)));
        match (values.next(), values.next()) {
            (Some(only), None) => cond = only,
            _ => break,
        }
    }
    cond
}

/// A cell or line of the tape, by the tape's place, a literal index and the line.
pub(crate) type CellKey = (DyadPtr, i32, crate::identities::tape::Line);

/// `tape[k]:type == T` or `!=` with `T` a number type or `type`, either side first, or
/// `tape[k]:type ⊆ T` with `T` a number type, each under any number of `not`, or the same of
/// `tape[0].f:type` for a `dyad` field `f`: the cell or field checked, the type it narrows to, and
/// whether the branch that holds is the `then`.
///
/// # Safety
/// `cond` must be a reduced dyad from the store.
unsafe fn type_check_of(types: &Core, cond: DyadPtr) -> Option<(CellKey, DyadPtr, bool)> {
    let cond = types.through(cond);
    if dyad::ty(cond) == types.not_ {
        let (key, ty, holds) = type_check_of(types, *(dyad::value(cond) as *const DyadPtr))?;
        return Some((key, ty, !holds));
    }
    let subset = dyad::ty(cond) == types.subset;
    let eq = subset || crate::identities::mint::origin(dyad::ty(cond)) == types.eq;
    if !eq && crate::identities::mint::origin(dyad::ty(cond)) != types.ne {
        return None;
    }
    let ops = dyad::value(cond) as *const DyadPtr;
    let (l, r) = (types.through(*ops), types.through(*ops.add(1)));
    let is_read = |n: DyadPtr| crate::identities::tape::is_line_type_read(types, n);
    let (read, ty) = if is_read(l) {
        (l, r)
    } else if is_read(r) && !subset {
        (r, l)
    } else {
        return None;
    };
    let number = crate::identities::is_numtype_node(types, ty)
        || crate::identities::meta::is_node_valued(ty);
    if !number && (subset || ty != types.type_) {
        return None;
    }
    crate::identities::tape::type_read_key(types, read).map(|key| (key, ty, eq))
}

/// `{type: callee, value: [args…, null]}`: null-terminated so `run` can count
/// the arguments; a nullary call is a leaf, its one zero word the terminator.
pub(crate) fn build_call(store: &mut Store, callee: DyadPtr, args: &[DyadPtr]) -> DyadPtr {
    if args.is_empty() {
        return store.alloc_leaf(callee);
    }
    let mut ops = args.to_vec();
    ops.push(std::ptr::null_mut());
    store.alloc_words(callee, &ops)
}

/// The words of a null-terminated run, the terminator left out: a call's arguments as
/// `build_call` laid them, a list operand's tail.
///
/// # Safety
/// `p` must point at a null-terminated run of node words.
pub unsafe fn null_terminated<'a>(p: *const DyadPtr) -> &'a [DyadPtr] {
    let n = (0..).take_while(|&i| !(*p.add(i)).is_null()).count();
    std::slice::from_raw_parts(p, n)
}

impl<'a> Parser<'a> {
    /// The function a held run body is for one field-type set: the cells lexed
    /// at the definition are constructed now, over the type's own scopes and one
    /// unnamed parameter per field. Entered on the type first, so a recursive use resolves to it.
    ///
    /// # Safety
    /// `ty` must carry a record whose run body is `held`; `key` one type per
    /// instance field.
    pub(super) unsafe fn construct_run_body(
        &mut self,
        ty: DyadPtr,
        held: DyadPtr,
        key: &[DyadPtr],
        at: usize,
        spelling: &str,
    ) -> Result<DyadPtr, ParseError> {
        let types = self.types;
        let text = crate::identities::run_body::text_of(held);
        let tape = &*crate::identities::run_body::cells_of(held);
        let (cells, origin) = (tape.held_cells(), tape.written_at());
        // The type's own scope over what encloses its fields', whose names the run's parameters
        // are: a hole stands where the fields' scope does.
        let mut chain = vec![crate::identities::meta::body_of(ty)];
        let mut scope =
            crate::identities::scope::parent_of(crate::identities::meta::record_scope_of(ty));
        while !scope.is_null() {
            chain.push(scope);
            scope = crate::identities::scope::parent_of(scope);
        }
        let mut nested = ScopeStack::new();
        for &scope in chain[1..].iter().rev() {
            nested.push(scope);
        }
        nested.push_hole();
        nested.push(chain[0]);
        let base_depth = nested.depth();
        let spec = self.rt.store.alloc_words(types.fn_type, &[std::ptr::null_mut(); FN_SLOTS]);
        crate::identities::run_body::insert(self.rt.store, types, held, key, spec);

        let cx = Context {
            feed: Some(Feed { cells, next: 0, base_depth, in_run_order: false }),
            origin,
            ..Context::nested(&self.cx, text, nested)
        };
        let g = self.enter(cx);
        let inner = g.0.construct_run_body_in(ty, key, spec);
        let inner_pos = g.0.cx.pos;
        drop(g);

        match inner {
            Ok(f) => {
                // A run that is one instruction over the fields is that instruction, kept on the
                // mint, and its nodes jump to it.
                if let Some(instruction) = crate::identities::instruction::named_by(types, f) {
                    crate::identities::meta::keep_instruction(ty, instruction);
                }
                Ok(f)
            }
            Err(e) => {
                crate::identities::run_body::remove(self.rt.store, types, held, key);
                self.cx.pos = at;
                Err(ParseError::RunBodyFailed {
                    name: spelling.to_string(),
                    rendered: crate::report::render(
                        &format!("run body of `{spelling}`"),
                        text,
                        inner_pos,
                        &crate::report::parse_message(&e),
                    ),
                })
            }
        }
    }

    /// Over the swapped-in state: the hidden parameter record, the return
    /// type (the type the set holds in the field `output_type`, else the type's
    /// `static output_type`, else `void`), and the body read as a function's, filling `spec`.
    ///
    /// # Safety
    /// As `construct_run_body`; `spec` the `fn` node minted for the set.
    unsafe fn construct_run_body_in(
        &mut self,
        ty: DyadPtr,
        key: &[DyadPtr],
        spec: DyadPtr,
    ) -> Result<DyadPtr, ParseError> {
        let types = self.types;
        let fields =
            crate::identities::array::items(crate::identities::meta::record_fields_of(ty)).to_vec();
        let field_bindings =
            crate::identities::array::items(crate::identities::meta::record_field_bindings_of(ty));
        // The parameters are the fields alone, in order, each under its field's name: a
        // node's operands are its fields, and its call passes exactly those.
        let names: Vec<String> = field_bindings.iter().map(|&b| Binding::spelling(b)).collect();
        let output_field = self.output_field(ty);
        let mut params: Vec<(Option<&str>, DyadPtr)> = Vec::with_capacity(fields.len());
        let mut output_name = None;
        for (i, &field_type) in key[..fields.len()].iter().enumerate() {
            let name = names.get(i).map(String::as_str);
            let ty = if output_field == Some(i) {
                // The field names the type this node's run gives, so `output_type 1` reads
                // `i32 1`; its parameter place goes unnamed.
                output_name = name;
                params.push((None, types.type_));
                continue;
            } else if field_type == types.scope || field_type == types.square_brackets {
                // A bracket parameter, typeless: the bracket the node's field holds, read by
                // its lines.
                std::ptr::null_mut()
            } else {
                field_type
            };
            params.push((name, ty));
        }
        let static_output = self.declared_output_type(ty);
        let output = output_field.map(|i| key[i]).or(static_output).unwrap_or(types.void_);
        let (input, places) = self.hidden_param_record(&params, 0)?;
        self.cx.run_fields = Some((ty, places.clone(), spec));
        let param_scope = crate::identities::meta::record_scope_of(input);
        self.cx.scopes.push(param_scope);
        let mut names_now = places.clone();
        let declared = match (output_name, output_field) {
            (Some(n), Some(i)) => {
                let binding = self.mint_binding(key[i], param_scope, n.as_bytes());
                self.declare_member(param_scope, n, binding, 0).map(|b| names_now[i] = b)
            }
            _ => Ok(()),
        };
        let declared = declared.and_then(|()| match static_output {
            Some(t) => self.declare_output_type(ty, t),
            None => Ok(()),
        });
        self.cx.scopes.pop();
        declared?;
        // The body was lexed where it is written, among the fields: a cell bound to a field now
        // names the parameter that stands for it.
        if let Some(feed) = self.cx.feed.as_mut() {
            for cell in &mut feed.cells {
                if let Some(i) = field_bindings.iter().position(|&f| f == cell.value(self.types)) {
                    cell.set_node(names_now[i]);
                }
            }
        }
        let signature =
            crate::identities::fn_mod::signature(self.rt.store, self.types, input, output)
                .map_err(ParseError::Run)?;
        let binding = std::ptr::null_mut();
        let f = self.fn_over_body(signature, input, &places, output, None, spec, binding)?;
        self.finish_facts(f)?;
        Ok(f)
    }

    /// Which of `ty`'s fields is its `type` field `output_type`, where each node's parse writes the
    /// type its run gives (›A mint's output type is written in its `static output_type`
    /// declaration; a type that does not mint has its parse write it into each node‹ [[R194]]).
    ///
    /// # Safety
    /// `ty` must carry a `RECORD_TAG` record.
    pub(super) unsafe fn output_field(&self, ty: DyadPtr) -> Option<usize> {
        let fields = crate::identities::array::items(crate::identities::meta::record_fields_of(ty));
        let mut scope = ScopeStack::new();
        scope.push(crate::identities::meta::record_scope_of(ty));
        scope
            .resolve(self.trie, crate::identities::mint::STATIC_FIELD)
            .ok()
            .and_then(|r| fields.iter().position(|&f| f == r.identity))
            .filter(|&i| crate::identities::hole::type_in(fields[i]) == self.types.type_)
    }

    /// The type `ty`'s own `static output_type` holds, what every node of it gives (›A mint's
    /// output type is written in its `static output_type` declaration; a type that does not mint
    /// has its parse write it into each node‹ [[R194]]); `None` when it declares none or the
    /// member holds no type.
    ///
    /// # Safety
    /// `ty` must be a record type from the store.
    pub(super) unsafe fn declared_output_type(&self, ty: DyadPtr) -> Option<DyadPtr> {
        use crate::identities::mint::STATIC_FIELD;
        let body = crate::identities::meta::body_of(ty);
        if body.is_null() {
            return None;
        }
        let mut members = ScopeStack::new();
        members.push(body);
        let found = members.resolve(self.trie, STATIC_FIELD).ok()?;
        let member = found.binding;
        let own = !member.is_null()
            && found.matched == STATIC_FIELD.len()
            && Binding::read(member).scope == body
            && crate::identities::gate::name_has(self.types, member, self.types.static_);
        if !own {
            return None;
        }
        let held = self.settled_type(self.types.through(member));
        crate::identities::type_identity_of(self.types, held)
    }

    /// The type's `static output_type`, declared over the member as a field of type `type` is,
    /// so `output_type lossy (lhs)` reads `f64 lossy (lhs)` in the run built for a type whose
    /// line gave `f64`; each cell of the held body the definition bound to the member now names
    /// it.
    ///
    /// # Safety
    /// `mint` must be a type with a body; `output` a type node.
    unsafe fn declare_output_type(
        &mut self,
        mint: DyadPtr,
        output: DyadPtr,
    ) -> Result<(), ParseError> {
        use crate::identities::mint::STATIC_FIELD;
        let scope = self.cx.scopes.current().expect("the run's parameters are open");
        let binding = self.mint_binding(output, scope, STATIC_FIELD.as_bytes());
        let binding = self.declare_member(scope, STATIC_FIELD, binding, 0)?;
        let mut members = ScopeStack::new();
        members.push(crate::identities::meta::body_of(mint));
        if let (Ok(origin), Some(feed)) =
            (members.resolve(self.trie, STATIC_FIELD), self.cx.feed.as_mut())
        {
            for cell in feed.cells.iter_mut().filter(|c| c.value(self.types) == origin.binding) {
                cell.set_node(binding);
            }
        }
        Ok(())
    }

    /// `(start, len)` of the text inside the `( … )` at the cursor, consumed
    /// with its brackets and constructed by nothing: an untaken branch dropped unlexed, a
    /// body held to be lexed later.
    pub(super) fn body_text_extent(&mut self) -> Result<(usize, usize), ParseError> {
        self.expect_open()?;
        let start = self.cx.pos;
        let close = self.skip_bracket(self.types.open_)?;
        Ok((start, close - start))
    }

    /// `fn`'s parse in Rust, which builds every `fn` read before identities/fn.logos gives its own
    /// (›A dependency cycle among core identities is broken with native versions first‹ [[R16]]).
    pub(crate) fn construct_fn(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        if !self.fn_head(tape)? {
            tape.set_constructed(0, true);
            return Ok(Constructed::Placed);
        }
        let (_, head) = self.cx.fn_head.as_ref().expect("read above");
        // SAFETY: `written` is a record node and `output` a type node, as `fn_head` read them.
        let signature = unsafe {
            crate::identities::fn_mod::signature(
                self.rt.store,
                self.types,
                head.written,
                head.output,
            )
        }
        .map_err(ParseError::Run)?;
        if !self.fn_body(tape, signature)? {
            tape.place(signature);
            for _ in 0..FN_HEAD_CELLS {
                tape.remove(1);
            }
        }
        Ok(Constructed::Placed)
    }

    /// The `( params ) -> ret` right of the `fn` at the center, read and put on the tape as a cell
    /// each: the parameters, a scope of their `x := T` lines, the `->`, the type, then the body's
    /// bracket, held, where one opens. `false`, the tape untouched, where `fn` takes nothing.
    ///
    /// `fn` reads its own bracket: built as any other, its lines would be locals of the scope the
    /// `fn` stands in (›An identity that changes what names mean inside its bracket, or when its
    /// body runs, reads its own bracket‹ [[R262]]).
    pub(crate) fn fn_head(&mut self, tape: &mut ParsingTape) -> Result<bool, ParseError> {
        let Some(literal) = self.own_bracket(tape) else {
            if !self.finds_right_side(tape) {
                return Ok(false);
            }
            return match tape.in_reach(1).copied() {
                Some(other) if self.is_bare_unknown(&other) => Ok(false),
                Some(other) => Err(self.fail_at(other.start, ParseError::ExpectedOpen)),
                None => Err(ParseError::ExpectedOpen),
            };
        };
        // The declaration's binding goes to the literal only where it is the whole value, the gate
        // words that gate it aside; elsewhere it waits for a literal deeper in the value.
        let claims = self.opens_value(tape);
        let pending = self.take_pending_binding();
        let frontier = std::mem::replace(&mut self.cx.pos, literal.start);
        let declared = if claims { pending } else { std::ptr::null_mut() };
        let head = self.read_field_type(|p| p.parse_fn_head(declared));
        if !claims {
            self.restore_pending_binding(pending);
        }
        let head = head?;
        self.cx.pos = frontier;

        let mut parameters = literal;
        parameters.set_node(self.parameter_lines(head.written));
        parameters.constructed = true;
        parameters.bracket = true;
        parameters.held = None;
        let source = self.cx.source;
        // SAFETY: the parse's source outlives its tape, and both nodes are from the store.
        let [mut arrow, mut output] = unsafe {
            [
                Cell::lexed(self.types.arrow_, source, head.arrow, head.result_at - head.arrow),
                Cell::lexed(head.output, source, head.result_at, head.result.len()),
            ]
        };
        arrow.constructed = true;
        output.constructed = true;
        tape.set_cell(1, parameters);
        tape.splice(2, vec![arrow, output]);
        if head.open {
            let mut body = literal;
            body.start = head.end;
            tape.insert(4, body);
        }
        self.cx.fn_head = Some((parameters.node(), head));
        Ok(true)
    }

    /// The lines `x := T` of the parameters `written`, as a scope that names nothing.
    fn parameter_lines(&mut self, written: DyadPtr) -> DyadPtr {
        use crate::identities::{array, declare, gate, hole, meta, scope};
        let (store, types) = (&mut *self.rt.store, self.types);
        let lines = scope::mint(store, types.scope, std::ptr::null_mut(), 0, 0);
        // SAFETY: `written` is the record `parse_record_taking` built, a binding for each field in
        // order, and `lines` the scope just minted.
        unsafe {
            scope::dyads(store, types.array_, lines);
            let names = array::items(meta::record_field_bindings_of(written));
            for (&name, &field) in names.iter().zip(array::items(meta::record_fields_of(written))) {
                let ty = hole::gated_type_in(field);
                let given =
                    if gate::is_node(ty) { store.alloc_head(ty, field as *mut u8) } else { field };
                let line = declare::build(store, types, name, given, field);
                scope::push_item(store, types.array_, lines, line);
            }
        }
        lines
    }

    /// A new signature over the head [`Self::fn_head`] put on `tape`, which `type_mint` does not
    /// keep yet.
    pub(super) fn fn_signature(&mut self, tape: &ParsingTape) -> Result<DyadPtr, ParseError> {
        let head = self.head_on(tape)?;
        let (written, output) = (head.written, head.output);
        // SAFETY: `written` is a record node and `output` a type node, as `parse_fn_head` read them.
        Ok(unsafe { crate::identities::fn_mod::unkept(self.rt.store, self.types, written, output) })
    }

    /// The head [`Self::fn_head`] put on `tape`, which still stands there.
    fn head_on(&self, tape: &ParsingTape) -> Result<&FnHead<'a>, ParseError> {
        match &self.cx.fn_head {
            Some((lines, head)) if tape.in_reach(1).is_some_and(|c| c.node() == *lines) => Ok(head),
            _ => Err(ParseError::Run(crate::run::RunError::FnOffPass)),
        }
    }

    /// The body right of the head [`Self::fn_head`] read last, built as the function's, typed by
    /// `signature`, which takes the place of the `fn` and of all it read. `false`, the tape
    /// untouched, where no body opens and none is asked for: `fn (…) -> T` is then the signature,
    /// as `i32` is a type (›`fn` is not a primitive: `fn (…) -> T` is a function's type, and its
    /// body the value‹ [[R199]]).
    pub(crate) fn fn_body(
        &mut self,
        tape: &mut ParsingTape,
        signature: DyadPtr,
    ) -> Result<bool, ParseError> {
        let head = self.head_on(tape)?;
        if !head.open && !head.member {
            return Ok(false);
        }
        let (_, head) = self.cx.fn_head.take().expect("it stands on the tape");
        let frontier = std::mem::replace(&mut self.cx.pos, head.end);
        let pending = self.take_pending_binding();
        let f = self.fn_of_head(head, signature);
        self.restore_pending_binding(pending);
        let f = f?;
        self.cx.pos = frontier;
        tape.place(f);
        for _ in 0..FN_HEAD_CELLS {
            tape.remove(1);
        }
        // The body's bracket.
        tape.remove(1);
        Ok(true)
    }

    /// The function `head` opens, typed by `signature`, its body at the cursor. A type body's
    /// member is given its node and its name, and its body waits ([`Self::build_waiting`]).
    fn fn_of_head(&mut self, head: FnHead<'a>, signature: DyadPtr) -> Result<DyadPtr, ParseError> {
        if !head.member {
            let FnHead { binding, input, params, output, result, .. } = head;
            let spec = std::ptr::null_mut();
            // SAFETY: `signature` is the one `fn`'s parse found for this head; `input`, `params`,
            // `output` and `binding` are those `parse_fn_head` read.
            return unsafe {
                let f = self.fn_over_body(
                    signature,
                    input,
                    &params,
                    output,
                    Some(result),
                    spec,
                    binding,
                )?;
                self.finish_facts(f)?;
                Ok(f)
            };
        }
        if head.slot == Some(SlotKind::Run) {
            let FnHead { binding, input, output, output_type, .. } = head;
            // SAFETY: as above.
            return unsafe { self.run_member(signature, input, output, output_type, binding) };
        }
        let mut head = head;
        let Some(kept) = head.kept.take() else {
            return Ok(self.await_body(head, signature));
        };
        self.cx.definitions.push(kept);
        // SAFETY: as above.
        let built = unsafe { self.member_over_body(&head, signature, std::ptr::null_mut()) };
        let def = self.cx.definitions.pop().expect("pushed above");
        let (f, receiver) = built?;
        if receiver != 0 {
            let open = self.cx.open.last_mut().expect("the `{ … }` is open");
            let kept = open.kept.as_mut().expect("the `fn` is written in a `{ … }`");
            kept.readers.push((head.binding, def.block.1));
        }
        Ok(f)
    }

    /// The function `head` opens over the body at the cursor, about the value of the definition
    /// open last, its first parameter, with how it uses that value.
    ///
    /// # Safety
    /// As [`Self::fn_over_body`]'s, `signature` and `spec` its own and the rest `head`'s.
    unsafe fn member_over_body(
        &mut self,
        head: &FnHead<'a>,
        signature: DyadPtr,
        spec: DyadPtr,
    ) -> Result<(DyadPtr, u64), ParseError> {
        let FnHead { binding, input, ref params, output, result, .. } = *head;
        let def = self.cx.definitions.last_mut().expect("a member is read in a definition");
        def.this_param = params[0];
        let f = self.fn_over_body(signature, input, params, output, Some(result), spec, binding)?;
        self.check_blocks_given_up()?;
        let receiver = self.unfinished.receiver(f);
        self.note_takes_value(f, receiver);
        self.finish_facts(f)?;
        Ok((f, receiver))
    }

    /// The node of the function `head` opens in a type body, its own body waiting for the type's
    /// fields (›A function in a type's body may build, take and give values of that type by the
    /// type's own name‹ [[R413]]).
    fn await_body(&mut self, head: FnHead<'a>, signature: DyadPtr) -> DyadPtr {
        let def = self.cx.definitions.last().expect("a member `fn` is read in a type body");
        let scope = def.scope;
        let mut words = [std::ptr::null_mut(); FN_SLOTS];
        words[FN_INPUT] = head.input;
        words[FN_OUTPUT] = head.output;
        if head.slot == Some(SlotKind::Free) {
            words[FN_TEARDOWN] = def.self_type;
        }
        let f = self.rt.store.alloc_words(signature, &words);
        if head.slot.is_some() {
            self.slot_built(f, false);
        }
        // SAFETY: `scope` is the scope node the type body was opened with.
        let at_scope = unsafe { self.cx.scopes.position(scope) };
        let inside = at_scope.expect("the type body is open") + 1;
        let waiting = WaitingFn {
            signature,
            scope,
            inside: self.cx.scopes.open[inside..].to_vec(),
            end: self.spot(head.end),
            origin: self.cx.origin.clone(),
            named_to: self.mark_at(head.end),
            macros: self.cx.macros,
            head,
        };
        self.waiting_fns.insert(f, waiting);
        self.fn_order.push(f);
        f
    }

    /// Builds the body of `f` where it waits for its type's fields, read in the scopes and the
    /// definition its line stands in; every other node, and a function whose type body is read
    /// no more, is left as it is.
    pub(super) fn build_waiting(&mut self, f: DyadPtr) -> Result<(), ParseError> {
        let Some(scope) = self.waiting_fns.get(&f).map(|w| w.scope) else { return Ok(()) };
        let Some((level, at)) = self.definition_of(scope) else { return Ok(()) };
        let waiting = self.waiting_fns.remove(&f).expect("read above");
        let WaitingFn { head, signature, inside, end, origin, named_to, macros, .. } = waiting;
        let source = end.source;
        let owner = self.outer.get(level).unwrap_or(&self.cx);
        let cx = Context {
            pos: end.at,
            origin,
            named_to: std::cell::Cell::new(named_to),
            macros,
            held: owner.held,
            building_at_read: owner.building_at_read.clone(),
            ..Context::nested(owner, source, ScopeStack::new())
        };
        let g = self.enter(cx);
        let Parser { cx, outer, .. } = &mut *g.0;
        let owner = &mut outer[level];
        // SAFETY: `scope` is the scope node the type body was opened with.
        let at_scope = unsafe { owner.scopes.position(scope) };
        let depth = at_scope.expect("the body's scope is open") + 1;
        cx.scopes = owner.scopes.lend(depth);
        inside.into_iter().for_each(|bracket| cx.scopes.push(bracket));
        let around = owner.frames.partition_point(|open| open.below < depth);
        let open = owner.frames.get(around).map_or(owner.open.len(), |f| f.open_below);
        cx.frames = lend(&mut owner.frames, around);
        cx.definitions = lend(&mut owner.definitions, at);
        cx.definitions.push(owner.definitions[0].lend_to(head.slot, &head.params));
        cx.open = lend(&mut owner.open, open);
        if let Some((feed, pairs)) = owner.walked(source) {
            cx.feed = feed.take();
            cx.pairs = std::mem::replace(pairs, Pairs::new(""));
        }
        // SAFETY: `f` is the node `await_body` minted with `FN_SLOTS` words, `signature` and
        // `head` those it was made of.
        let built = unsafe { g.0.member_over_body(&head, signature, f) };
        let failed_at = g.0.cx.pos;
        let Parser { cx, outer, .. } = &mut *g.0;
        let owner = &mut outer[level];
        if let Some((feed, pairs)) = owner.walked(source) {
            *feed = cx.feed.take();
            *pairs = std::mem::replace(&mut cx.pairs, Pairs::new(""));
        }
        take_back(&mut owner.open, std::mem::take(&mut cx.open));
        let def = cx.definitions.pop().expect("pushed above");
        owner.definitions[0].take_back(def);
        take_back(&mut owner.definitions, std::mem::take(&mut cx.definitions));
        take_back(&mut owner.frames, std::mem::take(&mut cx.frames));
        cx.scopes.truncate(depth);
        owner.scopes.take_back(std::mem::take(&mut cx.scopes));
        drop(g);
        let failed = Spot { at: failed_at, ..end };
        // SAFETY: a member's `binding` is a binding dyad from the store.
        let name = || unsafe { Binding::spelling(head.binding) };
        built.map(|_| ()).map_err(|e| {
            self.fail_in(&failed, e).unwrap_or_else(|(text, at, e)| {
                let name = name();
                let file = format!("body of `{name}`");
                let message = crate::report::parse_message(&e);
                let rendered = crate::report::render(&file, text, at, &message);
                ParseError::FnBodyFailed { name, rendered }
            })
        })
    }

    /// Whether `f`, the `parse` a type's body fills, runs: not while its own body is read, where
    /// the type's name stands for the type and a value of it is inert.
    ///
    /// # Safety
    /// `f` must be a `fn` node from the store.
    pub(super) unsafe fn parse_runs(&self, f: DyadPtr) -> bool {
        fn_built(f) || self.waiting_fns.contains_key(&f)
    }

    /// [`Self::build_waiting`] for the function `id` names or is, where one is written in a body
    /// being read: what reads a function reads what its body does.
    pub(super) fn build_named(&mut self, id: DyadPtr) -> Result<(), ParseError> {
        if self.waiting_fns.is_empty() {
            return Ok(());
        }
        // SAFETY: the caller's `id` is null or a dyad from the store.
        self.build_waiting(unsafe { self.types.through(id) })
    }

    /// The type body whose block is `scope`, while its lines or its functions are read: which
    /// parse of `outer` holds its definition, one past the last for the parse running now, and
    /// where among that parse's.
    fn definition_of(&self, scope: DyadPtr) -> Option<(usize, usize)> {
        let at = |cx: &Context| cx.definitions.iter().rposition(|def| def.scope == scope);
        let here = at(&self.cx).map(|i| (self.outer.len(), i));
        here.or_else(|| {
            let parses = self.outer.iter().enumerate().rev();
            parses.into_iter().find_map(|(level, cx)| Some((level, at(cx)?)))
        })
    }

    /// The place `at` in the text being read.
    pub(super) fn spot(&self, at: usize) -> Spot<'a> {
        Spot { source: self.cx.source, at, placed: self.cx.placed_in() }
    }

    /// The failure `e` at `spot`, put at its place in the text being read.
    ///
    /// # Errors
    /// The outermost text `spot` stands in, its place there and the failure as that text shows it,
    /// where the text being read is another.
    pub(super) fn fail_in(
        &mut self,
        spot: &Spot<'a>,
        e: ParseError,
    ) -> Result<ParseError, (&'a str, usize, ParseError)> {
        let (mut text, mut at, mut e) = (spot.source, spot.at, e);
        for &(start, around) in spot.placed.iter().rev() {
            if std::ptr::eq(text, self.cx.source) {
                break;
            }
            e = types::placed_failed(text, at, &e);
            (text, at) = (around, start);
        }
        if std::ptr::eq(text, self.cx.source) {
            Ok(self.fail_at(at, e))
        } else {
            Err((text, at, e))
        }
    }

    /// The `( params ) -> ret` of a function declared as `binding`, null where it is declared as
    /// nothing, up to its body.
    fn parse_fn_head(&mut self, binding: DyadPtr) -> Result<FnHead<'a>, ParseError> {
        // A `static` function reached through a value takes that value
        // (DESIGN ›The constructor is a field‹): the `fn` takes it first. So does a `fn` written
        // in a `{ … }`, whose sibling names are the value's.
        let kept = self.kept_entry(binding);
        let written_in = match &kept {
            Some(entry) => Some(entry.scope),
            None if binding.is_null() || self.cx.member_fn_depth != Some(self.cx.frames.len()) => {
                None
            }
            None => self.cx.definitions.last().filter(|d| d.this_param.is_null()).map(|d| d.scope),
        };
        let member = written_in.is_some();
        let slot = if member { self.slot_read(binding) } else { None };
        let (input, written, params) = self.parse_record_taking(written_in)?;
        self.skip_whitespace();
        let arrow = self.cx.pos;
        self.expect_arrow()?;
        self.skip_whitespace();
        let result_at = self.cx.pos;
        let output_type = slot == Some(SlotKind::Run) && self.arrow_is_output_type();
        let output = if output_type {
            // stand-in for #853: the run member is typed by no member yet.
            self.types.dyad_
        } else {
            let was = std::mem::replace(&mut self.cx.type_position, true);
            let items = self.drive_until_open(RightSide::ReturnType);
            self.cx.type_position = was;
            let out =
                self.one_of(items.map_err(ParseError::refused_now)?).map_err(|e| match e {
                    ParseError::Empty => ParseError::ExpectedReturnType,
                    e => e,
                })?;
            // The function is built here, so its result type is needed now, and nothing of it
            // waits for the run (›`fn` is not a primitive: a function is a type in this same
            // shape‹ [[R199]]).
            self.operand_dyad(out)
                .and_then(|d| self.type_known_now(d))
                .map_err(|e| self.fail_at(result_at, e.refused_now()))?
        };
        let source = self.cx.source;
        let result = source[result_at..self.cx.pos].trim_end();
        let open = self.at_open();
        let end = self.cx.pos;
        Ok(FnHead {
            binding,
            kept,
            member,
            slot,
            input,
            written,
            params,
            arrow,
            output,
            output_type,
            result,
            result_at,
            end,
            open,
        })
    }

    /// The member `name` of `cr`, kept from its first reading on; for a call whose first
    /// argument is, or has, the Logos signature `given`, the one that takes it. `None` where
    /// Cranelift has no such name.
    pub(super) fn cranelift_member(
        &mut self,
        name: &str,
        given: Option<DyadPtr>,
    ) -> Result<Option<DyadPtr>, ParseError> {
        use crate::identities::cranelift::{self, Member};
        use crate::identities::type_mint::{mint_of_parts, KeyPart};
        let types = self.types;
        let mut key = vec![KeyPart::Name(name.to_string())];
        key.extend(given.map(KeyPart::Node));
        let keep = |p: &mut Self, key: &[KeyPart], made: Option<DyadPtr>| {
            // SAFETY: `cr` and the signature are from the store, as is what is made of them.
            unsafe { mint_of_parts(p.rt.store, types, types.cranelift, key, |_| Ok(made)) }
                .map_err(ParseError::Run)
        };
        if let Some(kept) = keep(self, &key, None)? {
            return Ok(Some(kept));
        }
        let member = match given {
            Some(_) => cranelift::member_of_logos(name),
            None => cranelift::member(name),
        };
        let Some(member) = member else { return Ok(None) };
        let (Member::Is(text) | Member::Does { text, .. }) = &member;
        let text =
            crate::identities::string::build_text(self.rt.store, types.string_, text.as_bytes());
        // SAFETY: the text was just written from a `&str`, into a store that outlives the parse.
        let text: &'a str = unsafe {
            std::str::from_utf8(crate::identities::string::text(text)).expect("written from text")
        };
        let mut nested = ScopeStack::new();
        nested.push(types.root_scope);
        // SAFETY: the root scope is a scope node from the store.
        unsafe { nested.open_new(self.rt.store, types.scope) };
        let cx = Context::nested(&self.cx, text, nested);
        let g = self.enter(cx);
        // The text's own names, whatever the program gave them.
        g.0.declare_name(cranelift::NAME, types.cranelift, 0)?;
        if let Some(signature) = given {
            g.0.declare_name(cranelift::GIVEN, signature, 0)?;
        }
        let made = match &member {
            Member::Is(_) => g.0.parse_expression_cell().map(|c| c.identity(types)),
            Member::Does { entry, .. } => {
                let effect = crate::parse::EFFECT_RUNS | crate::parse::EFFECT_UNSEEN;
                g.0.parse_extern_fn(*entry, effect, std::ptr::null_mut())
            }
        };
        drop(g);
        let made = made?;
        if let Member::Does { gives, .. } = &member {
            // The call that fills an `array` reads its type here.
            if gives.contains(' ') {
                // SAFETY: `made` is the function just built.
                let output = unsafe { *(dyad::value(made) as *const DyadPtr).add(FN_OUTPUT) };
                keep(self, &[KeyPart::Name(gives.clone())], Some(output))?;
            }
        }
        keep(self, &key, Some(made))
    }

    /// `fn ( params ) -> ret` after `extern «name»`: the function whose body is the Rust function
    /// behind `entry`, its machine code where a compiled function's stands, and whose effect has
    /// the bits `effect`. `binding` is the declaration's, or null.
    pub(super) fn parse_extern_fn(
        &mut self,
        entry: crate::run::MachineFn,
        effect: u64,
        binding: DyadPtr,
    ) -> Result<DyadPtr, ParseError> {
        let types = self.types;
        if !self.consume_token(types.fn_type) {
            return Err(ParseError::ExternTakesSignature);
        }
        // A slot's line is checked where the type closes, which takes no `extern` function there.
        let FnHead { input, written, output, open, .. } = self.parse_fn_head(binding)?;
        if open {
            return Err(ParseError::ExternBody);
        }
        let mut words = [std::ptr::null_mut(); FN_SLOTS];
        words[FN_INPUT] = input;
        words[FN_OUTPUT] = output;
        words[FN_BCODE] = crate::identities::extern_mod::code(self.rt.store, types, entry);
        words[FN_EFFECT] = self.effect_leaf(effect);
        let node = self.rt.store.alloc_words(types.fn_type, &words);
        // SAFETY: `input` and `written` were just built by `parse_fn_head`, `output` is a type
        // node, and `node` holds `FN_SLOTS` words.
        unsafe {
            self.type_by_signature(node, written, output)?;
            // The Rust function reads no value (`exported!`).
            self.note_takes_value(node, 0);
        }
        Ok(node)
    }

    /// The parameters of the function `f` laid out from the start of its call frame, each binding
    /// a place of it; the bytes they take.
    ///
    /// # Safety
    /// `f` must be a function node from the store, `input` the record of its parameters and
    /// `params` their bindings in order.
    unsafe fn lay_out_parameters(&self, f: DyadPtr, input: DyadPtr, params: &[DyadPtr]) -> usize {
        use crate::identities::{array, by_copy, hole, meta};
        let mut size = 0;
        for (&param, &binding) in array::items(meta::record_fields_of(input)).iter().zip(params) {
            // Sized by the rule the argument block lays them out by (`by_copy::slots`). The
            // name's bytes are of the parameter's type as declared, its gate node with it.
            let width = by_copy::place_width(self.types, hole::type_in(param));
            Binding::lay_out(binding, hole::gated_type_in(param), f, size);
            size += width;
        }
        size
    }

    /// The [`FN_FRAME`] slot of a function whose call frame takes `size` bytes.
    fn frame_leaf(&mut self, size: usize) -> DyadPtr {
        if size == 0 {
            return std::ptr::null_mut();
        }
        let u64_ty = self.types.numtypes[crate::identities::NumType::U64 as usize];
        self.rt.store.alloc_blob(u64_ty, &(size as u64).to_ne_bytes())
    }

    /// The type `logos` gets the member `name`, a `pub static` function that writes the value it is
    /// called on, takes `params` and gives nothing, and whose body is the node `body` builds over
    /// the bindings of that value and of the parameters, which ends a value of the type `ends`. Its
    /// line stands last in the type's body (›A type keeps its fields in its `body` …‹ [[R392]]). A
    /// type that has the member keeps it.
    ///
    /// # Safety
    /// `logos` must be a type identity node carrying a record and each of `params` a spelling and a
    /// type node, `ends` a type node, from the store; `body` gives a node from it.
    pub(crate) unsafe fn declare_writer(
        &mut self,
        logos: DyadPtr,
        name: &str,
        params: &[(&str, DyadPtr)],
        ends: DyadPtr,
        body: impl FnOnce(&mut Store, &Core, &[DyadPtr]) -> Result<DyadPtr, ParseError>,
    ) -> Result<(), ParseError> {
        use crate::identities::{meta, scope};
        self.fill_body(logos)?;
        let owner = meta::body_of(logos);
        if self.member_in(&[owner], name)?.is_some() {
            return Ok(());
        }
        let types = self.types;
        let (input, written, bindings) = self.record_over(owner, params)?;
        let mut words = [std::ptr::null_mut(); FN_SLOTS];
        words[FN_INPUT] = input;
        words[FN_OUTPUT] = types.void_;
        let f = self.rt.store.alloc_words(types.fn_type, &words);
        self.type_by_signature(f, written, types.void_)?;
        let frame = self.lay_out_parameters(f, input, &bindings);
        self.note_takes_value(f, RECEIVER_READS | RECEIVER_WRITES);
        let body = body(self.rt.store, types, &bindings)?;
        let slots = dyad::value(f) as *mut DyadPtr;
        *slots.add(FN_BODY) = body;
        *slots.add(FN_FRAME) = self.frame_leaf(frame);
        *slots.add(FN_EFFECT) = self.effect_leaf(EFFECT_RUNS);
        use crate::identities::drop_model::{teardown_of_type, Teardown};
        if teardown_of_type(types, ends) != Teardown::Nothing {
            let entry = in_use::Moves { root: bindings[0], ty: ends, last: None };
            let words = [entry, in_use::Moves::of_dyad(types)]
                .map(|moves| moves.words(self.rt.store, types))
                .concat();
            *slots.add(FN_MOVES) =
                crate::identities::array::build(self.rt.store, types.array_, &words);
        }
        let gates = self.member_gates()?;
        let line = self.static_line(owner, name, f, gates)?;
        let lines = [scope::exprs_of(owner).unwrap_or_default(), &[line]].concat();
        scope::set_dyads(self.rt.store, types.array_, owner, &lines);
        Ok(())
    }

    /// The [`FN_EFFECT`] slot of a function whose bits are `effect`.
    pub(super) fn effect_leaf(&mut self, effect: u64) -> DyadPtr {
        if effect == 0 {
            return std::ptr::null_mut();
        }
        let u64_ty = self.types.numtypes[crate::identities::NumType::U64 as usize];
        self.rt.store.alloc_blob(u64_ty, &effect.to_ne_bytes())
    }

    /// The function `f` takes the value it works on, its body using it as `bits` say, where its
    /// first parameter is that value: its [`FN_RECEIVER`] leaf, the one fact [`takes_value`]
    /// reads at a call.
    ///
    /// # Safety
    /// `f` must be a function node of `FN_SLOTS` words from the store, its input a record.
    pub(super) unsafe fn note_takes_value(&mut self, f: DyadPtr, bits: u64) {
        if !crate::identities::is_receiver(f, 0) {
            return;
        }
        let u64_ty = self.types.numtypes[crate::identities::NumType::U64 as usize];
        let leaf = self.rt.store.alloc_blob(u64_ty, &bits.to_ne_bytes());
        *(dyad::value(f) as *mut DyadPtr).add(FN_RECEIVER) = leaf;
    }

    /// The `{ … }` a `fn` declared as `binding` is written in, as the definition its body is read
    /// in (›`{ … }` outside text is a scope kept as a value, read with `.`‹ [[R374]]): the innermost
    /// open scope is that `{ … }`'s own.
    fn kept_entry(&mut self, binding: DyadPtr) -> Option<OpenType> {
        let scope = self.cx.open.last()?.scope?;
        if binding.is_null() || self.cx.scopes.current() != Some(scope) {
            return None;
        }
        let types = self.types;
        let kept = self.cx.open.last_mut()?.kept.as_mut()?;
        if kept.ty.is_null() {
            kept.ty = self.rt.store.alloc_leaf(types.type_);
        }
        let ty = kept.ty;
        // SAFETY: `scope` is the open `{ … }`'s block node, its closed lines reduced dyads.
        let names = unsafe { crate::identities::instance::kept_names(types, scope) };
        // SAFETY: a kept name is a binding dyad from the store.
        let fields = names.into_iter().filter(|&name| unsafe { types.is_storage(name) });
        Some(OpenType::kept(scope, fields.collect(), ty))
    }

    /// The `{ … }` whose block is `scope`, while its lines are read.
    pub(super) fn open_kept(&self, scope: DyadPtr) -> Option<&KeptValue> {
        self.cx.open.iter().rev().find(|o| o.scope == Some(scope))?.kept.as_ref()
    }

    /// The function typed by `signature`, a written one's or a `run` body's built for a set: the
    /// frame opened on the `fn` node, the parameters laid out in it on their bindings, the
    /// body parsed deferred with the parameter scope reopened. The node is `spec`, a run
    /// body's node minted for its set or one its name points at already, or fresh, and `binding`
    /// points at it before the body parses, so a recursive self-call resolves its types. `result`
    /// is the source after `->`, `None` for a type's `run` body, which writes none.
    /// [`Self::finish_facts`] is called on the node next.
    ///
    /// # Safety
    /// `signature` must be a function's type, `fn` itself where a parameter's or the output is not
    /// known; `input` a record node and `params` the bindings of its fields in order; `spec` null or
    /// a `fn` node minted with `FN_SLOTS` words, null but for [`FN_INPUT`], [`FN_OUTPUT`] and
    /// [`FN_TEARDOWN`]; `binding` null or a binding dyad from the store.
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn fn_over_body(
        &mut self,
        signature: DyadPtr,
        input: DyadPtr,
        params: &[DyadPtr],
        output: DyadPtr,
        result: Option<&str>,
        spec: DyadPtr,
        binding: DyadPtr,
    ) -> Result<DyadPtr, ParseError> {
        // SAFETY: `input` is a record over holes, each with its type node or null.
        let unbuilt = unsafe {
            let fields = crate::identities::meta::record_fields_of(input);
            let taken = crate::identities::array::items(fields).iter();
            let taken = taken.map(|&field| crate::identities::hole::type_in(field));
            taken.chain([output]).any(|t| types::still_building(self.types, t).is_some())
        };
        if unbuilt {
            return Err(ParseError::TypeNotBuilt);
        }
        let node = if spec.is_null() {
            let mut early = [std::ptr::null_mut(); FN_SLOTS];
            early[FN_INPUT] = input;
            early[FN_OUTPUT] = output;
            let node = self.rt.store.alloc_words(signature, &early);
            if !binding.is_null() {
                // SAFETY: `binding` is a binding dyad from the store (the caller's contract).
                unsafe { self.cx.scopes.publish(binding, node) };
            }
            node
        } else {
            // SAFETY: `spec` holds `FN_SLOTS` words (the caller's contract), as every
            // signature's value does.
            unsafe {
                dyad::set_ty(spec, signature);
                let slots = dyad::value(spec) as *mut DyadPtr;
                *slots.add(FN_INPUT) = input;
                *slots.add(FN_OUTPUT) = output;
            }
            spec
        };
        self.open_facts(node);
        // A call frame is an instance of its function, so a parameter resolves
        // to a frame slot as a local does (DESIGN ›Resolution is one rule‹). The
        // parameter scope opens at the current depth, so a lesser depth is outside the function.
        self.cx.frames.push(OpenFn::over(node, self.cx.scopes.depth(), self.cx.open.len()));
        // SAFETY: `input` is the record just built, `params` its bindings.
        let size = unsafe { self.lay_out_parameters(node, input, params) };
        self.cx.frames.last_mut().expect("pushed above").size = size;

        // The body is deferred (it runs at calls), so parse-time rebinding is
        // off inside.
        // SAFETY: `input` is the record just built; its record stores its scope.
        let scope = unsafe { crate::identities::meta::record_scope_of(input) };
        // Names declared outside the body may not be moved or freed inside; the parameters, in
        // this scope, whose fence is its own depth, may (DESIGN ›A function's surface‹).
        self.cx.scopes.push(scope);
        self.cx.runtime_depth += 1;
        // The body's value lands in the type the result's relations mark; the node keeps them for
        // a call's `.type`.
        let declared = output;
        // SAFETY: `output` is a type node from the store.
        let output =
            unsafe { crate::identities::read::type_under(self.types, output) }.unwrap_or(output);
        // A `void!` body gives nothing, as a `void` one, and its end fills `value`.
        // SAFETY: as above.
        let filled_at_end = unsafe { crate::identities::union::void_value_of(self.types, output) };
        let gives_nothing = output == self.types.void_ || filled_at_end.is_some();
        let value = if gives_nothing { BlockValue::Void } else { BlockValue::Returned };
        let body = self.body_as(value);
        self.cx.runtime_depth -= 1;
        self.cx.scopes.pop();
        let OpenFn { size: frame_size, returns, result: place, gives_at, statics, .. } =
            self.cx.frames.pop().expect("pushed above");
        let read = self.unfinished.close(node);
        let body = body?;
        if let Some(at) = gives_at.filter(|_| !place.is_null()) {
            return Err(self.fail_at(at, ParseError::ResultWrittenGives));
        }
        // The value its lines give is the call's, so an `if` among them is a used one.
        let made = if gives_nothing {
            None
        } else {
            // SAFETY: `body` is the valid dyad just built.
            unsafe { crate::identities::drop_model::handed_ends(self.types, body) }?
        };
        let body = match filled_at_end {
            // SAFETY: `body` is the body just built, giving nothing; `value` is the `void` member
            // of `output`, and `scope` the parameters' scope, the body's.
            Some(value) => unsafe {
                let filled = [output, value];
                crate::identities::union::end_filled(self.rt.store, self.types, body, filled, scope)
            },
            None => body,
        };

        // SAFETY: `body`/`output` are valid dyads just built.
        let body = unsafe { self.land_result(body, output)? };
        // A type's `run` has no `->` to write `own` in, so over a pointer result its close writes
        // it: stand-in for P128.
        // SAFETY: `output` is the type the node was minted with, from the store.
        let plain_pointer = unsafe {
            crate::identities::numtype::is_pointer_type(output)
                && crate::identities::meta::destructor_of(output).is_null()
        };
        let result_type = if result.is_none() && made == Some(true) && plain_pointer {
            // SAFETY: as above.
            let owned = unsafe {
                crate::identities::drop_model::own_type(self.rt.store, self.types, output)
            }?;
            // SAFETY: `node`'s value is the `FN_SLOTS`-word record written above, and `owned` a
            // type node.
            unsafe {
                *(dyad::value(node) as *mut DyadPtr).add(FN_OUTPUT) = owned;
                self.type_by_signature(node, input, owned)?;
            }
            owned
        } else {
            declared
        };
        // The last value, once its type is, and every `return`'s operand, which a `return` makes
        // the call's value, are checked against the result type a call reads.
        // SAFETY: `result_type` is the result type node the function carries.
        unsafe { check_handed(self.types, result_type, result, made) }?;
        for r in &returns {
            // SAFETY: as above.
            unsafe { check_handed(self.types, result_type, result, r.made) }
                .map_err(|e| self.fail_at(r.at, e))?;
        }
        {
            use crate::identities::drop_model::hands_on_received;
            let places = &self.places;
            let received = |b| places.received(b);
            // SAFETY: `body` and each `r.node` are reduced dyads built in this body.
            let leaves = |node| unsafe { hands_on_received(self.types, node, &received) };
            if leaves(body) {
                return Err(ParseError::ReceivedFunctionLeaves);
            }
            if let Some(at) = returns.iter().find(|r| leaves(r.node)).map(|r| r.at) {
                return Err(self.fail_at(at, ParseError::ReceivedFunctionLeaves));
            }
        }
        for r in returns {
            let ends: Vec<DyadPtr> = r
                .live
                .iter()
                .copied()
                .filter(|name| r.ended.contains(name))
                .chain(r.landed.iter().copied())
                .collect();
            // SAFETY: `r.node` is a `return` node built in this body, not yet run; `ends` are
            // places the scopes it leaves hold.
            unsafe {
                self.land_result(r.node, output)?;
                crate::identities::return_mod::set_ends(self.rt.store, self.types, r.node, &ends);
            }
        }

        let frame = self.frame_leaf(frame_size);
        // SAFETY: `node`'s value is the `FN_SLOTS`-word record written above, and `read` its own.
        unsafe { self.write_facts(node, read) };
        let statics = if statics.is_empty() {
            std::ptr::null_mut()
        } else {
            crate::identities::array::build(self.rt.store, self.types.array_, &statics)
        };
        // SAFETY: `node`'s value is the `FN_SLOTS`-word record written above, nothing else's.
        unsafe {
            let slots = dyad::value(node) as *mut DyadPtr;
            *slots.add(FN_BODY) = body;
            *slots.add(FN_FRAME) = frame;
            *slots.add(FN_STATICS) = statics;
        }
        Ok(node)
    }

    /// Types the function `node` by its signature, its parameters `input` and its `output`.
    ///
    /// # Safety
    /// As [`crate::identities::fn_mod::signature`], and `node` must be a function's node.
    pub(super) unsafe fn type_by_signature(
        &mut self,
        node: DyadPtr,
        input: DyadPtr,
        output: DyadPtr,
    ) -> Result<(), ParseError> {
        let signature =
            crate::identities::fn_mod::signature(self.rt.store, self.types, input, output)
                .map_err(ParseError::Run)?;
        dyad::set_ty(node, signature);
        Ok(())
    }

    /// `given`, a body or a `return`, its values landed in the result type `output`. The landing
    /// refuses a plain address an owning result would take, and only a result has a way out to
    /// name: it can be written without `own`.
    ///
    /// # Safety
    /// As [`crate::identities::commit_fn_body`].
    unsafe fn land_result(
        &mut self,
        given: DyadPtr,
        output: DyadPtr,
    ) -> Result<DyadPtr, ParseError> {
        crate::identities::commit_fn_body(self.rt.store, self.types, given, output).map_err(|e| {
            match e {
                ParseError::NonOwningIntoOwning => ParseError::OwnResultBorrows,
                e => e,
            }
        })
    }

    /// A `return` just built, its word at `at`, written only inside a function: it leaves
    /// every scope open since the body began, so a name one of them holds moves out, as the
    /// body's last line does, and the address of one may not leave; the body's close checks
    /// what it hands on against the result and commits it to the result type.
    ///
    /// # Safety
    /// `node` must be a `return` node `[value, op]` from the store.
    pub(crate) unsafe fn note_return(
        &mut self,
        node: DyadPtr,
        at: usize,
    ) -> Result<(), ParseError> {
        let Some(frame) = self.cx.frames.last() else {
            return Err(self.fail_at(at, ParseError::ReturnOutsideFunction));
        };
        let open_below = frame.open_below;
        self.check_exit_gives_up_blocks(at)?;
        let types = self.types;
        let place = types.through(*(dyad::value(node) as *const DyadPtr));
        let left = |p: DyadPtr| self.holder_of(p).is_some_and(|holder| holder >= open_below);
        if crate::identities::drop_model::lent_place(types, place).is_some_and(left) {
            return Err(ParseError::AddressOfHeld);
        }
        if left(place) {
            self.return_moves_out(node, place)?;
        }
        // Whether the operand is owned is read from one arm, so every arm must agree first.
        let operand = *(dyad::value(node) as *const DyadPtr);
        let made = crate::identities::drop_model::handed_ends(types, operand)?;
        let live = self.cx.open[open_below..]
            .iter()
            .flat_map(|s| s.exit.iter())
            .filter(|item| item.end.is_none())
            .map(|item| item.what)
            .collect();
        let landed = self.cx.open[open_below..]
            .iter()
            .flat_map(|s| {
                let in_line = |h: &ExitItem| s.arguments.is_some() || h.from == s.lines + 1;
                s.exit.iter().filter(move |h| {
                    h.end.is_none() && in_line(h) && s.address_holds.contains(&h.what)
                })
            })
            .map(|h| h.what)
            .collect();
        let open = OpenReturn {
            node,
            at,
            made,
            live,
            ended: Vec::new(),
            landed,
            level: self.cx.open.len() - 1,
            line_closed: false,
            cursor: self.cx.ended_log.len(),
        };
        self.cx.frames.last_mut().expect("checked above").returns.push(open);
        Ok(())
    }

    /// What the `return` at the center of `tape` leaves with: the value to its right, or where none
    /// stands, what the result place holds (›A scope's value is what it evaluates to, and `return`
    /// is an optional early exit from the enclosing function‹ [[R207]]).
    pub(crate) fn return_operand(&mut self, tape: &mut ParsingTape) -> Result<DyadPtr, ParseError> {
        if self.side_at(tape, 1)?.is_some() {
            return self.take_right(tape);
        }
        let mut cell = *tape.at(0).expect("the word's own cell");
        cell.set_node(self.result_place(cell.start)?);
        self.check_unwritten(&cell)?;
        Ok(cell.value(self.types))
    }

    /// `return a` of a name a scope the `return` leaves holds: the operand becomes `move a`, and
    /// `a` is dead from this line, as a written `move a` makes it (›A last value moves out‹
    /// [[R66]]).
    ///
    /// # Safety
    /// `node` must be a `return` node `[value, op]` from the store; `binding` the name's
    /// binding, held by an open scope.
    unsafe fn return_moves_out(
        &mut self,
        node: DyadPtr,
        binding: DyadPtr,
    ) -> Result<(), ParseError> {
        if self.ends_outer_name(Binding::read(binding).scope, binding) {
            return Err(ParseError::MoveOfOuterName);
        }
        let moved = crate::identities::drop_model::build_move(self.rt.store, self.types, binding)
            .map_err(ParseError::Run)?;
        *(dyad::value(node) as *mut DyadPtr) = moved;
        self.mark_dead(Ended::name(binding), moved);
        Ok(())
    }

    /// The returns of the function being parsed from index `from`; none outside one.
    fn returns_from(&mut self, from: usize) -> &mut [OpenReturn] {
        self.cx.frames.last_mut().map(|f| &mut f.returns[from..]).unwrap_or_default()
    }

    fn returns_len(&self) -> usize {
        self.cx.frames.last().map_or(0, |f| f.returns.len())
    }

    /// A `defer`'s body. It runs as its scope ends, once the way out is chosen and with nothing
    /// to take a value, so a `return` in it, at any depth, and a body that gives a value are
    /// refused where they are written (›A scope's value is what it evaluates to, and `return` is
    /// an optional early exit from the enclosing function‹ [[R207]]), as a raise and a `try` are,
    /// whose error nobody there receives.
    pub(crate) fn parse_deferred(&mut self) -> Result<DyadPtr, ParseError> {
        let (start, from) = (self.cx.pos, self.returns_len());
        self.cx.deferring.push(self.cx.frames.len());
        let body = self.parse_expression_cell();
        self.cx.deferring.pop();
        let body = body?;
        if let Some(at) = self.returns_from(from).first().map(|r| r.at) {
            return Err(self.fail_at(at, ParseError::ReturnInDefer));
        }
        self.check_defer_gives_up_blocks(start)?;
        let value = body.value(self.types);
        // SAFETY: `value` is what the reduced dyad just parsed gives.
        if unsafe { flow::of(self.types, value) }.gives {
            // SAFETY: as above.
            let e = unsafe { flow::dropped(self.types, value) }.err();
            return Err(self.fail_at(body.start, e.unwrap_or(ParseError::DeferGives)));
        }
        Ok(value)
    }

    /// `if cond then` with an optional `else else`: the node is
    /// `[cond, then, else]`, else null when absent, so an else-less `if` is a
    /// statement. Each branch is a bracket or the next expression, and a bare
    /// `else` binds to the nearest `if`.
    pub fn parse_if(&mut self, if_type: DyadPtr, alone: bool) -> Result<DyadPtr, ParseError> {
        let returns_start = self.returns_len();
        let cond = self.parse_condition()?;
        let types = self.types;

        // A comptime condition resolves the conditional now, in the one pass:
        // an untaken bracket's tokens are dropped unlexed, so nothing inside
        // is resolved, committed or declared, and branches for other comptime types coexist.
        // SAFETY: `cond` is the reduced dyad just parsed.
        let value = unsafe { condition_value(types, cond) };
        // SAFETY: `value` is `cond` or one of its lines.
        if let Some(truth) = unsafe { bool_literal_value(types, value) } {
            return self.parse_comptime_if(if_type, cond, truth, alone);
        }

        // DESIGN ›A type is a comptime value, resolved in the pass‹, a checked tape cell.
        // SAFETY: as above.
        let check = unsafe { type_check_of(types, value) };

        // A runtime branch may or may not run, so parse-time rebinding is off
        // inside it.
        self.cx.runtime_depth += 1;
        self.cx.narrow_next = check.filter(|&(_, _, holds)| holds).map(|(key, ty, _)| (key, ty));
        let (if_depth, log_start) = (self.cx.open.len(), self.cx.ended_log.len());
        let returns_then = self.returns_len();
        let ends_mark = self.cx.scopes.ends_mark();
        let mut ended_by_then = Vec::new();
        self.cx.next_passes_out = alone;
        let then = self.parse_branch();
        let (log_then, returns_else) = (self.cx.ended_log.len(), self.returns_len());
        self.cx.narrow_next = None;
        // `else if …` is sugar: the `if` right after `else` becomes the
        // else-branch directly, so a chain nests right-associatively.
        let branches = then.and_then(|then| {
            let els = if self.consume_else() {
                // SAFETY: the journal holds the bindings this parse ended.
                ended_by_then = unsafe {
                    self.cx
                        .scopes
                        .undo_ends(ends_mark, |b| self.imports.is_file_name(self.types, b))
                };
                if self.consume_token(self.types.if_) {
                    self.parse_if(if_type, alone)
                } else {
                    self.cx.narrow_next =
                        check.filter(|&(_, _, holds)| !holds).map(|(key, ty, _)| (key, ty));
                    self.cx.next_passes_out = alone;
                    self.parse_branch()
                }
            } else {
                Ok(std::ptr::null_mut())
            };
            els.map(|els| (then, els))
        });
        self.cx.narrow_next = None;
        self.cx.runtime_depth -= 1;
        let (then, els) = branches?;
        // What the then arm ended is dead after the `if`, as what the else arm ended is.
        for (name, node) in ended_by_then {
            // SAFETY: `name` is a binding dyad the journal held.
            if !unsafe { Binding::read(name) }.is_dead() {
                // SAFETY: as above.
                unsafe { self.cx.scopes.mark_dead(name, node) };
            }
        }

        // A `!=` check whose branch always leaves, as a raise does even where it hands back a
        // `T!`, leaves the cell checked for the rest of the scope (›A tape read checked against a
        // number type reads as that number‹ [[R229]]).
        if let Some((key, ty, false)) = check {
            // SAFETY: `then` is the reduced dyad just parsed.
            if els.is_null() && unsafe { flow::of(types, then) }.ends_scope() {
                let scope = self.cx.open.last_mut().expect("the `if` stands in an open scope");
                scope.narrowed.push((key, ty));
            }
        }

        let marks = ArmMarks {
            depth: if_depth,
            log_start,
            log_then,
            returns_start,
            returns_then,
            returns_else,
        };
        Ok(self.if_over(marks, [cond, then, els]))
    }

    /// `node`, an `if` or a `catch`'s choice just built, each path of its value making it where a
    /// line held for the run does ([`crate::identities::drop_model::settle`]).
    pub(crate) fn settle(&mut self, mut node: DyadPtr) -> Result<DyadPtr, ParseError> {
        if self.cx.open.last().is_some_and(|open| open.settles) {
            // SAFETY: `node` was just built over reduced dyads, and nothing has run it.
            unsafe { crate::identities::drop_model::settle(self.rt.store, self.types, &mut node) }?;
        }
        Ok(node)
    }

    /// `node`, an `if` just built in a body, whose arms would disagree, one making its value and
    /// another borrowing one, only over a value of a type known only when the program runs:
    /// whether they agree is known only then, so the `if` waits for the run and is parsed where its
    /// line runs (›A type known only when the program runs still works; what needs it is parsed
    /// when its line runs‹ [[R377]]). Any other `if` is checked where its value is read. An `if`
    /// that starts its line, `alone`, and whose value passes out of its block where the line runs
    /// (›A scope's value is what it evaluates to, and `return` is an optional early exit from the
    /// enclosing function‹ [[R207]]) does not wait: a line held for the run passes out nothing.
    pub(crate) fn if_arms_known(&mut self, node: DyadPtr, alone: bool) -> Result<(), ParseError> {
        if !self.waits_here() || alone && self.value_passes_out() {
            return Ok(());
        }
        // SAFETY: `node` is the node `parse_if` just built over reduced dyads.
        let differ = unsafe {
            dyad::ty(node) == self.types.if_
                && crate::identities::drop_model::ends_differ_at_run(self.types, node)
        };
        if differ {
            return Err(self.known_at_run());
        }
        Ok(())
    }

    /// Whether the value of the construct that starts the line being read, just built, passes
    /// out of its block where the line runs rather than going to a reader: in a block of lines of
    /// their own, a line follows it, or the block's own value passes out where no reader to its
    /// right can take it.
    fn value_passes_out(&mut self) -> bool {
        let Some(open) = self.cx.open.last() else {
            return false;
        };
        if open.list || open.arguments.is_some() || open.quote.is_some() {
            return false;
        }
        (open.passes_out && !open.cell) || self.line_follows()
    }

    /// Why a value a line of the innermost scope gives is refused there, as a line that gives
    /// one is refused where it is written: the refusal of the first scope out from here that a
    /// value passing out reaches and that gives none, a `-> void` body or a `{ … }`. Where a held
    /// line nothing lands is parsed, a value reaching its own block is the line's, refused where
    /// the line stands.
    pub(super) fn value_refused_here(&self) -> Option<String> {
        for (at, open) in self.cx.open.iter().enumerate().rev() {
            if let Some(e) = &open.gives_none {
                return Some(crate::report::parse_message(e));
            }
            if self.cx.held_open == Some(at) {
                // SAFETY: a held line lives as long as the store.
                let line = unsafe { self.cx.held_line.as_ref() };
                return line.and_then(|line| line.value_refused()).map(str::to_owned);
            }
            if !open.passes_out {
                return None;
            }
        }
        None
    }

    /// Whether another line of the block being read follows the cursor: a `,` with neither a
    /// closer nor the end of the text after it.
    fn line_follows(&mut self) -> bool {
        let at = self.cx.pos;
        let follows = self.consume_separator() && {
            self.skip_whitespace();
            self.cx.pos < self.cx.source.len()
                && !self.peek_token().is_some_and(|(id, _)| self.is_closer(id))
        };
        self.cx.pos = at;
        follows
    }

    /// The `if` node over a condition and its arms, read at `marks`. A held name an arm moved or
    /// freed ends on every path: an arm that did not end it frees it at its end, an else-less `if`
    /// in the arm it gains, and a condition that leaves before either arm runs frees it too
    /// (›`move` and `free` are static: the parse marks the name dead‹ [[R70]], rule 2).
    pub(super) fn if_over(&mut self, marks: ArmMarks, [cond, then, els]: [DyadPtr; 3]) -> DyadPtr {
        let ArmMarks { depth, log_start, log_then, returns_start, returns_then, returns_else } =
            marks;
        let log_end = self.cx.ended_log.len();
        let then_ended = self.ended_outside(log_start..log_then, depth);
        let else_ended = self.ended_outside(log_then..log_end, depth);
        let not_in = |ended: &[DyadPtr], other: &[DyadPtr]| -> Vec<DyadPtr> {
            other.iter().copied().filter(|name| !ended.contains(name)).collect()
        };
        let then_ends = not_in(&then_ended, &else_ended);
        let else_ends = not_in(&else_ended, &then_ended);
        let condition_ends = self.ended_outside(log_start..log_end, depth);
        // A `return` in the condition or the then arm leaves through the `if`, which frees
        // these on its way, though its line may end them after it, in the else arm. An else
        // arm's `return` stands after the then arm in the log, so its line never ends them.
        let returns = self.returns_from(returns_start);
        let (in_condition, in_then) = returns.split_at_mut(returns_then - returns_start);
        for r in in_condition {
            r.live.retain(|name| !condition_ends.contains(name));
        }
        for r in &mut in_then[..returns_else - returns_then] {
            r.live.retain(|name| !then_ends.contains(name));
        }
        let node = crate::identities::if_mod::build(self.rt.store, self.types, cond, then, els);
        // SAFETY: `node` was just built; the ends are places the enclosing scopes hold.
        unsafe {
            crate::identities::if_mod::set_ends(
                self.rt.store,
                self.types,
                node,
                [&then_ends, &else_ends, &condition_ends],
            )
        };
        node
    }

    /// `catch` and its arm, over the `T!` on its left: that `T!`'s value, or where it holds an
    /// error, what the arm gives, landed in `T`, unless the arm leaves (›Target: errors are values
    /// (`T!`), handled by `if`, passed on by `try`…‹ [[R140]]). Built after every operator, it
    /// takes the whole expression on its left, built first; an operator there would take the
    /// `T!` as one of its operands, so it is refused (stand-in for #159).
    pub(crate) fn construct_catch(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        use crate::identities::meta::prec;
        let at = tape.at(0).map_or(self.cx.pos, |c| c.start);
        let operator = tape.iter().map(|(_, c)| *c).find(|c| {
            let id = self.cell_identity(c);
            c.start < at
                && !c.constructed
                && self.reads_left(id)
                && self.precedence_of_cell(id) > prec::RETURN
        });
        if let Some(word) = operator {
            return Err(self.fail_at(word.start, ParseError::CatchInsideExpression));
        }
        self.build_before(tape, at, prec::RETURN)?;
        let Some(left) = tape.at(-1).copied().filter(|c| self.is_operand_cell(c)) else {
            return Err(self.fail_at(at, ParseError::MissingOperand));
        };
        let operand = self.as_operand(left)?;
        let Some(fallible) = self.fallible_parts(operand) else {
            return Err(self.fail_at(left.start, ParseError::CatchNeedsFallible));
        };
        tape.remove(-1);
        let node = self.catch_over(operand, fallible)?;
        // Its value is read where it is written, as a used `if`'s is, through the records.
        // SAFETY: `node` is the `catch` just built over reduced dyads.
        unsafe { crate::identities::drop_model::handed_ends(self.types, node) }
            .map_err(|e| self.fail_at(at, e))?;
        tape.place(node);
        Ok(Constructed::Placed)
    }

    /// The `catch` node over `operand`, of the `T!` whose members `fallible` names, its arm read
    /// at the cursor, after the `(e)` that names the error for it where one is written.
    fn catch_over(
        &mut self,
        operand: DyadPtr,
        [fallible, value, err]: [DyadPtr; 3],
    ) -> Result<DyadPtr, ParseError> {
        use crate::identities::{catch, hole, try_mod, union};
        let types = self.types;
        let kept = self.line_keeps(operand);
        // SAFETY: `operand` gives `fallible`, whose members are `value` and `err`.
        let (first, read, holds) = unsafe {
            let (first, read) = try_mod::read_once(self.rt.store, types, operand, fallible, kept);
            (first, read, union::build_holds(self.rt.store, types, read, fallible, err))
        };
        let holds = holds.map_err(ParseError::Run)?;
        // SAFETY: `value` is a member hole of `fallible`.
        let ty = unsafe { hole::type_in(value) };
        self.skip_whitespace();
        let arm_at = self.cx.pos;
        let named = self
            .catch_name()
            .map(|name| {
                // SAFETY: as above.
                unsafe {
                    union::build_member(
                        self.rt.store,
                        types,
                        read,
                        fallible,
                        err,
                        union::Access::Read,
                    )
                }
                .map(|error| (name, error))
            })
            .transpose()
            .map_err(ParseError::Run)?;
        let (arm, marks) = self.read_arm(named)?;
        let arm = self.land_arm(arm, ty, arm_at)?;
        let access = if kept { union::Access::Take } else { union::Access::Read };
        // SAFETY: as above.
        let given =
            unsafe { union::build_member(self.rt.store, types, read, fallible, value, access) }
                .map_err(ParseError::Run)?;
        let choice = self.if_over(marks, [holds, arm, given]);
        let choice = self.settle(choice)?;
        Ok(catch::build(self.rt.store, types, first, choice, ty))
    }

    /// `(e)` at the cursor with a bracket after it, the name `catch (e) ( … )` gives its error:
    /// where its spelling lies, with the cursor past it. Anything else is `None`, the cursor where
    /// it was; a bracket with one name in it and a bracket after it is no expression.
    fn catch_name(&mut self) -> Option<(usize, usize)> {
        let at = self.cx.pos;
        let named = self
            .consume_token(self.types.open_)
            .then(|| self.lex_spelling_fresh())
            .flatten()
            .filter(|_| self.consume_token(self.types.close_) && self.at_open());
        if named.is_none() {
            self.cx.pos = at;
        }
        named.map(|(start, len, _)| (start, len))
    }

    /// An arm at the cursor, read as an `if`'s then arm is, with the marks [`Self::if_over`]
    /// takes for an `if` whose condition is built and whose else arm is not read. A `named` arm,
    /// a bracket, declares the name in its first line ([`Self::declare_name_next`]).
    fn read_arm(
        &mut self,
        named: Option<((usize, usize), DyadPtr)>,
    ) -> Result<(DyadPtr, ArmMarks), ParseError> {
        self.cx.runtime_depth += 1;
        let (depth, log_start, returns_start) =
            (self.cx.open.len(), self.cx.ended_log.len(), self.returns_len());
        self.cx.next_passes_out = false;
        self.cx.name_next = named;
        let arm = self.parse_branch();
        self.cx.name_next = None;
        self.cx.runtime_depth -= 1;
        let marks = ArmMarks {
            depth,
            log_start,
            log_then: self.cx.ended_log.len(),
            returns_start,
            returns_then: returns_start,
            returns_else: self.returns_len(),
        };
        Ok((arm?, marks))
    }

    /// The first line of the block just opened, where `catch (e)` handed it its name: `e :=` the
    /// error, closed as any line is.
    fn declare_name_next(&mut self) -> Result<(), ParseError> {
        let Some((name, error)) = self.cx.name_next.take() else {
            return Ok(());
        };
        let line = self.borrow_error(name, error)?;
        // SAFETY: `line` is the declaration just built, a line of the innermost scope.
        unsafe { self.close_line(line) };
        Ok(())
    }

    /// `e := error` in the open scope, `e` spelled at `(start, len)`: `e` names the error, a place
    /// of the frame that borrows what `error` reads, as a parameter borrows its argument, so no
    /// copy is made, nothing is held and the `T!` still ends it.
    fn borrow_error(
        &mut self,
        (start, len): (usize, usize),
        error: DyadPtr,
    ) -> Result<DyadPtr, ParseError> {
        let (store, types, source) = (&mut *self.rt.store, self.types, self.cx.source);
        // SAFETY: `error` is the member read just built.
        let (ty, width) = unsafe { crate::identities::copy_place(store, types, error) }
            .map_err(ParseError::Run)?
            .expect("the error a `T!` holds moves whole into a place");
        let binding = self.declare_name(&source[start..start + len], ty, start)?;
        // SAFETY: `binding` was just declared; `ty` is a type node.
        let place = unsafe { self.place_for(binding, ty, width) };
        let init = crate::identities::build_init(self.rt.store, types, place, error)?;
        Ok(crate::identities::declare::build(self.rt.store, types, binding, error, init))
    }

    /// `arm`, read at `at`, each node that gives its value landed in `ty`, as a function's result
    /// lands in its `->` type; every path through it gives one or leaves. A line held for the run
    /// and a value the arm only borrows land in a pointer that only lends, whether `ty` owns or
    /// not: no copy stands in for a pointer the arm borrows, so who owns it would show only when it
    /// runs.
    fn land_arm(&mut self, arm: DyadPtr, ty: DyadPtr, at: usize) -> Result<DyadPtr, ParseError> {
        use crate::identities::{drop_model, numtype, pointer, waiting};
        let (store, types) = (&mut *self.rt.store, self.types);
        let mut arm = arm;
        // SAFETY: `arm` is the reduced dyad just parsed; `ty` is a type node from the store.
        let flow = unsafe {
            let held_into = if numtype::is_pointer_type(ty) {
                pointer::make_pointer_type(store, types, numtype::gated_pointee_of(ty))
                    .map_err(ParseError::Run)?
            } else {
                ty
            };
            let held = waiting::lands_in(types, arm, held_into);
            self.cx.open.last_mut().expect("a line is read in an open scope").settles |= held;
            flow::rewrite_given(types, &mut arm, &mut |leaf| {
                if dyad::ty(leaf) == types.waiting.line {
                    return Ok(leaf);
                }
                let borrows = drop_model::teardown_of(types, leaf) == drop_model::Teardown::Nothing;
                let into = if borrows { held_into } else { ty };
                crate::identities::land(store, types, leaf, into)
            })
        };
        match flow {
            Ok(Flow { falls: false, .. }) => Ok(arm),
            Ok(_) => Err(self.fail_at(at, ParseError::CatchArmGivesNothing)),
            Err(e) => Err(self.fail_at(at, e)),
        }
    }

    /// The held names the ended log's `range` ended that a scope outside depth `inside` holds, in
    /// the order they were declared, each once.
    fn ended_outside(&self, range: std::ops::Range<usize>, inside: usize) -> Vec<DyadPtr> {
        let mut names: Vec<(usize, Option<exit_list::At>, DyadPtr)> = self.cx.ended_log[range]
            .iter()
            .filter(|&&(_, holder)| holder < inside)
            .map(|&(name, holder)| {
                // SAFETY: held places and `name` are dyads from the store.
                let at = unsafe { self.cx.open[holder].exit.holding(self.types, name) };
                (holder, at, name)
            })
            .collect();
        names.sort_by_key(|&(holder, at, _)| (holder, at.is_none(), at));
        let mut once: Vec<DyadPtr> = Vec::with_capacity(names.len());
        for (_, _, place) in names {
            if !once.contains(&place) {
                once.push(place);
            }
        }
        once
    }

    fn bracketed_body(&mut self) -> Result<DyadPtr, ParseError> {
        self.expect_open()?;
        let body = self.parse_sequence()?;
        self.expect_close()?;
        Ok(body)
    }

    /// An `if` or `while` condition: a scope of its own whether or not it is bracketed, so what it
    /// makes that nothing takes, and what `&` holds there, ends once it has been read (›A call
    /// stays a call in a condition, and `while` reads as `if`‹ [[R266]]).
    fn parse_condition(&mut self) -> Result<DyadPtr, ParseError> {
        self.cx.next_block = BlockValue::Condition;
        let cond = self.parse_block(false, LinesEnd::Condition);
        self.cx.next_block = BlockValue::Used;
        let cond = cond?.1.value(self.types);
        // A condition lands in `bool` as a value lands in a place of `bool`, so a `dyad` it ends
        // in is read through and a line held for the run lands there when it runs.
        // SAFETY: `cond` is the reduced dyad just parsed.
        unsafe { crate::identities::land(self.rt.store, self.types, cond, self.types.bool_) }
            .map_err(|_| ParseError::NonBoolCondition)
    }

    /// [`Self::bracketed_body`] for a body whose value the construct around it does `value` with.
    fn body_as(&mut self, value: BlockValue) -> Result<DyadPtr, ParseError> {
        self.cx.next_block = value;
        let body = self.bracketed_body();
        self.cx.next_block = BlockValue::Used;
        body
    }

    /// A branch of `if`, or a `while` body: a bracket, or the next expression,
    /// which ends before an `else` (DESIGN ›Expressions are self-delimiting‹).
    fn parse_branch(&mut self) -> Result<DyadPtr, ParseError> {
        if self.at_open() {
            return self.bracketed_body();
        }
        // A bare branch is a scope as a bracket is, holding one expression.
        self.skip_whitespace();
        let start = self.cx.pos;
        let was = self.cx.else_ends.replace(self.cx.open.len() + 1);
        let body = self.parse_sequence();
        self.cx.else_ends = was;
        let body = body?;
        if self.cx.pos == start {
            return Err(ParseError::Empty);
        }
        Ok(body)
    }

    /// Whether the innermost open scope is a bare branch [`Self::parse_branch`] reads.
    pub(crate) fn in_bare_branch(&self) -> bool {
        self.cx.else_ends == Some(self.cx.open.len())
    }

    /// An untaken branch: a bracket is dropped unlexed; a bare one is parsed
    /// and dropped, since only constructing it finds where it ends.
    fn skip_branch(&mut self) -> Result<(), ParseError> {
        if self.at_open() {
            return self.body_text_extent().map(|_| ());
        }
        self.cx.runtime_depth += 1;
        self.cx.dropping += 1;
        let dead = self.parse_branch();
        self.cx.dropping -= 1;
        self.cx.runtime_depth -= 1;
        dead.map(|_| ())
    }

    /// True with an else: the then-branch is the result and the else-tail is
    /// dropped. False: the then-branch is dropped. An else-less `if` stays an `if`
    /// node either way, its untaken arm none.
    fn parse_comptime_if(
        &mut self,
        if_type: DyadPtr,
        cond: DyadPtr,
        truth: bool,
        alone: bool,
    ) -> Result<DyadPtr, ParseError> {
        let types = self.types;
        let none = std::ptr::null_mut();
        if truth {
            self.cx.next_passes_out = alone;
            let then = self.parse_branch()?;
            if self.consume_else() {
                self.skip_else_tail(if_type)?;
                return Ok(then);
            }
            return Ok(crate::identities::if_mod::build(self.rt.store, types, cond, then, none));
        }
        self.skip_branch()?;
        if self.consume_else() {
            if self.consume_token(self.types.if_) {
                return self.parse_if(if_type, alone);
            }
            self.cx.next_passes_out = alone;
            return self.parse_branch();
        }
        Ok(crate::identities::if_mod::build(self.rt.store, types, cond, none, none))
    }

    /// Drop the dead tail after a taken `else`: `if ( cond ) then` links
    /// while further `else`s follow, or the final branch. A bare condition's
    /// end is found only by constructing it, so that link is parsed and dropped.
    fn skip_else_tail(&mut self, if_type: DyadPtr) -> Result<(), ParseError> {
        loop {
            if !self.consume_token(self.types.if_) {
                return self.skip_branch();
            }
            if !self.at_open() {
                self.cx.runtime_depth += 1;
                self.cx.dropping += 1;
                let dead = self.parse_if(if_type, false);
                self.cx.dropping -= 1;
                self.cx.runtime_depth -= 1;
                return dead.map(|_| ());
            }
            self.body_text_extent()?; // ( cond )
            self.skip_branch()?;
            if !self.consume_else() {
                return Ok(());
            }
        }
    }

    /// The node is `[operand, op, bool]`.
    ///
    /// # Safety
    /// `operand` must be a reduced dyad from the store.
    pub(crate) unsafe fn build_not(
        &mut self,
        not_id: DyadPtr,
        operand: DyadPtr,
    ) -> Result<DyadPtr, ParseError> {
        let types = self.types;
        if crate::identities::read::output_type(types, operand) != types.bool_ {
            return Err(ParseError::NonBoolOperands);
        }
        // A bool-literal operand folds now (pure, nothing lost): what keeps a
        // comptime chain comptime.
        if let Some(v) = bool_literal_value(types, operand) {
            return Ok(crate::identities::bool_mod::literal_node(
                self.rt.store,
                self.types.bool_,
                !v,
            ));
        }
        Ok(self.rt.store.alloc_words(not_id, &[operand, types.ops.not_, types.bool_]))
    }

    /// `while cond body`: the node is `[cond, body]`; the condition and body are read as `if`'s
    /// are; a value the body gives ends the loop and passes out (›A scope's value is what it
    /// evaluates to, and `return` is an optional early exit from the enclosing function‹
    /// [[R207]]); a `return` in it leaves the enclosing function.
    pub fn parse_while(&mut self, while_id: DyadPtr, alone: bool) -> Result<DyadPtr, ParseError> {
        let (cond, body) = self.parse_while_parts(alone)?;
        Ok(self.rt.store.alloc_words(while_id, &[cond, body, self.types.ops.while_]))
    }

    fn parse_while_parts(&mut self, alone: bool) -> Result<(DyadPtr, DyadPtr), ParseError> {
        self.skip_whitespace();
        let start = self.cx.pos;
        let repeats = (start, self.returns_len());
        let held_end = if self.in_pass_order() { self.condition_reads_call() } else { None };
        let cond = if let Some(end) = held_end {
            self.cx.pos = end;
            self.hold_condition(start)?
        } else {
            let was = std::mem::replace(&mut self.cx.each_pass, true);
            let was_read = std::mem::replace(&mut self.cx.each_pass_read, false);
            // The condition runs every pass as the body does, so a name declared outside may not
            // be moved or freed in it either.
            self.cx.next_fenced = true;
            let cond = self.parse_condition();
            self.cx.next_fenced = false;
            self.cx.each_pass = was;
            let read = std::mem::replace(&mut self.cx.each_pass_read, was_read);
            let cond = cond?;
            // The condition stood for the nodes its `dyad` names held as it was parsed, and runs
            // again each pass: it is parsed again each time (›A `dyad ?` place is transparent: a
            // placeholder for a new node of any type‹ [[R293]]), and what this parse made never
            // runs.
            if read {
                self.hold_condition(start)?
            } else {
                cond
            }
        };
        // A repeated body: parse-time rebinding is off inside.
        self.cx.runtime_depth += 1;
        self.cx.next_fenced = true;
        let body = self.loop_body(alone, repeats);
        self.cx.next_fenced = false;
        self.cx.runtime_depth -= 1;
        Ok((cond, body?))
    }

    /// The body of `while` or `for`, a bracket or the next expression, as an `if` arm is read;
    /// `repeats`, a place in the source and a count of the function's exits, marks where what
    /// runs again on each pass began.
    fn loop_body(&mut self, alone: bool, repeats: (usize, usize)) -> Result<DyadPtr, ParseError> {
        self.cx.next_block = BlockValue::Body;
        self.cx.next_passes_out = alone;
        let body = self.parse_branch();
        self.cx.next_block = BlockValue::Used;
        let body = body?;
        self.check_exits_on_next_pass(repeats)?;
        Ok(body)
    }

    /// `for i in a..b ( body )`, with an optional `..step` and optionally no
    /// index (DESIGN ›The scope's constructor is the driver‹): end-exclusive;
    /// the counter is a fresh block-local either way, so both tiers run one node shape.
    pub fn parse_for(&mut self, for_id: DyadPtr, alone: bool) -> Result<DyadPtr, ParseError> {
        let name = self.loop_name()?;
        // The range, constructed by parse_rank, the `..` cells inert
        // delimiters read by position.
        let parts: Vec<(DyadPtr, usize)> = self
            .drive_until_open(RightSide::Range)?
            .into_iter()
            .map(|(c, s)| (c.value(self.types), s))
            .collect();
        let dotdot = self.types.dotdot_;
        let types = self.types;
        // The `..` cells are uses of that identity: its binding, read through.
        // SAFETY: every item `drive_until_open` returned is a dyad from the store.
        let is_dotdot = |d: &DyadPtr| unsafe { types.through(*d) } == dotdot;
        let (start, end, step) = match parts.as_slice() {
            [(s, _), (d, _), (e, _)] if is_dotdot(d) => (*s, *e, None),
            [(s, _), (d, _), (e, _), (d2, _), (st, _)] if is_dotdot(d) && is_dotdot(d2) => {
                (*s, *e, Some(*st))
            }
            _ => return Err(ParseError::ExpectedRange),
        };

        // Concrete types must match, literals commit, all-literals default to i32.
        let types = self.types;
        // SAFETY: `step` is the reduced dyad just parsed.
        let step_was_literal =
            step.is_some_and(|s| unsafe { dyad::ty(types.through(s)) } == types.rational);
        let mut parts = vec![start, end];
        if let Some(s) = step {
            parts.push(s);
        }
        // The parts' types decide the counter's, so a part of a type known only when the program
        // runs is read then (›A type known only when the program runs still works; what needs it
        // is parsed when its line runs‹ [[R377]]).
        let at_run = |&p: &DyadPtr| {
            // SAFETY: `parts` are reduced dyads just parsed.
            unsafe { crate::identities::dyad_place::known_only_at_run(types, p) }
        };
        if parts.iter().any(at_run) {
            return Err(self.known_at_run());
        }
        // SAFETY: `parts` are reduced dyads just parsed.
        let logos =
            unsafe { crate::identities::resolve_loop_parts(self.rt.store, types, &mut parts)? };
        let (start, end) = (parts[0], parts[1]);
        let step = parts.get(2).copied().unwrap_or(std::ptr::null_mut());
        if step_was_literal {
            use crate::identities::numtype;
            // SAFETY: `step` is the committed literal just built; `logos` a numtype node.
            let (bits, nt) = unsafe {
                // Storage here would mean the literal check above let a variable through.
                use crate::identities::read::{read_kind, Read};
                if !matches!(read_kind(types, step), Read::Scalar(_)) || types.is_storage(step) {
                    return Err(ParseError::BadStep);
                }
                (
                    numtype::read_scalar(dyad::ty(step), dyad::value(step)),
                    numtype::of_type_node(logos),
                )
            };
            if numtype::apply_compare(numtype::CmpOp::Gt, nt, bits, 0) == 0 {
                return Err(ParseError::BadStep);
            }
        }

        // SAFETY: `logos` is a numtype node from resolve_loop_parts.
        let width = unsafe { crate::identities::numtype::of_type_node(logos) }.bytes();
        // A repeated body: a name declared outside may not be moved or freed
        // inside; the loop variable, declared in the scope opened next, is inside.
        self.open_fenced_scope();
        // Parse-time rebinding is off inside a repeated body, the counter's name included.
        self.cx.runtime_depth += 1;
        // A named counter is a name of the enclosing frame; a nameless one is the run's own.
        let mut var = std::ptr::null_mut();
        let repeats = (self.cx.pos, self.returns_len());
        let body = match name {
            Some((nstart, nlen)) => {
                let source = self.cx.source;
                self.declare_name(&source[nstart..nstart + nlen], logos, nstart).and_then(
                    |binding| {
                        // SAFETY: `binding` was just declared; `logos` is a type node.
                        var = unsafe { self.place_for(binding, logos, width) };
                        self.loop_body(alone, repeats)
                    },
                )
            }
            None => self.loop_body(alone, repeats),
        };
        self.cx.runtime_depth -= 1;
        self.cx.scopes.pop();
        let body = body?;

        let ops = [var, start, end, step, body, types.ops.for_];
        Ok(self.rt.store.alloc_words(for_id, &ops))
    }

    /// The cell after `for` decides: a spelling followed by `in` is the name;
    /// a fresh spelling not followed by `in` wanted it, since nothing declared
    /// lexes there; anything else begins the range, and the cursor goes back.
    fn loop_name(&mut self) -> Result<Option<(usize, usize)>, ParseError> {
        let at = self.cx.pos;
        let Some((nstart, nlen, fresh)) = self.lex_spelling_fresh() else {
            return Ok(None);
        };
        if self.consume_token(self.types.in_) {
            return Ok(Some((nstart, nlen)));
        }
        if fresh {
            return Err(ParseError::ExpectedIn);
        }
        self.cx.pos = at;
        Ok(None)
    }

    /// What a bracket's values go through before the constructor that took the bracket builds
    /// its node: a held type is built, a group `a | b` spreads the build over its two members, each
    /// value's type is read, and a value made here is held by the parameter it lands in (›Holding
    /// is decided at the binding site, parameters included‹ [[R61]]).
    ///
    /// # Safety
    /// `callee` and every `arg` must be dyads from the store, and `build` must take values that
    /// are.
    unsafe fn over_arguments<F>(
        &mut self,
        callee: DyadPtr,
        args: &[DyadPtr],
        build: &mut F,
    ) -> Result<DyadPtr, ParseError>
    where
        F: FnMut(&mut Self, &[DyadPtr]) -> Result<DyadPtr, ParseError>,
    {
        let mut args: Vec<DyadPtr> = args.iter().map(|&a| self.held_type_or(a)).collect();
        for i in 0..args.len() {
            // SAFETY: `args` are reduced dyads from the store.
            if let Some((connective, a, b)) = crate::identities::group::members(self.types, args[i])
            {
                args[i] = a;
                let a = self.over_arguments(callee, &args, build)?;
                args[i] = b;
                let b = self.over_arguments(callee, &args, build)?;
                return crate::identities::group::join(self.rt.store, self.types, connective, a, b);
            }
        }
        for (i, &arg) in args.iter().enumerate() {
            // A value that ends in a line held for the run gives a `dyad`, as a landing does
            // (`identities::land`). An `if` whose arms give two types gives one where its
            // parameter's type lands each arm, and a `?` written in place of code one where the
            // parameter's type lands it.
            // SAFETY: `args` are reduced dyads just parsed.
            unsafe { crate::identities::waiting::lands_in(self.types, arg, self.types.dyad_) };
            // SAFETY: as above.
            match unsafe { crate::identities::read::value_type(self.types, arg) } {
                Ok(_) | Err(ParseError::ArmsDiffer | ParseError::UnwrittenValue) => {}
                Err(e) => return Err(e),
            }
            // A `dyad` is held only where it lands as itself, being read through elsewhere.
            // SAFETY: as above; `callee` is a resolved dyad from the store.
            unsafe {
                use crate::identities::drop_model::{param_holds, teardown_of, Teardown};
                if !matches!(teardown_of(self.types, arg), Teardown::Nothing | Teardown::Dyad)
                    && !param_holds(self.types, callee, i)
                {
                    return Err(ParseError::UnboundOwningValue);
                }
            }
        }
        build(self, &args)
    }

    /// `T (…)` for a number type `T`: the written conversion, losing what `T` cannot hold where
    /// `lossy` is set, as `i32 lossy (x)` (›A type's `parse` decides what converts into it;
    /// unwritten, a value converts only into a type that holds it exactly‹ [[R155]]).
    ///
    /// # Safety
    /// `ty` must be a number type node and every `arg` a dyad from the store.
    pub(crate) unsafe fn build_conversion(
        &mut self,
        ty: DyadPtr,
        args: &[DyadPtr],
        lossy: bool,
    ) -> Result<DyadPtr, ParseError> {
        self.over_arguments(ty, args, &mut |p, args| {
            if let &[value] = args {
                // SAFETY: as below.
                if let Some(checked) = unsafe { p.checked_conversion(ty, value, lossy) }? {
                    return Ok(checked);
                }
            }
            // SAFETY: `ty` is a number type node; `args` are reduced dyads.
            unsafe { crate::identities::build_cast(p.rt.store, p.types, ty, args, lossy) }
        })
    }

    /// The written conversion of `value` into the number type `ty` where it may have no value of
    /// `ty`, a float of a `lossy` type into an integer type: it gives `ty!`, whose `err` holds an
    /// error of `error.no_whole_number` where the float is no number (NaN) or infinite (›A checked
    /// error is a fault: the task that hit it is cancelled‹ [[R141]]). `None` for every other
    /// conversion.
    ///
    /// # Safety
    /// `ty` must be a number type node and `value` a reduced dyad from the store.
    pub(crate) unsafe fn checked_conversion(
        &mut self,
        ty: DyadPtr,
        value: DyadPtr,
        lossy: bool,
    ) -> Result<Option<DyadPtr>, ParseError> {
        use crate::identities::{convert, dyad_place, gate, read};
        let types = self.types;
        let lossy = lossy || gate::is_lossy(types, value);
        let value =
            dyad_place::read_through(self.rt.store, types, value, ty, lossy).unwrap_or(value);
        let from = read::output_type(types, value);
        if !lossy || !convert::may_fail(types, from, ty) {
            return Ok(None);
        }
        let fallible = self.fallible_of(ty, self.cx.pos)?;
        Ok(Some(convert::build_checked(self.rt.store, types, value, from, fallible)))
    }

    /// `T (…)` for a record type `T` whose body fills no `parse`: a value of `T` from the
    /// bracket's values, positional in order (›`X (…)` is one spelling, and X's constructor
    /// decides what the bracket is‹ [[R270]]).
    ///
    /// # Safety
    /// `ty` must be a record type node and every `arg` a dyad from the store.
    pub(crate) unsafe fn build_instance(
        &mut self,
        ty: DyadPtr,
        args: &[DyadPtr],
    ) -> Result<DyadPtr, ParseError> {
        self.over_arguments(ty, args, &mut |p, args| {
            // SAFETY: `ty` is a record type node; `args` are reduced dyads from the store.
            unsafe {
                if !crate::identities::meta::run_body_of(ty).is_null() {
                    return Err(ParseError::RunTypeApplied);
                }
                crate::identities::instance::build_ctor(
                    p.rt.store,
                    p.types,
                    p.types.construct_,
                    ty,
                    args,
                    crate::identities::dyad_place::Holder::Nobody,
                )
            }
        })
    }

    /// `f (…)` for a function `f`: the call. A record result is copied out where the call runs,
    /// and a call for a type resolves now, in the pass, where it can.
    ///
    /// # Safety
    /// `callee` and every `arg` must be dyads from the store.
    pub(crate) unsafe fn build_fn_call(
        &mut self,
        callee: DyadPtr,
        args: &[DyadPtr],
    ) -> Result<DyadPtr, ParseError> {
        self.over_arguments(callee, args, &mut |p, args| {
            // SAFETY: `callee` and `args` are reduced dyads from the store.
            unsafe { p.call_over(callee, args.to_vec()) }
        })
    }

    /// A function handed to a parameter of a signature is called where the parameter is: the
    /// handing call is a use of every outer name its body reads, checked once every argument is
    /// taken (›A call is a use of every outer name the callee's body reads‹ [[R71]]); a place
    /// handed there, of every outer name the functions written into it read. Its call there has
    /// no value to work on ([`Self::refuse_needs_value`]).
    ///
    /// # Safety
    /// `callee` and every `arg` must be dyads from the store.
    unsafe fn check_handed_functions(
        &mut self,
        callee: DyadPtr,
        args: &[DyadPtr],
    ) -> Result<(), ParseError> {
        for (param, arg) in crate::identities::fn_mod::handed(self.types, callee, args) {
            let name = param.map_or(String::new(), |b| Binding::spelling(b));
            self.refuse_needs_value(arg, &name)?;
            self.check_call_reads(self.types.through(arg))?;
            self.note_handed_moves(arg);
        }
        Ok(())
    }

    /// # Safety
    /// As [`Self::build_fn_call`].
    unsafe fn call_over(
        &mut self,
        callee: DyadPtr,
        mut args: Vec<DyadPtr>,
    ) -> Result<DyadPtr, ParseError> {
        // Each uncommitted literal argument commits to its parameter's declared type.
        let types = self.types;
        let deeds = self.cx.lists.deeds();
        // SAFETY: `callee` and `args` are reduced dyads from the store.
        unsafe {
            use crate::identities::drop_model::{build_hold, param_holds, teardown_of, Teardown};
            let written = args.clone();
            crate::identities::commit_call_args(self.rt.store, types, callee, &mut args)?;
            for (i, arg) in args.iter_mut().enumerate() {
                // What the argument lands as, a new node a `dyad ?` parameter takes a value
                // in included, which takes the value written there with it.
                if teardown_of(types, *arg) == Teardown::Nothing {
                    continue;
                }
                if !param_holds(types, callee, i) {
                    return Err(ParseError::UnboundOwningValue);
                }
                *arg = build_hold(self.rt.store, types, *arg);
            }
            self.check_handed_functions(callee, &written)?;
        }
        let call = build_call(self.rt.store, callee, &args);
        self.cx.lists.done_by(deeds, call);
        self.kept.keep_of_call(call);
        // SAFETY: `callee` is a reduced dyad from the store.
        let record_out = unsafe {
            crate::identities::fn_mod::call_parts(types, callee).and_then(|(_, out)| {
                crate::identities::read::carry_of(types, out)
                    .and_then(crate::identities::read::Carry::bytes)
                    .map(|w| (out, w))
            })
        };
        if let Some((out, _)) = record_out {
            // The node that copies the record out stands where the call does, so the call is
            // checked as a use here.
            // SAFETY: `callee` is a reduced dyad from the store.
            unsafe {
                self.check_call_reads(callee)?;
                self.note_call_effect(callee, Hands::Call(call));
            }
            // The record result is copied out where the call runs: into the name that
            // takes it, else scratch.
            return Ok(crate::identities::by_copy::build_result(
                self.rt.store,
                types,
                std::ptr::null_mut(),
                call,
                out,
            ));
        }
        // SAFETY: `call` was just built over reduced dyads, a call of `callee`.
        unsafe {
            let write =
                crate::identities::hashmap::write_of_call(self.rt.store, types, callee, call)?;
            if let Some(write) = write {
                self.check_call_reads(callee)?;
                self.note_call_effect(callee, Hands::Call(call));
                return Ok(write);
            }
        }
        // A type-returning call resolves now, at comptime, so the result
        // flows as an ordinary type value; the outer-name check runs first,
        // since a body that reads a dead name must not run.
        // SAFETY: `callee` is a reduced dyad.
        if unsafe { self.returns_type(callee) } {
            self.check_call_reads(callee)?;
            // SAFETY: as above.
            unsafe { self.note_call_effect(callee, Hands::Call(call)) };
            // A call that waits for the run gives a type value then, and so does one in a field's
            // default that may give another type for the next value (›Two muts, and the storage
            // partition‹ [[R129]]).
            let each_value = self.cx.each_value.is_some();
            // SAFETY: as above, a function.
            let again = each_value
                && !unsafe { super::same_whenever_run(self.rt.store, self.types, callee) };
            if again || !self.runs_in_pass(&args) {
                return Ok(call);
            }
            // SAFETY: `callee` is a reduced dyad.
            unsafe { self.refuse_unwritten(callee, &args) }?;
            // SAFETY: `call` was just built over reduced dyads.
            unsafe {
                self.note_run_now(call);
                self.eval_type_call(call)
            }
        } else {
            Ok(call)
        }
    }

    /// Mint a scope node carrying its enclosing scope (DESIGN ›Meta-navigation‹)
    /// and push it; the link is set before anything inside is parsed, so a
    /// constructor running inside walks up over settled structure.
    pub(super) fn open_scope(&mut self) -> DyadPtr {
        if self.names_field_type() {
            return self.open_fenced_scope();
        }
        // SAFETY: the parser opens only scope nodes from the store, and its hole is never the
        // innermost.
        unsafe { self.cx.scopes.open_new(self.rt.store, self.types.scope) }
    }

    /// As [`Self::open_scope`], for a scope whose lines run again or later: a function's
    /// parameter scope, which its body reopens, a loop's, or the brackets of a field's default.
    pub(super) fn open_fenced_scope(&mut self) -> DyadPtr {
        self.cx.scopes.open_fenced(self.rt.store, self.types.scope)
    }

    /// One expression is returned as itself; several become a sequence node
    /// `[expr0 … exprN, null]` yielding the trailing one, itself the scope
    /// its declarations live in (DESIGN ›A scope's value is what it evaluates to‹).
    pub fn parse_sequence(&mut self) -> Result<DyadPtr, ParseError> {
        self.parse_sequence_cell().map(|c| c.value(self.types))
    }

    /// [`Self::parse_sequence`] as the cell, its facts with it.
    pub(crate) fn parse_sequence_cell(&mut self) -> Result<Cell, ParseError> {
        self.parse_block(false, LinesEnd::Closer).map(|(_, value)| value)
    }

    /// The lines of the open scope, each closed as it completes, read to the scope's end
    /// (DESIGN ›The scope's constructor is the driver‹). Returns the scope's tail, its last line
    /// that is not prose, with where that line ended; none when there is no such line.
    pub fn read_lines(&mut self, end: LinesEnd) -> Result<Option<(Cell, usize)>, ParseError> {
        if end == LinesEnd::Condition {
            let Built { items, before, after } = self.drive_segment(RightSide::Condition)?;
            let line = self.one_of(items)?;
            let open = self.cx.open.last_mut().expect("the condition's scope is open");
            let handed = std::mem::take(&mut open.prose);
            let lines =
                before.into_iter().chain([line.value(self.types)]).chain(handed).chain(after);
            for item in lines {
                // SAFETY: `item` is the line just parsed or a comment lifted out of it.
                unsafe { self.close_line(item) };
            }
            return Ok(Some((line, self.cx.pos)));
        }
        let (mut tail, mut from) = (None, self.cx.pos);
        loop {
            let held = (self.cx.held_back.len(), self.cx.held_unknown.len());
            let Some(item) = self.next_cell() else {
                break;
            };
            // SAFETY: the line is the one `next_cell` just returned.
            if let Some(line) = unsafe { self.line_read(item?, held, from) }? {
                tail = Some((line, self.cx.pos));
                from = self.cx.pos;
            }
        }
        if end == LinesEnd::TextEnd {
            if let Some((_, len)) = self.peek_token().filter(|&(id, _)| self.is_closer(id)) {
                let closer = &self.cx.source[self.cx.pos..self.cx.pos + len];
                return Err(ParseError::StrayCloser(Box::new(closer.to_string())));
            }
        }
        Ok(tail)
    }

    /// `line`, read from `from` on, is a line of the innermost scope: checked and closed, and given
    /// back as it stands there, `None` for prose. `held` is as [`Self::check_line_runs`] takes it.
    ///
    /// # Safety
    /// `line` must hold a reduced dyad this parser built or a driver it runs handed over.
    pub(super) unsafe fn line_read(
        &mut self,
        mut line: Cell,
        held: (usize, usize),
        from: usize,
    ) -> Result<Option<Cell>, ParseError> {
        // SAFETY: the caller's contract.
        unsafe {
            let prose =
                crate::identities::numtype::is_comment_type(dyad::ty(line.value(self.types)));
            if !prose {
                self.check_line_runs(&mut line, held)?;
            }
            self.close_line(line.value(self.types));
            if prose {
                return Ok(None);
            }
            self.note_part(&line, from);
        }
        Ok(Some(line))
    }

    /// A line that gives the innermost scope its value, starting at `start`: where that scope is a
    /// function's body, a body that writes the result place leaves only by `return` or a raise,
    /// so the line is refused once the place is written, and the body's close refuses the first
    /// one written before it (›A scope's value is what it evaluates to, and `return` is an
    /// optional early exit from the enclosing function‹ [[R207]]).
    fn note_body_gives(&mut self, start: usize) -> Result<(), ParseError> {
        let depth = self.cx.open.len() - 1;
        let Some(frame) = self.cx.frames.last_mut().filter(|f| f.open_below == depth) else {
            return Ok(());
        };
        if frame.result.is_null() {
            frame.gives_at.get_or_insert(start);
            return Ok(());
        }
        Err(self.fail_at(start, ParseError::ResultWrittenGives))
    }

    /// A line of the innermost scope, read: where the scope's lines are its own, a line after one
    /// that always ends the scope never runs and is refused, as is a line that gives a value in
    /// a `-> void` body; at a program's or a file's top level, where nothing lands the value a
    /// line gives, the nodes that give it give one type (›A scope's value is what it evaluates
    /// to, and `return` is an optional early exit from the enclosing function‹ [[R207]]). A line
    /// that is `?` alone is code not written yet, and the lines after it are read as usual
    /// (›`undefined`, `?`, `@void` and `native`‹ [[R135]]). `held` marks where the cells this
    /// line holds begin among those held back.
    pub(super) fn check_line_runs(
        &mut self,
        line: &mut Cell,
        held: (usize, usize),
    ) -> Result<(), ParseError> {
        let open = self.cx.open.last().expect("a line is read inside an open scope");
        if !open.own_lines() {
            return Ok(());
        }
        // The cells this line holds that no reader took as data are scopes, refused as such.
        let mut unread = None;
        for (cell, start, e) in self.cx.held_back.split_off(held.0) {
            if self.rt.take_unread_lines(cell) {
                unread.get_or_insert((start, e));
            }
        }
        if let Some((start, e)) = unread {
            return Err(self.fail_at(start, e));
        }
        let unknowns = self.cx.held_unknown.split_off(held.1);
        self.settle_unknown(unknowns)?;
        let open = self.cx.open.last_mut().expect("checked above");
        let refused = match open.ended_by {
            Some((Flow { gives: true, .. }, ended)) => {
                // SAFETY: a line is a reduced dyad from the store.
                match unsafe { flow::dropped(self.types, ended.value(self.types)) } {
                    // Nothing reads a `T!` with a line after it, so it is refused where it stands.
                    Err(e) => Some((ended.start, e)),
                    Ok(()) => Some((line.start, ParseError::LineAfterValue)),
                }
            }
            Some(_) => Some((line.start, ParseError::LineAfterLeave)),
            None => None,
        };
        if let Some((at, e)) = refused {
            if open.cell {
                open.held_back.get_or_insert((at, e));
                return Ok(());
            }
            return Err(self.fail_at(at, e));
        }
        if self.written_alone(line) {
            return self.unknown_line(line);
        }
        let open = self.cx.open.last().expect("checked above");
        // SAFETY: a line is a reduced dyad from the store.
        let flow = unsafe { flow::of(self.types, line.value(self.types)) };
        if let Some(e) = open.gives_none.clone().filter(|_| flow.gives) {
            // SAFETY: as above.
            let dropped = unsafe { flow::dropped(self.types, line.value(self.types)) };
            return Err(self.fail_at(line.start, dropped.err().unwrap_or(e)));
        }
        if flow.gives {
            self.note_body_gives(line.start)?;
        }
        let open = self.cx.open.last_mut().expect("checked above");
        // SAFETY: as above.
        let passes = unsafe { flow::passes_value(self.types, line.value(self.types)) };
        if std::mem::take(&mut open.moves_through) && !passes {
            return Err(self.fail_at(line.start, ParseError::HeldTakenOnTheWay));
        }
        if std::mem::take(&mut open.gives_held) && flow.gives {
            // SAFETY: as above.
            if let Some(e) = unsafe { self.gives_held(line.value(self.types)) } {
                return Err(self.fail_at(line.start, e));
            }
        }
        if flow.gives && !passes {
            self.give_held_out(line).map_err(|e| self.fail_at(line.start, e))?;
        }
        let open = self.cx.open.last().expect("checked above");
        if flow.gives && open.top {
            // SAFETY: as above.
            if let Err(e) = unsafe { flow::check_line_value(self.types, line.value(self.types)) } {
                return Err(self.fail_at(line.start, e));
            }
        }
        if flow.ends_scope() {
            self.cx.open.last_mut().expect("checked above").ended_by = Some((flow, *line));
        }
        Ok(())
    }

    /// Whether `line`, a line of the innermost scope, whose lines are its own, is `?` written
    /// alone: code not written yet (›`undefined`, `?`, `@void` and `native`‹ [[R135]]). What is
    /// written decides, not the value the line gives. A quote's `{…}` and a bare branch hold an
    /// expression, not lines, so a `?` there is the value.
    pub(super) fn written_alone(&self, line: &Cell) -> bool {
        let bytes = self.cx.source.as_bytes();
        if !self.is_bare_unknown(line) || bytes.get(line.start) != Some(&b'?') {
            return false;
        }
        let next = bytes[line.start + 1..].iter().find(|b| !b.is_ascii_whitespace());
        if !matches!(next, None | Some(b',' | b')' | b'}' | b'#')) {
            return false;
        }
        let depth = self.cx.open.len();
        let in_quote = depth >= 2 && self.cx.open[depth - 2].quote.is_some();
        !in_quote && self.cx.else_ends != Some(depth)
    }

    /// `line`, `?` written alone: code not written yet, noted where it is written, which ends the
    /// run where it is reached; the lines after it are read as usual. In a `( … )` cell it is so
    /// unless a reader takes the cell's lines as data before the line the cell stands in closes,
    /// which decides it then ([`Self::settle_unknown`]).
    fn unknown_line(&mut self, line: &mut Cell) -> Result<(), ParseError> {
        let place = self.place_text(line.start);
        let node = crate::identities::unwritten::build(self.rt.store, self.types, &place);
        let written = line.node();
        line.set_node(node);
        line.bracket = false;
        let open = self.cx.open.last_mut().expect("a line is read inside an open scope");
        if open.cell {
            let (scope, at) = (open.scope.expect("a cell is a block"), open.lines);
            open.unknown.push(UnknownLine { scope, at, node, start: line.start });
            self.rt.hold_unwritten(scope, at, written);
            return Ok(());
        }
        // SAFETY: `node` is the `unwritten` node just built.
        unsafe { self.note_unwritten(node) }.map_err(|e| self.fail_at(line.start, e))
    }

    /// The lines that are `?` alone of the cells the line just read holds, `held`, decided as it
    /// closes ([`Self::unknown_as_code`]); in a cell they wait for the line it stands in.
    fn settle_unknown(&mut self, held: Vec<UnknownLine>) -> Result<(), ParseError> {
        let open = self.cx.open.last_mut().expect("a line is read inside an open scope");
        if open.cell {
            open.unknown.extend(held);
            return Ok(());
        }
        self.unknown_as_code(held)
    }

    /// Each of `held` whose cell no reader took as data is code not written yet, noted where it
    /// is written; the others are the value `?` again.
    fn unknown_as_code(&mut self, held: Vec<UnknownLine>) -> Result<(), ParseError> {
        for unknown in held {
            if self.rt.take_unwritten(unknown.scope, unknown.at) {
                // SAFETY: `unknown.node` is an `unwritten` node.
                unsafe { self.note_unwritten(unknown.node) }
                    .map_err(|e| self.fail_at(unknown.start, e))?;
            }
        }
        Ok(())
    }

    /// Where `at` in the source being read is, as a report names it.
    pub(super) fn place_text(&self, at: usize) -> String {
        self.origin_at(at).place()
    }

    /// Where the author wrote byte `at` of the source being read, a held copy's included.
    pub(super) fn origin_at(&self, at: usize) -> crate::report::Origin {
        self.cx.origin.at(self.mark_at(at))
    }

    /// Where byte `at` of the source being read stands in it.
    fn mark_at(&self, at: usize) -> crate::report::Mark {
        let furthest = self.cx.named_to.get();
        let place = crate::report::line_col_from(self.cx.source, furthest, at);
        if place.offset >= furthest.offset {
            self.cx.named_to.set(place);
        }
        place
    }

    /// Why `line`, a line of the innermost scope, may not give a name the scope holds as the
    /// scope's value where it was not moved there: the scope's end frees it under the value.
    ///
    /// # Safety
    /// `line` must be a reduced dyad from the store.
    unsafe fn gives_held(&self, line: DyadPtr) -> Option<ParseError> {
        let types = self.types;
        let open = self.cx.open.last().expect("a line is read inside an open scope");
        let held = |p: DyadPtr| open.exit.holding(types, p).is_some();
        let mut refused = None;
        let mut at = line;
        let _ = flow::walk(types, &mut at, &mut |slot: *mut DyadPtr| {
            let place = types.through(*slot);
            if crate::identities::drop_model::lent_place(types, place).is_some_and(held) {
                refused.get_or_insert(ParseError::AddressOfHeld);
            } else if held(place) {
                refused.get_or_insert(ParseError::HeldGivenUnmoved);
            }
            Ok(())
        });
        refused
    }

    /// Asks each open `( … )` that starts its line, once a name is about to pass out through it,
    /// whether what follows its closer takes its place ([`Self::takes_the_place`]), as `.free()`
    /// does: then the bracket's value is that reader's and passes out no further (›A last value
    /// moves out‹ [[R66]]).
    fn settle_passes_out(&mut self) {
        let at = self.cx.pos;
        for k in (0..self.cx.open.len()).rev() {
            let open = &mut self.cx.open[k];
            if !open.passes_out {
                break;
            }
            let Some(lines_at) = open.lines_at.take() else {
                continue;
            };
            self.cx.pos = lines_at;
            let next = self
                .skip_bracket(self.types.open_)
                .ok()
                .and_then(|_| self.next_identity().map(|n| (n, self.cx.pos)));
            if self.takes_the_place(None, next) {
                self.cx.open[k].passes_out = false;
                break;
            }
        }
        self.cx.pos = at;
    }

    /// A line that gives as its value a name a scope holds, out of each scope it leaves as that
    /// scope's value, up to the holder: the name moves out, as a written `move` moves it, so the
    /// holder's end frees it only on the paths that go on (›A last value moves out‹ [[R66]]).
    /// The address of such a name is refused. At the top level nothing takes the value.
    fn give_held_out(&mut self, line: &mut Cell) -> Result<(), ParseError> {
        let types = self.types;
        // SAFETY: a line is a reduced dyad from the store.
        let place = unsafe { types.through(line.value(self.types)) };
        self.settle_passes_out();
        let reach = self.cx.open.iter().rposition(|o| !o.passes_out).unwrap_or(0);
        // SAFETY: `place` is a dyad from the store.
        let lent = unsafe { crate::identities::drop_model::lent_place(types, place) };
        let holders = [lent, Some(place)]
            .map(|p| p.and_then(|p| self.holder_of(p)).filter(|&h| !self.cx.open[h].top));
        // A holder the value does not leave as its value is told to check the line it gives in:
        // a reader to the left of a construct takes the value, and only that is a borrow.
        for &h in holders.iter().flatten().filter(|&&h| h < reach) {
            self.cx.open[h].gives_held = true;
        }
        let [lent, held] = holders.map(|h| h.filter(|&h| h >= reach));
        if lent.is_some() {
            return Err(ParseError::AddressOfHeld);
        }
        // SAFETY: as above.
        if unsafe { dyad::ty(place) } != types.binding_ {
            return Ok(());
        }
        let Some(holder) = held else {
            return Ok(());
        };
        // SAFETY: `place` is a binding an open scope holds, a scope node from the store.
        if unsafe { self.ends_outer_name(Binding::read(place).scope, place) } {
            return Err(ParseError::MoveOfOuterName);
        }
        // SAFETY: as above.
        let moved =
            unsafe { crate::identities::drop_model::build_move(self.rt.store, types, place) }
                .map_err(ParseError::Run)?;
        let inner = self.cx.open.len() - 1;
        if holder == inner {
            // The line gives the scope its value, so no line after it reads the name: the scope
            // holds it up to this line, and a line held to be parsed when it runs still finds it.
            let open = &mut self.cx.open[inner];
            // SAFETY: held places and `place` are dyads from the store.
            if let Some(at) = unsafe { open.exit.holding(types, place) } {
                open.exit.end_at(at, open.lines);
            }
        } else {
            self.mark_dead(Ended::name(place), moved);
            for open in &mut self.cx.open[holder..inner] {
                open.moves_through = true;
            }
        }
        let open = &mut self.cx.open[inner];
        if let Some(pending) = open.unrun.last_mut().filter(|u| u.node == line.value(self.types)) {
            pending.node = moved;
        }
        line.set_node(moved);
        Ok(())
    }

    /// Each bracket the parse opens, skips or scans recurses, so a wall of `(` costs stack
    /// like a runaway recursion; once the stack is spent the parse is the checked error.
    pub(super) fn check_stack(&self) -> Result<(), ParseError> {
        if crate::stack::exhausted(self.rt.ctx.stack_limit) {
            return Err(ParseError::TooDeep);
        }
        Ok(())
    }

    /// [`Parser::parse_sequence`], with the scope the block opened, whose `dyads` hold
    /// every line whatever the value collapsed to.
    pub(super) fn parse_block(
        &mut self,
        list: bool,
        end: LinesEnd,
    ) -> Result<(DyadPtr, Cell), ParseError> {
        self.parse_block_as(if list { Lines::List } else { Lines::Own }, false, end)
    }

    /// The lines of a `(` just lexed, `tape`'s center: a call's argument list when the call
    /// reading it marked its left neighbour as the callee ([`Self::read_arguments`]), else a
    /// cell a reader may yet take as data.
    pub(crate) fn parse_paren_cell(&mut self, tape: &ParsingTape) -> Result<Cell, ParseError> {
        let left = tape.at(-1).map(|c| c.start);
        let lines = match self.cx.open.last().and_then(|o| o.arguments_after) {
            Some((at, callee)) if left == Some(at) => Lines::Arguments(callee),
            _ => Lines::Own,
        };
        self.cx.next_passes_out = self.starts_line(tape);
        self.parse_block_as(lines, true, LinesEnd::Closer).map(|(_, value)| value)
    }

    /// The lines of a `{` just lexed, the scope kept as a value.
    pub(super) fn parse_kept_block(&mut self) -> Result<(DyadPtr, Cell), ParseError> {
        self.parse_block_as(Lines::Kept, false, LinesEnd::Closer)
    }

    /// The cell `offset` right of the center, read by a call whose callee stands just left of
    /// it: a `(` lexed there is the call's argument list. `callee` is the callee, where the call
    /// knows it before it reads the list.
    pub(crate) fn read_arguments(
        &mut self,
        tape: &mut ParsingTape,
        offset: isize,
        callee: Option<DyadPtr>,
    ) -> Result<Option<Cell>, ParseError> {
        let after = tape.at(offset - 1).map(|c| (c.start, callee));
        let was = self.cx.open.last_mut().map(|o| std::mem::replace(&mut o.arguments_after, after));
        let cell = self.cell_at(tape, offset);
        if let (Some(open), Some(was)) = (self.cx.open.last_mut(), was) {
            open.arguments_after = was;
        }
        cell
    }

    fn parse_block_as(
        &mut self,
        lines: Lines,
        cell: bool,
        end: LinesEnd,
    ) -> Result<(DyadPtr, Cell), ParseError> {
        self.check_stack()?;
        let value = std::mem::take(&mut self.cx.next_block);
        let scope = if std::mem::take(&mut self.cx.next_fenced) {
            self.open_fenced_scope()
        } else {
            self.open_scope()
        };
        let narrowed = self.cx.narrow_next.take().into_iter().collect();
        let gives_none = match (value, lines) {
            (_, Lines::Kept) => Some(ParseError::KeptScopeGives),
            (BlockValue::Void, _) => Some(ParseError::VoidBodyGives),
            _ => None,
        };
        let arguments = match lines {
            Lines::Arguments(callee) => Some(callee),
            _ => None,
        };
        let list = lines == Lines::List;
        let passes_out = std::mem::take(&mut self.cx.next_passes_out)
            && matches!(value, BlockValue::Used | BlockValue::Body)
            && lines == Lines::Own;
        let kept = (lines == Lines::Kept).then(|| KeptValue {
            ty: std::ptr::null_mut(),
            readers: Vec::new(),
            depth: (self.cx.frames.len(), self.cx.definitions.len()),
            in_program_frame: self.in_program_frame(),
        });
        let open = OpenScope {
            narrowed,
            scope: Some(scope),
            list,
            arguments,
            gives_none,
            passes_out,
            lines_at: (passes_out && cell).then_some(self.cx.pos),
            cell,
            kept,
            ..OpenScope::default()
        };
        self.cx.open.push(open);
        // A hole names a field's type on the field's own line, not in a bracket its value opens.
        let field_hole = self.cx.field_hole.take();
        let taken = arguments.is_some() || list;
        let around = taken.then(|| self.cx.lists.open(self.cx.frames.len()));
        let read =
            self.declare_name_next().and_then(|()| self.read_lines(end)).and_then(
                |tail| match lines {
                    // SAFETY: `scope` is the block just read, still open.
                    Lines::Kept => unsafe { self.close_kept(scope) }.map(Some),
                    _ => self.check_fallible_names_read().map(|()| tail),
                },
            );
        self.cx.field_hole = field_hole;
        if let Some(around) = around {
            self.cx.lists.close(around);
        }
        let tail = match read {
            Ok(tail) => tail,
            Err(e) => {
                self.leave_block();
                return Err(e);
            }
        };
        // SAFETY: `scope` is the block just read, the innermost open one.
        unsafe { self.end_block(scope, value, cell, tail.map(|(line, _)| line)) }
    }

    /// The innermost open block is left by an error: what its lines made ends.
    pub(super) fn leave_block(&mut self) {
        self.cx.scopes.pop();
        let mut open = self.cx.open.pop().expect("a block is open");
        self.end_after_fault(&mut open);
    }

    /// The end of `scope`, the innermost open block, its lines read and `tail` the last that is no
    /// prose: the block, and the cell that stands for it, a bracket's where `cell`.
    ///
    /// # Safety
    /// `scope` must be the scope node of the innermost open block, and `tail` one of its lines.
    pub(super) unsafe fn end_block(
        &mut self,
        scope: DyadPtr,
        value: BlockValue,
        cell: bool,
        tail: Option<Cell>,
    ) -> Result<(DyadPtr, Cell), ParseError> {
        let array_ = self.types.array_;
        self.cx.scopes.pop();
        // SAFETY: `scope` was minted by `open_scope` with a value, so it has an
        // array; the store outlives the slice and nothing pushes to it below.
        let exprs = unsafe {
            crate::identities::scope::dyads(self.rt.store, array_, scope);
            crate::identities::scope::exprs_of(scope).expect("a block scope has dyads")
        };
        // What the block parsed and did not run runs when the block runs;
        // what it did run stands in the body as its result.
        let mut closed = self.cx.open.pop().expect("a block is open");
        let taken = closed.arguments.is_some() || closed.list;
        if let Some((start, e)) = closed.held_back.take() {
            self.rt.hold_back_lines(scope);
            self.cx.held_back.push((scope, start, e));
        }
        // A line that is `?` alone stays a line of its cell, which a reader taking the cell's lines
        // as data turns back into the value `?`; a cell holding one stays a line of the bracket
        // around it, so a reader of that bracket's lines takes the cell, code.
        let unknown = std::mem::take(&mut closed.unknown);
        let own_unknown = (unknown.iter().chain(&self.cx.held_unknown))
            .any(|u| u.scope == scope || exprs.contains(&u.scope));
        self.cx.held_unknown.extend(unknown);
        self.hand_on_notes(&mut closed);
        if closed.arguments.is_some() {
            self.hand_on_address_holds(&mut closed);
        }
        if taken {
            self.cx.lists.keep(scope, std::mem::take(&mut closed.parts));
        }
        let own = closed.own_lines();
        // Prose and a `defer` (it runs at exit, never as the tail) are
        // invisible to value flow.
        let defer_ = self.types.defer_;
        // SAFETY: `exprs` are reduced dyads just parsed/built.
        let is_value = |e: DyadPtr| unsafe {
            !crate::identities::numtype::is_comment_type(dyad::ty(e)) && dyad::ty(e) != defer_
        };
        // SAFETY: `scope` is the block just read.
        let kept_by = unsafe { crate::identities::scope::kept_by(scope) };
        let values = exprs.iter().filter(|&&e| is_value(e)).count();
        if values > 0 || !kept_by.is_null() {
            let types = self.types;
            // An argument list's or a `[…]`'s last item that is a place it holds moves out to
            // the call; its address may not leave. A block's own lines did this as each closed.
            if !own {
                let tail = exprs.iter().rposition(|&e| is_value(e)).expect("values >= 1");
                // SAFETY: `exprs[tail]` is a reduced dyad just parsed.
                let place = unsafe { types.through(exprs[tail]) };
                // SAFETY: held places and `place` are dyads from the store.
                let held_at = |p: DyadPtr| unsafe { closed.exit.holding(types, p) };
                // SAFETY: as above.
                let lent = unsafe { crate::identities::drop_model::lent_place(types, place) };
                if lent.and_then(held_at).is_some() {
                    self.end_after_fault(&mut closed);
                    return Err(ParseError::AddressOfHeld);
                }
                if let Some(at) = held_at(place) {
                    closed.exit.end_at(at, tail);
                    // SAFETY: `place` is a place this scope's binding site laid out.
                    let moved = unsafe {
                        crate::identities::drop_model::build_move(self.rt.store, types, place)
                    }
                    .map_err(|e| {
                        self.end_after_fault(&mut closed);
                        ParseError::Run(e)
                    })?;
                    // SAFETY: `tail` indexes the scope's own lines, which nothing else reads yet.
                    unsafe { crate::identities::scope::set_item(scope, tail, moved) };
                }
            }
        }
        // One line whose end runs nothing: the block gives its line's value, and the line around it
        // holds what the block held (›A scope's value is what it evaluates to, and `return` is an
        // optional early exit from the enclosing function‹ [[R207]]).
        let ends_run = closed.exit.iter().any(ExitItem::held_somewhere);
        let lends = value == BlockValue::Used || !own;
        if values > 0
            && exprs.len() == 1
            && kept_by.is_null()
            && !ends_run
            && !own_unknown
            // SAFETY: `scope` is the block just read, its line a reduced dyad.
            && (lends || unsafe { self.line_ends_nothing(scope) })
        {
            let line = tail.filter(|c| c.value(self.types) == exprs[0]);
            // SAFETY: `exprs` are reduced dyads from the store.
            let line = line.unwrap_or_else(|| unsafe { Cell::built(exprs[0]) });
            if !cell {
                return Ok((scope, line));
            }
            // SAFETY: `scope` was minted by `open_scope` above, is unaliased and holds one line.
            unsafe { crate::identities::scope::fill_as_line(self.types, scope) };
            return Ok((scope, line.grouped(scope)));
        }
        let exit: Vec<DyadPtr> =
            closed.exit.iter().map(|h| h.build(self.rt.store, self.types)).collect();
        // SAFETY: `scope` was minted by `open_scope` above and is unaliased.
        let cell = unsafe {
            crate::identities::scope::fill(self.types, scope);
            if own {
                if closed.settles {
                    let mut block = scope;
                    let settled = crate::identities::drop_model::settle(
                        self.rt.store,
                        self.types,
                        &mut block,
                    );
                    if let Err(e) = settled {
                        self.end_after_fault(&mut closed);
                        return Err(e);
                    }
                }
                crate::identities::drop_model::keep_moved(self.types, scope);
            }
            crate::identities::scope::extend_exit(self.rt.store, array_, scope, &exit);
            Cell::built(scope)
        };
        Ok((scope, cell))
    }

    /// Whether the end of the one line of `scope`, a block just read, frees nothing.
    ///
    /// # Safety
    /// `scope` must be a scope node from the store that holds one line, a reduced dyad.
    unsafe fn line_ends_nothing(&mut self, scope: DyadPtr) -> bool {
        use crate::identities::{drop_model, scope};
        let ends_nothing = drop_model::ends_nothing(self.types, scope, &self.makes_nothing);
        if ends_nothing && !drop_model::moves_out(self.types, scope) {
            self.makes_nothing.extend(scope::lines_run(scope));
        }
        ends_nothing
    }

    /// `closed`, a scope just closed inside the line being parsed: what it runs when that line
    /// runs, and the values the pass ran early in it, go to the scope open around it, and a
    /// `return` inside it stands in that scope's line from here.
    pub(super) fn hand_on_notes(&mut self, closed: &mut OpenScope) {
        self.note_read_in(closed);
        if let Some(open) = self.cx.open.last_mut() {
            open.runs.append(&mut closed.runs);
            open.runs.append(&mut closed.closed_runs);
            open.runs.extend(closed.unrun.iter().flat_map(|u| &u.runs));
            open.stood.append(&mut closed.take_stood());
            open.settles |= closed.settles;
        }
        self.close_returns(self.cx.open.len());
    }

    /// `{ … }`'s value, of the record its names lay out, made from them by a line that runs after
    /// every line written in it; its tail. A name the scope holds moves into the value, whose end
    /// ends it (›`{ … }` outside text is a scope kept as a value, read with `.`‹ [[R374]]).
    ///
    /// # Safety
    /// `scope` must be the innermost open scope, the block whose lines were just read.
    unsafe fn close_kept(&mut self, scope: DyadPtr) -> Result<(Cell, usize), ParseError> {
        let open = self.cx.open.len() - 1;
        let kept = self.cx.open[open].kept.take().expect("a `{ … }`'s lines make its value");
        let (record, names) = self.kept_record(scope, kept)?;
        crate::identities::scope::set_kept_as(scope, record);
        let types = self.types;
        let made_at = self.cx.open[open].lines;
        let mut entries = Vec::with_capacity(names.len());
        for name in names {
            let held = self.cx.open[open].exit.holding(types, name);
            entries.push(match held {
                Some(at) => {
                    self.cx.open[open].exit.end_at(at, made_at);
                    crate::identities::drop_model::build_move(self.rt.store, types, name)
                        .map_err(ParseError::Run)?
                }
                None => name,
            });
        }
        let value = crate::identities::instance::build_ctor(
            self.rt.store,
            types,
            types.construct_,
            record,
            &entries,
            crate::identities::dyad_place::Holder::Owner,
        )?;
        self.cx.scopes.settle_item(scope, value);
        self.settle_line(value);
        crate::identities::scope::set_kept_by(scope, value);
        Ok((Cell::built(value), self.cx.pos))
    }

    /// A line of the innermost scope is complete: the names it declared or ended settle on
    /// it (see [`ScopeStack::close_item`]), and a `defer` line joins the exit. A held name the
    /// line ended is held up to it; one an enclosing scope holds, this scope holds from its
    /// start up to it, so a `return` or fault before the line frees it (DESIGN ›`move` and
    /// `free` are static: the parse marks the name dead‹), and the pass that runs the line
    /// tells the holder. A comment is a line of the scope too, but none of that is its own: a
    /// comment that leads an expression closes before it, and leaves it all to that line.
    ///
    /// # Safety
    /// `item` must be a line this parser just returned.
    unsafe fn close_line(&mut self, item: DyadPtr) {
        // SAFETY: `item` is a reduced dyad from the store.
        if unsafe { crate::identities::numtype::is_comment_type(dyad::ty(item)) } {
            let scope = self.cx.scopes.current().expect("a line closes inside an open scope");
            // SAFETY: `scope` is the open scope's node, `item` a reduced dyad.
            unsafe {
                crate::identities::scope::push_item(self.rt.store, self.types.array_, scope, item)
            };
            self.cx.open.last_mut().expect("a line closes inside an open scope").lines += 1;
            return;
        }
        // SAFETY: the pending bindings were minted by this parser's declares.
        unsafe { self.cx.scopes.close_item(self.rt.store, self.types.array_, item) };
        // SAFETY: the caller's contract.
        unsafe { self.settle_line(item) };
    }

    /// What the line `item` of the innermost scope noted as it was parsed settles on it, a line
    /// of a scope node or a part of a quote: the names it ended, a `defer`, what it made and runs,
    /// and the values the pass ran early in it.
    ///
    /// # Safety
    /// `item` must be a line this parser just returned, or a part of the quote being read.
    pub(super) unsafe fn settle_line(&mut self, item: DyadPtr) {
        let depth = self.cx.open.len() - 1;
        let line = self.cx.open[depth].lines;
        if let Some(frame) = self.cx.frames.last_mut() {
            for r in frame.returns.iter_mut().filter(|r| r.level == depth && !r.line_closed) {
                r.ended.extend(self.cx.ended_log[r.cursor..].iter().map(|&(name, _)| name));
                r.line_closed = true;
            }
        }
        let ended = std::mem::take(&mut self.cx.open[depth].ended);
        if !ended.is_empty() {
            self.ended_held.insert(item);
        }
        for name in ended {
            let open = &mut self.cx.open[depth];
            // SAFETY: held places and `name` are dyads from the store.
            if let Some(at) = unsafe { open.exit.holding(self.types, name) } {
                open.exit.end_at(at, line);
                continue;
            }
            if line > 0 {
                open.exit.prepend_ended(ExitItem { what: name, from: 0, end: Some(line) });
            }
            if let Some(unrun) = open.unrun.last_mut().filter(|u| u.line == line) {
                unrun.ends.push(name);
            }
        }
        // SAFETY: `item` is a reduced dyad from the store.
        if unsafe { dyad::ty(item) } == self.types.defer_ {
            let deferred = ExitItem { what: item, from: line + 1, end: None };
            // SAFETY: `item` is a `defer` node from the store.
            unsafe { self.cx.open[depth].exit.push(self.types, deferred) };
        }
        let open = &mut self.cx.open[depth];
        open.unsettled.clear();
        if open.cell && open.read_now == Some(line) {
            self.read_now.insert(item);
        }
        let runs = std::mem::take(&mut open.runs);
        match open.unrun.last_mut().filter(|u| u.line == line) {
            Some(unrun) => {
                unrun.runs = runs;
                unrun.stood = std::mem::take(&mut open.stood);
            }
            None => open.closed_runs.extend(runs),
        }
        open.lines += 1;
    }

    /// `value` was just made, a copy too. Its end calls the `free` bodies the end's walk gives, so
    /// making it uses every outer name they read (›A call is a use of every outer name the callee's
    /// body reads‹ [[R71]]). What a `dyad` holds is known only at run, so its end checks nothing
    /// here.
    pub(super) fn check_end_reads(&mut self, value: DyadPtr) -> Result<(), ParseError> {
        if value.is_null() {
            return Ok(());
        }
        // SAFETY: `value` is a reduced dyad from the store.
        unsafe { self.check_end(crate::identities::drop_model::made_end(self.types, value)) }
    }

    /// The code being read makes a value or a place that `teardown` ends.
    ///
    /// # Safety
    /// `teardown` must be an answer of `teardown_of_type` or `teardown_of`.
    pub(super) unsafe fn check_end(
        &mut self,
        teardown: crate::identities::drop_model::Teardown,
    ) -> Result<(), ParseError> {
        use crate::identities::drop_model::{walk_end, AtParse, EndStep};
        if self.cx.dropping > 0 {
            return Ok(());
        }
        self.note_end(teardown);
        // SAFETY: a type's `free` slot holds null or a function node from the store.
        walk_end(self.types, teardown, AtParse, &mut |step, _| match step {
            EndStep::Free(free) => self.check_call_reads(free),
            EndStep::Block | EndStep::Dyad => Ok(()),
        })
    }

    /// `cell` was just built where the pass runs a line once it has parsed it: a node that runs,
    /// a call or an operator, runs only then. A node that runs nothing holds nothing that runs, so
    /// what the line noted inside it, the cells it took among it, left the line. The bracket of a
    /// type's body runs nothing either: its lines ran as they were read.
    pub(super) fn note_runs(&mut self, cell: &Cell) {
        use crate::identities::read::{read_kind, Read};
        if !self.in_pass_order() {
            return;
        }
        let types = self.types;
        let value = cell.value(types);
        let open = self.cx.open.last_mut().expect("a node is built in an open scope");
        // SAFETY: a constructed cell holds null or a node from the store.
        let runs = unsafe {
            matches!(read_kind(types, value), Read::Executable(_))
                && !crate::identities::ran::stands_ran(types, value)
        } && !self.handed_bodies.contains_key(&value);
        if runs {
            open.runs.push(cell.start);
        } else {
            open.runs.retain(|&s| !holds_offset((cell.start, cell.end()), s));
        }
    }

    /// A constructor took `taken` off the tape into its own cell, which starts at `to`, each with
    /// where the cell after it started: what the line noted as running inside them, from where
    /// each starts to there, runs where that cell stands, or not at all.
    pub(super) fn runs_moved_to(&mut self, taken: &[(Cell, usize)], to: usize) {
        let source = self.cx.source;
        let spans: Vec<(usize, usize)> = taken
            .iter()
            .filter_map(|(c, until)| c.span_in(source).map(|(start, end)| (start, end.max(*until))))
            .collect();
        if spans.is_empty() {
            return;
        }
        let open = self.cx.open.last_mut().expect("a node is built in an open scope");
        for s in open.runs.iter_mut().filter(|s| spans.iter().any(|&span| holds_offset(span, **s)))
        {
            *s = to;
        }
    }

    /// What the line being parsed noted as running from `from` up to `at` runs inside the node
    /// built at `at`, where that node runs it: an `=`'s place, which it reaches after its right
    /// side.
    pub(crate) fn runs_inside(&mut self, from: usize, at: usize) {
        let open = self.cx.open.last_mut().expect("a node is built in an open scope");
        open.runs.retain(|&s| s < from || s >= at);
    }

    /// Where the pass runs each line once it has parsed it: the top level, or a held line
    /// parsed when it runs, outside every deferred body.
    pub(crate) fn in_pass_order(&self) -> bool {
        self.cx.feed.as_ref().is_none_or(|f| f.in_run_order) && !self.deferred()
    }

    /// Whether what is being parsed runs later than the pass, or again: a body inside a function,
    /// a loop or a branch, and the line of a field's default, which runs for each new value as a
    /// function's body runs for each call (›Two muts, and the storage partition‹ [[R129]]).
    pub(super) fn deferred(&self) -> bool {
        self.cx.runtime_depth > 0 || self.cx.each_value.is_some()
    }

    /// Whether what is being parsed is a field's default outside its brackets, where a type may be
    /// the field's: every value of the type has one layout, so the pass gives that type, once, at
    /// the type's line.
    pub(super) fn names_field_type(&self) -> bool {
        self.cx.runtime_depth == 0 && self.cx.each_value == Some(self.cx.open.len())
    }

    /// Whether what is being parsed stands outside the brackets of a line that may declare a
    /// field: a field's default ([`Self::names_field_type`]), or the value of a name declared in a
    /// `( … )` the pass reads, of which a word may make a type.
    pub(super) fn on_field_line(&self) -> bool {
        if self.cx.each_value.is_some() || self.cx.runtime_depth > 0 {
            return self.names_field_type();
        }
        self.cx.open.last().is_some_and(|open| open.cell)
    }

    /// `read`, by the pass where [`Self::names_field_type`] says that it reads a field's type.
    pub(super) fn read_field_type<T>(&mut self, read: impl FnOnce(&mut Self) -> T) -> T {
        if !self.names_field_type() {
            return read(self);
        }
        let each_value = self.cx.each_value.take();
        let given = read(self);
        self.cx.each_value = each_value;
        given
    }

    /// Whether what stands on the line before a point where the parse needs a value runs there:
    /// the pass runs the line once, as it parses it, and the line does not place what stands there,
    /// whose operands run when the placed node does (›A tape read checked against a number type
    /// reads as that number‹ [[R229]]).
    pub(super) fn runs_line_first(&self) -> bool {
        !self.cx.each_pass && self.in_pass_order() && self.cx.placed_side.is_none()
    }

    /// Whether the pass runs the line being parsed, once, as it parses it, and the line places
    /// what is being parsed.
    pub(super) fn places_in_pass(&self) -> bool {
        !self.cx.each_pass && self.in_pass_order() && self.cx.placed_side.is_some()
    }

    /// Whether a part whose value the parse needs to go on reading runs now, in the pass, its
    /// value standing in for it (›The pass runs only as far as it must, in order, and never twice‹
    /// [[R288]]): outside a body it does, and inside one when everything it reads is known while
    /// the program is parsed, each of `reads` a type, a literal or the no value a call through a
    /// type works on; a part that reads a parameter or a local waits for the run. A file read as
    /// Logos reads only its address, written as plain text, so it always runs in the pass and asks
    /// nothing here. A `static` initializer asks for the pass where the parse would not need it
    /// ([`Self::parse_in_pass`]).
    pub(super) fn runs_in_pass(&self, reads: &[DyadPtr]) -> bool {
        !self.deferred()
            // SAFETY: each read is a reduced dyad from the store.
            || reads.iter().all(|&r| unsafe { crate::identities::is_comptime_arg(self.types, r) })
    }

    /// Whether `line` declares a name over a value that gives the same whenever it runs, and does
    /// nothing else.
    ///
    /// # Safety
    /// `line` must be a reduced dyad from the store.
    unsafe fn declares_same(&self, line: DyadPtr) -> bool {
        dyad::ty(line) == self.types.declare_
            && self.gives_same(crate::identities::declare::rhs_of(line))
    }

    /// Whether `node` gives the same whenever it runs, and does nothing else.
    ///
    /// # Safety
    /// `node` must be a reduced dyad from the store.
    unsafe fn gives_same(&self, node: DyadPtr) -> bool {
        crate::identities::default::gives_same(&self.rt.store.starts, self.types, node)
    }

    /// The pass runs `node`, a part of the line being parsed, for the type it gives.
    ///
    /// # Safety
    /// `node` must be a reduced dyad from the store.
    pub(super) unsafe fn note_run_now(&mut self, node: DyadPtr) {
        if self.cx.open.iter().any(|open| open.cell) && !self.gives_same(node) {
            self.note_read_now();
        }
    }

    /// The pass ran a part of the line being parsed, or read a place in it.
    pub(super) fn note_read_now(&mut self) {
        let open = self.cx.open.last_mut().expect("a line is read in an open scope");
        open.read_now = Some(open.lines);
    }

    /// What the pass read and ran in `closed`, a scope just closed inside the line being parsed, is a
    /// part of that line.
    pub(super) fn note_read_in(&mut self, closed: &OpenScope) {
        if closed.read_now.is_some() || closed.typed_now {
            self.note_read_now();
        }
    }

    /// The pass read a type that another read may give another: the type of the name the line being
    /// parsed declares where `named`, or a part of its value.
    pub(super) fn note_type_read(&mut self, named: bool) {
        if named {
            self.cx.open.last_mut().expect("a line is read in an open scope").typed_now = true;
        } else {
            self.note_read_now();
        }
    }

    /// What the pass read to build `cell`, at the center of `tape`, is no part of the default of the
    /// field whose type it gives ([`Self::is_field_type`]); `read_now` is what its scope noted
    /// before.
    pub(super) fn leave_field_type(
        &mut self,
        tape: &ParsingTape,
        cell: &Cell,
        read_now: Option<usize>,
    ) {
        if self.cx.open.last().is_none_or(|open| !open.cell || open.read_now == read_now) {
            return;
        }
        // SAFETY: a constructed cell holds null or a node from the store.
        let known = unsafe {
            crate::identities::type_identity_of(self.types, self.cell_identity(cell)).is_some()
        };
        let next = self.next_after(tape).map(|(next, _)| next);
        if known && self.is_field_type(tape, cell.start, next) {
            self.cx.open.last_mut().expect("seen above").read_now = read_now;
            self.note_type_read(true);
        }
    }

    /// `parse`, a part the author asks the pass to run once where it is written, a `static`
    /// initializer: every part of it runs in the pass, and a read of a name
    /// that only the run gives a value is refused (`once_at`). It runs before the line it stands
    /// in closes, so the `?`s of its cells are decided once it is read.
    pub(super) fn parse_in_pass<T>(
        &mut self,
        parse: impl FnOnce(&mut Self) -> Result<T, ParseError>,
    ) -> Result<T, ParseError> {
        let depth = std::mem::replace(&mut self.cx.runtime_depth, 0);
        let each_value = self.cx.each_value.take();
        let held = self.cx.held_unknown.len();
        let parsed = self.made_once(|p| {
            let parsed = parse(p)?;
            let cells = p.cx.held_unknown.split_off(held);
            p.unknown_as_code(cells).map(|()| parsed)
        });
        self.cx.runtime_depth = depth;
        self.cx.each_value = each_value;
        parsed
    }

    /// `make` for a value made once, at its definition, whose place lives as long as the program.
    pub(super) fn made_once<T>(&mut self, make: impl FnOnce(&mut Self) -> T) -> T {
        let at = self.cx.once_at.replace(self.cx.frames.len());
        let open = std::mem::replace(&mut self.cx.once_open, self.cx.open.len());
        let made = make(self);
        self.cx.once_at = at;
        self.cx.once_open = open;
        made
    }

    /// A call's argument list closed: the names it holds for `&` are held from here by the scope
    /// the call stands in, whose end frees them (DESIGN ›Holding is decided at the binding site,
    /// parameters included‹ [[R61]]).
    fn hand_on_address_holds(&mut self, list: &mut OpenScope) {
        let held: Vec<DyadPtr> = list
            .address_holds
            .iter()
            .copied()
            .filter(|&name| list.exit.holds_itself(name))
            .collect();
        if !held.is_empty() {
            // SAFETY: the list's items are the places its binding sites and `defer`s gave it.
            unsafe { list.exit.retain(self.types, |h| !held.contains(&h.what)) };
        }
        for name in held {
            self.hold(name);
            self.note_address_hold(name);
        }
    }

    /// `name`, which `&` landed a value in, is held for `&` by the scope that holds it.
    pub(super) fn note_address_hold(&mut self, name: DyadPtr) {
        if let Some(at) = self.holder_of(name) {
            self.cx.open[at].address_holds.push(name);
        }
    }

    /// The block at `depth` closed: a `return` inside it stands in the enclosing scope's line
    /// from here, which may end names after the block.
    fn close_returns(&mut self, depth: usize) {
        let log_len = self.cx.ended_log.len();
        for r in self.returns_from(0).iter_mut().filter(|r| r.level == depth) {
            r.level = depth - 1;
            r.line_closed = false;
            r.cursor = log_len;
        }
    }

    /// Where the open scopes of the text being parsed begin: its top level, the program's or
    /// that of a file read as Logos, which shares its reader's stack. A scope's offsets are
    /// positions in its own text.
    pub(super) fn text_top(&self) -> usize {
        self.cx.open.iter().rposition(|o| o.top).unwrap_or(0)
    }

    /// The line being read is refused and never runs, nor any part of it not run yet: the
    /// innermost top level, whose lines the pass runs as they close, takes it back, and every
    /// scope open inside it, each a part of it, its pending lines.
    pub(super) fn unpend_refused_line(&mut self) {
        let top = self.text_top();
        let (outer, inner) = self.cx.open.split_at_mut(top + 1);
        let open = &mut outer[top];
        let at = open.lines;
        open.unrun.retain(|l| l.line != at);
        for open in inner {
            open.unrun.clear();
        }
    }

    /// Run everything parsed and not yet run, outermost scope first, and hand back the line
    /// that gave the program its value, with the value, its values kept on the stack until
    /// [`Self::end_tail`] (DESIGN ›The pass runs only as far as it must, in order, and never
    /// twice‹). A block's cursor moves to its last line, so its own run starts after it. The
    /// lists are taken first, so a nested drain finds nothing. A scope's lines count as run as
    /// they go, prose, `defer` and `[…]` lines included. The closed lines of an open argument
    /// list or `[…]`, and the parts of an open quote, are parts of the line being parsed: each
    /// that runs runs too, then standing in its place for the value it gave, which the call that
    /// takes the bracket, or the word that reads the quote, reads. A line that gives its block,
    /// the program or a file its value ends it there: the lines after it never run, nor those of
    /// the scopes open inside it (›A scope's value is what it evaluates to, and `return` is an
    /// optional early exit from the enclosing function‹ [[R207]]).
    pub fn drain(&mut self) -> Result<Option<(DyadPtr, i64)>, ParseError> {
        let lists: Vec<_> = self
            .cx
            .open
            .iter_mut()
            .map(|s| {
                s.closed_runs.clear();
                (s.scope, s.own_lines(), std::mem::take(&mut s.unrun))
            })
            .collect();
        let mut items = Vec::new();
        for (depth, (scope, own, list)) in lists.into_iter().enumerate() {
            if list.is_empty() {
                continue;
            }
            let given = self.cx.open[depth].given_at.is_some();
            if let Some(scope) = scope.filter(|_| own && !given) {
                // SAFETY: `scope` is the block `open_scope` minted; the pending items are the
                // last of its `dyads`, the item being parsed not yet among them.
                let lines =
                    unsafe { crate::identities::scope::exprs_of(scope) }.map_or(0, <[_]>::len);
                self.rt.set_cursor(scope, crate::run::Cursor { at: lines, given: None });
            }
            let part = !own;
            for unrun in list {
                let runs = if own {
                    // A `[…]` line is a list that goes whole to the call that takes it, which
                    // evaluates its lines when it runs (DESIGN ›A bracket goes to the call whole‹).
                    // SAFETY: every pending item is a dyad this parser built into its store.
                    unsafe {
                        let ty = dyad::ty(unrun.node);
                        !crate::identities::numtype::is_comment_type(ty)
                            && ty != self.types.defer_
                            && ty != self.types.square_brackets
                    }
                } else {
                    let placed = self.cx.placed_side.is_some_and(|side| side < depth);
                    !placed && self.runs_first(depth, &unrun)
                };
                items.push((unrun, runs, depth, part));
            }
        }
        for (unrun, runs, depth, part) in items {
            let UnrunLine { node, line, ends, stood, .. } = unrun;
            if self.cx.open[..=depth].iter().any(|s| s.given_at.is_some()) {
                // SAFETY: each stood node is one `ran_value` built, live until something takes
                // it; the line never runs to take it.
                unsafe { crate::identities::drop_model::end_stood(&mut self.rt, &stood) }
                    .map_err(ParseError::Run)?;
                continue;
            }
            if part || !runs {
                // A part stands in the line its call or word stands in, which has not ended.
                self.cx.open[depth].stood.extend(stood.iter().copied());
            }
            if runs {
                // The holder frees the names the line ends no more, even when the line
                // faults, as a scope's run counts its ending line (`ExitItem::held_at`).
                for name in ends {
                    let at = self.holder_of(name).unwrap_or(0);
                    self.cx.open[at].reached.push(name);
                }
            }
            if runs && part {
                self.cx.open[depth].read_now = Some(line);
                // SAFETY: `node` is line `line` of the bracket or quote open at `depth`.
                unsafe { self.run_part(depth, line, node) }?;
            } else if runs {
                // SAFETY: as above.
                if self.cx.open[depth].own_lines() && !unsafe { self.declares_same(node) } {
                    self.cx.open[depth].read_now = Some(line);
                    if self.cx.open[depth].cell {
                        self.read_now.insert(node);
                    }
                }
                // SAFETY: `node` is line `line` of the scope open at `depth`, `stood` its own.
                unsafe { self.run_pending_line(depth, line, node, &stood) }?;
            }
            self.cx.open[depth].ran = line + 1;
        }
        Ok(self.cx.program_value)
    }

    /// A pending line of the scope open at `depth` runs, its scratch going with it. A value it
    /// gives ends the scope there: a block's run gives it, the program shows it, and a file drops
    /// it (›Importing is dropping the text there, wrapped in its own scope‹ [[R306]]). A type
    /// body's lines are no scope's lines, and end as they did.
    ///
    /// # Safety
    /// `node` must be line `line` of the scope open at `depth`, a dyad this parser built into its
    /// store, and `stood` the values the pass ran early that stand in it.
    unsafe fn run_pending_line(
        &mut self,
        depth: usize,
        line: usize,
        node: DyadPtr,
        stood: &[DyadPtr],
    ) -> Result<(), ParseError> {
        use crate::identities::drop_model::{end_line, end_line_giving, end_stood};
        let mark = self.rt.stack_mark();
        let held = self.rt.line_mark();
        // SAFETY: the caller's contract.
        let plan = unsafe { crate::identities::drop_model::makes(self.types, node, false) };
        self.rt.push_plan(&plan);
        // SAFETY: as above.
        let ran = unsafe { self.run_line_on_pass(node) };
        self.rt.pop_plan();
        let open = &self.cx.open[depth];
        let program = depth == 0 && open.top;
        let given = match ran {
            Ok(Some(value)) if open.top || open.scope.is_some() => value,
            ran => {
                // SAFETY: what the line made since `held` its run gave, still live; each stood
                // node is one `ran_value` built, live until something takes it.
                let (ended, left_over) =
                    unsafe { (end_line(&mut self.rt, held, ran), end_stood(&mut self.rt, stood)) };
                ended.and(left_over).map_err(ParseError::Run)?;
                self.rt.stack_release(mark);
                return Ok(());
            }
        };
        self.cx.open[depth].given_at = Some(line);
        if program {
            // The program's value is shown before its line ends.
            self.cx.open[depth].tail = Some((held, stood.to_vec()));
            self.cx.program_value = Some((node, given));
            return Ok(());
        }
        let Some(scope) = self.cx.open[depth].scope else {
            // A file's value is dropped with its line.
            // SAFETY: as above.
            let (ended, left_over) =
                unsafe { (end_line(&mut self.rt, held, Ok(())), end_stood(&mut self.rt, stood)) };
            ended.and(left_over).map_err(ParseError::Run)?;
            self.rt.stack_release(mark);
            return Ok(());
        };
        // The block hands the value on when it runs; what the value passes through is its own.
        // SAFETY: `node` is a reduced dyad from the store; the values since `held` are live, and
        // each stood node is one `ran_value` built.
        unsafe {
            let path = crate::identities::drop_model::made_through(self.types, node);
            let left: Vec<DyadPtr> = stood.iter().copied().filter(|s| !path.contains(s)).collect();
            let ended = end_line_giving(&mut self.rt, held, &path);
            ended.and_then(|()| end_stood(&mut self.rt, &left)).map_err(ParseError::Run)?;
        }
        self.rt.set_cursor(scope, crate::run::Cursor { at: line, given: Some(given) });
        Ok(())
    }

    /// The program's last line ends once its echo has read its value: what it made that nothing
    /// took ends now.
    pub fn end_tail(&mut self) -> Result<(), ParseError> {
        self.cx.open[0].end_left_over(&mut self.rt).map_err(ParseError::Run)
    }

    /// A fault or a failed parse unwinds the parse of an open scope: what the lines the pass
    /// ran left over, hold and defer ends, and the fault stays the error shown (DESIGN ›A checked error is a fault:
    /// the task that hit it is cancelled‹). The pass knows which lines ran, so the scope that
    /// holds a name alone decides: a name held from the scope's start is an enclosing
    /// scope's, and one a nested line the pass ran ended is not held.
    pub(super) fn end_after_fault(&mut self, open: &mut OpenScope) {
        // The fault stays the error shown.
        let _ = open.end_left_over(&mut self.rt);
        let ends: Vec<ExitItem> = open
            .exit
            .iter()
            .rev()
            // SAFETY: held places and reached names are dyads from the store.
            .filter(|item| item.from > 0 && unsafe { self.held_after_fault(open, item) })
            .copied()
            .collect();
        for item in ends {
            // SAFETY: the pass laid the scope's places out in the frame `self.rt` runs.
            if unsafe { item.run(&mut self.rt) }.is_err() {
                break;
            }
        }
    }

    /// Whether `item` is still held where `open`'s pass stopped on a fault or a failed parse:
    /// held at that line, and not ended by a nested line the pass ran.
    ///
    /// # Safety
    /// `item`'s place and `open`'s reached names must be dyads from the store.
    unsafe fn held_after_fault(&self, open: &OpenScope, item: &ExitItem) -> bool {
        item.held_at_fault(self.types, open.ran)
            && !open.reached.iter().any(|&n| exit_list::holds(self.types, item, n))
    }

    /// The end of the program: the root scope's own run (DESIGN ›The scope's
    /// constructor is the driver‹), yielding the tail it ran, whose line ends at
    /// [`Self::end_tail`].
    pub fn finish(&mut self) -> Result<Option<(DyadPtr, i64)>, ParseError> {
        self.drain()
    }

    /// Whether `node`, a line of the program, gives a value the pass never ran: a `[…]` line,
    /// which goes whole to a call that takes it (›A bracket goes to the call whole‹ [[R228]]).
    ///
    /// # Safety
    /// `node` must be a reduced dyad from the store.
    pub unsafe fn gives_unrun(&self, node: DyadPtr) -> bool {
        dyad::ty(node) == self.types.square_brackets && flow::of(self.types, node).gives
    }

    /// The program's end: what the program holds and defers, handed to the top scope,
    /// runs after every top-level line. The file driver calls this at program end; a
    /// nested scope ran its own at its end.
    pub fn exit(&mut self) -> Result<(), ParseError> {
        let reached = self.cx.open[0].reached_lines();
        let top = self.hand_exit();
        // SAFETY: `top` is the top scope, its places in the program frame `self.rt` runs.
        unsafe { crate::identities::scope::run_exit(&mut self.rt, top, reached) }
            .map_err(ParseError::Run)
    }

    /// The program's end after a fault or a failed parse, as a nested scope's
    /// ([`Self::end_after_fault`]).
    pub fn exit_after_fault(&mut self) {
        let mut top = std::mem::replace(&mut self.cx.open[0], OpenScope::program());
        self.end_after_fault(&mut top);
    }

    /// What the program holds and defers so far joins the top scope's exit, where the
    /// REPL keeps a session's across its lines, and a name this parse ended that an earlier
    /// line's item holds is held no longer; returns the top scope.
    pub fn hand_exit(&mut self) -> DyadPtr {
        use crate::identities::scope;
        debug_assert!(!self.rt.store.copies_open(), "each constructor puts back the list it found");
        self.end_earlier_holds();
        let top = self.cx.scopes.current().expect("the top scope is open");
        // A line that gave the program its value ended it: the lines after never ran, so what
        // they declare never was and what they end is still held.
        let reached = self.cx.open[0].given_at.map(|at| at + 1);
        let items: Vec<DyadPtr> = std::mem::take(&mut self.cx.open[0].exit)
            .into_iter()
            .filter(|h| reached.is_none_or(|r| h.from <= r))
            .map(|h| ExitItem { end: h.end.filter(|&end| reached.is_none_or(|r| end < r)), ..h })
            .map(|h| h.build(self.rt.store, self.types))
            .collect();
        // SAFETY: `top` is a scope node the driver minted; `items` exit items just built.
        unsafe { scope::extend_exit(self.rt.store, self.types.array_, top, &items) };
        top
    }

    /// What the files a failed REPL line imported still hold, and what they defer, leaves the
    /// line's end and joins `session`'s, as a kept line's does: a file loads once per run, and
    /// the run is the session (DESIGN ›Importing is dropping the text there, wrapped in its own
    /// scope‹).
    ///
    /// # Safety
    /// `session` must be the scope node the driver minted for the session.
    pub unsafe fn hand_imported_exit(&mut self, session: DyadPtr) {
        let types = self.types;
        let open = &mut self.cx.open[0];
        let imported = std::mem::take(&mut open.imported);
        let (files, own): (Vec<ExitItem>, Vec<ExitItem>) =
            std::mem::take(&mut open.exit).into_iter().partition(|h| imported.contains(&h.what));
        // SAFETY: the items stay the places the top level's binding sites and `defer`s gave it.
        open.exit = unsafe { exit_list::ExitList::from_items(types, own) };
        // A file's holds start at its import, which ran at parse whatever line the pass reached;
        // whether the line's own `free` or `move` of one ended it is read as the fault's end reads
        // the line's own holds.
        let top = &self.cx.open[0];
        let held: Vec<ExitItem> = files
            .into_iter()
            // SAFETY: the files' places and the reached names are dyads from the store.
            .filter(|&item| unsafe { self.held_after_fault(top, &ExitItem { from: 0, ..item }) })
            .map(|item| ExitItem { end: None, ..item })
            .collect();
        let items: Vec<DyadPtr> = held.iter().map(|h| h.build(self.rt.store, self.types)).collect();
        // SAFETY: the caller's contract; `items` are exit items just built.
        unsafe {
            crate::identities::scope::extend_exit(self.rt.store, self.types.array_, session, &items)
        };
    }

    /// The names an earlier REPL line holds that this parse ended: the top scope's end frees
    /// them no more. Returns them.
    pub fn end_earlier_holds(&mut self) -> Vec<DyadPtr> {
        use crate::identities::{drop_model, scope};
        let top = self.cx.scopes.current().expect("the top scope is open");
        let ended = std::mem::take(&mut self.cx.open[0].ended_earlier);
        // SAFETY: `top` is a scope node the driver minted, its exit null or exit items.
        unsafe {
            for &place in &ended {
                self.split_earlier_hold(top, place);
            }
            for &node in scope::exit_items(top) {
                let item = drop_model::exit_item_of(node);
                if ended.iter().any(|&name| exit_list::holds(self.types, &item, name)) {
                    drop_model::end_exit_item(self.rt.store, self.types, node);
                }
            }
        }
        ended
    }

    /// The session `top` holds the `{ … }` value whose entry `place` is, held whole by an earlier
    /// REPL line: that hold becomes one hold per entry with an end, where it stood, as a scope
    /// still open splits its own (›`move` and `free` take a field path too‹ [[R75]]). Nothing
    /// for a name, or an entry already held on its own.
    ///
    /// # Safety
    /// `top` must be the session's scope node, its exit null or exit items; `place` a binding or a
    /// `field` place from the store.
    unsafe fn split_earlier_hold(&mut self, top: DyadPtr, place: DyadPtr) {
        use crate::identities::{drop_model, instance, scope};
        let types = self.types;
        if dyad::ty(place) != types.field_ {
            return;
        }
        let held = |p: &Self, place: DyadPtr| {
            scope::exit_items(top)
                .iter()
                // SAFETY: `top`'s exit holds exit item nodes, their places dyads from the store.
                .position(|&node| unsafe {
                    exit_list::holds(p.types, &drop_model::exit_item_of(node), place)
                })
        };
        if held(self, place).is_some() {
            return;
        }
        let record = instance::field_parts(place).0;
        self.split_earlier_hold(top, record);
        let Some(at) = held(self, record) else {
            return;
        };
        let Some(entries) = drop_model::held_entries(self.rt.store, types, record) else {
            return;
        };
        let items = scope::exit_items(top);
        let from = drop_model::exit_item_of(items[at]).from;
        let mut nodes = items[..at].to_vec();
        for what in entries {
            nodes.push(ExitItem { what, from, end: None }.build(self.rt.store, types));
        }
        nodes.extend_from_slice(&items[at + 1..]);
        scope::set_exit(self.rt.store, types.array_, top, &nodes);
    }

    /// [`Self::end_earlier_holds`] for a line that failed: only the names whose ending line the
    /// pass ran, and whose `free` or `move` it reached there (DESIGN ›`free` and `move` end a
    /// name; no drop flag‹).
    pub fn end_failed_earlier_holds(&mut self) -> Vec<DyadPtr> {
        use crate::identities::drop_model::ended_at_run;
        let rt = &self.rt;
        let top = &mut self.cx.open[0];
        let reached = &top.reached;
        // SAFETY: the ended names are places an earlier line laid out in the program frame.
        top.ended_earlier
            .retain(|&name| reached.contains(&name) && unsafe { ended_at_run(rt, name) });
        self.end_earlier_holds()
    }
}

/// Whether the source `start..end` holds `offset`; its start always does, so a cell of no length
/// holds the notes moved to it.
fn holds_offset((start, end): (usize, usize), offset: usize) -> bool {
    offset == start || (start <= offset && offset < end)
}
