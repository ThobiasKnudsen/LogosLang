// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The parser: one pass over the source, the scope's constructor lexing a segment and
//! constructing its cells highest parse_rank first (DESIGN ›The scope's constructor is the
//! driver‹). This file holds the parser and the context a sub-parse pushes; each job is the
//! file beside it: tape, scopes, error, lex, driver, operands, declare, fields, types, mint_key,
//! bodies, facts, in_use, exit_list, quotes, waiting.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::binding::Binding;
use crate::dyad::DyadPtr;
use crate::regex_trie::{Declarations, RegexTrie, RegexTrieError};
use crate::store::Store;
use crate::Core;

mod bodies;
mod declare;
mod driver;
mod error;
mod exit_list;
mod facts;
mod fields;
mod in_use;
mod lex;
mod mint_key;
mod operands;
mod quotes;
mod read_in_logos;
mod scopes;
mod tape;
mod types;
mod waiting;

pub use bodies::*;
pub use driver::*;
pub use error::*;
#[cfg(test)]
pub(crate) use exit_list::HOLD_STEPS;
#[cfg(test)]
pub(crate) use facts::FACT_STEPS;
pub(crate) use fields::role_index;
pub(crate) use in_use::Hands;
pub use in_use::KeptUses;
#[cfg(test)]
pub(crate) use in_use::USES_ASKED;
pub use lex::lex_fragment;
pub(crate) use lex::*;
#[cfg(test)]
pub(crate) use mint_key::SAME_RUN_READS;
pub(crate) use mint_key::{can_change, holds_no_address, same_whenever_run, SameRun};
pub use operands::PlaceFunctions;
pub(crate) use operands::TapeRead;
#[cfg(test)]
pub(crate) use operands::{GROUP_WALKS, NAMES_CHECKED};
pub use quotes::*;
pub(crate) use read_in_logos::{Beside, LogosStep, Stands};
#[cfg(test)]
pub(crate) use read_in_logos::{LAST_READ, READ_BY};
pub use scopes::*;
pub use tape::*;
pub use types::*;
pub(crate) use waiting::HeldLine;
#[cfg(test)]
pub(crate) use waiting::WORDS_SCANNED;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Assoc {
    Left,
    Right,
}

