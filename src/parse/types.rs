// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! Type bodies: the field list, the slot fills and `static` members, a held `type (…)`
//! built at its run, and a run type's specialization and comptime fold.

use super::declare::Settled;
use super::*;
use crate::dyad;
use crate::identities::type_mint::{self, KeyPart};
use crate::start_graph::{Carry, In, Out};

/// What a `type (…)` body's lines have filled so far: the head the type node
/// takes at the close, its one set of slots, and its values' fields. Also the `{ … }` a `fn`
/// written in it is read in, whose value the `fn` works on as a `static` function does.
#[derive(Clone)]
pub(super) struct OpenType {
    pub(super) scope: DyadPtr,
    /// The slot lines read so far, checked against their slots at the close.
    slot_lines: Vec<SlotLine>,
    /// From a `lex_rank = …` line; written onto the declaration's binding at
    /// the close.
    lex_rank: Option<f64>,
    /// From the `run` line: the body lexed once into its cells; a node of the type constructs it
    /// per field-type set.
    run_body: DyadPtr,
    /// The hidden receiver of the body being read, a parse's node or a `free`'s or
    /// `static` function's value; null otherwise.
    pub(super) this_param: DyadPtr,
    /// `this_param` is a parse's node, whose fields are reached through `tape[0]`, never bare.
    pub(super) in_parse: bool,
    /// `this_param` is the value a `free` body tears down, whose fields it frees.
    pub(super) in_free: bool,
    /// `this_param` is the value a `read` or `write` slot runs on, whose fields it writes as the
    /// type's parse does.
    pub(super) in_access: bool,
    /// The parse body's `tape` parameter while `in_parse`.
    pub(super) tape_param: DyadPtr,
    /// The parse body read so far stamps a type it gets as it runs, so its node's fields are
    /// reached by name from here.
    pub(super) stamps_at_run: bool,
    /// The type every stamp read so far makes the node a value of, so the node's fields are those
    /// it declares; null where the stamps differ or one names a type known only as it runs.
    pub(super) stamped: DyadPtr,
    /// Each move the `static` function being read made out of the block a field of its value
    /// holds, until a write of that field gives the block up: the field's binding, where the
    /// move stands, and the scopes open there, in which the write must stand.
    pub(super) moved_out: Vec<(DyadPtr, usize, Vec<DyadPtr>)>,
    /// The fields' scope and the fields declared so far: what a body written
    /// below them reaches by name.
    pub(super) block: (DyadPtr, Vec<DyadPtr>),
    /// The type node being defined, its record written at the close: what its name means in its parse.
    pub(super) self_type: DyadPtr,
    /// A name holds the type, so a line held in the body reads the record the close writes into
    /// `self_type` as written after it.
    pub(super) named: bool,
    /// The `static` members declared so far, in written order.
    pub(super) statics: Vec<DyadPtr>,
    /// The body's lines read so far, its comments apart, in written order.
    lines: Vec<DyadPtr>,
}

impl Carry for OpenType {
    fn carry(&self, out: &mut Out) {
        let OpenType {
            scope,
            slot_lines,
            lex_rank,
            run_body,
            this_param,
            in_parse,
            in_free,
            in_access,
            tape_param,
            stamps_at_run,
            stamped,
            moved_out,
            block,
            self_type,
            named,
            statics,
            lines,
        } = self;
        (*scope, *run_body, *this_param).carry(out);
        slot_lines.carry(out);
        lex_rank.carry(out);
        ((*in_parse, *in_access), *in_free, *tape_param).carry(out);
        stamps_at_run.carry(out);
        moved_out.carry(out);
        block.carry(out);
        (*self_type, *stamped, *named).carry(out);
        statics.carry(out);
        lines.carry(out);
    }

    fn uncarry(inp: &mut In) -> Self {
        let (scope, run_body, this_param) = Carry::uncarry(inp);
        let slot_lines = Carry::uncarry(inp);
        let lex_rank = Carry::uncarry(inp);
        let ((in_parse, in_access), in_free, tape_param) = Carry::uncarry(inp);
        let stamps_at_run = Carry::uncarry(inp);
        let moved_out = Carry::uncarry(inp);
        let block = Carry::uncarry(inp);
        let (self_type, stamped, named) = Carry::uncarry(inp);
        let statics = Carry::uncarry(inp);
        OpenType {
            scope,
            slot_lines,
            lex_rank,
            run_body,
            this_param,
            in_parse,
            in_free,
            in_access,
            tape_param,
            stamps_at_run,
            stamped,
            moved_out,
            block,
            self_type,
            named,
            statics,
            lines: Carry::uncarry(inp),
        }
    }
}

/// A type body's lines read up to its close, its type given no record yet: what they filled, and
/// its fields and their names in written order, declared in `field_scope`, its functions whose
/// bodies wait for the layout, and whether its type is the node a name holds.
pub(super) struct ReadBody {
    def: OpenType,
    fields: Vec<DyadPtr>,
    bindings: Vec<DyadPtr>,
    field_scope: DyadPtr,
    waiting: Vec<DyadPtr>,
    named: bool,
}

/// What reading a type body gives: its lines, or the mint a held build's key found partway, the
/// cursor past the body's close.
enum BodyRead {
    Lines(Box<ReadBody>),
    Found(DyadPtr),
}

/// A slot's line of a type body: its member's binding, where its name stands, the value read for
/// the slot (a `fn`, or the rank or side landed in its type; null where none was), and for `run`
/// whether its arrow is `output_type`.
#[derive(Clone, Copy)]
struct SlotLine {
    binding: DyadPtr,
    at: usize,
    built: DyadPtr,
    output_type: bool,
}

impl Carry for SlotLine {
    fn carry(&self, out: &mut Out) {
        let SlotLine { binding, at, built, output_type } = *self;
        ((binding, built), at, output_type).carry(out);
    }

    fn uncarry(inp: &mut In) -> Self {
        let ((binding, built), at, output_type) = Carry::uncarry(inp);
        SlotLine { binding, at, built, output_type }
    }
}

/// What a type body has built, as [`Parser::contents`] reads it for the type's contents and for
/// the key of its place.
pub(super) struct Contents {
    pub(super) key: Vec<KeyPart>,
    /// Every value in it has a key: none is a record, a pointer, a text or a `static` not yet
    /// written.
    pub(super) exact: bool,
    /// The contents find a mint: they are exact, and hold no float and no writable `static`.
    pub(super) shared: bool,
    /// A body is written in it, a slot's or a function's.
    pub(super) written_here: bool,
}

impl Contents {
    fn no_key(&mut self) {
        self.exact = false;
        self.shared = false;
    }
}

impl OpenType {
    /// The `{ … }` of `scope`, its value of the record `ty`, read where a `fn` written in it is:
    /// `fields` its names written above the `fn` that hold bytes, the value's first fields in
    /// order. It fills no slot.
    pub(super) fn kept(scope: DyadPtr, fields: Vec<DyadPtr>, ty: DyadPtr) -> Self {
        let none = std::ptr::null_mut();
        OpenType {
            scope,
            slot_lines: Vec::new(),
            lex_rank: None,
            run_body: none,
            this_param: none,
            in_parse: false,
            in_free: false,
            in_access: false,
            tape_param: none,
            stamps_at_run: false,
            stamped: none,
            moved_out: Vec::new(),
            block: (scope, fields),
            self_type: ty,
            named: false,
            statics: Vec::new(),
            lines: Vec::new(),
        }
    }

    /// This type body, lent to the body of its function over `params`, the value it works on
    /// first, until [`Self::take_back`]. The slot `slot`'s reads what the slot works on: a parse
    /// its `tape` and the node `tape[0]` reaches, a `free` the value an owner's teardown hands in, a
    /// `read` or `write` the value one of whose fields is read or written from outside.
    pub(super) fn lend_to(&mut self, slot: Option<SlotKind>, params: &[DyadPtr]) -> Self {
        let is = |kind| slot == Some(kind);
        let in_parse = is(SlotKind::Parse);
        let tape = params.get(1).filter(|_| in_parse);
        OpenType {
            block: (self.block.0, std::mem::take(&mut self.block.1)),
            named: self.named,
            in_parse,
            in_free: is(SlotKind::Free),
            in_access: is(SlotKind::Read) || is(SlotKind::Write),
            tape_param: tape.copied().unwrap_or(std::ptr::null_mut()),
            ..OpenType::kept(self.scope, Vec::new(), self.self_type)
        }
    }

    /// Puts back the fields [`Self::lend_to`] lent.
    pub(super) fn take_back(&mut self, lent: Self) {
        self.block = lent.block;
    }

    /// The parse body stamps its node a value of `ty`, null for a type known only as it runs.
    pub(super) fn note_stamp(&mut self, ty: DyadPtr) {
        let agrees = !self.stamps_at_run || self.stamped == ty;
        self.stamped = if agrees { ty } else { std::ptr::null_mut() };
        self.stamps_at_run = true;
    }
}

/// A slot `type`'s parse reads from the `static` members a type body declares (›Every type
/// declares its own slots as `static` fields; `type`'s parse checks the mandatory ones‹
/// [[R219]]). identities/type.logos checks the form of each; the seed knows them by their names,
/// to run them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotKind {
    ParseRank,
    Associativity,
    Parse,
    Run,
    Free,
    Read,
    Write,
}

impl SlotKind {
    pub(super) const ALL: [SlotKind; 7] = [
        SlotKind::ParseRank,
        SlotKind::Associativity,
        SlotKind::Parse,
        SlotKind::Run,
        SlotKind::Free,
        SlotKind::Read,
        SlotKind::Write,
    ];

    /// The slot a member line declares under `spelling`.
    pub(super) fn named(spelling: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.spelling() == spelling)
    }

    pub fn spelling(self) -> &'static str {
        match self {
            SlotKind::ParseRank => "parse_rank",
            SlotKind::Associativity => "associativity",
            SlotKind::Parse => "parse",
            SlotKind::Run => "run",
            SlotKind::Free => "free",
            SlotKind::Read => "read",
            SlotKind::Write => "write",
        }
    }

    /// How the slot is declared, as an error shows it.
    pub fn form(self) -> &'static str {
        match self {
            SlotKind::ParseRank => "parse_rank := static (*.parse_rank + 1)",
            SlotKind::Associativity => "associativity := static right",
            SlotKind::Parse => "parse := static fn (tape := parsing_tape) -> void! ( … )",
            SlotKind::Run => {
                "run := static fn () -> output_type ( … )`, or `-> void` for a type with no \
                 `output_type"
            }
            SlotKind::Free => "free := static fn () -> void ( … )",
            SlotKind::Read => {
                "read := static fn (member := u64) -> void ( … )`, or \
                 `read := static fn (member := u64) -> void! ( … )"
            }
            SlotKind::Write => "write := static fn (member := u64) -> void ( … )",
        }
    }

    /// What the seed hands the slot's `fn` beside the value it works on, and reads from it, as an
    /// error says it; only asked of a slot that holds a `fn`.
    pub fn call(self) -> &'static str {
        match self {
            SlotKind::ParseRank | SlotKind::Associativity => {
                unreachable!("a rank or a side is a value, which nothing calls")
            }
            SlotKind::Parse => "hands a `parsing_tape` and reads a `void!` from",
            SlotKind::Run => {
                "hands nothing and reads an `output_type` from, or nothing where the type has none"
            }
            SlotKind::Free => "hands nothing and reads nothing from",
            SlotKind::Read | SlotKind::Write => {
                "hands a `u64`, which field it is, and reads nothing or a `void!` from"
            }
        }
    }
}

impl Parser<'_> {
    /// Whether the type body built last declares the slot `kind` among its `static` members.
    pub(crate) fn built_declares(&self, kind: SlotKind) -> bool {
        // SAFETY: `built_statics` holds the binding dyads of the body's `static` members.
        self.cx.built_statics.iter().any(|&b| unsafe { Binding::spelling(b) } == kind.spelling())
    }
}

/// A `lex_rank = …` line writes the rank onto the binding of the declaration the body is the
/// value of; stand-in for Question 358.
const LEX_RANK: &str = "lex_rank";

/// What a list of field lines is read for. A parameter takes no `pub`, which a read from outside
/// asks of a member and a field; only a type body's lines fill slots, declare `static` members
/// and give a field a default.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FieldList {
    Parameters,
    Members,
    TypeBody,
}

impl FieldList {
    /// Whether a line of the list may name `t`, which has no place: a type body's names any type,
    /// `square_brackets` among them; a parameter's and a member's one still being built, whose
    /// place is laid out when it is ([`Parser::lay_awaiting`]).
    ///
    /// # Safety
    /// `t` must be a type node from the store.
    pub(super) unsafe fn holds_placeless(self, types: &Core, t: DyadPtr) -> bool {
        self == FieldList::TypeBody || still_building(types, t).is_some()
    }
}

/// The type a value of `t` is of, where the parse that makes it is still to build it.
///
/// # Safety
/// `t` must be null or a valid dyad from the store.
pub(super) unsafe fn still_building(types: &Core, t: DyadPtr) -> Option<DyadPtr> {
    use crate::identities::{meta, read};
    let left = |t: DyadPtr| meta::kind_of(t).is_some() && meta::given_up(t);
    read::type_under(types, t).filter(|&t| !read::is_built(t) && !left(t))
}

/// Whether a value of `t` holds one of `own`, a type still being built, in its own bytes: it is
/// one, or a union with a member that does.
///
/// # Safety
/// `t` must be null or a valid dyad from the store, and `own` a type node from it.
unsafe fn holds_whole(types: &Core, t: DyadPtr, own: DyadPtr) -> bool {
    use crate::identities::{hole, union};
    let member = |&line: &DyadPtr| holds_whole(types, hole::type_in(line), own);
    still_building(types, t).is_some_and(|t| {
        t == own || union::is_union(types, t) && union::members(t).iter().any(member)
    })
}

/// Whether `t` is `own` or made of it, as a pointer to it or a union of it.
///
/// # Safety
/// `t` must be null or a type node from the store.
unsafe fn made_of(types: &Core, t: DyadPtr, own: DyadPtr) -> bool {
    use crate::identities::{gate, hole, numtype, union};
    if t.is_null() || own.is_null() {
        return false;
    }
    let t = gate::under(t);
    let member = |&line: &DyadPtr| made_of(types, hole::type_in(line), own);
    t == own
        || numtype::is_pointer_type(t) && made_of(types, numtype::gated_pointee_of(t), own)
        || union::is_union(types, t) && union::members(t).iter().any(member)
}

/// Pushes the type `t` onto the key of the body that builds `own`. `own` is another node in each
/// build of the body, and so is each type made of it: such a type is pushed as what it is made of.
///
/// # Safety
/// As [`made_of`].
unsafe fn push_type(types: &Core, t: DyadPtr, own: DyadPtr, key: &mut Vec<KeyPart>) {
    use crate::identities::{gate, hole, numtype, union};
    if !made_of(types, t, own) {
        key.push(KeyPart::Node(t));
        return;
    }
    key.extend(gate::attributes(t).iter().map(|&a| KeyPart::Node(a)));
    let t = gate::under(t);
    if t == own {
        key.push(KeyPart::Word(0));
    } else if numtype::is_pointer_type(t) {
        key.push(KeyPart::Word(1));
        push_type(types, numtype::gated_pointee_of(t), own, key);
    } else {
        let members = union::members(t);
        key.push(KeyPart::Word(1 + members.len() as u64));
        for (&line, &binding) in members.iter().zip(union::member_bindings(t)) {
            key.push(KeyPart::Name(Binding::spelling(binding)));
            push_type(types, hole::type_in(line), own, key);
        }
    }
}