/// The one-pass elaborator: deferred reduction by parse_rank over the explicit
/// tape, not Pratt; operators wait on the tape until parse_rank says to
/// reduce them.
pub struct Parser<'a> {
    /// The sub-parse being driven now; `outer` holds the ones it interrupted, innermost last.
    cx: Context<'a>,
    outer: Vec<Context<'a>>,
    /// For each constructor written in Logos that is running, innermost last: where it was
    /// handed its tape, which is lexed on and read there ([`Parser::lex_on`]).
    tape_hosts: Vec<Handed>,
    /// Each text identities/scope.logos is reading, innermost last.
    logos_texts: Vec<read_in_logos::LogosText<'a>>,
    trie: &'a mut RegexTrie,
    types: &'a Core,
    imports: Imports,
    /// The pass's one runtime (DESIGN ›Build and run are one self-directing
    /// pass‹): one runtime keeps the frame arena and the allocation ledger
    /// whole across the pass.
    rt: crate::run::Runtime<'a>,
    /// The lowering table, when the driver attached one: handed to a nested
    /// import's runtime so `f.compile()` at an imported top level works as at
    /// the driver's own.
    lower: Option<&'a crate::compile::LowerTable>,
    /// The start, where the text is a file it reads: the one place a name Rust made is written
    /// (›Sections, the arche, and effect identities: kernel access is a position, not a mode‹
    /// [[R88]]), and a `file «…»` reaches only the files it reads.
    start: Option<&'a crate::identities::carried::Start<'a>>,
    /// What each group a line built runs as before a point after it, for `taken` or not, kept so
    /// a later point does not walk its members again (›Reading a program takes time in step with
    /// its size; no walk runs once per path‹ [[R170]]).
    group_standing: std::cell::RefCell<HashMap<(DyadPtr, bool), Option<operands::Standing>>>,
    /// Each line that ended a name its scope or one outside it holds, kept as it closed: a write
    /// into one of its sides is refused, since what the line frees on its way out was decided for
    /// the sides it was read with: stand-in for #885.
    ended_held: HashSet<DyadPtr>,
    /// Each line of a `( … )` a reader may take as data that the pass ran, or ran or read a part
    /// of, as it was parsed.
    read_now: HashSet<DyadPtr>,
    /// Each line of a closed one-line body found to make no value with an end, which no parse
    /// writes any more: a body around it does not walk it again (›Reading a program takes time in
    /// step with its size; no walk runs once per path‹ [[R170]]).
    makes_nothing: HashSet<DyadPtr>,
    /// Each body a bracket right after `type` was read as, by the scope placed for it, until a
    /// stamp of `type` over that scope builds the type from it.
    handed_bodies: HashMap<DyadPtr, types::ReadBody>,
    /// Each function of a type body whose own body waits until the type's fields are read
    /// ([`Parser::build_waiting`]), by its node.
    waiting_fns: HashMap<DyadPtr, bodies::WaitingFn<'a>>,
    /// The functions of the type bodies being read, in written order, one body's after those of
    /// the body around it.
    fn_order: Vec<DyadPtr>,
    /// What holds a value of a type still being built, by that type, until it is built
    /// ([`Parser::lay_awaiting`]).
    awaiting: HashMap<DyadPtr, Vec<types::Awaiting<'a>>>,
    /// Where the line of each field of a type body stands, by its binding, until the type is built
    /// ([`Parser::check_starts`]).
    field_spots: HashMap<DyadPtr, bodies::Spot<'a>>,
    /// What waits for the end of a function's body that is being read ([`Parser::finish_facts`]).
    unfinished: facts::Unfinished<'a>,
    /// Each name noted among an open scope's `fallible_names`, so a read of any other name asks
    /// no scope.
    fallible: HashSet<DyadPtr>,
    /// What each place of a signature holds, as far as a call through it is checked.
    places: PlaceFunctions,
    /// While what code read elsewhere does here is checked: what that is, for the names that code
    /// makes as it runs, which only a function written in it reads.
    done_there: Rc<crate::identities::default::Outside>,
    kept: KeptUses,
    /// What the line being parsed as it runs may end; `None` outside one.
    line_ends: Option<in_use::LineEnds<'a>>,
}

/// Everything a sub-parse (a held `type (…)`, a run body, an `import`) sets aside and puts
/// back: one value, pushed by [`Parser::enter`] and popped by its guard on every path.
struct Context<'a> {
    source: &'a str,
    pos: usize,
    /// Where the word whose `parse` written in Logos runs stands in `source`, innermost; `None`
    /// where none runs, or none that `source` has a place for.
    word: Option<usize>,
    scopes: ScopeStack,
    /// The binding of the declaration awaiting its value, or null: a function's points at its
    /// node before the body parses, so a recursive self-call resolves its types.
    pending_binding: DyadPtr,
    /// The `fn` whose parse is running: the lines its parameters stand as on the tape, and its head,
    /// until its body is read ([`Parser::fn_head`]).
    fn_head: Option<(DyadPtr, bodies::FnHead<'a>)>,
    /// The binding of the name left of the `.` being constructed, or null.
    member_root: DyadPtr,
    /// The bindings the member read under construction reaches, root first: what `.` writes
    /// onto the cell it places, for the write it may be the target of.
    member_path: Vec<DyadPtr>,
    /// The last value `path_operand` gave and the node it stands for, with the item it went
    /// through, or nulls: what `.` and `:` write onto the cell they place where they place that
    /// value ([`Cell::reached`]).
    member_reached: (DyadPtr, Reached),
    /// The type and field parameters of the run body being constructed, and the `fn` node whose
    /// frame they lie in.
    run_fields: Option<(DyadPtr, Vec<DyadPtr>, DyadPtr)>,
    /// Open function frames, innermost last: empty at top level, where
    /// declarations get global storage; inside a function each local claims
    /// the next byte offset in the top frame.
    frames: Vec<OpenFn>,
    /// The frame depth of each `defer` body open around the position, innermost last: an error
    /// raised or passed on at that depth reaches nobody.
    deferring: Vec<usize>,
    /// The `try`s lexed and not yet built, innermost last.
    tries: Vec<quotes::TryCover>,
    /// How many deferred-or-repeated bodies enclose the position, where parse order and run order
    /// do not coincide, so a part runs in the pass only by [`Parser::runs_in_pass`]. Comptime-taken
    /// `if` branches do not count.
    runtime_depth: u32,
    /// A `while` condition is being parsed, which runs again on every pass.
    each_pass: bool,
    /// That condition read a `dyad` name through to the node it holds now.
    each_pass_read: bool,
    /// The value on a field's line is being parsed, which runs again for each new value: how many
    /// scopes stood open around it.
    each_value: Option<usize>,
    /// The type definitions open around the position, innermost last; slot
    /// fills and fields write into the top.
    definitions: Vec<OpenType>,
    /// The open scopes, innermost last, the base entry the top level; its
    /// length is the bracket depth.
    open: Vec<OpenScope>,
    /// The folder a relative `file «…»` path resolves against: the reading file's own folder
    /// while a file is read as Logos, else the working directory.
    dir: PathBuf,
    /// The project's folder, which a `file «…»` stays inside: the folder of the file the command
    /// line read, which every file read from it keeps; `None` on the command line, which reaches
    /// any path.
    root: Option<PathBuf>,
    /// Body items a constructed segment yielded, in the order they are lines,
    /// not yet handed out.
    queued: std::collections::VecDeque<Cell>,
    /// The last `=` built, or held line that writes when it runs: what the sibling-write rule
    /// reads at the next item.
    last_write: LastWrite,
    /// Whether the constructor now running was woken at discovery, its token
    /// just lexed and the source after it unread, rather than at the boundary:
    /// an identity that reads its own bracket reads source only at discovery.
    discovering: bool,
    /// While `.` lexes the member to its right: the member is read by its spelling, so a
    /// raw-text word it happens to spell is not woken, and a name that spans a `.` is not it.
    member_asleep: bool,
    /// The identity whose constructor is running, whose lazy reads lex its right side.
    reader: DyadPtr,
    /// The stop mode of the segment being lexed, so a lazy read inside a
    /// constructor stops at the same boundaries the loop would.
    lex_mode: Option<RightSide>,
    /// Where a bracket of the line being parsed opens that holds a read of what a call that gives
    /// a `dyad` gives, still ahead: what stands before it runs first (`Parser::note_cuts`).
    cuts: Vec<usize>,
    /// Where the source the last such scan covered ends.
    cuts_end: usize,
    /// While an `if` reads a bare branch: the depth of the branch's own scope,
    /// where `else` and `,` end it; a nested bracket reads them as usual.
    else_ends: Option<usize>,
    /// The held run body whose cells the driver is reading now, if any.
    feed: Option<Feed>,
    /// The part of the held line being parsed that was parsed where it is written, which its
    /// first segment starts from.
    kept: Option<waiting::Kept>,
    /// While a held `type (…)` is built at its run, the function frames open
    /// where it was written: a place declared at that depth is the type's, global.
    held_depth: usize,
    /// The held line being parsed, whose record of identities as they stood where it was held
    /// the dispatch reads ([`Parser::as_held`]); null outside one.
    held_line: *const waiting::HeldLine,
    /// In a file read as Logos, the types being built where it is first read, since its text
    /// runs there ([`Parser::building_here`]); empty in every other parse.
    building_at_read: Vec<DyadPtr>,
    /// Where a held line nothing lands is parsed, the index among the open scopes of the block its
    /// lines stand in, whose value is the line's own.
    held_open: Option<usize>,
    /// While a held `type (…)` is built at its run, its held node: the place the body is written
    /// in, one for every build of it. Null for a body built where it is read.
    held: DyadPtr,
    /// While a held `type (…)` is built at its run, the name its declaration gives it and the node
    /// being built, which the name stands for in the body: its place in the call's frame takes the
    /// type only once it is built. Nulls elsewhere.
    held_own: (DyadPtr, DyadPtr),
    /// While a held `type (…)` is built at its run, what its key in `type_mint` asks of the build.
    place_key: mint_key::PlaceKey,
    /// While a held `type (…)` is built at its run, what it hears of its construction.
    recording: Option<mint_key::Recording>,
    /// The contents of the type body built last, for a test to compare a build with the mint its
    /// key found.
    #[cfg(test)]
    built_contents: Vec<crate::identities::type_mint::KeyPart>,
    /// The bindings of the `static` members the type body built last declares, its slots among
    /// them, in written order.
    built_statics: Vec<DyadPtr>,
    /// A cell the branch about to open is checked against a type, with that type.
    narrow_next: Option<(CellKey, DyadPtr)>,
    /// The name `catch (e)` gives the block about to open, where it is spelled, and the read of
    /// the error it borrows: that block's first line declares it.
    name_next: Option<((usize, usize), DyadPtr)>,
    /// While a `static` line of a type body is read, the frame depth a
    /// `fn` written as the member's value opens at: that `fn` takes the value first.
    member_fn_depth: Option<usize>,
    /// While a `static` name's value parses: the frame depth
    /// it stands at. It runs once, at the definition, so its places are global
    /// and no call's slot is in reach (DESIGN ›Two muts, and the storage partition‹).
    once_at: Option<usize>,
    /// With `once_at`, how many scopes are open where that name stands: a scope open inside them
    /// is a part of its value, whose own names it holds.
    once_open: usize,
    /// While the right side of a write that places it is read: the index among the open scopes of
    /// the one the write stands in; each scope open inside it holds a part of what is placed.
    placed_side: Option<usize>,
    /// While a line of a list of fields reads its type: that list, which decides what a hole there
    /// may name with no place of its own ([`types::FieldList::holds_placeless`]).
    field_hole: Option<types::FieldList>,
    /// How many `macro`s are open around the position, whose run an `inline` gives its text to.
    macros: u32,
    /// While a type body reads a line that declares nothing: the texts a `macro` standing as that
    /// line placed there, which the body reads as its own lines next; `None` elsewhere.
    placed: Option<Vec<Vec<u8>>>,
    /// While the source is code a `macro` placed in a type body, whose end ends the body's lines
    /// and whose places are none of the body's own text: where each `macro` around it stands, with
    /// the text it stands in, the outermost first.
    around: Vec<(usize, types::Reading<'a>)>,
    /// While the read in hand is a type, built included: the `T` of `-> T` or of `@T`. `own`
    /// there marks that type.
    type_position: bool,
    /// Every held name a `move` or `free` ended, with the index of the open scope that held
    /// it: an `if` reads which of its arms ended which.
    ended_log: Vec<(DyadPtr, usize)>,
    /// While a branch the pass drops is parsed only to find where it ends: it never runs, so
    /// it ends no name.
    dropping: usize,
    /// What the construct around the block about to open does with its value.
    next_block: bodies::BlockValue,
    /// The block about to open runs again on each pass, a `while`'s condition or body.
    next_fenced: bool,
    /// The construct around the block about to open starts its line, so the block's value is
    /// the line's, unless a reader to its right takes it.
    next_passes_out: bool,
    /// The tape the innermost scope's line being read is built on, compared by address only: a
    /// reader's right side is built on a tape of its own.
    line_tape: *const tape::ParsingTape,
    /// What `line_tape` holds of a line identities/scope.logos reads; `None` for any other.
    in_logos: Option<Box<read_in_logos::WordOnLine>>,
    /// The line that gave the program its value, with the value.
    program_value: Option<(DyadPtr, i64)>,
    /// Each `( … )` cell closed with a line refused as a line of a scope, where that line starts
    /// and why: the line the cell stands in decides once it closes.
    held_back: Vec<(DyadPtr, usize, ParseError)>,
    /// The lines that are `?` alone of the `( … )` cells closed in the line being read, decided
    /// as it closes, as `held_back` is.
    held_unknown: Vec<bodies::UnknownLine>,
    /// What the argument lists of the line being read hold.
    lists: in_use::Lists,
    /// Where `source` was written, which a report names a place in it by.
    origin: crate::report::Origin,
    /// The furthest place in `source` named so far, which the next is counted on from.
    named_to: std::cell::Cell<crate::report::Mark>,
    /// The brackets of `source` walked so far.
    pairs: Pairs<'a>,
}

impl<'a> Context<'a> {
    fn top(source: &'a str, scopes: ScopeStack) -> Self {
        Context {
            source,
            pos: 0,
            word: None,
            scopes,
            pending_binding: std::ptr::null_mut(),
            fn_head: None,
            member_root: std::ptr::null_mut(),
            member_path: Vec::new(),
            member_reached: (std::ptr::null_mut(), Reached::NONE),
            run_fields: None,
            frames: Vec::new(),
            deferring: Vec::new(),
            tries: Vec::new(),
            runtime_depth: 0,
            each_pass: false,
            each_pass_read: false,
            each_value: None,
            definitions: Vec::new(),
            open: vec![OpenScope::top_level()],
            dir: PathBuf::from("."),
            root: None,
            queued: std::collections::VecDeque::new(),
            last_write: LastWrite::NONE,
            discovering: false,
            member_asleep: false,
            reader: std::ptr::null_mut(),
            lex_mode: None,
            cuts: Vec::new(),
            cuts_end: 0,
            else_ends: None,
            feed: None,
            kept: None,
            held_depth: 0,
            held_line: std::ptr::null(),
            building_at_read: Vec::new(),
            held_open: None,
            held: std::ptr::null_mut(),
            held_own: (std::ptr::null_mut(), std::ptr::null_mut()),
            place_key: mint_key::PlaceKey::None,
            recording: None,
            #[cfg(test)]
            built_contents: Vec::new(),
            built_statics: Vec::new(),
            narrow_next: None,
            name_next: None,
            member_fn_depth: None,
            once_at: None,
            once_open: 0,
            placed_side: None,
            field_hole: None,
            macros: 0,
            placed: None,
            around: Vec::new(),
            type_position: false,
            ended_log: Vec::new(),
            dropping: 0,
            next_block: bodies::BlockValue::Used,
            next_fenced: false,
            next_passes_out: false,
            line_tape: std::ptr::null(),
            in_logos: None,
            program_value: None,
            held_back: Vec::new(),
            held_unknown: Vec::new(),
            lists: in_use::Lists::default(),
            origin: crate::report::Origin::start(None),
            named_to: std::cell::Cell::new(crate::report::Mark::START),
            pairs: Pairs::new(source),
        }
    }

    /// A sub-parse over `source`: fresh state, keeping only what the interrupted parse
    /// leaves in force across it.
    fn nested(outer: &Self, source: &'a str, scopes: ScopeStack) -> Self {
        Context {
            dir: outer.dir.clone(),
            root: outer.root.clone(),
            held_depth: outer.held_depth,
            held_own: outer.held_own,
            held_line: outer.held_line,
            last_write: outer.last_write,
            reader: outer.reader,
            ..Context::top(source, scopes)
        }
    }
}

/// The last `=` node built, or held line that writes, the scope it was written in, the place it
/// writes as `=` read it, the name and the field's binding that place reached when it was a
/// `v.f` over a name (nulls otherwise), and the bindings a path of fields from a name reached it
/// by, the name first (null otherwise).
#[derive(Clone, Copy)]
struct LastWrite {
    node: DyadPtr,
    scope: DyadPtr,
    place: DyadPtr,
    fill: (DyadPtr, DyadPtr),
    path: DyadPtr,
}

impl LastWrite {
    const NONE: LastWrite = LastWrite {
        node: std::ptr::null_mut(),
        scope: std::ptr::null_mut(),
        place: std::ptr::null_mut(),
        fill: (std::ptr::null_mut(), std::ptr::null_mut()),
        path: std::ptr::null_mut(),
    };
}

#[cfg(test)]
thread_local! {
    /// The most values run early that a scope held on this thread once a sub-parse in it ended, or
    /// a running line once it ran a part parsed then.
    pub(crate) static LONGEST_STOOD: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Puts back the context a [`Parser::enter`] set aside, by return or by unwinding.
struct Entered<'p, 'a>(&'p mut Parser<'a>);

impl Drop for Entered<'_, '_> {
    fn drop(&mut self) {
        let outer = self.0.outer.pop().expect("pushed by enter");
        let inner = std::mem::replace(&mut self.0.cx, outer);
        self.0.leave_context(inner);
    }
}

/// Where a running constructor written in Logos was handed its tape: how many sub-parses were
/// set aside then, and how many frames were in flight, the innermost the one its line runs in.
#[derive(Clone, Copy)]
struct Handed {
    outer: usize,
    frames: usize,
}

/// Drives the sub-parse a running constructor's tape belongs to, in the frame its line runs in:
/// the sub-parse is set aside at `outer[at]` where one was entered since, and the frames calls
/// pushed since, the constructor's own first, are set aside too. Puts both back where they were,
/// by return or by unwinding.
struct TapeHost<'p, 'a> {
    parser: &'p mut Parser<'a>,
    at: Option<usize>,
    frames: crate::run::SetAside,
}

impl<'p, 'a> TapeHost<'p, 'a> {
    fn new(parser: &'p mut Parser<'a>, handed: Handed) -> Self {
        let at = Some(handed.outer).filter(|&at| at < parser.outer.len());
        if let Some(at) = at {
            std::mem::swap(&mut parser.cx, &mut parser.outer[at]);
        }
        let frames = parser.rt.set_aside_frames(handed.frames);
        TapeHost { parser, at, frames }
    }
}

impl Drop for TapeHost<'_, '_> {
    fn drop(&mut self) {
        self.parser.rt.restore_frames(&mut self.frames);
        if let Some(at) = self.at {
            std::mem::swap(&mut self.parser.cx, &mut self.parser.outer[at]);
        }
    }
}

impl<'a> Parser<'a> {
    pub fn new(
        source: &'a str,
        store: &'a mut Store,
        trie: &'a mut RegexTrie,
        types: &'a Core,
        scopes: ScopeStack,
    ) -> Self {
        // The parser reaches the store through its runtime, so the one
        // `&mut Store` has one owner.
        let rt = crate::run::Runtime::new(types, store);
        Parser {
            cx: Context { open: vec![OpenScope::program()], ..Context::top(source, scopes) },
            outer: Vec::new(),
            tape_hosts: Vec::new(),
            logos_texts: Vec::new(),
            rt,
            trie,
            types,
            imports: Imports::default(),
            lower: None,
            start: None,
            group_standing: std::cell::RefCell::default(),
            ended_held: HashSet::new(),
            read_now: HashSet::new(),
            makes_nothing: Default::default(),
            handed_bodies: HashMap::new(),
            waiting_fns: HashMap::new(),
            fn_order: Vec::new(),
            awaiting: HashMap::new(),
            field_spots: HashMap::new(),
            unfinished: facts::Unfinished::default(),
            fallible: HashSet::new(),
            places: PlaceFunctions::default(),
            done_there: Rc::default(),
            kept: KeptUses::default(),
            line_ends: None,
        }
    }

    /// A parse of the file at `path`, a path of the repository, that `start` reads: what it reaches
    /// is found from the file's folder.
    pub(crate) fn reading_start(
        mut self,
        start: &'a crate::identities::carried::Start<'a>,
        path: &str,
    ) -> Self {
        self.start = Some(start);
        self.cx.dir = Path::new(path).parent().map(Into::into).unwrap_or_default();
        self
    }

    /// Whether the line being read stands in one of the version's brackets.
    pub(crate) fn in_version_bracket(&self) -> bool {
        // SAFETY: an open scope is a scope node from the store.
        self.cx.scopes.current().is_some_and(|scope| unsafe {
            crate::identities::version::is_bracket(self.types, scope)
        })
    }

    /// Drive a sub-parse under `cx`; the guard puts the interrupted context back when it drops.
    fn enter(&mut self, cx: Context<'a>) -> Entered<'_, 'a> {
        let outer = std::mem::replace(&mut self.cx, cx);
        self.outer.push(outer);
        Entered(self)
    }

    /// The sub-parse in `inner` has ended: what it ran early that still stands does so in what the
    /// parse around it reads now.
    fn leave_context(&mut self, inner: Context<'a>) {
        let (rt, open) = (&self.rt, self.cx.open.last_mut().expect("the root scope is open"));
        // What was taken since goes, so the list of a line that runs many times does not grow.
        while open.stood.len() > open.stood_from
            && open.stood.last().is_some_and(|&n| !rt.stands(n))
        {
            open.stood.pop();
        }
        // A value the sub-parse ran early stands in what it built, which may run after it.
        let stood = inner.open.into_iter().flat_map(|mut o| o.take_stood());
        open.stood.extend(stood.filter(|&n| rt.stands(n)));
        #[cfg(test)]
        LONGEST_STOOD.with(|n| n.set(n.get().max(open.stood.len())));
    }

    /// So an imported file's top-level `f.compile()` runs under the nested
    /// pass exactly as under the driver.
    pub fn with_lower(mut self, lower: &'a crate::compile::LowerTable) -> Self {
        self.lower = Some(lower);
        self.rt.set_compiler(lower);
        self
    }

    /// Run an item now, a REPL line or a tail the pass never ran: the drivers'
    /// one read of an item's value.
    ///
    /// # Safety
    /// `node` must be a valid dyad this parser built into its store.
    pub unsafe fn value_of(&mut self, node: DyadPtr) -> Result<i64, ParseError> {
        self.run_on_pass(node).map_err(ParseError::Run)
    }

    /// The REPL's: a session is one run, so its per-line parsers share one
    /// registry.
    pub fn with_imports(mut self, imports: Imports) -> Self {
        self.imports = imports;
        self
    }

    pub fn take_imports(&mut self) -> Imports {
        std::mem::take(&mut self.imports)
    }

    /// The REPL's, as [`Parser::with_imports`]: a place written on one line is called on another.
    pub fn with_places(mut self, places: PlaceFunctions) -> Self {
        self.places = places;
        self
    }

    pub fn take_places(&mut self) -> PlaceFunctions {
        std::mem::take(&mut self.places)
    }

    /// The REPL's, as [`Parser::with_places`]: a function written on one line runs on another.
    pub fn with_kept_uses(mut self, kept: KeptUses) -> Self {
        self.kept = kept;
        self
    }

    pub fn take_kept_uses(&mut self) -> KeptUses {
        std::mem::take(&mut self.kept)
    }

    pub(crate) fn store(&mut self) -> &mut Store {
        self.rt.store
    }

    /// Copied out, so a `&mut self` call can follow.
    pub(crate) fn types(&self) -> &'a Core {
        self.types
    }

    /// Whether the read in hand is a type: the `T` of `-> T` or of `@T`.
    pub(crate) fn in_type_position(&self) -> bool {
        self.cx.type_position
    }

    /// The REPL parses each line with a fresh `Parser` over one persistent
    /// scope stack.
    pub fn into_scopes(self) -> ScopeStack {
        self.cx.scopes
    }

    /// The pass's runtime, to run what was parsed: a fresh one would run the
    /// scope from its start.
    pub fn into_runtime(self) -> crate::run::Runtime<'a> {
        self.rt
    }
}

impl<'a> Parser<'a> {}

#[cfg(test)]
#[allow(clippy::undocumented_unsafe_blocks)] // a test reads the nodes it built a line above
mod tests;