/// What holds a value of a type still being built, and is laid out once that type is (›A function
/// in a type's body may build, take and give values of that type by the type's own name‹
/// [[R413]]).
pub(super) enum Awaiting<'a> {
    /// A field's line in the type's own body, and the binding it declares.
    Field(DyadPtr, bodies::Spot<'a>),
    /// A parameter's line, which a type whose nodes run has no place for.
    Parameter(bodies::Spot<'a>),
    /// The record over a list of parameters.
    Parameters(DyadPtr),
    /// A union `type_mint` keeps already.
    Union(OpenUnion, bodies::Spot<'a>),
}

/// A union that is not laid out: its mint, its lines, the tag's first, declared in `scope` by
/// `bindings`, and the `body` below them.
pub(super) struct OpenUnion {
    mint: DyadPtr,
    scope: DyadPtr,
    body: DyadPtr,
    lines: Vec<DyadPtr>,
    bindings: Vec<DyadPtr>,
}

/// The name that gives a formed type its identity: its binding, and for a name declared in a held
/// body while it is built, that body's held node and where the name's value starts in its text.
#[derive(Clone, Copy)]
struct OwnName {
    binding: DyadPtr,
    written: Option<(DyadPtr, usize)>,
}

impl OwnName {
    const NONE: OwnName = OwnName { binding: std::ptr::null_mut(), written: None };

    fn is_none(&self) -> bool {
        self.binding.is_null()
    }
}

/// What the parse reads: the text, the cursor in it, and what it keeps of places in it. Swapped
/// with the parse's own to read code a `macro` placed, and swapped back after.
pub(super) struct Reading<'a> {
    source: &'a str,
    pos: usize,
    feed: Option<lex::Feed>,
    kept: Option<waiting::Kept>,
    cuts: Vec<usize>,
    cuts_end: usize,
    origin: crate::report::Origin,
    named_to: crate::report::Mark,
    pairs: Pairs<'a>,
}

impl<'a> Context<'a> {
    /// The held cells and the walked brackets of `source`, while this parse reads it, or reads
    /// code a `macro` placed in it.
    pub(super) fn walked(
        &mut self,
        source: &'a str,
    ) -> Option<(&mut Option<lex::Feed>, &mut Pairs<'a>)> {
        if std::ptr::eq(self.source, source) {
            return Some((&mut self.feed, &mut self.pairs));
        }
        let (_, reading) = self.around.iter_mut().find(|(_, r)| std::ptr::eq(r.source, source))?;
        Some((&mut reading.feed, &mut reading.pairs))
    }

    /// Where each `macro` that placed the code being read stands, with the text it stands in, the
    /// outermost first.
    pub(super) fn placed_in(&self) -> Vec<(usize, &'a str)> {
        self.around.iter().map(|(at, reading)| (*at, reading.source)).collect()
    }
}

impl<'a> Reading<'a> {
    /// The start of `source`, code a `macro` placed where `origin` names.
    fn placed(source: &'a str, origin: crate::report::Origin) -> Self {
        Reading {
            source,
            pos: 0,
            feed: None,
            kept: None,
            cuts: Vec::new(),
            cuts_end: 0,
            origin,
            named_to: crate::report::Mark::START,
            pairs: Pairs::new(source),
        }
    }

    fn swap(&mut self, cx: &mut Context<'a>) {
        std::mem::swap(&mut self.source, &mut cx.source);
        std::mem::swap(&mut self.pos, &mut cx.pos);
        std::mem::swap(&mut self.feed, &mut cx.feed);
        std::mem::swap(&mut self.kept, &mut cx.kept);
        std::mem::swap(&mut self.cuts, &mut cx.cuts);
        std::mem::swap(&mut self.cuts_end, &mut cx.cuts_end);
        std::mem::swap(&mut self.origin, &mut cx.origin);
        self.named_to = cx.named_to.replace(self.named_to);
        std::mem::swap(&mut self.pairs, &mut cx.pairs);
    }
}

/// Where a field lies in each value of its record: its byte, and whether its type's `offset N`
/// said it.
#[derive(Clone, Copy)]
struct Laid {
    byte: usize,
    given: bool,
}

/// The failure `e` at `at` in `text`, code a `macro` placed, as one where the `macro` stands.
pub(super) fn placed_failed(text: &str, at: usize, e: &ParseError) -> ParseError {
    let message = crate::report::parse_message(e);
    let rendered = crate::report::render("placed code", text, at, &message);
    ParseError::PlacedCodeFailed(Box::new(rendered))
}

/// What the lines of a body a Logos `parse` is handed declare.
struct BodyLines {
    /// The names of its `static` lines.
    statics: Vec<DyadPtr>,
    fields: Vec<LineField>,
    /// Whether every line declares one or the other.
    declares: bool,
}

/// A field as its `line` gives it: its type with its attributes, its `offset` among them once one
/// is written there, and the value each new node starts with in it, null for none.
struct LineField {
    line: DyadPtr,
    ty: DyadPtr,
    default: DyadPtr,
}

impl LineField {
    /// # Safety
    /// The field's line must be in the store.
    unsafe fn name(&self) -> DyadPtr {
        crate::identities::declare::binding_of(self.line)
    }
}

/// Each field's byte inside a value of a record, and the value's extent: in a type body, where
/// `reads_offset` holds, a field whose type holds an `offset` starts where that says; every other
/// field starts at the next byte its type's alignment allows after the field written before it,
/// as C lays out a struct; the size reaches the end of the field that ends last, rounded up to
/// the widest field's alignment, which is the record's (›Every name of a scope is seen from
/// anywhere in it; written order counts in four cases only‹ [[R372]], ›Inside a type body, where a
/// field starts is its `offset N` relation, counted in bits: `a := offset 8 mut i32`‹ [[R385]],
/// ›`.size_bytes` is a `u64`‹ [[R282]]).
///
/// # Errors
/// As [`field_width`] and [`field_end`].
///
/// # Safety
/// `fields` must be the fields' types from the store, each with its attributes.
unsafe fn lay_out_fields(
    types: &Core,
    fields: &[DyadPtr],
    reads_offset: bool,
) -> Result<(Vec<Laid>, crate::identities::meta::Extent), ParseError> {
    use crate::identities::gate;
    let (mut end, mut size, mut align) = (0usize, 0usize, 1);
    let mut laid = Vec::with_capacity(fields.len());
    for &field in fields {
        let t = gate::under(field);
        let field_align = crate::identities::read::place_align(types, t);
        let given = reads_offset.then(|| gate::start_of(types, field));
        let (byte, given) = match given.flatten() {
            Some(start) => (start.byte(), true),
            None => (end.next_multiple_of(field_align) as u64, false),
        };
        end = field_end(byte, field_width(types, t)?)?;
        size = size.max(end);
        align = align.max(field_align);
        laid.push(Laid { byte: byte as usize, given });
    }
    let size_bytes = size.next_multiple_of(align) as u64;
    Ok((laid, crate::identities::meta::Extent { size_bytes, align }))
}

/// The bytes a field of type `t` takes.
///
/// # Errors
/// [`meta::why_unbuilt`](crate::identities::meta::why_unbuilt) where `t` has none, as the type whose
/// field it is.
///
/// # Safety
/// `t` must be null or a type node from the store.
unsafe fn field_width(types: &Core, t: DyadPtr) -> Result<u64, ParseError> {
    use crate::identities::{meta, read};
    if let Some(unbuilt) = read::type_under(types, t).filter(|&t| !read::is_built(t)) {
        return Err(meta::why_unbuilt(unbuilt));
    }
    Ok(crate::identities::by_copy::place_width(types, t) as u64)
}

/// The byte a field of `width` bytes that starts at `byte` ends at.
///
/// # Errors
/// `LayoutTooFar` past the store's whole room, which no value outgrows.
fn field_end(byte: u64, width: u64) -> Result<usize, ParseError> {
    byte.checked_add(width)
        .and_then(|end| usize::try_from(end).ok())
        .filter(|&end| end <= crate::store::ARENA_CAP)
        .ok_or(ParseError::LayoutTooFar)
}

/// Refuses the record type `ty` where a field owns what it holds and its body has no `free`, which
/// alone frees it.
///
/// # Safety
/// `ty` must carry its record, its fields' bindings naming their holder.
unsafe fn check_fields_free(types: &Core, ty: DyadPtr) -> Result<(), ParseError> {
    if !crate::identities::meta::instances_free_of(ty).is_null() {
        return Ok(());
    }
    let unfreed: Vec<String> =
        crate::identities::copy::owning_fields(types, ty).map(|b| Binding::spelling(b)).collect();
    if unfreed.is_empty() {
        Ok(())
    } else {
        Err(ParseError::FieldsNeedFree(unfreed))
    }
}

impl<'a> Parser<'a> {
    /// A function's `( field-list )` as a record node whose value is a `RECORD_TAG` record
    /// holding the scope, the `fields` array and the packed `size_bytes`, and the call as its
    /// constructor (›`fn` is not a primitive: `fn (…) -> T` is a function's type, and its body
    /// the value‹ [[R199]]). Fresh field names are read raw, which is why the list has its own
    /// sub-parse.
    pub fn parse_record(&mut self) -> Result<DyadPtr, ParseError> {
        self.parse_record_taking(None).map(|(input, _, _)| input)
    }

    /// `parse_record` with an unnamed `dyad` field first where the function is written in the body
    /// whose scope is `body`, the value of that body it works on; then the record of the parameters
    /// as written, which leaves that field out, since the signature's fields are the written ones
    /// (›`fn` is not a primitive: `fn (…) -> T` is a function's type, and its body the value‹
    /// [[R199]]); and the fields' bindings in order.
    pub(super) fn parse_record_taking(
        &mut self,
        body: Option<DyadPtr>,
    ) -> Result<(DyadPtr, DyadPtr, Vec<DyadPtr>), ParseError> {
        let (scope, fields_arr, bindings) = self.parse_field_list(body)?;
        let call = self.types.call_parse;
        let null = std::ptr::null_mut();
        // Laid out first: the bindings keep the offsets of the last layout, the whole record's.
        let written = match body {
            Some(_) => {
                // SAFETY: `fields_arr` is the array of field holes just built, the value's first.
                let fields = unsafe { crate::identities::array::items(fields_arr)[1..].to_vec() };
                let fields =
                    crate::identities::array::build(self.rt.store, self.types.array_, &fields);
                let written = self.rt.store.alloc_leaf(self.types.type_);
                Some(self.record_node(written, scope, fields, &bindings[1..], null, call)?)
            }
            None => None,
        };
        let input = self.rt.store.alloc_leaf(self.types.type_);
        let input = self.record_node(input, scope, fields_arr, &bindings, null, call)?;
        Ok((input, written.unwrap_or(input), bindings))
    }

    /// What [`Self::parse_record_taking`] gives, for parameters no text writes: each of `params`
    /// its spelling and its type, the unnamed value of the body `owner` before them.
    ///
    /// # Safety
    /// `owner` must be a type's body scope and each type a type node, from the store.
    pub(super) unsafe fn record_over(
        &mut self,
        owner: DyadPtr,
        params: &[(&str, DyadPtr)],
    ) -> Result<(DyadPtr, DyadPtr, Vec<DyadPtr>), ParseError> {
        use crate::identities::{array, hole, scope, string};
        let (types, null) = (self.types, std::ptr::null_mut());
        let names = scope::mint(self.rt.store, types.scope, null, 0, 0);
        let mut fields = Vec::with_capacity(params.len() + 1);
        let mut bindings = Vec::with_capacity(params.len() + 1);
        for &(name, ty) in std::iter::once(&("", types.dyad_)).chain(params) {
            let field = hole::build(self.rt.store, types.unknown, ty, null);
            let spelling = string::build_text(self.rt.store, types.string_, name.as_bytes());
            let rec = Binding::new(field, names, spelling);
            fields.push(field);
            bindings.push(Binding::alloc(self.rt.store, types.binding_, rec));
        }
        Binding::set_receiver(bindings[0], owner);
        let call = types.call_parse;
        let listed = array::build(self.rt.store, types.array_, &fields[1..]);
        let written = self.rt.store.alloc_leaf(types.type_);
        let written = self.record_node(written, names, listed, &bindings[1..], null, call)?;
        let listed = array::build(self.rt.store, types.array_, &fields);
        let input = self.rt.store.alloc_leaf(types.type_);
        let input = self.record_node(input, names, listed, &bindings, null, call)?;
        Ok((input, written, bindings))
    }

    /// `input`, a type node with no record yet, made the record node over a field list: its
    /// fields laid out onto their bindings, an `offset` they carry read by none, since a list of
    /// parameters or a `{ … }` is no type body (›Inside a type body, where a field starts is its
    /// `offset N` relation, counted in bits: `a := offset 8 mut i32`‹ [[R385]]); then the record
    /// holding the scope, the fields, their bindings, their total and `body`, the scope its
    /// `static` members are read in, null for none, and `parse` in its constructor slot.
    fn record_node(
        &mut self,
        input: DyadPtr,
        scope: DyadPtr,
        fields: DyadPtr,
        bindings: &[DyadPtr],
        body: DyadPtr,
        parse: DyadPtr,
    ) -> Result<DyadPtr, ParseError> {
        let bindings = crate::identities::array::build(self.rt.store, self.types.array_, bindings);
        let record = crate::identities::meta::record_layout(
            self.rt.store,
            scope,
            fields,
            bindings,
            crate::identities::meta::UNBUILT,
            body,
            crate::identities::meta::prec::APPLY,
            Assoc::Left,
            parse,
        );
        // SAFETY: `input` was minted above with no record; nothing reads one until now. `fields`
        // holds the field holes just built, with their bindings.
        unsafe {
            dyad::set_head(input, record.cast());
            self.lay_parameters(input)?;
        }
        Ok(input)
    }

    /// Lays the fields of the record `input` out onto their bindings, or has them wait for the
    /// first type among theirs that is still being built.
    ///
    /// # Errors
    /// As [`lay_out_fields`].
    ///
    /// # Safety
    /// `input` must be what [`Self::record_node`] made.
    unsafe fn lay_parameters(&mut self, input: DyadPtr) -> Result<(), ParseError> {
        use crate::identities::{array, hole, meta};
        let fields: Vec<DyadPtr> = array::items(meta::record_fields_of(input))
            .iter()
            .map(|&field| hole::gated_type_in(field))
            .collect();
        if let Some(ty) = fields.iter().find_map(|&t| still_building(self.types, t)) {
            self.awaiting.entry(ty).or_default().push(Awaiting::Parameters(input));
            return Ok(());
        }
        let (laid, extent) = lay_out_fields(self.types, &fields, false)?;
        for (&binding, at) in array::items(meta::record_field_bindings_of(input)).iter().zip(laid) {
            Binding::set_field_offset(binding, input, at.byte);
        }
        meta::keep_whole_extent(input, extent);
        Ok(())
    }

    /// Lays out what holds a value of `ty`, which is built now, in the order it was read in
    /// ([`Awaiting`]).
    ///
    /// # Errors
    /// What refuses each of them where `ty` stands already, at its place.
    ///
    /// # Safety
    /// `ty` must be a type identity that is built.
    unsafe fn lay_awaiting(&mut self, ty: DyadPtr) -> Result<(), ParseError> {
        use crate::identities::meta;
        let runs = meta::is_record_type(ty) && !meta::run_body_of(ty).is_null();
        for awaiting in self.awaiting.remove(&ty).unwrap_or_default() {
            match awaiting {
                Awaiting::Parameter(spot) if runs => {
                    return Err(self.fail_at_spot(&spot, ParseError::BadDeclaredType));
                }
                Awaiting::Parameter(_) | Awaiting::Field(..) => {}
                Awaiting::Parameters(input) => self.lay_parameters(input)?,
                Awaiting::Union(union, spot) => self.lay_union(union, spot)?,
            }
        }
        Ok(())
    }

    /// The failure `e` at `spot`, as [`Self::fail_in`] puts it where the text being read holds
    /// it, else as that text shows it.
    pub(super) fn fail_at_spot(&mut self, spot: &bodies::Spot<'a>, e: ParseError) -> ParseError {
        self.fail_in(spot, e).unwrap_or_else(|(_, _, e)| e)
    }

    /// The fields of a type body laid out in each value of their type, as the holder's parse gives
    /// them: a field whose line writes no `offset N` gets one there, for the byte it is laid at, so
    /// each field's relation node holds where it starts (›Inside a type body, where a field starts
    /// is its `offset N` relation, counted in bits: `a := offset 8 mut i32`‹ [[R385]]); the value's
    /// extent.
    ///
    /// # Errors
    /// As [`lay_out_fields`], and the run error of a mint.
    ///
    /// # Safety
    /// `fields` must be what [`Self::body_lines`] took from the body's lines.
    unsafe fn give_offsets(
        &mut self,
        fields: &mut [LineField],
    ) -> Result<crate::identities::meta::Extent, ParseError> {
        let types: Vec<DyadPtr> = fields.iter().map(|field| field.ty).collect();
        let (laid, extent) = lay_out_fields(self.types, &types, true)?;
        for (field, at) in fields.iter_mut().zip(laid).filter(|(_, at)| !at.given) {
            self.give_offset(field, at.byte as u64).map_err(ParseError::Run)?;
        }
        Ok(extent)
    }

    /// The `offset N` of `byte` on the line of `field`.
    ///
    /// # Errors
    /// The run error of a mint.
    ///
    /// # Safety
    /// As [`Self::give_offsets`].
    unsafe fn give_offset(
        &mut self,
        field: &mut LineField,
        byte: u64,
    ) -> Result<(), crate::run::RunError> {
        use crate::identities::{declare, gate};
        let start = gate::Start::at_byte(byte);
        let [was, now] = declare::give_start(self.rt.store, self.types, field.line, start)?;
        // A hole's own type may hold marks the line's right side does not.
        field.ty = if field.ty == was {
            now
        } else {
            gate::started_at(self.rt.store, self.types, start, field.ty)?
        };
        Ok(())
    }

    /// The record a `{ … }` is a value of: each live name of `scope` that holds bytes a field of
    /// its spelling, type and gates in written order, and the block of the `{ … }` that made it
    /// the record's body, so a name that holds none, a `fn` or a type, reads through the value as
    /// a `static` member does (›`{ … }` outside text is a scope kept as a value, read with `.`‹
    /// [[R374]]). Where every name holds bytes, the record is the mint of its shape, the names'
    /// spellings, gates and types in written order, which `type_mint` keeps (›Every type is minted
    /// by its contents through `type_mint`; the name that holds a `type ( … )` gives it its
    /// identity‹ [[R383]]); a name that holds none is a type of its own (›`fn` is not a
    /// primitive: a function is a type in this same shape‹ [[R199]]), and so is the record read
    /// through it, laid out on `kept.ty` when a `fn` written here needed it. A `fn` that read the
    /// value read its fields by their place among the names then, so those names must still be
    /// the first fields. Returns the record with the names its fields are made from.
    ///
    /// # Safety
    /// `scope` must be the innermost open scope, the block whose lines were just read, and `kept`
    /// what its lines noted.
    pub(super) unsafe fn kept_record(
        &mut self,
        scope: DyadPtr,
        kept: KeptValue,
    ) -> Result<(DyadPtr, Vec<DyadPtr>), ParseError> {
        use crate::identities::{hole, instance, read::carry_of};
        let types = self.types;
        let mut names = Vec::new();
        let mut own = !kept.ty.is_null();
        for name in instance::kept_names(types, scope) {
            if !types.is_storage(name) {
                own = true;
                continue;
            }
            if carry_of(types, types.type_of(name)).is_none() {
                return Err(ParseError::KeptEntry(Box::new(Binding::spelling(name))));
            }
            names.push(name);
        }
        for (reader, read) in &kept.readers {
            if let Some(i) = (0..read.len()).find(|&i| names.get(i) != Some(&read[i])) {
                return Err(ParseError::KeptReadEnded {
                    name: Box::new(Binding::spelling(read[i])),
                    reader: Box::new(Binding::spelling(*reader)),
                });
            }
        }
        let place = if own {
            None
        } else {
            // A name's type as it stands, its gate node with it, is its entry's.
            let mut key = Vec::with_capacity(names.len() * 2);
            for &name in &names {
                key.push(KeyPart::Name(Binding::spelling(name)));
                key.push(KeyPart::Node(Binding::gated(name)));
            }
            let (place, kept) = type_mint::find(self.rt.store, types, types.open_curly_, &key)
                .map_err(ParseError::Run)?;
            if let Some(shape) = kept {
                return Ok((shape, names));
            }
            Some(place)
        };
        let ty = if kept.ty.is_null() { self.rt.store.alloc_leaf(types.type_) } else { kept.ty };
        let field_scope = self.open_scope();
        let mut fields = Vec::with_capacity(names.len());
        let mut bindings = Vec::with_capacity(names.len());
        let declared = names.iter().try_for_each(|&name| {
            let gated = Binding::gated(name);
            let field = hole::build(self.rt.store, types.unknown, gated, std::ptr::null_mut());
            let binding = self.declare_field_name(&Binding::spelling(name), field, self.cx.pos)?;
            fields.push(field);
            bindings.push(binding);
            Ok(())
        });
        self.cx.scopes.pop();
        declared?;
        let fields = crate::identities::array::build(self.rt.store, types.array_, &fields);
        let record =
            self.record_node(ty, field_scope, fields, &bindings, scope, types.derived_parse)?;
        if let Some(place) = place {
            type_mint::keep(self.rt.store, types, place, record).map_err(ParseError::Run)?;
        }
        Ok((record, names))
    }

    /// `{`'s constructor: the lines up to its `}`, the scope kept as a value.
    pub(crate) fn construct_curly(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        let (_, value) = self.parse_kept_block()?;
        self.take_closer(self.types.open_curly_)?;
        tape.place(value.value(self.types));
        Ok(Constructed::Placed)
    }

    /// `union`'s constructor: `( members )` as the union of its tag's line and those members, the
    /// mint `type_mint` keeps under `union` and each line's spelling and gated type in order (›A
    /// union holds one of its members at a time: `union ( a := T, b := U )`‹ [[R379]]). For the
    /// name that `num := type union ( … )` declares it gives the name's own dyad over that mint's
    /// record (›Every type is minted by its contents through `type_mint`; the name that holds a
    /// `type ( … )` gives it its identity‹ [[R383]]).
    pub(crate) fn construct_union(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        // `union` is a word of the one rank whose `( … )` is its own (›Every identity has a
        // `parse_rank`, and `(` works in two steps‹ [[R259]]); with nothing it takes to its right
        // it stands as itself.
        let Some(members) = self.own_bracket(tape) else {
            if !self.finds_right_side(tape) {
                return Ok(Constructed::Decline);
            }
            return match self.type_operand(tape, 1)? {
                Some(other) => Err(self.fail_at(other.start, ParseError::UnionNeedsMembers)),
                None => Ok(Constructed::Decline),
            };
        };
        let node = self.read_own_bracket(tape, members, |p| p.union_body())?;
        tape.place(node);
        Ok(Constructed::Placed)
    }

    /// The union a `( members )` read from its opener at the frontier makes.
    fn union_body(&mut self) -> Result<DyadPtr, ParseError> {
        let own_name = self.name_given(&[self.types.type_, self.types.union.union]);
        let opened_at = self.cx.pos;
        self.expect_open()?;
        let depth = self.cx.scopes.depth();
        let scope = self.open_scope();
        let (mut lines, mut bindings) = (Vec::new(), Vec::new());
        let u8_ = self.types.numtypes[crate::identities::NumType::U8 as usize];
        let tag = crate::identities::union::TAG_LINE;
        // The tag line is declared after the members, so a member's type reads an outer `tag`, and
        // then stands first.
        let read = self
            .field_lines(FieldList::Members, scope, &mut lines, &mut bindings)
            .and_then(|()| self.declare_own_line(tag, u8_, opened_at, &mut lines, &mut bindings))
            .map(|()| {
                lines.rotate_right(1);
                bindings.rotate_right(1);
            });
        // As a type's body stands below its fields, where a member is looked up through a value.
        let body = self.open_scope();
        while self.cx.scopes.depth() > depth {
            self.cx.scopes.pop();
        }
        read.map_err(|e| match e {
            ParseError::StaticMisplaced | ParseError::BadDeclaredType => ParseError::UnionLine,
            other => other,
        })?;
        self.expect_close()?;
        let members = lines.len() - 1;
        if members == 0 || members > crate::identities::union::MOST_MEMBERS {
            let e = match members {
                0 => ParseError::UnionNeedsMembers,
                _ => ParseError::UnionTooManyMembers,
            };
            return Err(self.fail_at(opened_at, e));
        }
        // SAFETY: the lines are holes just built with their bindings, their types type nodes.
        unsafe {
            let mint = self.mint_union(scope, body, lines, bindings, opened_at)?;
            self.named_type(own_name, mint, std::ptr::null_mut())
        }
    }

    /// `offset`'s constructor: the number to its right, a `u64`, then the value after it, given
    /// with `offset` holding that number among the attributes of its type, as an attribute word
    /// gives one; a number known only when the line runs is one too, which marks a type when the
    /// line runs, and is refused over any other value, placed at the number. Where the line places
    /// what it marks, as `tape[1].dyads[k].rhs = offset (at * 8) f.rhs` does, the number is the one
    /// the line holds as it runs, no operand of the placed node (›Inside a type body, where a field
    /// starts is its `offset N` relation, counted in bits: `a := offset 8 mut i32`‹ [[R385]]). With
    /// nothing to take it declines, and `offset` stands as its own value, the type of each `offset
    /// N` (›A constructor's outcome is read off its own node; no holding, no re-invocation‹
    /// [[R261]]).
    pub(crate) fn construct_offset(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        use crate::identities::gate;
        if gate::asked_by_is(self, tape) {
            return self.ask_offset(tape);
        }
        if !self.finds_right_side(tape) {
            return Ok(Constructed::Decline);
        }
        let word_at = tape.at(0).map_or(self.cx.pos, |word| word.start);
        let Some(bits) = self.type_operand(tape, 1)? else {
            return Err(self.fail_at(word_at, ParseError::OffsetForm));
        };
        let mut node = self.as_operand(bits)?;
        let types = self.types;
        let u64_ = types.numtypes[crate::identities::NumType::U64 as usize];
        // SAFETY: `node` is a reduced dyad just parsed, and `u64_` a number type node.
        let (mut n, gives_u64) = unsafe {
            (
                crate::identities::tape::constant_value(types, node, u64_),
                crate::identities::read::output_type(types, node) == u64_,
            )
        };
        if n.is_err() && !gives_u64 {
            return Err(self.fail_at(bits.start, ParseError::OffsetBits));
        }
        if n.is_err() && self.places_in_pass() {
            // SAFETY: as above, and `run_here` gives a reduced dyad.
            unsafe {
                node = self.run_here(tape, bits.start, node)?;
                n = crate::identities::tape::constant_value(types, node, u64_);
            }
        }
        tape.remove(1);
        if tape.at(1).is_none() {
            return Err(self.fail_at(word_at, ParseError::OffsetForm));
        }
        let (gates, at_run) = match n {
            Ok(n) => {
                let start =
                    gate::Start::at_bit(n as u64).map_err(|e| self.fail_at(bits.start, e))?;
                let gates = gate::offset(self.rt.store, types, start).map_err(ParseError::Run)?;
                (gates, std::ptr::null_mut())
            }
            Err(_) => (gate::Gates::NONE, node),
        };
        // A word built after the number, `offset 8 + 8`, leaves the field's type unread.
        gate::mark(self, tape, gates, at_run, Some(word_at)).map_err(|e| match e {
            ParseError::GateBeforeLaterWord => ParseError::OffsetForm,
            ParseError::OffsetBitsAtRun => self.fail_at(bits.start, e),
            e => e,
        })
    }

    /// `x is offset N`, right of `is`: `offset` takes its number only where a number or a name
    /// stands to its right, and asks for that number; with none there it asks for any
    /// (›`x is c` is membership‹ [[R281]]).
    fn ask_offset(&mut self, tape: &mut ParsingTape) -> Result<Constructed, ParseError> {
        use crate::identities::gate;
        let bits = tape.at(1).copied().filter(|c| !c.bracket && c.held.is_none());
        let asked = match bits.filter(|c| self.is_operand_cell(c)) {
            Some(bits) => {
                let node = self.as_operand(bits)?;
                let types = self.types;
                let u64_ = types.numtypes[crate::identities::NumType::U64 as usize];
                // SAFETY: `node` is a reduced dyad just read, and `u64_` a number type node.
                let n = unsafe { crate::identities::tape::constant_value(types, node, u64_) };
                let n = n.map_err(|_| self.fail_at(bits.start, ParseError::OffsetBits))?;
                let start =
                    gate::Start::at_bit(n as u64).map_err(|e| self.fail_at(bits.start, e))?;
                tape.remove(1);
                gate::offset_instance(self.rt.store, types, start).map_err(ParseError::Run)?
            }
            None => self.types.offset,
        };
        // SAFETY: `asked` is the word `offset` or an instance of it.
        unsafe { gate::ask(self, tape, asked) }
    }

    /// `T!`, a value of `T` or an error: `union ( value := T, err := error )`, that very mint,
    /// with no type of its own (›Target: errors are values (`T!`), handled by `if`, passed on by
    /// `try`…‹ [[R140]]).
    pub(crate) fn construct_fallible(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        let Some(left) = tape.at(-1).copied() else {
            return Err(ParseError::MissingOperand);
        };
        let lhs = self.operand_dyad(left)?;
        let value = self.type_operand_now(lhs, left.start, ParseError::FallibleNeedsType)?;
        let mint = self.fallible_of(value, left.start)?;
        tape.remove(-1);
        tape.place(mint);
        Ok(Constructed::Gave)
    }

    /// `value!`, `union ( value := value, err := error )` (›Target: errors are values (`T!`),
    /// handled by `if`, passed on by `try`…‹ [[R140]]); an error is placed at `at`.
    pub(crate) fn fallible_of(&mut self, value: DyadPtr, at: usize) -> Result<DyadPtr, ParseError> {
        let u8_ = self.types.numtypes[crate::identities::NumType::U8 as usize];
        let own = [
            (crate::identities::union::TAG_LINE, u8_),
            ("value", value),
            ("err", self.types.error.get().value),
        ];
        // Its lines meet only one another, so a kept mint needs them declared no more.
        // SAFETY: each line's type is a type node.
        let (place, kept) =
            unsafe { self.find_union(own.map(|(name, ty)| (name.to_string(), ty))) }?;
        if let Some(mint) = kept {
            return Ok(mint);
        }
        let depth = self.cx.scopes.depth();
        let scope = self.open_scope();
        let (mut lines, mut bindings) = (Vec::new(), Vec::new());
        let declared = own.into_iter().try_for_each(|(name, ty)| {
            self.declare_own_line(name, ty, at, &mut lines, &mut bindings)
        });
        let body = self.open_scope();
        while self.cx.scopes.depth() > depth {
            self.cx.scopes.pop();
        }
        declared?;
        // SAFETY: the lines are holes just built with their bindings, their types type nodes, and
        // `type_mint` keeps nothing at `place`.
        unsafe { self.form_union(place, scope, body, lines, bindings, at) }
    }

    /// `name := ty`, a line a type's own parse writes and no program text did, declared as a
    /// member in the open scope, the type's, and pushed onto `lines` and `bindings`; an error is
    /// placed at `at`.
    fn declare_own_line(
        &mut self,
        name: &str,
        ty: DyadPtr,
        at: usize,
        lines: &mut Vec<DyadPtr>,
        bindings: &mut Vec<DyadPtr>,
    ) -> Result<(), ParseError> {
        let line = crate::identities::hole::build(
            self.rt.store,
            self.types.unknown,
            ty,
            std::ptr::null_mut(),
        );
        let scope = self.cx.scopes.current().expect("a type's line is declared in its scope");
        let binding = self.mint_binding(line, scope, name.as_bytes());
        // No program text wrote it, so no line stands above it: a member's type read before it
        // is declared reads an outer spelling.
        // SAFETY: `binding` was minted by `Binding::alloc` just above.
        let declared =
            unsafe { self.cx.scopes.declare_in(self.trie, name, binding, scope, &[scope]) };
        if let Err(e) = declared {
            self.cx.pos = at;
            return Err(ParseError::Resolve(e));
        }
        bindings.push(binding);
        lines.push(line);
        Ok(())
    }

    /// The union of `lines`, its tag's and then its members', declared in `scope` by `bindings`
    /// with `body` below them: the mint `type_mint` keeps under their names and types, made the
    /// first time (›Every type is minted by its contents through `type_mint`; the name that holds
    /// a `type ( … )` gives it its identity‹ [[R383]]).
    ///
    /// # Safety
    /// `lines` must be holes from the store, each over a type node, and `bindings` their
    /// bindings in the same order.
    unsafe fn mint_union(
        &mut self,
        scope: DyadPtr,
        body: DyadPtr,
        lines: Vec<DyadPtr>,
        bindings: Vec<DyadPtr>,
        at: usize,
    ) -> Result<DyadPtr, ParseError> {
        let named = lines.iter().zip(&bindings).map(|(&line, &binding)| {
            (Binding::spelling(binding), crate::identities::hole::gated_type_in(line))
        });
        match self.find_union(named)? {
            (_, Some(mint)) => Ok(mint),
            (place, None) => self.form_union(place, scope, body, lines, bindings, at),
        }
    }

    /// The place `type_mint` keeps the union of `lines`, each a spelling and its type as declared,
    /// in order, and the mint kept there.
    ///
    /// # Safety
    /// Each line's type must be a type node from the store.
    unsafe fn find_union(
        &mut self,
        lines: impl IntoIterator<Item = (String, DyadPtr)>,
    ) -> Result<(u64, Option<DyadPtr>), ParseError> {
        let key: Vec<KeyPart> = lines
            .into_iter()
            .flat_map(|(name, ty)| [KeyPart::Name(name), KeyPart::Node(ty)])
            .collect();
        type_mint::find(self.rt.store, self.types, self.types.union.union, &key)
            .map_err(ParseError::Run)
    }

    /// The union of `lines`, declared in `scope` by `bindings` with `body` below them, made and
    /// kept at `place`: its record holds its members from here on, and [`Self::lay_union`] lays them
    /// out, the tag at byte 0 and each member at the one byte they share (›Inside a type body,
    /// where a field starts is its `offset N` relation, counted in bits: `a := offset 8 mut i32`‹
    /// [[R385]]).
    ///
    /// # Safety
    /// As [`Self::mint_union`]; `place` must be the place [`Self::find_union`] gave for these
    /// lines, where `type_mint` keeps nothing.
    unsafe fn form_union(
        &mut self,
        place: u64,
        scope: DyadPtr,
        body: DyadPtr,
        lines: Vec<DyadPtr>,
        bindings: Vec<DyadPtr>,
        at: usize,
    ) -> Result<DyadPtr, ParseError> {
        use crate::identities::{array, meta};
        let (types, null) = (self.types, std::ptr::null_mut());
        let (former, parse) = (types.union.union, types.derived_parse);
        let record = meta::formed_record(
            self.rt.store,
            former,
            null,
            null,
            null,
            meta::UNBUILT,
            body,
            parse,
        );
        let mint = self.rt.store.alloc_head(types.type_, record);
        // The members are known before they are laid out, and a union's record is read for them.
        let holes = array::build(self.rt.store, types.array_, &lines);
        let names = array::build(self.rt.store, types.array_, &bindings);
        meta::fill_record(mint, scope, holes, names, body);
        let at = self.spot(at);
        self.lay_union(OpenUnion { mint, scope, body, lines, bindings }, at)?;
        type_mint::keep(self.rt.store, types, place, mint).map_err(ParseError::Run)?;
        Ok(mint)
    }

    /// Lays `union`, written at `at`, out, or has it wait for the first type among its members' that
    /// is still being built.
    ///
    /// # Errors
    /// As [`Self::check_members`], placed at `at`, and the run error of a mint.
    ///
    /// # Safety
    /// As [`Self::form_union`]; `union`'s mint must carry the record it made.
    unsafe fn lay_union(
        &mut self,
        union: OpenUnion,
        at: bodies::Spot<'a>,
    ) -> Result<(), ParseError> {
        use crate::identities::{hole, meta, union};
        let types = self.types;
        let waits = union.lines.iter().find_map(|&l| still_building(types, hole::type_in(l)));
        if let Some(ty) = waits {
            self.awaiting.entry(ty).or_default().push(Awaiting::Union(union, at));
            return Ok(());
        }
        let OpenUnion { mint, scope, body, lines, bindings } = union;
        self.check_members(&lines[1..], &bindings[1..]).map_err(|e| self.fail_at_spot(&at, e))?;
        let (members_at, extent) = union::lay_out(types, &lines[1..]);
        let written = self.declared_lines(&bindings)?;
        let mut fields = self.body_lines(&written).map_err(ParseError::Run)?.fields;
        debug_assert_eq!(fields.len(), lines.len(), "each line of a union declares a field");
        for (i, field) in fields.iter_mut().enumerate() {
            let byte = if i == 0 { 0 } else { members_at };
            self.give_offset(field, byte).map_err(ParseError::Run)?;
        }
        self.write_body(mint, body, written)?;
        self.fill_type(mint, body, scope, mint, &fields)?;
        meta::keep_whole_extent(mint, extent);
        self.lay_awaiting(mint)
    }

    /// A union holds only members whose values move whole into its room, or a `void` one, which
    /// holds nothing (`void!`, ›Target: a constructor returns `void!`, so a user's syntax error is
    /// a recoverable value‹ [[R142]]), and a member's type takes no `pub`, every member being read
    /// from outside, and no `offset`, the union laying its members out at one byte.
    ///
    /// # Safety
    /// `members` must be holes from the store, each over a type node, and `bindings` their
    /// bindings in the same order.
    unsafe fn check_members(
        &self,
        members: &[DyadPtr],
        bindings: &[DyadPtr],
    ) -> Result<(), ParseError> {
        for (&member, &binding) in members.iter().zip(bindings) {
            // ›A union holds one of its members at a time: `union ( a := T, b := U )`‹ [[R379]]
            let gated = crate::identities::hole::gated_type_in(member);
            if crate::identities::gate::has(gated, self.types.pub_) {
                return Err(ParseError::UnionMemberPub);
            }
            // stand-in for #1011
            if crate::identities::gate::has(gated, self.types.offset) {
                return Err(ParseError::UnionMemberOffset);
            }
            let ty = crate::identities::hole::type_in(member);
            if ty != self.types.void_ && crate::identities::read::carry_of(self.types, ty).is_none()
            {
                return Err(ParseError::UnionMemberUnkept(Box::new(Binding::spelling(binding))));
            }
        }
        Ok(())
    }

    /// A `fn`'s parameter list, in a scope of its own that the body reopens. Also the fields'
    /// bindings in order, the first one the unnamed value the function works on where `body` is
    /// the scope of the body it is written in; their offsets are the caller's to write once the
    /// record node exists.
    fn parse_field_list(
        &mut self,
        body: Option<DyadPtr>,
    ) -> Result<(DyadPtr, DyadPtr, Vec<DyadPtr>), ParseError> {
        self.expect_open()?;
        let scope = self.open_fenced_scope();

        let mut fields = Vec::new();
        let mut bindings = Vec::new();
        if let Some(body) = body {
            let field = crate::identities::hole::build(
                self.rt.store,
                self.types.unknown,
                self.types.dyad_,
                std::ptr::null_mut(),
            );
            let binding = self.mint_binding(field, scope, b"");
            // SAFETY: `binding` was minted by `Binding::alloc` just above.
            unsafe { Binding::set_receiver(binding, body) };
            fields.push(field);
            bindings.push(binding);
        }
        let lines = self.field_lines(FieldList::Parameters, scope, &mut fields, &mut bindings);
        self.cx.scopes.pop();
        lines?;
        self.expect_close()?;
        let fields_arr = crate::identities::array::build(self.rt.store, self.types.array_, &fields);
        Ok((scope, fields_arr, bindings))
    }

    /// The lines of a parameter list, of a union's members, or of a type body (DESIGN ›A type
    /// body describes one level‹): its fields among its slot fills, `static` members and prose.
    /// Each name is declared into `scope`, below the type's own in a type body, against every
    /// name open there.
    fn field_lines(
        &mut self,
        list: FieldList,
        scope: DyadPtr,
        fields: &mut Vec<DyadPtr>,
        bindings: &mut Vec<DyadPtr>,
    ) -> Result<(), ParseError> {
        let relaxed = list == FieldList::TypeBody;
        // A place in code a `macro` placed is no place in the held body's text, which the key
        // of the build counts its lines by.
        let counted = relaxed && self.cx.around.is_empty();
        loop {
            if relaxed {
                // A type body's line has run as it was read, its `static` made there.
                self.cx.open.last_mut().expect("the type body's scope is open").runs.clear();
            }
            if counted && self.place_check(fields, bindings)? {
                return Ok(());
            }
            if self.at_close() {
                break;
            }
            if relaxed {
                if self.at_end() {
                    if !self.cx.around.is_empty() {
                        break;
                    }
                    return Err(ParseError::UnclosedBracket);
                }
                if let Some(def) = self.cx.definitions.last_mut() {
                    def.block = (scope, fields.clone());
                }
                // Prose before a field or member is read past.
                if self.prose_at()?.is_some() {
                    self.skip_prose()?;
                    continue;
                }
            }
            let at = self.cx.pos;
            let Some((start, len, fresh)) = self.lex_spelling_fresh() else {
                if !relaxed {
                    return Err(ParseError::ExpectedField);
                }
                self.code_line(at, scope, fields, bindings)?;
                if !self.consume_separator() {
                    break;
                }
                continue;
            };
            // `self.cx.source` is `&'a str` (Copy), so the slice is independent
            // of the `&mut self` needed below.
            let source = self.cx.source;
            let name = &source[start..start + len];
            if list == FieldList::Members && name == crate::identities::union::TAG_LINE {
                self.cx.pos = start;
                return Err(ParseError::UnionMemberTag);
            }
            let next = self.peek_token().map(|(id, _)| id);
            let declares = next == Some(self.types.declare_);
            let assigns = next == Some(self.types.assign);
            if declares {
                self.refuse_unnamed(name, fresh, start)?;
            }
            let word = self.cx.scopes.resolve(self.trie, name).ok().map(|r| r.identity);
            let slot = SlotKind::named(name).filter(|_| relaxed);
            if relaxed && word.is_some() && slot.is_none() && !declares && !assigns {
                self.cx.pos = start;
                self.code_line(start, scope, fields, bindings)?;
                if !self.consume_separator() {
                    break;
                }
                continue;
            }
            // A gate word gates a value, so none stands where a line's name does.
            if word.is_some_and(|id| self.is_gate_word(id)) {
                self.cx.pos = start;
                return Err(ParseError::GateNeedsValue);
            }
            if relaxed && name == LEX_RANK && assigns {
                self.lex_rank_line()?;
                if !self.consume_separator() {
                    break;
                }
                continue;
            }
            // stand-in for Question 358
            if relaxed && name == LEX_RANK && declares {
                self.cx.pos = start;
                return Err(ParseError::LexRankDeclared);
            }
            if let Some(kind) = slot {
                if assigns {
                    return Err(self.slot_filled(kind, start));
                }
                if !declares {
                    self.cx.pos = start;
                    return Err(ParseError::TypeBodyLine);
                }
            }
            if !self.consume_token(self.types.declare_) {
                // A bare field name stands alone on its line; `x = 5` in a type body is refused
                // whatever `x` names (›Slot words are known only inside a type body‹ [[R220]]).
                let alone = self.at_close()
                    || matches!(
                        self.peek_token(),
                        Some((id, _)) if id == self.types.sep_
                    );
                if relaxed && !alone {
                    self.cx.pos = start;
                    return Err(if assigns {
                        ParseError::TypeBodyLine
                    } else {
                        ParseError::Resolve(ResolveError::Unknown(name.to_string()))
                    });
                }
                return Err(self.untyped(start, relaxed));
            }
            // The binding is the name's home from its `:=`, so on its own line the name is the
            // innermost of its spelling, and `.name` the one outside (›An unknown spelling is a
            // node of type `unknown_name`; `:=` makes the binding, and the node comes with the
            // value‹ [[R251]]).
            let binding = self.mint_binding(std::ptr::null_mut(), scope, name.as_bytes());
            if list == FieldList::Parameters {
                self.enter_binding(name, binding, start)?;
            } else {
                self.declare_member(scope, name, binding, start)?;
            }
            if let Some(kind) = slot {
                self.slot_line(kind, binding, start)?;
            }
            let outer = self.cx.field_hole.replace(list);
            // A field's value runs for each new value of the type (›Two muts, and the storage
            // partition‹ [[R129]]), a `static` one once, here.
            let (each, from) = (self.cx.each_value, self.cx.pos);
            let elsewhere = relaxed && !self.static_ahead();
            let lists = elsewhere.then(|| self.cx.lists.leave());
            if elsewhere {
                self.cx.each_value.get_or_insert(self.cx.open.len());
            }
            let settled =
                if relaxed { self.read_body_line(binding) } else { self.read_field_value(binding) };
            self.cx.each_value = each;
            if let Some(lists) = lists {
                self.cx.lists.back_in(lists);
            }
            self.cx.field_hole = outer;
            let mut settled = match settled {
                Err(ParseError::WaitsForRun(_)) if relaxed => {
                    return Err(self.typed_by_run(name, start, from));
                }
                settled => settled?,
            };
            if let Some(kind @ (SlotKind::ParseRank | SlotKind::Associativity)) = slot {
                settled = self.slot_value(kind, settled, start)?;
            }
            // What the value carries decides: `static` makes one place stored with the type, not
            // a field of the layout, whatever word wrote it (›A type's attributes are one relation
            // node, its type: `x := mut i32 5`; the binding holds none‹ [[R381]]); never a
            // parameter, which each call fills.
            if settled.is_static(self.types) {
                if !relaxed {
                    self.cx.pos = start;
                    return Err(ParseError::StaticMisplaced);
                }
                self.static_member(name, binding, settled, start)?;
                if !self.consume_separator() {
                    break;
                }
                continue;
            }
            // `name := T ?` declares the field's type through the hole `?` built, and so does
            // `name := T`. After a default, `size := u64 0`, the field's type is the default's.
            let mut default = std::ptr::null_mut();
            // A field line's comments are the body's, as a `static` line's are; a parameter's
            // go to the line the `fn` stands in.
            if relaxed {
                self.settle_body_prose();
            }
            use crate::identities::gate;
            let (cell, value, gates) = settled.parts();
            if self.is_bare_unknown(&cell) {
                return Err(self.untyped(start, relaxed));
            }
            let logos = if cell.hole {
                // A type whose nodes run has no place for a field or a parameter: its `T ?` is an
                // empty node, not a hole.
                // SAFETY: `value` is the place `?` just built.
                if !unsafe { self.types.is_hole(value) } {
                    self.cx.pos = start;
                    return Err(ParseError::BadDeclaredType);
                }
                // SAFETY: as above.
                unsafe { crate::identities::hole::type_in(value) }
            } else if relaxed {
                // SAFETY: `value` is a reduced dyad just parsed.
                if unsafe { crate::identities::dyad_place::known_only_at_run(self.types, value) } {
                    return Err(self.typed_by_run(name, start, from));
                }
                // SAFETY: `value` is a reduced dyad just parsed.
                let given = unsafe { self.field_default(self.types.through(value)) };
                let (logos, taken) = given.map_err(|e| self.fail_at(cell.start, e))?;
                default = taken;
                logos
            } else {
                self.cx.pos = start;
                return Err(ParseError::BadDeclaredType);
            };
            // An `own` parameter consumes its argument, which no call does yet.
            // SAFETY: `logos` is a type node.
            let owning = unsafe {
                crate::identities::numtype::is_pointer_type(logos)
                    && !crate::identities::meta::destructor_of(logos).is_null()
            };
            if list == FieldList::Parameters && owning {
                self.cx.pos = start;
                return Err(ParseError::OwnParameterNotInSeed);
            }
            // SAFETY: as above.
            let waits = unsafe { still_building(self.types, logos) };
            if let (FieldList::Parameters, Some(ty)) = (list, waits) {
                let line = Awaiting::Parameter(self.spot(start));
                self.awaiting.entry(ty).or_default().push(line);
            }
            let own = self.cx.definitions.last().map(|def| def.self_type).filter(|_| relaxed);
            // SAFETY: `logos` and the type of an open body are type nodes.
            if let Some(ty) = own.filter(|&ty| unsafe { holds_whole(self.types, logos, ty) }) {
                let line = Awaiting::Field(binding, self.spot(start));
                self.awaiting.entry(ty).or_default().push(line);
            }
            // The gates the value was given are the field's, in the type its `?` node holds
            // (›Gates are type nodes: `x := mut i32 5`; the record holds no gates‹ [[R381]]).
            // SAFETY: `logos` is a type node.
            let declared = unsafe { gate::gated(self.rt.store, self.types, gates, logos) }
                .map_err(ParseError::Run)?;
            let field = crate::identities::hole::build(
                self.rt.store,
                self.types.unknown,
                declared,
                default,
            );
            // SAFETY: `binding` was minted above; `field` is the place just built.
            unsafe { Binding::set_dyad(binding, field) };
            // SAFETY: `gates` came from this store.
            let public = unsafe { gate::words_of(gates) }.contains(&self.types.pub_);
            if public && list == FieldList::Parameters {
                self.cx.pos = start;
                return Err(ParseError::PubParameter);
            }
            if relaxed {
                let rhs = settled.rhs();
                let line = crate::identities::declare::build(
                    self.rt.store,
                    self.types,
                    binding,
                    rhs,
                    field,
                );
                self.keep_line(line);
                self.field_spots.insert(binding, self.spot(start));
            }
            fields.push(field);
            bindings.push(binding);
            if !self.consume_separator() {
                break;
            }
        }
        if counted {
            self.place_check(fields, bindings)?;
        }
        Ok(())
    }

    /// A line of a type body that declares nothing, at `start`, read as a block's line is and kept
    /// among the body's lines, where the type's parse decides whether it may stand. Nothing runs
    /// it, so what it makes, ends and gives is noted in a scope of its own. A `macro` that stands
    /// as nothing leaves no line, and the code it placed is read next, as lines of the body
    /// (›`macro x` runs `x` while the pass builds what holds it, and stands as its value; `inline
    /// «…»` reads its text as code in the place of the nearest `macro`‹ [[R400]]).
    ///
    /// # Errors
    /// `TypeBodyLine` for a `:=` in brackets, which declares its name in the bracket's own scope.
    fn code_line(
        &mut self,
        start: usize,
        scope: DyadPtr,
        fields: &mut Vec<DyadPtr>,
        bindings: &mut Vec<DyadPtr>,
    ) -> Result<(), ParseError> {
        self.note_cuts();
        let outer = self.cx.placed.replace(Vec::new());
        self.cx.open.push(OpenScope::default());
        let held = (self.cx.held_back.len(), self.cx.held_unknown.len());
        let mut tape = ParsingTape::new();
        let line_tape = std::mem::replace(&mut self.cx.line_tape, &tape);
        let items = self.segment_items(&mut tape);
        self.cx.line_tape = line_tape;
        let read = items.and_then(|items| {
            if items.is_empty() {
                return Ok(None);
            }
            let mut line = self.one_of(items)?;
            // Nothing runs the line, so `?` alone is the value here and no code not written yet.
            if !self.written_alone(&line) {
                self.check_line_runs(&mut line, held)?;
            }
            Ok(Some(line.value(self.types)))
        });
        let mut open = self.cx.open.pop().expect("pushed above");
        let placed = std::mem::replace(&mut self.cx.placed, outer).unwrap_or_default();
        let line = match read {
            Ok(line) => line,
            Err(e) => {
                self.end_after_fault(&mut open);
                return Err(e);
            }
        };
        let body = self.cx.open.last_mut().expect("the type body's scope is open");
        body.prose.append(&mut open.prose);
        body.stood.append(&mut open.take_stood());
        if let Some(line) = line {
            // SAFETY: `line` is a reduced dyad from the store.
            if unsafe { dyad::ty(line) } == self.types.declare_ {
                return Err(self.fail_at(start, ParseError::TypeBodyLine));
            }
            self.keep_line(line);
            let body = self.cx.definitions.last().expect("a type body is open").scope;
            // SAFETY: the pending bindings were minted by this parser's declares.
            unsafe { self.cx.scopes.settle_item(body, line) };
        }
        self.settle_body_prose();
        for text in placed {
            self.read_placed(start, &text, scope, fields, bindings)?;
        }
        Ok(())
    }

    /// `text`, code a `macro` standing at `start` placed, read as lines of the type body around it
    /// by the reader of the body's own lines, over the scopes, frames and fields open there; a
    /// failure in it is shown in it, and placed where the `macro` stands.
    fn read_placed(
        &mut self,
        start: usize,
        text: &[u8],
        scope: DyadPtr,
        fields: &mut Vec<DyadPtr>,
        bindings: &mut Vec<DyadPtr>,
    ) -> Result<(), ParseError> {
        let text = String::from_utf8_lossy(text);
        let node = crate::identities::string::build_text(
            self.rt.store,
            self.types.string_,
            text.as_bytes(),
        );
        // SAFETY: `node` is the string node just built; its bytes live as long as the store.
        let bytes = unsafe { crate::identities::string::text(node) };
        let placed: &'a str = std::str::from_utf8(bytes).expect("copied from a `str` just above");
        let mut reading = Reading::placed(placed, self.origin_at(start));
        reading.swap(&mut self.cx);
        self.cx.around.push((start, reading));
        let read = self.field_lines(FieldList::TypeBody, scope, fields, bindings).and_then(|()| {
            self.skip_whitespace();
            match self.cx.source[self.cx.pos..].chars().next() {
                Some(_) if !self.at_close() => Err(ParseError::Trailing),
                Some(closer) => Err(ParseError::StrayCloser(Box::new(closer.to_string()))),
                None => Ok(()),
            }
        });
        let failed_at = self.cx.pos;
        let (_, mut reading) = self.cx.around.pop().expect("pushed above");
        reading.swap(&mut self.cx);
        read.map_err(|e| {
            let e = placed_failed(placed, failed_at, &e);
            self.fail_at(start, e)
        })
    }

    /// `macro x` standing as a whole line of a type body, the line [`Self::code_line`] reads: `x`
    /// runs now, after the body's lines before it, and the texts each `inline` in it gave go
    /// where the `macro` stands, which then stands as nothing; a value it gives stands as itself,
    /// a line that declares nothing (›`macro x` runs `x` while the pass builds what holds it, and
    /// stands as its value; `inline «…»` reads its text as code in the place of the nearest
    /// `macro`‹ [[R400]]).
    pub(crate) fn construct_macro(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        let at = tape.at(0).map_or(self.cx.pos, |cell| cell.start);
        if self.cx.placed.is_none() || !self.starts_line(tape) {
            return Err(self.fail_at(at, ParseError::MacroOutsideTypeBody));
        }
        // The lines its operand holds are no lines of the type body, so a `macro` among them
        // stands nowhere.
        let mut placed = self.cx.placed.take().unwrap_or_default();
        let outer = self.rt.open_inline();
        self.cx.macros += 1;
        let operand = self.parse_expression();
        self.cx.macros -= 1;
        let mark = self.rt.stack_mark();
        let ran = operand.and_then(|node| {
            self.drain_body()?;
            let depth = self.cx.open.len() - 1;
            // SAFETY: `node` is the operand just parsed into this parser's store.
            unsafe {
                self.run_held(depth, node, |p| p.run_on_pass(node).map_err(ParseError::Run))
            }?;
            Ok(node)
        });
        // A run that did not complete keeps its scratch, as a line's does: a raise's leave holds
        // its error there until the call it leaves takes it.
        if ran.is_ok() {
            self.rt.stack_release(mark);
        }
        placed.extend(self.rt.close_inline(outer));
        self.cx.placed = Some(placed);
        let node = ran.map_err(|e| match e {
            ParseError::OnceReadsUnmade => ParseError::MacroReadsUnmade,
            e => e,
        })?;
        // SAFETY: `node` is a reduced dyad from the store.
        if unsafe { crate::identities::read::output_type(self.types, node) } == self.types.void_ {
            tape.remove(0);
        } else {
            tape.place(node);
        }
        Ok(Constructed::Placed)
    }

    /// The right side of a type body's line declaring `binding`, read from after its `:=` once,
    /// alike for a field and a `static` member, before what it carries says which the line is: a
    /// `fn` written as the value takes the type's value first, and a hole names a field's type
    /// with no place of its own (`field_hole`, the caller's).
    fn read_body_line(&mut self, binding: DyadPtr) -> Result<Settled, ParseError> {
        self.note_cuts();
        let outer_member = self.cx.member_fn_depth.replace(self.cx.frames.len());
        let settled = self.read_declared(binding).and_then(|read| self.settle_declared(read));
        self.cx.member_fn_depth = outer_member;
        settled
    }

    /// The refusal of the line of the field `name`, written at `start`, its value after `from`,
    /// where only a run of the default gives the field's type: every value of a type has one
    /// layout (›Two muts, and the storage partition‹ [[R129]]).
    fn typed_by_run(&mut self, name: &str, start: usize, from: usize) -> ParseError {
        self.cx.pos = from;
        self.skip_whitespace();
        let from = self.cx.pos;
        let read = self.skip_to_type().and_then(|at| Ok((at, self.words_left()?)));
        let (at, words) = match read {
            Ok(read) => read,
            Err(e) => return e,
        };
        let source = self.cx.source;
        let default = source[at..self.cx.pos].trim();
        // A type reads each `,` of the bracket after it as one before a further value.
        let lines = default.starts_with('(') && default.contains(',');
        let default = match default {
            _ if default.contains('\n') => "(( … ))".to_string(),
            _ if lines || words.iter().flatten().any(|&w| self.built_after_type(w)) => {
                format!("({default})")
            }
            _ => default.to_string(),
        };
        let unfit = match words.first() {
            // stand-in for #794
            Some(&Some(w)) if w == self.types.dyad_ => crate::parse::Unfit::OfDyad,
            // stand-in for #885
            Some(&Some(w)) if w == self.types.type_ => crate::parse::Unfit::TypeAtRun,
            _ => crate::parse::Unfit::TypedByRun {
                field: name.to_string(),
                line: source[start..at].trim_end().to_string(),
                default,
            },
        };
        self.fail_at(from, ParseError::DefaultUnfit(Box::new(unfit)))
    }

    /// Where a field's type stands on its line, the value at the cursor: past its gate words and
    /// each `offset N`, whose `N` ends at the first space outside a bracket.
    fn skip_to_type(&mut self) -> Result<usize, ParseError> {
        loop {
            let words = self.gates_ahead().1;
            self.cx.pos = words;
            if self.next_identity() != Some(self.types.offset) {
                return Ok(words);
            }
            self.skip_word()?;
            self.skip_whitespace();
            let spaced = |p: &Self| p.cx.source[p.cx.pos..].starts_with(char::is_whitespace);
            while self.skip_word()? && !spaced(self) {}
        }
    }

    /// The type of a field whose line writes the value `held` for the field to start as,
    /// `size := u64 0`, and its default: `held` gives the type, and each new value runs the
    /// default for its own field, which takes what it gives as `x := held` would (›Two muts, and
    /// the storage partition‹ [[R129]], ›A filled `free` is the value's teardown; one name owns each
    /// value‹ [[R65]]).
    ///
    /// # Errors
    /// `StatementAsValue` for a line that gives no value, `DefaultUnheld` for a value no field can
    /// hold, and `DefaultUnfit` for what [`crate::identities::default::outside`] refuses.
    ///
    /// # Safety
    /// `held` must be a reduced dyad from the store, read through its gates and its name.
    unsafe fn field_default(&mut self, held: DyadPtr) -> Result<(DyadPtr, DyadPtr), ParseError> {
        use crate::identities::read::{carry_of, value_type};
        use crate::identities::{by_copy, copy, default, is_type_value};
        let types = self.types;
        let unfit = |why| ParseError::DefaultUnfit(Box::new(why));
        let held = by_copy::unnamed(self.rt.store, types, held).map_err(ParseError::Run)?;
        let ty = value_type(types, held)?;
        if carry_of(types, ty).is_none() {
            return Err(ParseError::DefaultUnheld);
        }
        default::outside(&self.rt.store.starts, types, held).map_err(unfit)?;
        // stand-in for #794
        if ty == types.dyad_ {
            return Err(unfit(crate::parse::Unfit::OfDyad));
        }
        // stand-in for #885
        if ty == types.type_ && !is_type_value(types, held) {
            return Err(unfit(crate::parse::Unfit::TypeAtRun));
        }
        Ok((ty, copy::taken(self.rt.store, types, held).map_err(ParseError::Run)?))
    }

    /// The type body's line declaring `binding` as `name`, written at `at`, is a `static`
    /// member, over its right side `settled`: one place stored with the type (›Two muts, and the
    /// storage partition‹ [[R129]]), met by its siblings alone (›Name resolution: a bare name is
    /// the innermost declaration of its spelling, each leading dot skips one more outward, and a
    /// spelling is declared again only in another scope‹ [[R335]]).
    fn static_member(
        &mut self,
        name: &str,
        binding: DyadPtr,
        settled: Settled,
        at: usize,
    ) -> Result<(), ParseError> {
        let body = self.cx.definitions.last().expect("a member is declared in a type body").scope;
        // SAFETY: `binding` was entered among the fields under `name`, its siblings checked.
        unsafe { self.cx.scopes.move_into(self.trie, name, binding, body) };
        self.refuse_unplaced(&settled)?;
        // The program holds what the member's place holds, as any `static` place's.
        let node = self.made_once(|p| p.land_declared(binding, settled, at))?;
        self.pend_line(node);
        self.keep_line(node);
        self.cx.definitions.last_mut().expect("read above").statics.push(binding);
        // SAFETY: `binding` is the binding just declared; the pending bindings were minted by this
        // parser's declares.
        unsafe {
            self.hear_static(binding);
            self.cx.scopes.settle_item(body, node);
        }
        self.settle_body_prose();
        Ok(())
    }

    /// `line`, just read, is a line of the type body being read.
    fn keep_line(&mut self, line: DyadPtr) {
        self.cx.definitions.last_mut().expect("a type body is open").lines.push(line);
        self.cx.open.last_mut().expect("the type body's scope is open").lines += 1;
    }

    /// The comments the type body's line just read lifted out are lines of the body.
    fn settle_body_prose(&mut self) {
        let body = self.cx.definitions.last().expect("a member is declared in a type body").scope;
        let open = self.cx.open.last_mut().expect("the type body's scope is open");
        for comment in std::mem::take(&mut open.prose) {
            // SAFETY: the pending bindings were minted by this parser's declares.
            unsafe { self.cx.scopes.settle_item(body, comment) };
        }
    }

    /// The right side `settled` of the rank or side slot `kind`'s line, its name at `start`: a
    /// value gated `static` whole, landed in the slot's type as in any place of that type
    /// (›`parse_rank` is one `f64` on one shared axis, and may be relative‹ [[R171]]). The landed
    /// value is what the member holds and what the close writes into the type's record.
    fn slot_value(
        &mut self,
        kind: SlotKind,
        settled: Settled,
        start: usize,
    ) -> Result<Settled, ParseError> {
        let (_, value, gates) = settled.parts();
        // SAFETY: `gates` came from this store.
        if !Self::slot_gates(self.types, &unsafe { crate::identities::gate::words_of(gates) }) {
            return Err(self.fail_at(start, ParseError::SlotNotWhole(kind)));
        }
        let value = if kind == SlotKind::ParseRank {
            self.rank_value(value)?.0
        } else {
            self.direction_value(value)?
        };
        self.slot_built(value, false);
        Ok(settled.landed(value))
    }

    /// A slot's line declaring `binding`, its name at `start`, its value next: gated `static`,
    /// it is read as any member is, and checked against its slot at the body's close.
    fn slot_line(
        &mut self,
        kind: SlotKind,
        binding: DyadPtr,
        start: usize,
    ) -> Result<(), ParseError> {
        if !Self::slot_gates(self.types, &self.gates_ahead().0) {
            return Err(self.fail_at(start, ParseError::SlotForm(kind)));
        }
        let line = SlotLine { binding, at: start, built: std::ptr::null_mut(), output_type: false };
        self.cx
            .definitions
            .last_mut()
            .expect("a slot is declared in a type body")
            .slot_lines
            .push(line);
        Ok(())
    }

    /// The slot whose line declares `binding`, a member `fn` about to be read in the type body
    /// open last: its body is read as that slot's (›Every type declares its own slots as `static`
    /// fields; `type`'s parse checks the mandatory ones‹ [[R219]]).
    pub(super) fn slot_read(&self, binding: DyadPtr) -> Option<SlotKind> {
        let line = self.cx.definitions.last()?.slot_lines.last()?;
        // SAFETY: a slot line's binding is a binding dyad from the store.
        (line.binding == binding && line.built.is_null())
            .then(|| SlotKind::named(&unsafe { Binding::spelling(binding) }))
            .flatten()
    }

    /// The value read for the slot line open last is `built`; for `run`, `output_type` says
    /// whether its arrow is `output_type`.
    pub(super) fn slot_built(&mut self, built: DyadPtr, output_type: bool) {
        let def = self.cx.definitions.last_mut().expect("a slot is declared in a type body");
        let line = def.slot_lines.last_mut().expect("the slot's line was read");
        line.built = built;
        line.output_type = output_type;
    }

    /// A slot's gate words are `static`, and `pub` beside it or not, in either order.
    fn slot_gates(types: &Core, words: &[DyadPtr]) -> bool {
        words.contains(&types.static_)
            && words.iter().all(|&word| word == types.static_ || word == types.pub_)
    }

    /// The side the `direction` value `value` holds, `left` or `right` itself, read as the value
    /// runs, once, so a name or a member that holds `right` gives it too (›Associativity's values
    /// are `left` and `right`, the values of the type `direction`‹ [[R216]]); it stands in
    /// `value`'s place (›The pass runs only as far as it must, in order, and never twice‹
    /// [[R288]]).
    fn direction_value(&mut self, value: DyadPtr) -> Result<DyadPtr, ParseError> {
        let types = self.types;
        // SAFETY: `value` is a reduced dyad from the store.
        if unsafe { crate::identities::read::output_type(types, value) } != types.direction {
            return Err(ParseError::BadAssociativity);
        }
        self.drain()?;
        // SAFETY: as above.
        let bits = unsafe { self.run_on_pass(value) }.map_err(|_| ParseError::BadAssociativity)?;
        // SAFETY: `left` and `right` are the shared values of `direction`.
        match unsafe { crate::identities::direction::side(types, bits) } {
            Some(Assoc::Left) => Ok(types.left_),
            Some(Assoc::Right) => Ok(types.right_),
            None => Err(ParseError::BadAssociativity),
        }
    }

    /// `lex_rank = …`, read from its name: the rank of the name the type body is the value of,
    /// written onto its binding at the body's close.
    fn lex_rank_line(&mut self) -> Result<(), ParseError> {
        self.consume_token(self.types.assign);
        let value = self.parse_expression()?;
        let (_, rank) = self.rank_value(value)?;
        self.cx.definitions.last_mut().expect("read in a type body").lex_rank = Some(rank);
        Ok(())
    }

    /// The refusal of a slot written `kind = …`, as no type declares one, at `start`: it shows the
    /// slot declared with the value written.
    fn slot_filled(&mut self, kind: SlotKind, start: usize) -> ParseError {
        self.consume_token(self.types.assign);
        let from = self.cx.pos;
        let written = self.line_end().map(|end| self.cx.source[from..end].trim().to_string());
        let plain = |v: &String| v.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '.'));
        let value = match (kind, written) {
            (SlotKind::ParseRank | SlotKind::Associativity, Ok(v)) if plain(&v) => v,
            (SlotKind::ParseRank | SlotKind::Associativity, Ok(v)) => format!("({v})"),
            _ => String::new(),
        };
        self.cx.pos = start;
        ParseError::SlotFilled(kind, Box::new(value))
    }

    /// Where the line at the cursor ends, at its `,` or the closer of the body around it; the
    /// cursor is left where it was.
    fn line_end(&mut self) -> Result<usize, ParseError> {
        let at = self.cx.pos;
        let end = loop {
            self.skip_whitespace();
            let here = self.cx.pos;
            if here >= self.cx.source.len() {
                break Ok(here);
            }
            let r = match self.token_at(here, true) {
                Ok(r) => r,
                Err(e) => break Err(e),
            };
            if r.identity == self.types.sep_ || self.is_closer(r.identity) {
                break Ok(here);
            }
            self.cx.pos += r.matched;
            if self.is_opener(r.identity) {
                if let Err(e) = self.skip_bracket(r.identity) {
                    break Err(e);
                }
            }
        };
        self.cx.pos = at;
        end
    }

    fn at_end(&mut self) -> bool {
        self.skip_whitespace();
        if self.cx.feed.is_some() {
            return self.feed_index().is_none();
        }
        self.cx.pos >= self.cx.source.len()
    }

    /// The `#` token at the cursor, `(start, len)`, its text with it.
    fn prose_at(&mut self) -> Result<Option<(usize, usize)>, ParseError> {
        self.skip_whitespace();
        let source = self.cx.source;
        let start = self.cx.pos;
        if start >= source.len() {
            return Ok(None);
        }
        match self.token_at(start, false) {
            Ok(r) if r.identity == self.types.hash_ => Ok(Some((start, r.matched))),
            Err(e @ ParseError::Resolve(ResolveError::Unmatched { .. })) => Err(e),
            _ => Ok(None),
        }
    }

    fn skip_prose(&mut self) -> Result<(), ParseError> {
        while let Some((start, len)) = self.prose_at()? {
            self.cx.pos = start + len;
        }
        Ok(())
    }

    /// One body for one level (DESIGN ›A type body describes one level‹): its
    /// lines fill the type's slots, declare its values' fields, and declare
    /// its `static` members; every other line must be prose, since nothing runs a type body later.
    pub fn parse_type_body(&mut self, id: DyadPtr) -> Result<DyadPtr, ParseError> {
        let own_name = self.name_given(&[self.types.type_]);
        let own = self.own_type_node(own_name);
        let node = if own.is_null() { self.rt.store.alloc_leaf(id) } else { own };
        self.build_type_body(node, own_name)
    }

    /// The node the name `own_name` holds from now on, made before a line of the type's body is
    /// read, so the body names the type it builds: a type with no record yet, which the type takes
    /// once it is built (›Every name of a scope is seen from anywhere in it; written order counts
    /// in four cases only‹ [[R372]], ›An unknown spelling is a node of type `unknown_name`; `:=`
    /// makes the binding, and the node comes with the value‹ [[R251]]). Null where no name holds
    /// the type, or where its name holds a node already.
    fn own_type_node(&mut self, own_name: OwnName) -> DyadPtr {
        if own_name.is_none() {
            return std::ptr::null_mut();
        }
        if own_name.binding == self.held_own_name().binding {
            if !self.cx.held_own.1.is_null() {
                return std::ptr::null_mut();
            }
            let node = self.rt.store.alloc_leaf(self.types.type_);
            self.cx.held_own = (own_name.binding, node);
            return node;
        }
        // SAFETY: a name given is the binding `:=` is filling, live for the whole drive.
        if !unsafe { Binding::read(own_name.binding).building } {
            return std::ptr::null_mut();
        }
        let node = self.rt.store.alloc_leaf(self.types.type_);
        // SAFETY: as above.
        unsafe { self.cx.scopes.publish(own_name.binding, node) };
        node
    }

    /// The node [`Self::own_type_node`] gave the name `own_name`, the one type node the binding
    /// `:=` is still filling holds; null where it gave none. A held build's name is no binding
    /// `:=` fills: it may hold the type of its frame bytes, `type` itself, which a type built now
    /// must never take the place of.
    ///
    /// # Safety
    /// `own_name`'s binding must be a binding dyad, as a name given is.
    unsafe fn own_type_given(&self, own_name: OwnName) -> DyadPtr {
        if own_name.binding == self.cx.held_own.0 {
            return self.cx.held_own.1;
        }
        if !self.cx.scopes.filling().is_some_and(|(binding, _)| binding == own_name.binding) {
            return std::ptr::null_mut();
        }
        let node = Binding::read(own_name.binding).dyad;
        if !node.is_null() && dyad::ty(node) == self.types.type_ {
            node
        } else {
            std::ptr::null_mut()
        }
    }

    /// Runs the lines of the open type body parsed and not yet run; a failure among them is the
    /// body's.
    pub(super) fn drain_body(&mut self) -> Result<(), ParseError> {
        self.drain().map(|_| ()).map_err(|e| match e {
            ParseError::Run(r) => {
                ParseError::TypeBodyFailed(Box::new(crate::report::run_message(&r)))
            }
            other => other,
        })
    }

    /// Builds the type body at the cursor into `self_type`, a type node with no record yet, for
    /// `own_name`, none where no name holds the type.
    fn build_type_body(
        &mut self,
        self_type: DyadPtr,
        own_name: OwnName,
    ) -> Result<DyadPtr, ParseError> {
        self.expect_open()?;
        let opened_at = self.cx.pos;
        let read = match self.read_type_body(self_type, own_name)? {
            BodyRead::Lines(read) => *read,
            BodyRead::Found(kept) => return Ok(kept),
        };
        let ReadBody { ref def, ref fields, ref bindings, field_scope, .. } = read;
        self.expect_close()?;
        use crate::identities::{meta, type_mod};
        let (node, null) = (def.self_type, std::ptr::null_mut());
        // SAFETY: `node` was minted at the open with no record, and nothing reads one until now;
        // `def` was just closed over these fields and their names, and no value is laid out yet.
        let (contents, keys) = unsafe {
            let mut lines = self.body_lines(&def.lines).map_err(ParseError::Run)?.fields;
            let extent = self.give_offsets(&mut lines).map_err(|e| self.fail_at(opened_at, e))?;
            let record = type_mod::empty_record(self.rt.store, self.types, null, meta::UNBUILT);
            dyad::set_head(node, record.cast());
            self.fill_type(node, def.scope, field_scope, node, &lines)?;
            meta::keep_whole_extent(node, extent);
            let written = self.written_at(opened_at - 1);
            self.type_contents(def, fields, bindings, written)
        };
        #[cfg(test)]
        {
            self.cx.built_contents = contents.clone();
        }
        self.fill_slots(node, def)?;
        // SAFETY: `node`'s slots are installed, and no value of it is laid out yet.
        unsafe { crate::identities::read::keep_place_extent(self.types, node) };
        self.build_functions(node, read)?;
        // A body that is never shared, as type_mint.logos's own, asks nothing of `type_mint`.
        if !keys {
            return Ok(node);
        }
        // The seed's key starts at its own constructor, not at `type`, which identities/type.logos
        // writes in place (›Every type is minted by its contents through `type_mints`; the place a
        // `type ( … )` is written gives it its identity‹ [[R383]]).
        // SAFETY: the key's nodes are types, gates and functions of the body just built, and the
        // held node it is written in.
        unsafe {
            let types = self.types;
            let (place, kept) =
                type_mint::find(self.rt.store, types, types.conv_seed_parse, &contents)
                    .map_err(|e| self.fail_at(opened_at - 1, ParseError::Run(e)))?;
            let mint = match kept {
                Some(mint) => mint,
                None => {
                    let mint = self.mint_of(node, !own_name.is_none());
                    type_mint::keep(self.rt.store, types, place, mint).map_err(ParseError::Run)?;
                    mint
                }
            };
            self.named_type(own_name, mint, node)
        }
    }

    /// Builds the functions of the type body `read` holds, whose type `node` is laid out: the ones
    /// its slots hold first, since a value of the type is read, written and freed through them, its
    /// `parse` after those, then the others in written order.
    ///
    /// # Errors
    /// The first failure of a body, at its place in it; `FieldsNeedFree` for a field that owns
    /// what it holds where no `free` line frees it; as [`Self::check_starts`].
    fn build_functions(&mut self, node: DyadPtr, read: ReadBody) -> Result<(), ParseError> {
        let ReadBody { mut def, fields, bindings, field_scope, waiting: mut order, .. } = read;
        def.block = (field_scope, fields);
        let slots: Vec<_> = def.slot_lines.iter().map(|line| line.built).collect();
        // SAFETY: `node` carries the record `fill_slots` filled, and is laid out.
        let parse = unsafe {
            self.lay_awaiting(def.self_type)?;
            crate::identities::meta::constructor_of(node)
        };
        let depth = self.cx.scopes.depth();
        self.cx.scopes.push(field_scope);
        self.cx.scopes.push(def.scope);
        self.cx.definitions.push(def);
        self.cx.open.push(OpenScope::default());
        order.sort_by_key(|f| (!slots.contains(f), *f == parse));
        let built = order.into_iter().try_for_each(|f| self.build_waiting(f));
        let mut body = self.cx.open.pop().expect("pushed above");
        let around = self.cx.open.last_mut().expect("a type body is read inside an open scope");
        around.stood.append(&mut body.take_stood());
        self.cx.definitions.pop();
        self.cx.scopes.truncate(depth);
        built?;
        // SAFETY: `node`'s record holds its fields; each field's binding is a binding dyad.
        unsafe {
            check_fields_free(self.types, node)?;
            self.check_starts(node, &bindings)
        }
    }

    /// Refuses the type `node`, whose fields the lines of `bindings` declare, where a new value
    /// of it would lose what one of them owns ([`crate::identities::start::over_an_owner`]), or
    /// each read of one would make what nothing frees
    /// ([`crate::identities::start::owned_by_a_node`]).
    ///
    /// # Errors
    /// `StartOverOwner`, at the line of the field written over it, or `DefaultUnfit`, at the line of
    /// that field.
    ///
    /// # Safety
    /// `node` must be a type node carrying its record, laid out.
    unsafe fn check_starts(
        &mut self,
        node: DyadPtr,
        bindings: &[DyadPtr],
    ) -> Result<(), ParseError> {
        use crate::identities::start;
        let lost = start::over_an_owner(&self.rt.store.starts, self.types, node);
        let refused = lost
            .map(|(under, over)| {
                let names = Box::new((Binding::spelling(under), Binding::spelling(over)));
                (over, ParseError::StartOverOwner(names))
            })
            .or_else(|| {
                let field = start::owned_by_a_node(self.types, node)?;
                let why = crate::parse::Unfit::EachRead(Binding::spelling(field));
                Some((field, ParseError::DefaultUnfit(Box::new(why))))
            });
        let mut line = None;
        for binding in bindings {
            let spot = self.field_spots.remove(binding);
            line = line.or(spot.filter(|_| refused.as_ref().is_some_and(|(at, _)| at == binding)));
        }
        let Some((_, error)) = refused else { return Ok(()) };
        Err(match line {
            Some(line) => self.fail_at_spot(&line, error),
            None => error,
        })
    }

    /// The lines of the type body whose `(` the cursor stands after, read up to its `)` into
    /// `self_type`, a type node with no record yet, for `own_name`, none where no name holds the
    /// type; the lines, comments apart, are the `dyads` of the type's own scope, its `body`. The
    /// fields' scope stands below that one, so the body's lines are read in the type's scope with
    /// its fields open around them. A held build whose key found its mint partway stops there,
    /// whichever parse reads the body.
    fn read_type_body(
        &mut self,
        self_type: DyadPtr,
        own_name: OwnName,
    ) -> Result<BodyRead, ParseError> {
        let opened_at = self.cx.pos - 1;
        let depth = self.cx.scopes.depth();
        let field_scope = self.open_scope();
        let scope = self.open_scope();
        self.cx.definitions.push(OpenType {
            scope,
            slot_lines: Vec::new(),
            lex_rank: None,
            run_body: std::ptr::null_mut(),
            this_param: std::ptr::null_mut(),
            in_parse: false,
            in_free: false,
            in_access: false,
            tape_param: std::ptr::null_mut(),
            stamps_at_run: false,
            stamped: std::ptr::null_mut(),
            moved_out: Vec::new(),
            block: (field_scope, Vec::new()),
            self_type,
            named: !own_name.is_none(),
            statics: Vec::new(),
            lines: Vec::new(),
        });
        // A `fn` literal on a slot's right side must not claim the enclosing
        // declaration's binding.
        let suppressed = self.take_pending_binding();
        // The body's declarations are pending until its close: a type is
        // comptime and its members are stored at the definition. Everything
        // before the body runs first, and a failure among its lines is the body's.
        let outer = self.drain();
        let functions = self.fn_order.len();
        self.cx.open.push(OpenScope::default());
        let saved_depth = std::mem::replace(&mut self.cx.runtime_depth, 0);
        let each_value = self.cx.each_value.take();
        let (mut fields, mut bindings) = (Vec::new(), Vec::new());
        let read = outer.and_then(|_| {
            self.field_lines(FieldList::TypeBody, field_scope, &mut fields, &mut bindings)
        });
        let read = read.and_then(|()| self.drain_body());
        self.cx.runtime_depth = saved_depth;
        self.cx.each_value = each_value;
        let mut body = self.cx.open.pop().expect("pushed above");
        self.note_read_in(&body);
        // What the pass ran early in a line of the body that nothing runs ends with the line the
        // type stands in.
        let around = self.cx.open.last_mut().expect("a type body is read inside an open scope");
        around.stood.append(&mut body.take_stood());
        self.restore_pending_binding(suppressed);
        let def = self.cx.definitions.pop().expect("pushed above");
        while self.cx.scopes.depth() > depth {
            self.cx.scopes.pop();
        }
        let waiting = self.fn_order.split_off(functions);
        read?;
        if !body.exit.is_empty() {
            return Err(ParseError::DeferInTypeBody);
        }
        self.refuse_own_field(&def)?;
        if let (true, mint_key::PlaceKey::Found(_, kept)) =
            (self.cx.definitions.is_empty() && !cfg!(test), &self.cx.place_key)
        {
            let kept = *kept;
            self.cx.pos = opened_at;
            self.body_text_extent()?;
            return Ok(BodyRead::Found(kept));
        }
        // SAFETY: `scope` is the scope node opened above.
        unsafe {
            let array = self.types.array_;
            crate::identities::scope::set_dyads(self.rt.store, array, scope, &def.lines);
        }
        let read = ReadBody { def, fields, bindings, field_scope, waiting, named: false };
        Ok(BodyRead::Lines(Box::new(read)))
    }

    /// Refuses the first field of the body read into `def` that holds a value of the body's own
    /// type, whose layout would contain itself, unless a value of the type travels as its address,
    /// which a field holds whatever the type's size.
    ///
    /// # Errors
    /// `FieldOfOwnType`, at the field's line.
    fn refuse_own_field(&mut self, def: &OpenType) -> Result<(), ParseError> {
        let declares = |kind: SlotKind| {
            // SAFETY: a slot line's binding is a binding dyad of the body.
            def.slot_lines
                .iter()
                .any(|l| unsafe { Binding::spelling(l.binding) } == kind.spelling())
        };
        let by_address =
            !declares(SlotKind::Run) && (declares(SlotKind::Free) || declares(SlotKind::Parse));
        let own = self.awaiting.get(&def.self_type).into_iter().flatten().find_map(|a| match a {
            Awaiting::Field(field, spot) => Some((*field, spot.clone())),
            _ => None,
        });
        match own {
            Some((field, spot)) if !by_address => {
                // SAFETY: `field` is the binding its line declared.
                let field = unsafe { Binding::spelling(field) };
                Err(self.fail_at_spot(&spot, ParseError::FieldOfOwnType(field)))
            }
            _ => Ok(()),
        }
    }

    /// What the slot lines of the body read into `def` fill in the record of `node`, the type made
    /// of that body, and the rank its `lex_rank` line gives the name it is declared as. Its
    /// `static` members are the ones [`Self::built_declares`] asks from then on.
    ///
    /// # Errors
    /// `SlotFnElsewhere`, `SlotCall` or `RunArrow` for a slot the seed cannot call;
    /// `LexRankNeedsName`.
    fn fill_slots(&mut self, node: DyadPtr, def: &OpenType) -> Result<(), ParseError> {
        use crate::identities::meta;
        self.cx.built_statics.clone_from(&def.statics);
        if let Some(rank) = def.lex_rank {
            // The rank is the name's, not the type's: it goes on the binding of
            // the declaration this body is the value of.
            let Some((binding, _)) = self.cx.scopes.filling() else {
                return Err(ParseError::LexRankNeedsName);
            };
            // SAFETY: `binding` is a binding dyad `:=` minted before driving its value, live for the whole drive.
            unsafe { Binding::set_lex_rank(binding, rank) };
        }
        let mut instances_free = std::ptr::null_mut();
        for &line in &def.slot_lines {
            // SAFETY: `node`'s record holds the body and its fields; a slot line's binding is a
            // binding dyad of the body, its value built by `fn` or landed by `slot_value`.
            let kind = unsafe { self.check_slot(node, line) }?;
            // SAFETY: `node` was just built; nothing has read its slots.
            unsafe {
                match kind {
                    SlotKind::Parse => meta::install_constructor(node, line.built),
                    // `def.run_body` is the body the `run` line held.
                    SlotKind::Run => meta::install_run_body(node, def.run_body),
                    SlotKind::Free => instances_free = line.built,
                    SlotKind::ParseRank => {
                        let f64_ = self.types.numtypes[crate::identities::NumType::F64 as usize];
                        let bits =
                            crate::identities::tape::constant_value(self.types, line.built, f64_)
                                .map_err(ParseError::Run)?;
                        meta::keep_rank(node, f64::from_bits(bits as u64), meta::assoc_of(node));
                    }
                    SlotKind::Associativity => {
                        let side = if line.built == self.types.right_ {
                            Assoc::Right
                        } else {
                            Assoc::Left
                        };
                        meta::keep_rank(node, meta::parse_rank_of(node), side);
                    }
                    // A field read from outside asks the type's static members for these.
                    SlotKind::Read | SlotKind::Write => {}
                }
            }
        }
        if !instances_free.is_null() {
            // SAFETY: `node` was just built with a record layout; the free is the `free` line's fn.
            unsafe { meta::install_instances_free(node, instances_free) };
        }
        Ok(())
    }

    /// `(`'s constructor where the bracket stands right after `type`: its lines read as `type`'s
    /// own body, not as a block (›A `tape[k]` read past the lexed frontier lexes on demand for
    /// every constructor‹ [[R231]]), and the type's own scope placed, which holds its lines
    /// in written order for the parse that reads them. The type a stamp of `type` makes over that
    /// scope takes the fields and the slots read here as its parse ends ([`Self::fill_type`]).
    pub(super) fn construct_type_body(
        &mut self,
        _open: DyadPtr,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        let own_name = match tape.at(0).copied() {
            Some(open) => self.name_given_to(&[self.types.type_], open.start),
            None => OwnName::NONE,
        };
        let own = self.own_type_node(own_name);
        let self_type =
            if own.is_null() { self.rt.store.alloc_leaf(self.types.type_) } else { own };
        let mut read = match self.read_type_body(self_type, own_name)? {
            BodyRead::Lines(read) => *read,
            // `type` passes a found mint through as it does any type.
            BodyRead::Found(kept) => {
                self.place_type_value(tape, kept);
                return Ok(Constructed::Placed);
            }
        };
        read.named = !own.is_null();
        self.expect_close()?;
        let scope = read.def.scope;
        tape.place_bracket(scope);
        self.handed_bodies.insert(scope, read);
        Ok(Constructed::Placed)
    }

    /// The name that gives the type being read here its identity: the name of the declaration
    /// whose whole right side up to the cursor, after the gate words that gate the value and the
    /// `type`s that give what their right side builds, names `formers` in order, whatever
    /// spelling names each (`type`, `.type`, an alias), the identity being what decides; none
    /// where no declaration holds it so (›Every type is minted by its contents through
    /// `type_mint`; the name that holds a `type ( … )` gives it its identity‹ [[R383]]). The
    /// cursor stays.
    fn name_given(&mut self, formers: &[DyadPtr]) -> OwnName {
        self.name_given_to(formers, self.cx.pos)
    }

    /// As [`Self::name_given`], over the right side up to `end` in the text read now.
    fn name_given_to(&mut self, formers: &[DyadPtr], end: usize) -> OwnName {
        if end == 0 {
            return self.held_own_name();
        }
        let Some((binding, at)) = self.cx.scopes.filling() else { return OwnName::NONE };
        let cursor = self.cx.pos;
        let mut named = Vec::new();
        let mut pos = at;
        while let Some(gap) =
            self.cx.source.get(pos..end).and_then(|t| t.find(|c: char| !c.is_whitespace()))
        {
            pos += gap;
            match self.token_at(pos, false) {
                Ok(r) if r.matched > 0 && pos + r.matched <= end => {
                    named.push(self.stands_for(r.binding, r.identity));
                    pos += r.matched;
                }
                _ => {
                    self.cx.pos = cursor;
                    return OwnName::NONE;
                }
            }
        }
        self.cx.pos = cursor;
        let words: Vec<DyadPtr> =
            named.into_iter().skip_while(|&id| self.is_gate_word(id)).collect();
        // `type T` gives `T` itself, so the name that holds it holds what `T` builds (›The ground
        // is one identity, spelled `type`; `logos` is a language‹ [[R134]]).
        let names_formers = words.len().checked_sub(formers.len()).is_some_and(|lead| {
            words[lead..] == *formers && words[..lead].iter().all(|&id| id == self.types.type_)
        });
        if !names_formers {
            return OwnName::NONE;
        }
        OwnName { binding, written: self.written_at(at) }
    }

    /// The place the byte `at` of the text read now is written: the held node the text is, one
    /// for every build of it, and `at` in it; none for a text built where it is read.
    pub(super) fn written_at(&self, at: usize) -> Option<(DyadPtr, usize)> {
        (!self.cx.held.is_null()).then_some((self.cx.held, at))
    }

    /// The mint `type_mint` keeps for the type just built at `node`: `node` itself where no
    /// name holds it, and where one does a dyad of its own over the same record, so a type no
    /// name holds is never the name's.
    ///
    /// # Safety
    /// `node` must be a type node carrying its record.
    unsafe fn mint_of(&mut self, node: DyadPtr, named: bool) -> DyadPtr {
        if !named {
            return node;
        }
        self.rt.store.alloc_head(self.types.type_, dyad::head(node))
    }

    /// What a formed type gives where its contents are the mint `mint`: the mint, or for the
    /// name that holds it the name's own dyad over the mint's record, which a value's type word
    /// then points at. A written name has one dyad per mint, which `type_mint` keeps under where
    /// the name is written, so a body that runs again finds it again; the first build makes it,
    /// of `node` where the builder has a dyad for the name already (›Every type is minted by its
    /// contents through `type_mint`; the name that holds a `type ( … )` gives it its identity‹
    /// [[R383]]).
    ///
    /// # Safety
    /// `mint` must be a type node carrying a record, `own_name`'s binding a binding dyad, and
    /// `node` null or a type node of the mint's contents.
    unsafe fn named_type(
        &mut self,
        own_name: OwnName,
        mint: DyadPtr,
        node: DyadPtr,
    ) -> Result<DyadPtr, ParseError> {
        if own_name.is_none() {
            return Ok(mint);
        }
        let types = self.types;
        // A held body makes its names' bindings again at each build, so a name written in one is
        // found by the held node and the place in its text.
        let (former, key) = match own_name.written {
            Some((held, at)) => (held, vec![KeyPart::Word(at as u64), KeyPart::Node(mint)]),
            None => (own_name.binding, vec![KeyPart::Node(mint)]),
        };
        let (place, kept) =
            type_mint::find(self.rt.store, types, former, &key).map_err(ParseError::Run)?;
        if let Some(named) = kept {
            return Ok(named);
        }
        let record = dyad::head(mint);
        let named = if node.is_null() {
            self.rt.store.alloc_head(types.type_, record)
        } else {
            dyad::set_head(node, record);
            node
        };
        type_mint::keep(self.rt.store, types, place, named).map_err(ParseError::Run)?;
        Ok(named)
    }

    /// [`crate::identities::type_mint::NAMED`] for the line a Logos parse builds in `cell`: the
    /// name that holds it is [`Self::line_own_name`]. The line's node is never the name's dyad:
    /// it may be any node the parse put in the cell; the name's dyad is the node the name was
    /// given before the body was read, where it was given one.
    ///
    /// # Safety
    /// `found` must be a type node carrying a record.
    pub(super) unsafe fn named_line_type(
        &mut self,
        found: DyadPtr,
        cell: Cell,
    ) -> Result<DyadPtr, ParseError> {
        let own_name = self.line_own_name(cell);
        let own = self.own_type_given(own_name);
        self.named_type(own_name, found, own)
    }

    /// The node the name that holds the line in `cell` holds, which takes each type a stamp
    /// `tape[k].type = type` makes for that line: the one made before the body right of the cell
    /// is read ([`Self::own_type_node`]), from the second stamp on the same one; null where no
    /// name holds the line.
    pub(super) fn line_own_type(&mut self, cell: Cell) -> DyadPtr {
        let own_name = self.line_own_name(cell);
        let made = self.own_type_node(own_name);
        if !made.is_null() || own_name.is_none() {
            return made;
        }
        // SAFETY: a name given is the binding `:=` is filling, live for the whole drive.
        unsafe { self.own_type_given(own_name) }
    }

    /// The name that holds the line a Logos parse builds in `cell`: the declaration whose right
    /// side up to the cell, after its gate words, is the cell's word alone.
    fn line_own_name(&mut self, cell: Cell) -> OwnName {
        let Some((start, end)) = cell.span_in(self.cx.source) else { return OwnName::NONE };
        if end == 0 {
            return self.held_own_name();
        }
        let Ok(word) = self.token_at(start, false) else { return OwnName::NONE };
        let former = self.stands_for(word.binding, word.identity);
        self.name_given_to(&[former], end)
    }

    /// The name that holds the `type (…)` whose bracket starts the text read now: in a held body,
    /// the name its declaration gave it where it is written, since its former and its declaration
    /// stand before the text; none elsewhere.
    fn held_own_name(&self) -> OwnName {
        if self.cx.held.is_null() {
            return OwnName::NONE;
        }
        // SAFETY: a parse's held node is a held type node from the store.
        let binding = unsafe { crate::identities::held_type::parts(self.cx.held).name };
        OwnName { binding, written: None }
    }

    /// The contents of the `type ( … )` body just built, as its key in `type_mint` after the
    /// former: [`Self::contents`], and, where a body is written in it, a slot's or a function's,
    /// the place the `type ( … )` itself is written, since a body is the same only where it is
    /// written. With it, whether those contents key a mint: not for a type that is never found by
    /// them, one that holds a writable `static`, a value with no key (a float, a record, a
    /// pointer, a text), or a body while it is built where it is read, which happens once
    /// (›Every type is minted by its contents through `type_mint`; the name that holds a
    /// `type ( … )` gives it its identity‹ [[R383]]).
    ///
    /// # Safety
    /// `def` must be the definition `parse_type_body` just closed, `fields` and `bindings` its
    /// fields, laid out, and their names.
    unsafe fn type_contents(
        &self,
        def: &OpenType,
        fields: &[DyadPtr],
        bindings: &[DyadPtr],
        written: Option<(DyadPtr, usize)>,
    ) -> (Vec<KeyPart>, bool) {
        let Contents { mut key, shared, written_here, .. } = self.contents(def, fields, bindings);
        let mut keys = shared;
        if written_here {
            match written {
                Some((held, at)) => {
                    key.push(KeyPart::Node(held));
                    key.push(KeyPart::Word(at as u64));
                }
                None => keys = false,
            }
        }
        (key, keys)
    }

    /// What `def`'s body has built, as a key: each field's spelling, its type with its attributes,
    /// its byte among them once the fields are laid out, and its whole default; each `static`
    /// member's spelling and gates with the type it holds, the whole value it holds, or the
    /// function it holds, one written in the body by its parameters' and result's types. A value
    /// with no key is described by its type.
    ///
    /// # Safety
    /// `fields` must be fields `def`'s body has built and `bindings` their names; its statics
    /// must be binding dyads of the body.
    pub(super) unsafe fn contents(
        &self,
        def: &OpenType,
        fields: &[DyadPtr],
        bindings: &[DyadPtr],
    ) -> Contents {
        use crate::identities::read::{place_layout, Read};
        use crate::identities::{hole, numtype};
        let types = self.types;
        let mut c = Contents { key: Vec::new(), exact: true, shared: true, written_here: false };
        let gates = |binding: DyadPtr| {
            use crate::identities::gate::{set_of, word_of_name};
            // SAFETY: `binding` is a binding dyad of the body.
            unsafe { set_of(word_of_name(types, binding)) }.into_iter().map(KeyPart::Node)
        };
        // SAFETY: `ty` is a type node and `at` a place of it.
        let whole = |ty: DyadPtr, at: *const u8, c: &mut Contents, by_bits: bool| match unsafe {
            place_layout(types, ty)
        } {
            Some((Read::Scalar(nt), _)) => {
                c.shared &= by_bits || !nt.is_float();
                // SAFETY: as above.
                let word = unsafe { numtype::read_scalar_nt(nt, at) };
                c.key.push(KeyPart::Word(word as u64));
            }
            // A rational is kept reduced, so equal numbers have equal parts.
            Some((Read::Rational, _)) => {
                // SAFETY: as above; a rational place is sixteen bytes.
                let (num, den) = unsafe { crate::identities::rational::read_at(at) };
                c.key.push(KeyPart::Word(num as u64));
                c.key.push(KeyPart::Word(den as u64));
            }
            _ => {
                c.no_key();
                c.key.push(KeyPart::Node(ty));
            }
        };
        // SAFETY: `ty` is a type node of the body, or null.
        let typed = |ty: DyadPtr, c: &mut Contents| unsafe {
            push_type(types, ty, def.self_type, &mut c.key);
        };
        for (&field, &binding) in fields.iter().zip(bindings) {
            let ty = hole::type_in(field);
            c.key.push(KeyPart::Name(Binding::spelling(binding)));
            typed(hole::gated_type_in(field), &mut c);
            let default = hole::default_in(field);
            if default.is_null() {
                continue;
            }
            if dyad::ty(default) == ty {
                whole(ty, dyad::value(default), &mut c, false);
            } else {
                // Code that makes the value has no key.
                c.no_key();
                c.key.push(KeyPart::Node(ty));
            }
        }
        for &binding in &def.statics {
            c.shared &= !crate::identities::gate::name_has(types, binding, types.mut_);
            c.key.push(KeyPart::Name(Binding::spelling(binding)));
            c.key.extend(gates(binding));
            // A member still unwritten holds no value to tell it by.
            if Binding::read(binding).unread {
                c.no_key();
                continue;
            }
            let held = types.through(Binding::read(binding).names(binding));
            if types.is_storage(held) {
                let ty = types.type_of(held);
                c.key.push(KeyPart::Node(ty));
                // A rank or a side is told by its bits.
                let rank = matches!(
                    SlotKind::named(&Binding::spelling(binding)),
                    Some(SlotKind::ParseRank | SlotKind::Associativity)
                );
                match self.rt.place_addr(held) {
                    Some(at) => whole(ty, at, &mut c, rank),
                    None => c.no_key(),
                }
            } else if crate::identities::meta::is_function(held) {
                c.key.push(KeyPart::Node(types.fn_type));
                if self.written_in(held, def) {
                    c.written_here = true;
                    let parts = dyad::value(held) as *const DyadPtr;
                    let input = *parts.add(FN_INPUT);
                    let params = crate::identities::array::items(
                        crate::identities::meta::record_fields_of(input),
                    );
                    for &param in params {
                        typed(hole::type_in(param), &mut c);
                    }
                    typed(*parts.add(FN_OUTPUT), &mut c);
                } else {
                    c.key.push(KeyPart::Node(held));
                }
            } else if crate::identities::is_type_value(types, held) {
                c.key.push(KeyPart::Node(types.type_));
                typed(held, &mut c);
            } else if dyad::ty(held) == types.rational {
                c.key.push(KeyPart::Node(types.rational));
                whole(types.rational, dyad::value(held), &mut c, false);
            } else {
                c.no_key();
                c.key.push(KeyPart::Node(dyad::ty(held)));
            }
        }
        if c.key.iter().any(|part| matches!(part, KeyPart::Node(node) if node.is_null())) {
            c.no_key();
        }
        c
    }

    /// The place `type_mint.contents_key(at, b)` gives for `body`, the scope a Logos parse is
    /// handed or, for a bracket of one line, that line: its contents from the place `at`, as
    /// [`Self::contents`] reads a body the seed builds, past its comments, each `static` line a
    /// member and every other line a field as it stands, its byte among its attributes where the
    /// parse has written one ([`Self::body_lines`]), so equal contents from one `at` reach one
    /// place. The seed's own `type ( … )` walks the same contents from its own
    /// first step, its constructor, so neither finds a type the other built; both are keyed by
    /// [`Self::type_contents`], so a body written in them is keyed by `written`, the place the
    /// bracket is written. Contents that find
    /// no mint, among them a writable `static`, a float and a body written in them built where it
    /// is read, reach a place no other reach finds (›Every type is minted by its contents through
    /// `type_mints`; the place a `type ( … )` is written gives it its identity‹ [[R383]]);
    /// stand-in for #668.
    ///
    /// # Errors
    /// `NotAScope` where `body` is neither a scope nor a declaration.
    ///
    /// # Safety
    /// `at` must be a place `type_mint` gave, and `body` a dyad from the store.
    pub(super) unsafe fn body_key(
        &mut self,
        at: u64,
        body: DyadPtr,
        written: Option<(DyadPtr, usize)>,
    ) -> Result<u64, crate::run::RunError> {
        use crate::identities::hole;
        let types = self.types;
        let lines = if dyad::ty(body) == types.scope {
            crate::identities::scope::exprs_of(body).unwrap_or(&[]).to_vec()
        } else if dyad::ty(body) == types.declare_ {
            vec![body]
        } else {
            return Err(crate::run::RunError::NotAScope(body));
        };
        let own =
            self.handed_bodies.get(&body).map_or(std::ptr::null_mut(), |read| read.def.self_type);
        let mut def = OpenType::kept(body, Vec::new(), own);
        let BodyLines { statics, fields, declares } = self.body_lines(&lines)?;
        def.statics = statics;
        let bindings: Vec<DyadPtr> = fields.iter().map(|f| f.name()).collect();
        let holes: Vec<DyadPtr> = fields
            .iter()
            .map(|f| hole::build(self.rt.store, types.unknown, f.ty, f.default))
            .collect();
        let key = match self.type_contents(&def, &holes, &bindings, written) {
            (key, true) if declares => key,
            _ => vec![KeyPart::Node(self.rt.store.alloc_leaf(types.type_))],
        };
        type_mint::walk(self.rt.store, types, at, &key)
    }

    /// The new type a Logos parse's `tape[0].type = type` stamps over the bracket `body`: a type with
    /// nothing in it, not built until that parse ends ([`Self::settle_type`]). Over a bracket right
    /// after `type` no name holds, it is the node the bracket's own lines name their type by.
    ///
    /// # Errors
    /// `BodyInBraces` for a `{ … }` (›Brackets divide by role‹ [[R204]]).
    ///
    /// # Safety
    /// `body` must be a scope from the store.
    pub(super) unsafe fn empty_type(&mut self, body: DyadPtr) -> Result<DyadPtr, ParseError> {
        use crate::identities::{meta, scope, type_mod};
        if !scope::kept_by(body).is_null() {
            return Err(ParseError::BodyInBraces);
        }
        let none = std::ptr::null_mut();
        let record = type_mod::empty_record(self.rt.store, self.types, none, meta::UNBUILT);
        let (node, named) = match self.handed_bodies.get(&body) {
            Some(read) => (read.def.self_type, read.named),
            None => (self.rt.store.alloc_leaf(self.types.type_), false),
        };
        dyad::set_head(node, record.cast());
        Ok(self.mint_of(node, named))
    }

    /// The type a Logos parse stamped, `fresh`, made of what that parse wrote, now that it has
    /// ended: its fields, slots and `static` members from the lines of the `body` it wrote, and the
    /// `size_bytes` and `align_bytes` it wrote (›A type keeps its fields in its `body`, the scope it
    /// was written with, in written order, and no list beside it …‹ [[R392]]). A type stamped over
    /// no bracket has no fields, and keeps what its parse leaves unwritten. A refusal that names no
    /// line of the body stands at the parser's position, which the caller puts at the parse's word.
    ///
    /// # Errors
    /// As [`Self::fill_type`] and [`Self::lay_out`].
    ///
    /// # Safety
    /// `fresh` must be what the runtime kept of the new node of a parse that has ended.
    pub(super) unsafe fn settle_type(
        &mut self,
        fresh: crate::run::Fresh,
    ) -> Result<(), ParseError> {
        use crate::identities::{meta, scope};
        let (ty, written) = (fresh.node, fresh.written);
        if !fresh.stamped || dyad::ty(ty) != self.types.type_ {
            return Ok(());
        }
        if meta::built(ty) {
            let size_bytes = written.size_bytes.unwrap_or_else(|| meta::size_bytes_of(ty));
            let align = written.align_bytes.unwrap_or_else(|| meta::align_bytes_of(ty)) as usize;
            meta::keep_whole_extent(ty, meta::Extent { size_bytes, align });
            return Ok(());
        }
        let lines = scope::exprs_of(fresh.over).unwrap_or(&[]).to_vec();
        let fields = self.body_lines(&lines).map_err(ParseError::Run)?.fields;
        let read = match written.body {
            Some(_) => self.fill_stamped(ty, fresh.over, &lines, &fields)?,
            None => None,
        };
        self.lay_out(ty, &fields, written)?;
        read.map_or(Ok(()), |read| self.build_functions(ty, read))
    }

    /// Fills the record of `ty`, stamped with nothing in it, from its `body` ([`Self::fill_type`])
    /// and its slots. A bracket right after `type` was read as `type`'s own body
    /// ([`Self::construct_type_body`]), so its fields and slot lines are the ones read there. Any
    /// other bracket is a block: each field takes a hole and a binding of its own in a scope of its
    /// own, so the block's lines stay as written. Gives the body `type` read, whose functions wait
    /// for the layout ([`Self::build_functions`]).
    ///
    /// # Errors
    /// As [`Self::fill_slots`] for a bracket right after `type`. For a block: `SlotInBlock` for a
    /// line that declares a slot, which only a bracket right after `type` builds; `FieldsNeedFree`
    /// for a field that owns what it holds, which only a `free` frees.
    ///
    /// # Safety
    /// As [`Self::fill_type`], and `lines` must be the lines of `body`.
    unsafe fn fill_stamped(
        &mut self,
        ty: DyadPtr,
        body: DyadPtr,
        lines: &[DyadPtr],
        fields: &[LineField],
    ) -> Result<Option<ReadBody>, ParseError> {
        use crate::identities::declare;
        let types = self.types;
        if let Some(read) = self.handed_bodies.remove(&body) {
            let own = read.def.self_type;
            self.fill_type(ty, body, read.field_scope, own, fields)?;
            self.fill_slots(ty, &read.def)?;
            return Ok(Some(read));
        }
        for &line in lines.iter().filter(|&&line| dyad::ty(line) == types.declare_) {
            if let Some(kind) = SlotKind::named(&Binding::spelling(declare::binding_of(line))) {
                return Err(ParseError::SlotInBlock(kind));
            }
        }
        let field_scope = self.open_scope();
        self.cx.scopes.pop();
        self.fill_type(ty, body, field_scope, ty, fields)?;
        check_fields_free(types, ty)?;
        Ok(None)
    }

    /// Fills the record of `ty`, which has nothing in it, from its `body`: for each line in
    /// `fields`, which [`Self::body_lines`] took from it, a hole and a binding in `field_scope`, the
    /// line's own where it was declared there, at the byte the line gives it in a value of `own`,
    /// the node the body's lines name the type by.
    ///
    /// # Errors
    /// As [`Self::declare_field_name`] for a field declared in another scope.
    ///
    /// # Safety
    /// `ty` must be a type node carrying an empty record, `body` a scope from the store or null
    /// where the caller gives it after, and each field declared in `field_scope` the binding of a
    /// hole.
    unsafe fn fill_type(
        &mut self,
        ty: DyadPtr,
        body: DyadPtr,
        field_scope: DyadPtr,
        own: DyadPtr,
        fields: &[LineField],
    ) -> Result<(), ParseError> {
        use crate::identities::{array, gate, hole, meta};
        let types = self.types;
        self.cx.scopes.push(field_scope);
        let (mut holes, mut bindings) = (Vec::new(), Vec::new());
        let declared = fields.iter().try_for_each(|line| {
            let name = line.name();
            let binding = if Binding::read(name).scope == field_scope {
                hole::rewrite(Binding::read(name).dyad, line.ty, line.default);
                name
            } else {
                let field = hole::build(self.rt.store, types.unknown, line.ty, line.default);
                self.declare_field_name(&Binding::spelling(name), field, self.cx.pos)?
            };
            // A line no `offset` was written into is refused as the type is laid out.
            let byte = gate::start_of(types, line.ty).map_or(0, gate::Start::byte);
            Binding::set_field_offset(binding, own, byte as usize);
            holes.push(Binding::read(binding).dyad);
            bindings.push(binding);
            Ok(())
        });
        self.cx.scopes.pop();
        declared?;
        let holes = array::build(self.rt.store, types.array_, &holes);
        let bindings = array::build(self.rt.store, types.array_, &bindings);
        meta::fill_record(ty, field_scope, holes, bindings, body);
        Ok(())
    }

    /// Builds `native`, a type whose fields Rust declares: the lines of its body first, each with
    /// the byte its field is laid at, then its record from them ([`Self::fill_type`]). The record
    /// stays one no body defined ([`crate::identities::meta::defined`]).
    ///
    /// # Errors
    /// As [`Self::give_offsets`].
    ///
    /// # Safety
    /// `native` must be what `Cx::declare_fields` made, not yet built.
    pub(crate) unsafe fn build_native(
        &mut self,
        native: &crate::identities::type_mod::Native,
    ) -> Result<(), ParseError> {
        use crate::identities::{meta, scope};
        let (ty, null) = (native.ty, std::ptr::null_mut());
        let written = self.declared_lines(&native.bindings)?;
        let mut fields = self.body_lines(&written).map_err(ParseError::Run)?.fields;
        let extent = self.give_offsets(&mut fields)?;
        let body = scope::mint(self.rt.store, self.types.scope, null, 0, 0);
        self.write_body(ty, body, written)?;
        self.fill_type(ty, null, native.scope, ty, &fields)?;
        meta::give_body(ty, body);
        meta::keep_whole_extent(ty, extent);
        Ok(())
    }

    /// Lays `ty` out as its parse wrote it: each field at the byte its line in `fields` holds, and
    /// the `size_bytes` and `align_bytes` in `written`. Nothing else lays the type out, so a value's
    /// bytes are held to end inside the size written.
    ///
    /// # Errors
    /// `TypeFieldsUnwritten` where the parse left its `body`, a byte or a size unwritten;
    /// `TypeTooSmall` where a place of the size written holds no whole value; otherwise as
    /// [`field_width`] and [`field_end`].
    ///
    /// # Safety
    /// `ty` must be a type node, filled from `fields` where `written` holds its `body`.
    unsafe fn lay_out(
        &mut self,
        ty: DyadPtr,
        fields: &[LineField],
        written: crate::identities::meta::WrittenFields,
    ) -> Result<(), ParseError> {
        use crate::identities::{array, gate, hole, meta, read};
        let types = self.types;
        let starts: Vec<_> = fields.iter().map(|f| gate::start_of(types, f.ty)).collect();
        let (Some(_), Some(size_bytes), Some(align), true) = (
            written.body,
            written.size_bytes,
            written.align_bytes,
            starts.iter().all(Option::is_some),
        ) else {
            let mut left = Vec::new();
            if written.body.is_none() {
                left.push("`body`".to_string());
            }
            for (field, _) in fields.iter().zip(&starts).filter(|(_, start)| start.is_none()) {
                left.push(format!("the `offset N` of `{}`", Binding::spelling(field.name())));
            }
            if written.size_bytes.is_none() {
                left.push("`size_bytes`".to_string());
            }
            if written.align_bytes.is_none() {
                left.push("`align_bytes`".to_string());
            }
            return Err(ParseError::TypeFieldsUnwritten(left));
        };
        // Where a value travels as its address, its fields do not decide the size written, so one of
        // them may be of the type itself (›`.size_bytes` is a `u64`, and `.align_bytes` is a field
        // beside it‹ [[R282]]).
        let own = read::travels_by_address(types, ty).then_some(size_bytes);
        let bindings = array::items(meta::record_field_bindings_of(ty)).to_vec();
        let mut end = 0;
        for (binding, start) in bindings.into_iter().zip(starts.into_iter().flatten()) {
            let t = hole::type_in(Binding::read(binding).dyad);
            let width = match own {
                Some(width)
                    if read::type_under(types, t).is_some_and(|t| dyad::shares_record(t, ty)) =>
                {
                    width
                }
                _ => field_width(types, t)?,
            };
            end = end.max(field_end(start.byte(), width)?);
        }
        meta::keep_block_bytes(ty, end as u64);
        let by_address = read::holds_address(types, ty);
        let needs = if by_address { meta::NODE_ADDRESS.size_bytes } else { end as u64 };
        if size_bytes < needs {
            let small = crate::parse::error::TooSmall { written: size_bytes, needs };
            return Err(ParseError::TypeTooSmall(Box::new(small)));
        }
        meta::keep_extent(ty, meta::Extent { size_bytes, align: align as usize });
        if !by_address {
            meta::keep_block_bytes(ty, size_bytes);
        }
        Ok(())
    }

    /// What `lines`, the lines of a body a Logos parse is handed, declare, past its comments, each
    /// field read from its line alone: `name := T ?`, `name := T` or `size := u64 0`, the
    /// [`Self::field_default`] written there its default, under the marks the line wrote and those the
    /// parse gave it since, its `offset N` among them (›Inside a type body, where a field starts is
    /// its `offset N` relation, counted in bits: `a := offset 8 mut i32`‹ [[R385]]). A line whose
    /// value [`Self::field_default`] refuses, or of which the pass has run a part, declares no field.
    ///
    /// # Errors
    /// The run error of a mint.
    ///
    /// # Safety
    /// `lines` must be dyads from the store.
    unsafe fn body_lines(&mut self, lines: &[DyadPtr]) -> Result<BodyLines, crate::run::RunError> {
        use crate::identities::{binding, declare, gate, hole, numtype};
        use crate::identities::{type_identity_of, type_value};
        let types = self.types;
        let mut read = BodyLines { statics: Vec::new(), fields: Vec::new(), declares: true };
        for &line in lines {
            if numtype::is_comment_type(dyad::ty(line)) {
                continue;
            }
            if dyad::ty(line) != types.declare_ {
                read.declares = false;
                continue;
            }
            let name = declare::binding_of(line);
            if gate::name_has(types, name, types.static_) {
                read.statics.push(name);
                continue;
            }
            let rhs = binding::through(types, declare::rhs_of(line));
            let marks = gate::value_parts(rhs).map(|(_, marks)| marks);
            let value = types.through(rhs);
            let (ty, default) = if hole::is_hole(types.unknown, value) {
                let (under, own) = gate::parts(hole::gated_type_in(value));
                let marks = match marks {
                    Some(marks) => gate::union(self.rt.store, types, marks, own)?,
                    None => own,
                };
                (gate::gated(self.rt.store, types, marks, under)?, std::ptr::null_mut())
            } else if let (None, false, Some(ty)) =
                (&marks, type_value::is_row(types, rhs), type_identity_of(types, rhs))
            {
                (ty, std::ptr::null_mut())
            } else {
                if self.read_now.contains(&line) {
                    read.declares = false;
                    continue;
                }
                match self.field_default(value) {
                    Ok((ty, default)) => {
                        let marks = marks.unwrap_or(gate::Gates::NONE);
                        (gate::gated(self.rt.store, types, marks, ty)?, default)
                    }
                    Err(ParseError::Run(e)) => return Err(e),
                    Err(_) => {
                        read.declares = false;
                        continue;
                    }
                }
            };
            read.fields.push(LineField { line, ty, default });
        }
        Ok(read)
    }

    /// The constructor of `former`, the word for `type` at the center, with its body right of it,
    /// in a body that runs later ([`Self::construct_held_type`]).
    pub(super) fn hold_type(
        &mut self,
        former: DyadPtr,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        let body = self.own_bracket(tape).expect("the driver chose it for a body right of it");
        let node = self.read_own_bracket(tape, body, |p| {
            let own_name = p.name_given(&[former]);
            p.hold_type_body(former, own_name.binding)
        })?;
        self.place_type_value(tape, node);
        Ok(Constructed::Placed)
    }

    /// A `type (…)` in a body that runs later reads that run's values, so its body is lexed now,
    /// from its bracket, and built each time it runs by the parse of `former` its line holds
    /// (›Deferral is authored, and unfinished work is visible‹ [[R298]]), for `own_name`, the name
    /// its declaration gives the type, or null.
    fn hold_type_body(
        &mut self,
        former: DyadPtr,
        own_name: DyadPtr,
    ) -> Result<DyadPtr, ParseError> {
        let types = self.types;
        let (start, len) = self.body_text_extent()?;
        let from = start - 1;
        let source = self.cx.source;
        let text = crate::identities::string::build_text(
            self.rt.store,
            types.string_,
            &source.as_bytes()[from..start + len + 1],
        );
        // SAFETY: `text` is the string node just built; its bytes live for the store.
        let held = unsafe { crate::identities::string::text(text) };
        let held = std::str::from_utf8(held).expect("copied from the source text");
        let mut fragment =
            lex::lex_held(&self.cx.scopes, self.trie, self.rt.store, types, held, (0, &[]))
                .map_err(ParseError::Resolve)?;
        fragment.origin = Some(self.origin_at(from));
        // What its construction reads and does is known only once it is built where it runs.
        let deeds = self.cx.lists.deeds();
        self.note_unseen();
        let cells = self.hold_type_line(fragment);
        let scope = self.cx.scopes.current().unwrap_or(std::ptr::null_mut());
        let frames: Vec<DyadPtr> = self.cx.frames.iter().map(|f| f.frame).collect();
        let node = crate::identities::held_type::build(
            self.rt.store,
            types,
            text,
            cells,
            scope,
            &frames,
            own_name,
            former,
        );
        self.cx.lists.done_by(deeds, node);
        Ok(node)
    }

    /// The held `type (…)` `node` now, inside the run that reached it: the mint its key finds, or
    /// its former and its bracket constructed as one line over the scopes open where it was
    /// written, by the parse its line holds, its reads of that function's names reading this
    /// call's frame. Everything the pass had open is set aside and restored.
    ///
    /// # Safety
    /// `node` must be a held type node from the store; the call it was written
    /// in must be the innermost activation.
    pub(super) unsafe fn construct_held_type(
        &mut self,
        node: DyadPtr,
    ) -> Result<DyadPtr, crate::run::RunError> {
        let place_key = self.reach_key(node)?;
        if let (mint_key::PlaceKey::Found(_, kept), false) = (&place_key, cfg!(test)) {
            let kept = *kept;
            self.take_bracket_builder(kept);
            return Ok(kept);
        }
        let held = crate::identities::held_type::parts(node);
        let open_fns = held.frames;
        let bytes = crate::identities::string::text(held.text);
        let text: &'a str = std::str::from_utf8(bytes).expect("copied from the source text");
        let line = held.cells;
        let (cells, origin) = ((*line).cells().held_cells(), (*line).cells().written_at());
        let mut body = *cells.first().expect("a held type's line holds its bracket");
        body.held = Some(text.len());
        // The former stands before the text, so its cell covers nothing where the text starts.
        let former = Cell::lexed(held.former, text, 0, 0);
        let mut chain = Vec::new();
        let mut at = held.scope;
        while !at.is_null() {
            chain.push(at);
            at = crate::identities::scope::parent_of(at);
        }
        let mut nested = ScopeStack::new();
        for &scope in chain.iter().rev() {
            nested.push(scope);
        }
        let base_depth = nested.depth();
        // One frame per function open where the body was written, so a read of
        // that function's names is no capture; nothing is claimed in them.
        let depth = open_fns.len();
        let frames = open_fns.iter().map(|&f| OpenFn::reopened(f)).collect();
        let cx = Context {
            frames,
            held_depth: depth,
            held: node,
            place_key,
            recording: Some(Self::recording(base_depth, depth, held.name)),
            feed: Some(Feed { cells, next: 0, base_depth, in_run_order: true }),
            origin,
            held_line: line,
            pairs: (*line).take_pairs(text),
            ..Context::nested(&self.cx, text, nested)
        };
        let began = crate::regex_trie::cut_changes();
        let ty = self.parse_as_it_runs(in_use::LineEnds::of_type(text), |p| {
            let g = p.enter(cx);
            let built = match g.0.construct_line(vec![former, body]) {
                Ok(cell) => g.0.settle_key(cell.identity(g.0.types)),
                Err(e) => Err(crate::run::RunError::MintFailed(Box::new(crate::report::render(
                    "type body",
                    text,
                    g.0.cx.pos,
                    &crate::report::parse_message(&e),
                )))),
            };
            // SAFETY: the text is the held type's own string node, which lives as long as the store,
            // as its line does.
            (*line).keep_pairs(std::mem::replace(&mut g.0.cx.pairs, Pairs::new("")), text, began);
            built
        })??;
        self.take_bracket_builder(ty);
        Ok(ty)
    }

    /// A type of node values minted while a run type's parse runs is the value that type's node
    /// makes, so a bracket taken into its place is built by one; stand-in for #462.
    ///
    /// # Safety
    /// `ty` must be a type node carrying its record.
    unsafe fn take_bracket_builder(&self, ty: DyadPtr) {
        let reader = self.cx.reader;
        if crate::identities::meta::is_record_type(reader)
            && !crate::identities::meta::run_body_of(reader).is_null()
            && crate::identities::meta::is_node_valued(ty)
            && crate::identities::meta::is_record_type(ty)
        {
            crate::identities::meta::install_bracket_builder(ty, reader);
        }
    }

    /// A rank is one `f64` (›`parse_rank` is one `f64` on one shared axis, and may be relative‹
    /// [[R171]]): `value` landed in `f64` as in any `f64` place, and the number it gives. A
    /// constant gives it without running. An expression runs now, once, after everything parsed
    /// before it (a rank may read a variable), and a node holding the number stands in its place
    /// (›The pass runs only as far as it must, in order, and never twice‹ [[R288]]); one that
    /// cannot run now is `NonComptimeRank`.
    fn rank_value(&mut self, value: DyadPtr) -> Result<(DyadPtr, f64), ParseError> {
        let types = self.types;
        let f64_ = types.numtypes[crate::identities::NumType::F64 as usize];
        // SAFETY: `value` is a reduced dyad from the store, `f64_` a number type node.
        let value = unsafe { crate::identities::land(self.rt.store, types, value, f64_) }?;
        // SAFETY: as above, `value` now landed.
        if let Ok(bits) = unsafe { crate::identities::tape::constant_value(types, value, f64_) } {
            return Ok((value, f64::from_bits(bits as u64)));
        }
        self.drain()?;
        // SAFETY: `value` is a reduced dyad from the store.
        let bits = unsafe { self.run_on_pass(value) }.map_err(|_| ParseError::NonComptimeRank)?;
        let stood = self.rt.store.alloc_blob(f64_, &bits.to_ne_bytes());
        Ok((stood, f64::from_bits(bits as u64)))
    }

    /// Whether the arrow at the cursor, a `run` line's, is `output_type` alone before the body,
    /// which the seed reads itself (›Every type declares its own slots as `static` fields;
    /// `type`'s parse checks the mandatory ones‹ [[R219]]): consumed when it is.
    pub(super) fn arrow_is_output_type(&mut self) -> bool {
        let at = self.cx.pos;
        let source = self.cx.source;
        if self
            .lex_spelling()
            .is_some_and(|(start, len)| &source[start..start + len] == "output_type")
            && self.at_open()
        {
            return true;
        }
        self.cx.pos = at;
        false
    }

    /// The `fn` of a `run` line, over its parameters `input` and giving `output`, held by
    /// `binding` and typed by `signature`: its body at the cursor is held as text, lexed once and
    /// built once per set of what a node's fields supply, so the `fn` itself has no body.
    ///
    /// # Safety
    /// `input` must be a record node and `binding` a binding dyad from the store.
    pub(super) unsafe fn run_member(
        &mut self,
        signature: DyadPtr,
        input: DyadPtr,
        output: DyadPtr,
        output_type: bool,
        binding: DyadPtr,
    ) -> Result<DyadPtr, ParseError> {
        let mut words = [std::ptr::null_mut(); FN_SLOTS];
        words[FN_INPUT] = input;
        words[FN_OUTPUT] = output;
        let node = self.rt.store.alloc_words(signature, &words);
        // SAFETY: `binding` is a binding dyad from the store (the caller's contract), and `node` a
        // function's.
        unsafe {
            // The body, held as text, is not known to use no field, so a call reaches `run` only
            // through a value; stand-in for #219.
            self.note_takes_value(node, RECEIVER_READS);
            self.cx.scopes.publish(binding, node);
        }
        self.hold_run_body()?;
        self.slot_built(node, output_type);
        Ok(node)
    }

    /// The `run` body at the cursor, with its brackets, copied into the store, which outlives the
    /// source, and lexed once, now, against the scopes open here: the type's held run body.
    fn hold_run_body(&mut self) -> Result<(), ParseError> {
        let types = self.types;
        let (start, len) = self.body_text_extent()?;
        let source = self.cx.source;
        let text = crate::identities::string::build_text(
            self.rt.store,
            types.string_,
            &source.as_bytes()[start - 1..start + len + 1],
        );
        // SAFETY: `text` is the string node just built; its bytes live for the store.
        let held = unsafe { crate::identities::string::text(text) };
        let held = std::str::from_utf8(held).expect("copied from the source text");
        let mut fragment =
            lex::lex_held(&self.cx.scopes, self.trie, self.rt.store, types, held, (0, &[]))
                .map_err(ParseError::Resolve)?;
        fragment.origin = Some(self.origin_at(start - 1));
        let cells = self.rt.store.keep_tape(fragment);
        let body = crate::identities::run_body::build(self.rt.store, types, text, cells);
        self.cx.definitions.last_mut().expect("a `run` line is read in a type body").run_body =
            body;
        Ok(())
    }

    /// The slot `line` declares, where the seed can call what it holds; whether it is declared in
    /// its own form is identities/type.logos's to say (›Every type declares its own slots as
    /// `static` fields; `type`'s parse checks the mandatory ones‹ [[R219]]). A rank or side was
    /// landed in its type at its line. Any other slot holds the `fn` read in its line, which takes
    /// the value the slot works on and after it, for `parse`, a `parsing_tape`, for `read` and
    /// `write`, a `u64`; it gives `void!` for `parse`, `void` for `free`, either of them for
    /// `read` and `write`, and for `run` `output_type` where `node` has one and `void` where it
    /// has none.
    ///
    /// # Errors
    /// `SlotFnElsewhere` for a value that is no `fn` of its own line; `SlotCall` for a `fn` that
    /// takes or gives something else; `RunArrow`.
    ///
    /// # Safety
    /// `node` must be the type being closed, given its record layout, and `line` one of its body's
    /// slot lines.
    unsafe fn check_slot(&mut self, node: DyadPtr, line: SlotLine) -> Result<SlotKind, ParseError> {
        use crate::identities::{array, hole, meta, union, NumType};
        let types = self.types;
        let kind = SlotKind::named(&Binding::spelling(line.binding))
            .expect("a slot line is named for its slot");
        // The member's place may hold the landed value through the node a path reads.
        if matches!(kind, SlotKind::ParseRank | SlotKind::Associativity) {
            return Ok(kind);
        }
        let held = types.through(Binding::read(line.binding).names(line.binding));
        if held != line.built {
            return Err(self.fail_at(line.at, ParseError::SlotFnElsewhere(kind)));
        }
        let parts = dyad::value(held) as *const DyadPtr;
        let (input, output) = (*parts.add(FN_INPUT), *parts.add(FN_OUTPUT));
        let fields = array::items(meta::record_fields_of(input));
        let gives_void = output == types.void_;
        let gives_fallible = union::void_value_of(types, output).is_some();
        let fits = match (kind, fields) {
            (SlotKind::Parse, &[_, tape]) => {
                hole::gated_type_in(tape) == types.tape.parsing_tape && gives_fallible
            }
            (SlotKind::Read | SlotKind::Write, &[_, member]) => {
                hole::type_in(member) == types.numtypes[NumType::U64 as usize]
                    && (gives_void || gives_fallible)
            }
            (SlotKind::Free, [_]) => gives_void,
            (SlotKind::Run, [_]) if line.output_type => output == types.dyad_,
            (SlotKind::Run, [_]) => gives_void,
            _ => false,
        };
        if !fits {
            return Err(self.fail_at(line.at, ParseError::SlotCall(kind)));
        }
        // stand-in for #853
        if kind == SlotKind::Run {
            let gives_output =
                self.output_field(node).is_some() || self.declared_output_type(node).is_some();
            if gives_output != line.output_type {
                return Err(self.fail_at(line.at, ParseError::RunArrow(gives_output)));
            }
        }
        Ok(kind)
    }

    /// A parameter record no text spelled: each name declared in its own scope, which the body
    /// reopens, checked against the others alone; the bindings, one per field, spelling-less for an
    /// unnamed one, for `fn_over_body` to lay out. `at` is the error position.
    pub(super) fn hidden_param_record(
        &mut self,
        params: &[(Option<&str>, DyadPtr)],
        at: usize,
    ) -> Result<(DyadPtr, Vec<DyadPtr>), ParseError> {
        let scope = self.open_fenced_scope();
        let mut fields = Vec::with_capacity(params.len());
        let mut bindings = Vec::with_capacity(params.len());
        let mut declared = Ok(());
        for &(name, ty) in params {
            let field = crate::identities::hole::build(
                self.rt.store,
                self.types.unknown,
                ty,
                std::ptr::null_mut(),
            );
            // A parameter with no name is a place the body reaches another way: a parse's node,
            // the value a `free` tears down, or a run body's field of type `type`.
            let binding = self.mint_binding(field, scope, name.unwrap_or_default().as_bytes());
            if let Some(name) = name {
                // SAFETY: `binding` was minted by `Binding::alloc` just above.
                if let Err(e) = unsafe { self.cx.scopes.declare(self.trie, name, binding) } {
                    self.cx.pos = at;
                    declared = Err(ParseError::Resolve(e));
                }
            }
            fields.push(field);
            bindings.push(binding);
        }
        self.cx.scopes.pop();
        declared?;
        let fields_arr = crate::identities::array::build(self.rt.store, self.types.array_, &fields);
        let input = self.rt.store.alloc_leaf(self.types.type_);
        let call = self.types.call_parse;
        Ok((
            self.record_node(input, scope, fields_arr, &bindings, std::ptr::null_mut(), call)?,
            bindings,
        ))
    }

    /// The run of a node whose type holds its `run` as a lexed body (›Deferral is authored, and
    /// unfinished work is visible‹ [[R298]]): the function for its field-type set, found on
    /// the type or built now, held in the node; a field whose type is unknown leaves it
    /// unresolved. The line the node stands in starts at `at`, the word that built it at `word`.
    ///
    /// # Safety
    /// `node` must be the node `run_logos_ctor` minted for a type whose record carries a run
    /// body.
    pub(crate) unsafe fn resolve_specialization(
        &mut self,
        node: DyadPtr,
        at: usize,
        spelling: &str,
        word: usize,
    ) -> Result<Option<DyadPtr>, ParseError> {
        use crate::identities::{meta, run_body};
        let ty = dyad::ty(node);
        let held = meta::run_body_of(ty);
        if held.is_null() {
            return Ok(None);
        }
        let key = match self.field_type_key(ty, node) {
            Ok(Some(key)) => key,
            Ok(None) => return Ok(None),
            Err(e) => {
                self.cx.pos = at;
                return Err(e);
            }
        };
        let mut spec = run_body::lookup(held, &key);
        if spec.is_null() {
            spec = self.construct_run_body(ty, held, &key, at, spelling)?;
        }
        run_body::set_spec(node, spec);
        // The node is a call of the function: a use of every outer name the
        // body reads, checked before a comptime node runs it.
        if let Err(e) = self.check_call_reads(spec) {
            self.cx.pos = at;
            return Err(e);
        }
        let deeds = self.cx.lists.deeds();
        self.note_call_effect(spec, Hands::Unknown);
        self.cx.lists.done_by(deeds, node);
        if let Some(folded) = self.fold_comptime_node(ty, node, spec, word)? {
            return Ok(Some(folded));
        }
        // A run whose result is copied out is copied where it runs: into the name that
        // takes it, else scratch.
        let out = *(dyad::value(spec) as *const DyadPtr).add(FN_OUTPUT);
        if crate::identities::read::carry_of(self.types, out)
            .and_then(crate::identities::read::Carry::bytes)
            .is_none()
        {
            return Ok(None);
        }
        Ok(Some(crate::identities::by_copy::build_result(
            self.rt.store,
            self.types,
            std::ptr::null_mut(),
            node,
            out,
        )))
    }

    /// A node whose fields hold literals and types known now, and whose function is
    /// [`same_whenever_run`], is comptime, its constructor a partial evaluator (›Deferral
    /// is authored, and unfinished work is visible‹ [[R298]]): it runs now and its literal stands
    /// in its place, so the result molds where it lands. A refusal stands at `word`.
    ///
    /// # Safety
    /// As `resolve_specialization`; `spec` the node's function.
    unsafe fn fold_comptime_node(
        &mut self,
        ty: DyadPtr,
        node: DyadPtr,
        spec: DyadPtr,
        word: usize,
    ) -> Result<Option<DyadPtr>, ParseError> {
        use crate::identities::read::{read_kind, Read};
        let types = self.types;
        let fields = crate::identities::array::items(crate::identities::meta::record_fields_of(ty));
        let slots = dyad::value(node) as *const DyadPtr;
        for (i, &field) in fields.iter().enumerate() {
            if crate::identities::hole::type_in(field) == types.type_ {
                if !crate::identities::is_type_value(types, *slots.add(i)) {
                    return Ok(None);
                }
                continue;
            }
            let slot = crate::identities::scope::value_node(types, *slots.add(i));
            let comptime = match read_kind(types, slot) {
                Read::Scalar(_) | Read::Rational => !types.is_storage(slot),
                // A literal handed on by `rational_number`, or into a rational field.
                Read::Executable(_) if dyad::ty(slot) == types.by_copy.out => {
                    let expr = types.through(*(dyad::value(slot) as *const DyadPtr));
                    dyad::ty(expr) == types.rational && !types.is_storage(expr)
                }
                _ => false,
            };
            if !comptime {
                return Ok(None);
            }
        }
        let out = *(dyad::value(spec) as *const DyadPtr).add(FN_OUTPUT);
        let numeric = crate::identities::is_numtype_node(types, out);
        // A run that may reach a `?` written in place of code runs where its line runs.
        if !numeric && out != types.bool_ && out != types.rational || !fn_unknown(spec).is_null() {
            return Ok(None);
        }
        if !same_whenever_run(self.rt.store, types, spec) {
            return Ok(None);
        }
        // A number or `bool` whose run ends in a fault is not folded: the fault is the run's.
        let folded = if numeric {
            let Ok(bits) = self.run_on_pass(node) else {
                return Ok(None);
            };
            self.scalar_value(crate::identities::numtype::of_type_node(out), bits)
        } else if out == types.bool_ {
            let Ok(holds) = self.run_on_pass(node) else {
                return Ok(None);
            };
            crate::identities::bool_mod::literal_node(self.rt.store, types.bool_, holds != 0)
        } else {
            // A rational result is copied out: here into a buffer, then a literal. Where it lands
            // converts that value while the program is read, so a fault refuses the program.
            let mut bytes = [0u8; 16];
            self.run_on_pass_into(spec, node, bytes.as_mut_ptr())
                .map_err(|e| self.fail_at(word, super::driver::failed(&e)))?;
            let (num, den) = crate::identities::rational::read_at(bytes.as_ptr());
            crate::identities::rational::build_literal(self.rt.store, types.rational, num, den)
        };
        Ok(Some(folded))
    }

    /// The node's field types (`run_body::field_types`), once each typed field holds its
    /// operand at its type, the field `output_type` the type its run gives, and each bracket
    /// field the bracket as an argument. `None` while a field is unfilled.
    ///
    /// # Safety
    /// As `resolve_specialization`; `ty` the node's type's origin.
    unsafe fn field_type_key(
        &mut self,
        ty: DyadPtr,
        node: DyadPtr,
    ) -> Result<Option<Vec<DyadPtr>>, ParseError> {
        let types = self.types;
        let fields = crate::identities::array::items(crate::identities::meta::record_fields_of(ty));
        let slots = dyad::value(node) as *mut DyadPtr;
        let output = self.output_field(ty);
        for (i, &field) in fields.iter().enumerate() {
            let declared = crate::identities::hole::type_in(field);
            let slot = *slots.add(i);
            if slot.is_null() {
                return Ok(None);
            }
            if output == Some(i) {
                // The run is built for the type it gives, so that type is needed now.
                *slots.add(i) = self.type_known_now(slot)?;
            } else if declared != types.square_brackets && declared != types.scope {
                let value = self.held_type_or(slot);
                *slots.add(i) = crate::identities::land(self.rt.store, types, value, declared)?;
            } else if crate::identities::tape::bracket_kind(types, slot).is_some()
                && dyad::ty(slot) != types.tape.bracket_arg
            {
                *slots.add(i) =
                    crate::identities::tape::build_bracket_arg(self.rt.store, types, slot)
                        .map_err(ParseError::Run)?;
            }
        }
        crate::identities::run_body::field_types(types, ty, node, output)
    }
}
