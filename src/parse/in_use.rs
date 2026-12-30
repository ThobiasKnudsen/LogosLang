// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! A call that may end the memory of a value it works on or was handed, while it runs (›A `static`
//! function writes the value it is called on, and respects `mut`‹ [[R239]]). What a function may
//! end is one of its facts.

use super::facts::Fact;
use super::*;
use crate::dyad;
use crate::identities::by_copy;
use crate::identities::drop_model;
use crate::identities::numtype::NumType;
use crate::identities::rational;
use crate::identities::read::{holders, output_type, stands_for_any, Holder, Holders, LastStep};
use crate::run::RunError;
use std::collections::HashMap;
use std::rc::Rc;

/// The memory a function may end: what a place of the type `ty` owns, which it frees or
/// writes over, reached from the name `root`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Moves {
    /// An outer name, or a parameter of the function; null where a pointer leads there.
    pub(super) root: DyadPtr,
    pub(super) ty: DyadPtr,
    /// The last step to that place.
    pub(super) last: Option<LastStep>,
}

impl Moves {
    /// Any memory: what is done by a function known only when it runs, or by code not read yet.
    pub(super) const UNKNOWN: Moves =
        Moves { root: std::ptr::null_mut(), ty: std::ptr::null_mut(), last: None };

    /// Any memory: what the end of a `dyad` does, by the type of what it holds at run. `free` is
    /// the type of no place, so a write over a `dyad` that a pointer leads to is told from it.
    pub(super) fn of_dyad(types: &Core) -> Moves {
        Moves { ty: types.free_, ..Moves::UNKNOWN }
    }

    /// No memory: the function calls one it was handed while it uses something inside what its
    /// parameter `root` holds, so the call that hands it both asks what that one ends there.
    fn asked_inside(types: &Core, root: DyadPtr) -> Moves {
        Moves { root, ty: types.fn_type, last: None }
    }

    /// Any memory: what code in another language does.
    pub(super) fn of_foreign(types: &Core) -> Moves {
        Moves { ty: types.extern_, ..Moves::UNKNOWN }
    }

    /// Whether it is [`Self::asked_inside`] of some parameter.
    pub(super) fn asks_inside(self, types: &Core) -> bool {
        self.ty == types.fn_type
    }

    /// As the words [`FN_MOVES`] holds: the last step to a name's own place is the name, and to an
    /// element whose index only the run knows the type an index is written in.
    pub(super) fn words(self, store: &mut Store, types: &Core) -> [DyadPtr; 3] {
        let last = match self.last {
            None => std::ptr::null_mut(),
            Some(LastStep::Name) => self.root,
            Some(LastStep::Field(field)) => field,
            Some(LastStep::Element(None)) => types.rational,
            Some(LastStep::Element(Some(index))) => {
                rational::build_literal(store, types.rational, index, 1)
            }
        };
        [self.root, self.ty, last]
    }

    /// What `words` hold.
    ///
    /// # Safety
    /// `words` must come from [`Self::words`].
    pub(super) unsafe fn of_words(types: &Core, words: &[DyadPtr; 3]) -> Moves {
        let &[root, ty, last] = words;
        let last = if last.is_null() {
            None
        } else if last == root {
            Some(LastStep::Name)
        } else if last == types.rational {
            Some(LastStep::Element(None))
        } else if dyad::ty(last) == types.rational {
            Some(LastStep::Element(rational::mold_to(last, NumType::I64)))
        } else {
            Some(LastStep::Field(last))
        };
        Moves { root, ty, last }
    }

    /// Whether it may end memory that a value found in it lies in, but writes no name of the
    /// program's: a `free` a `dyad` hides, or code in another language.
    fn is_hidden(self, types: &Core) -> bool {
        self == Moves::of_dyad(types) || self == Moves::of_foreign(types)
    }
}

/// What a call gives the parameters of the function it calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Hands {
    /// The arguments of this call's node.
    Call(DyadPtr),
    /// Values known only where the function is called.
    Unknown,
    /// Nothing, or the value that ends there, which no other code reaches.
    Nothing,
}

/// What the code of an argument does as the call reads that argument, which may end memory.
#[derive(Debug, Clone, Copy)]
enum Does {
    Ends(Moves),
    /// It calls this function, giving it this.
    Calls(DyadPtr, Hands),
}

#[derive(Debug, Clone, Copy)]
struct Deed {
    does: Does,
    /// The call, the line that waits for the run, or the node whose defaults do it, whose run does
    /// it; null where none does.
    by: DyadPtr,
}

impl From<Does> for Deed {
    fn from(does: Does) -> Deed {
        let by = match does {
            Does::Calls(_, Hands::Call(call)) => call,
            _ => std::ptr::null_mut(),
        };
        Deed { does, by }
    }
}

/// An argument a call's list holds: where its cell stands, where its text starts and ends, and
/// how many of the deeds in [`Lists`] stand before it is read and once it is.
#[derive(Debug, Clone, Copy)]
pub(super) struct Part {
    at: usize,
    from: usize,
    to: usize,
    before: usize,
    deeds: usize,
}

/// The argument lists of the line being read.
#[derive(Default)]
pub(super) struct Lists {
    /// The innermost open one.
    open: Option<OpenList>,
    deeds: Vec<Deed>,
    /// Those read, each with the bracket it is.
    read: Vec<(DyadPtr, Vec<Part>)>,
}

/// An argument list being read.
#[derive(Debug, Clone, Copy)]
pub(super) struct OpenList {
    /// How many functions are open around it. What a function written in it does, it does where it
    /// is called.
    frames: usize,
    /// How many deeds stood when it opened.
    deeds: usize,
}

/// How far [`Lists`] has come.
#[derive(Debug, Clone, Copy)]
pub(super) struct ListsMark {
    deeds: usize,
    read: usize,
}

impl Lists {
    /// How many deeds stand: what [`Self::done_by`] takes.
    pub(super) fn deeds(&self) -> usize {
        self.deeds.len()
    }

    /// The run of `node`, a call or a line that waits, does each deed noted from `from` on that
    /// nothing else was said to do.
    pub(super) fn done_by(&mut self, from: usize, node: DyadPtr) {
        for deed in self.deeds.iter_mut().skip(from).filter(|deed| deed.by.is_null()) {
            deed.by = node;
        }
    }

    /// The run of `node` does each deed noted from `from` on, those of the calls it runs too, which
    /// other nodes share with it.
    pub(super) fn all_done_by(&mut self, from: usize, node: DyadPtr) {
        for deed in self.deeds.iter_mut().skip(from) {
            deed.by = node;
        }
    }

    /// A list opens with `frames` functions open around it: what [`Self::close`] takes.
    pub(super) fn open(&mut self, frames: usize) -> Option<OpenList> {
        self.open.replace(OpenList { frames, deeds: self.deeds.len() })
    }

    pub(super) fn close(&mut self, around: Option<OpenList>) {
        self.open = around;
    }

    /// Code that runs elsewhere is read next, in no list that is open here: what
    /// [`Self::back_in`] takes.
    pub(super) fn leave(&mut self) -> (ListsMark, Option<OpenList>) {
        (self.mark(), self.open(usize::MAX))
    }

    pub(super) fn back_in(&mut self, (mark, around): (ListsMark, Option<OpenList>)) {
        self.back_to(mark);
        self.close(around);
    }

    /// The bracket `list`, read, holds `parts`.
    pub(super) fn keep(&mut self, list: DyadPtr, parts: Vec<Part>) {
        if !parts.is_empty() {
            self.read.push((list, parts));
        }
    }

    pub(super) fn mark(&self) -> ListsMark {
        ListsMark { deeds: self.deeds.len(), read: self.read.len() }
    }

    pub(super) fn back_to(&mut self, mark: ListsMark) {
        self.deeds.truncate(mark.deeds);
        self.read.truncate(mark.read);
    }
}

/// Who may end the memory of a value a call uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum By {
    /// The function called.
    Called,
    /// A function the call hands it.
    Handed,
    /// A function a later argument calls, giving it this.
    Argument(Hands),
    /// A `free` that a write runs; `anywhere` where nothing says what holds the place it writes, so
    /// whatever owns memory may.
    Write { anywhere: bool },
}

#[cfg(test)]
thread_local! {
    /// How many kept uses were asked on this thread whether a line about to run ends them.
    pub(crate) static USES_ASKED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// What a line parsed only when it runs is asked against (›A type known only when the program runs
/// still works; what needs it is parsed when its line runs‹ [[R377]]).
#[derive(Default)]
pub struct KeptUses {
    /// By the node whose run may end its memory, a call, a line that waits or one whose defaults run:
    /// each use let through since what that may end was not known, with the function it names.
    uses: HashMap<DyadPtr, Vec<Kept>>,
    /// The place each copy read for one stands for. What the value owns, the copy shares.
    places: HashMap<DyadPtr, DyadPtr>,
    /// The parameters given a value another place holds, each with the names that place may be
    /// reached from.
    shared: HashMap<DyadPtr, Vec<DyadPtr>>,
    /// Those the call about to be built is let through with.
    of_call: Vec<Kept>,
}

impl KeptUses {
    /// `copy` is read for what `place` holds.
    pub(super) fn stands_for(&mut self, copy: DyadPtr, place: DyadPtr) {
        self.places.insert(copy, place);
    }

    /// The run of `node` may end the memory of `uses`.
    pub(super) fn keep(&mut self, node: DyadPtr, uses: &[Kept]) {
        if !uses.is_empty() {
            self.uses.entry(node).or_default().extend_from_slice(uses);
        }
    }

    /// The call about to be built is let through with `uses`: those of the call it is built in.
    pub(super) fn about_to_call(&mut self, uses: Vec<Kept>) -> Vec<Kept> {
        std::mem::replace(&mut self.of_call, uses)
    }

    /// `call` is the call that was about to be built.
    pub(super) fn keep_of_call(&mut self, call: DyadPtr) {
        let uses = std::mem::take(&mut self.of_call);
        self.keep(call, &uses);
        self.of_call = uses;
    }

    /// Whether the parameter `name` was given a value another place holds.
    pub(super) fn is_shared(&self, name: DyadPtr) -> bool {
        self.shared.contains_key(&name)
    }

    /// The parameter `name` is given a value a path from one of `roots` leads to: whether that is
    /// new.
    fn share(&mut self, name: DyadPtr, roots: &[DyadPtr]) -> bool {
        let known = self.shared.entry(name).or_default();
        let from = known.len();
        for root in roots {
            if !known.contains(root) {
                known.push(*root);
            }
        }
        known.len() > from
    }

    /// The names a path from `name` may start at: itself, and what it was given.
    pub(super) fn shares(&self, name: DyadPtr) -> Vec<DyadPtr> {
        let mut names = vec![name];
        let mut at = 0;
        while let Some(name) = names.get(at) {
            for root in self.shared.get(name).into_iter().flatten() {
                if !names.contains(root) {
                    names.push(*root);
                }
            }
            at += 1;
        }
        names
    }
}

/// A use let through, and the function that may end its memory, or null.
#[derive(Clone)]
pub(super) struct Kept {
    g: DyadPtr,
    in_use: Rc<InUse>,
}

/// What a line or a `type (…)` may end that is parsed as it runs, as far as read.
pub(super) struct LineEnds<'a> {
    text: &'a str,
    /// What its report calls the text, and its failure.
    title: &'static str,
    fails: fn(Box<String>) -> RunError,
    moves: Vec<Moves>,
    /// How many of them the running calls were asked about.
    asked: usize,
    /// Why the line is refused, where it is: what a constructor the parse runs makes of that is
    /// not told.
    refused: Option<String>,
}

impl<'a> LineEnds<'a> {
    pub(super) fn of_line(text: &'a str) -> Self {
        LineEnds::of(text, "held line", RunError::WaitFailed)
    }

    pub(super) fn of_type(text: &'a str) -> Self {
        LineEnds::of(text, "type body", RunError::MintFailed)
    }

    fn of(text: &'a str, title: &'static str, fails: fn(Box<String>) -> RunError) -> Self {
        LineEnds { text, title, fails, moves: Vec::new(), asked: 0, refused: None }
    }
}

/// A use, and where it is written.
#[derive(Clone)]
pub(super) struct UseAt<'a> {
    in_use: Rc<InUse>,
    spot: bodies::Spot<'a>,
}

/// A call that uses a value by where it lies, or a write into the place an address leads to.
#[derive(Clone)]
pub(super) struct InUse {
    /// What the call hands on, and which of them the value is.
    args: Rc<[DyadPtr]>,
    used: usize,
    holders: Rc<Holders>,
    /// Whether the value itself owns memory, so the first of the holders is its own place.
    itself: bool,
    /// Whether the function called may use something inside the value while it calls one it was
    /// handed.
    lent: bool,
    /// The parameter of the open function whose own place is the last of the holders, or null: a
    /// call of that function asks what ends the value it hands there.
    parameter: DyadPtr,
    by: By,
    /// The function that may end the memory, as the call spells it, or the argument that calls it.
    function: String,
    /// Whether that function gives a value.
    gives: bool,
    /// The function called, and whether the value is the one it works on.
    called: String,
    works_on: bool,
    /// Each place on the path to the value as written, the name first; empty where the path is
    /// written another way.
    places: Vec<String>,
}

/// A use that was not refused in a function being read, asked again where a parameter of that one
/// comes to be given another value.
#[derive(Clone)]
pub(super) struct LetThrough<'a> {
    /// The function that might have ended its memory, or null for what `ends` says.
    g: DyadPtr,
    used: UseAt<'a>,
    ends: Option<Moves>,
}

/// A call about to be built.
pub(super) struct Calls<'n> {
    /// The function, the place it is called through, or the type whose value it makes; null for an
    /// index, whose own code ends nothing.
    pub(super) callee: DyadPtr,
    pub(super) name: &'n str,
    /// Where the callee is written, a member at the value it is reached through.
    pub(super) at: usize,
    /// Whether the first argument is the value the callee works on, and not one of the list's.
    pub(super) receives: bool,
}

/// The function `f`'s parameter `name` is, counted from the first.
///
/// # Safety
/// `f` must be a resolved dyad from the store.
unsafe fn parameter_of(f: DyadPtr, name: DyadPtr) -> Option<usize> {
    if name.is_null() || !crate::identities::meta::is_function(f) {
        return None;
    }
    let input = *(dyad::value(f) as *const DyadPtr).add(FN_INPUT);
    let names = crate::identities::meta::record_field_bindings_of(input);
    crate::identities::array::items(names).iter().position(|&param| param == name)
}

/// The types of the places a value of the type `ty` owns, one step in; `None` where only the run
/// knows them.
///
/// # Safety
/// `ty` must be null or a type node from the store.
unsafe fn owned_by(types: &Core, ty: DyadPtr) -> Option<Vec<DyadPtr>> {
    use crate::identities::{array, gate, hole, meta, numtype};
    let ty = gate::under(ty);
    if ty.is_null() {
        return Some(Vec::new());
    }
    if numtype::is_pointer_type(ty) {
        let owns = !meta::destructor_of(ty).is_null();
        return Some(owns.then(|| numtype::pointee_of(ty)).into_iter().collect());
    }
    if drop_model::teardown_of_type(types, ty) == drop_model::Teardown::Nothing {
        return Some(Vec::new());
    }
    let fields = meta::is_record_type(ty).then(|| array::items(meta::record_fields_of(ty)));
    fields.map(|fields| fields.iter().map(|&field| hole::type_in(field)).collect())
}

/// Whether a value of the type `ty` owns, at any depth, a place of a type `holds` takes, its own
/// among them; `unread` where only the run knows.
///
/// # Safety
/// `ty` must be null or a type node from the store.
unsafe fn reaches(
    types: &Core,
    ty: DyadPtr,
    unread: bool,
    holds: impl Fn(DyadPtr) -> bool,
) -> bool {
    let (mut todo, mut seen) = (vec![ty], HashSet::new());
    while let Some(ty) = todo.pop() {
        let ty = crate::identities::gate::under(ty);
        if ty.is_null() || !seen.insert(ty) {
            continue;
        }
        if holds(ty) {
            return true;
        }
        match owned_by(types, ty) {
            Some(owned) => todo.extend(owned),
            None if unread => return true,
            None => {}
        }
    }
    false
}

/// Whether what a value of the type `ty` holds lies in memory it may move, a block or a map's
/// entries.
///
/// # Safety
/// `ty` must be a type node from the store.
unsafe fn may_grow(types: &Core, ty: DyadPtr) -> bool {
    use crate::identities::{hashmap, numtype};
    numtype::is_pointer_type(ty) || hashmap::is_hashmap(types, ty)
}

/// Whether a value of the type `ty` may own another of it.
///
/// # Safety
/// `ty` must be null or a type node from the store.
unsafe fn holds_its_own(types: &Core, ty: DyadPtr) -> bool {
    let owned = owned_by(types, ty);
    owned.is_none_or(|owned| owned.into_iter().any(|o| reaches(types, o, true, |t| t == ty)))
}

/// `source` from the start of the path whose step stands at `at`: a cell of `v.f` starts at its
/// `.`.
fn path_around(source: &str, at: usize) -> &str {
    let Some(before) = source.get(..at) else { return "" };
    let (mut start, mut depth) = (at, 0);
    for (i, c) in before.char_indices().rev() {
        depth += i32::from(c == ']') - i32::from(c == '[');
        let on_path = c.is_alphanumeric() || matches!(c, '_' | '.' | ']');
        if depth < 0 || depth == 0 && !on_path && c != '[' {
            break;
        }
        start = i;
    }
    &source[start..]
}

/// The path that starts `text`, after each of its places: a name, then each `.f` and `[…]`. It
/// ends where `member` is called, or with the text; `None` where it is written another way.
fn places_written(text: &str, member: Option<&str>) -> Option<Vec<String>> {
    let word = |from: usize| {
        let rest = &text[from..];
        let letter = |c: char| c.is_alphanumeric() || c == '_';
        from + rest.find(|c| !letter(c)).unwrap_or(rest.len())
    };
    let upto = |ends: Vec<usize>| ends.into_iter().map(|end| text[..end].to_string()).collect();
    let mut ends = vec![Some(word(0)).filter(|&end| end > 0)?];
    loop {
        let from = *ends.last()?;
        let end = match text[from..].chars().next() {
            None => return member.is_none().then(|| upto(ends)),
            Some('.') => {
                let end = word(from + 1);
                if text[end..].starts_with('(') {
                    return (member == Some(&text[from + 1..end])).then(|| upto(ends));
                }
                end
            }
            Some('[') => {
                let mut depth = 0;
                let closer = text[from..].char_indices().find(|&(_, c)| {
                    depth += i32::from(c == '[') - i32::from(c == ']');
                    depth == 0
                })?;
                from + closer.0 + 1
            }
            Some(_) => return None,
        };
        ends.push(end);
    }
}

impl<'a> Parser<'a> {
    /// Whether paths that start at `root` and at `other` may reach one place. A name its function
    /// declares is made after the call began, so no parameter beside it stands for it but one
    /// given its value.
    ///
    /// # Safety
    /// Each must be null or a binding from the store.
    unsafe fn may_meet(&self, root: DyadPtr, other: DyadPtr) -> bool {
        let types = self.types;
        let meet = |root: DyadPtr, other: DyadPtr| {
            if root == other || root.is_null() || other.is_null() {
                return true;
            }
            let open = (stands_for_any(types, root), stands_for_any(types, other));
            let frames = (Binding::read(root).storage(types), Binding::read(other).storage(types));
            open.0 && open.1 || (open.0 || open.1) && frames.0 != frames.1
        };
        if !self.kept.is_shared(root) && !self.kept.is_shared(other) {
            return meet(root, other);
        }
        let others = self.kept.shares(other);
        let roots = self.kept.shares(root);
        roots.iter().any(|&root| others.iter().any(|&other| meet(root, other)))
    }

    /// Whether `f` may give a parameter of its own a value another place holds.
    ///
    /// # Safety
    /// `f` must be a function node from the store.
    unsafe fn may_share(&self, f: DyadPtr) -> bool {
        use crate::identities::{array, gate, meta};
        let types = self.types;
        let input = *(dyad::value(f) as *const DyadPtr).add(FN_INPUT);
        !input.is_null()
            && array::items(meta::record_field_bindings_of(input)).iter().any(|&name| {
                gate::name_has(types, name, types.mut_)
                    && by_copy::shares(types, gate::under(types.type_of(name)))
            })
    }

    /// The parameter whose place the caller of the open function answers for in `in_use`, or null.
    fn answered_for(&self, in_use: &InUse) -> DyadPtr {
        match self.kept.is_shared(in_use.parameter) {
            true => std::ptr::null_mut(),
            false => in_use.parameter,
        }
    }

    /// `=` gives the name `name` the value `value`. A parameter holds nothing of its own, so one
    /// given a value another place holds is that value from then on, and also before in a loop.
    ///
    /// # Errors
    /// A call read before that this refuses.
    ///
    /// # Safety
    /// `name` must be a binding dyad and `value` a reduced dyad from the store.
    pub(crate) unsafe fn note_parameter_shares(
        &mut self,
        name: DyadPtr,
        value: DyadPtr,
    ) -> Result<(), ParseError> {
        if !drop_model::is_parameter(self.types, name) || by_copy::is_own_copy(self.types, value) {
            return Ok(());
        }
        let roots = self.holders_of(value).roots;
        if !self.kept.share(name, &roots) {
            return Ok(());
        }
        let Some(f) = self.hearing() else { return Ok(()) };
        // What reaches `name` through another parameter already stands under `name` as well.
        let of_name = self.moves_of(f).into_iter().filter(|moves| moves.root == name);
        self.note_facts(of_name.map(Fact::Moves));
        for LetThrough { g, used, ends } in self.unfinished.let_through(f) {
            let known = ends.map_or_else(|| self.moves_known(g), |ends| vec![ends]);
            if let Some(error) = self.ends_in_use(g, &used.in_use, &known) {
                return Err(self.fail_at_spot(&used.spot, error));
            }
        }
        Ok(())
    }

    /// Whether `name` is laid out in the frame of the open function `f`.
    ///
    /// # Safety
    /// `name` must be a dyad from the store.
    unsafe fn lies_in_frame(&self, f: DyadPtr, name: DyadPtr) -> bool {
        dyad::ty(name) == self.types.binding_
            && Binding::read(name).storage(self.types) == Some(crate::binding::Frame::Call(f))
    }

    /// Whether `name` is a name of the open function `f`'s own, whose memory ends with its call.
    ///
    /// # Safety
    /// `name` must be null or a binding dyad from the store.
    pub(super) unsafe fn ends_with_call(&self, f: DyadPtr, name: DyadPtr) -> bool {
        !name.is_null()
            && self.lies_in_frame(f, name)
            && !drop_model::is_parameter(self.types, name)
    }

    /// Whether a caller of `f` learns that it does `moves`: what lies in the frame of `f` ends with
    /// its call, and only a parameter holds what a caller handed it.
    ///
    /// # Safety
    /// `f` must be a function node, and `moves` hold dyads from the store.
    pub(super) unsafe fn tells_callers(&self, f: DyadPtr, moves: Moves) -> bool {
        match moves.asks_inside(self.types) {
            true => moves.root.is_null() || parameter_of(f, moves.root).is_some(),
            false => !self.ends_with_call(f, moves.root),
        }
    }

    /// The memory `f` may end, as far as known.
    ///
    /// # Safety
    /// `f` must be null or a resolved dyad from the store.
    pub(super) unsafe fn moves_of(&self, f: DyadPtr) -> Vec<Moves> {
        match self.unfinished.moves(f) {
            Some(moves) => moves.to_vec(),
            None => fn_moves(self.types, f),
        }
    }

    /// What `f` may end by `moves`, seen where it is called with each of `hands`.
    ///
    /// # Safety
    /// `f` must be a function node, and each call of `hands` a call of it, from the store.
    pub(super) unsafe fn moves_through(
        &mut self,
        f: DyadPtr,
        hands: &[Hands],
        moves: Moves,
    ) -> Vec<Moves> {
        let Some(at) = parameter_of(f, moves.root) else { return vec![moves] };
        let mut seen = Vec::new();
        for &hands in hands {
            let roots = match hands {
                Hands::Nothing => Vec::new(),
                Hands::Unknown => vec![std::ptr::null_mut()],
                Hands::Call(call) => {
                    let args = null_terminated(dyad::value(call) as *const DyadPtr);
                    args.get(at).map_or(Vec::new(), |&arg| self.holders_of(arg).roots)
                }
            };
            seen.extend(roots.into_iter().map(|root| Moves { root, ..moves }));
        }
        seen
    }

    /// [`holders`] of `node`, seen through the `dyad` a call hands a node on in.
    ///
    /// # Safety
    /// `node` must be null or a reduced dyad from the store.
    unsafe fn holders_of(&mut self, node: DyadPtr) -> Holders {
        // A call of a type's function that names no value hands on none.
        if node.is_null() || crate::identities::is_no_value(self.types, node) {
            return Holders::default();
        }
        let places = &self.kept.places;
        // A node that is its own value is nobody's.
        let Some(node) = crate::identities::dyad_place::quoted(self.types, node) else {
            return Holders::default();
        };
        holders(&mut self.rt.store.ends, self.types, node, places)
    }

    /// Whether the code being read stands in an argument list, and in no function written there.
    fn in_argument(&self) -> bool {
        self.cx.lists.open.is_some_and(|list| list.frames == self.cx.frames.len())
    }

    /// Whether anything asks what the code being read may end.
    fn is_heard(&self) -> bool {
        self.hearing().is_some() || self.in_argument() || self.line_ends.is_some()
    }

    /// The code being read does `moves`.
    pub(super) fn note_moves(&mut self, moves: Moves) {
        if self.in_argument() {
            self.cx.lists.deeds.push(Does::Ends(moves).into());
        }
        self.note_fact(Fact::Moves(moves));
    }

    /// The code being read calls `callee` with `hands`.
    ///
    /// # Safety
    /// `callee` must be null or a resolved dyad from the store.
    pub(super) unsafe fn note_argument_calls(&mut self, callee: DyadPtr, hands: Hands) {
        if self.in_argument()
            && (self.is_unfinished(callee)
                || !fn_moves(self.types, callee).is_empty()
                || !callee.is_null() && self.is_own_function_place(callee))
        {
            self.cx.lists.deeds.push(Does::Calls(callee, hands).into());
        }
    }

    /// The innermost scope's line `line`, read from `from` on, is one of the values of the list the
    /// scope is.
    ///
    /// # Safety
    /// `line` must hold a reduced dyad from the store.
    pub(super) unsafe fn note_part(&mut self, line: &Cell, from: usize) {
        let deeds = self.cx.lists.deeds.len();
        let value = self.is_value_line(line.value(self.types));
        let list = self.cx.lists.open;
        match list {
            None => self.cx.lists.back_to(ListsMark { deeds: 0, read: 0 }),
            Some(list) if value => {
                let open = self.cx.open.last_mut().expect("its line was read");
                if open.arguments.is_none() && !open.list {
                    return;
                }
                let before = open.parts.last().map_or(list.deeds, |part| part.deeds);
                open.parts.push(Part { at: line.start, from, to: self.cx.pos, before, deeds });
            }
            Some(_) => {}
        }
    }

    /// The code being read ends what `place` owns, by a `free` or a write over it.
    ///
    /// # Safety
    /// `place` must be a reduced dyad from the store.
    pub(crate) unsafe fn note_memory_ended(&mut self, place: DyadPtr) {
        self.note_ended_in(place, output_type(self.types, place), None);
    }

    /// [`Self::note_memory_ended`] of the place of type `ty` that is `within` or reached from it, by
    /// `field` where that is known.
    ///
    /// # Safety
    /// `within` must be a reduced dyad from the store, `ty` null or a type node, and `field` a
    /// field's binding.
    pub(super) unsafe fn note_ended_in(
        &mut self,
        within: DyadPtr,
        ty: DyadPtr,
        field: Option<DyadPtr>,
    ) {
        self.note_left_in(within, ty, field);
        let ty = crate::identities::gate::under(ty);
        self.note_end(drop_model::teardown_of_type(self.types, ty));
    }

    /// What `place` owns is no longer reached from there: it ended, or was moved out.
    ///
    /// # Safety
    /// `place` must be a reduced dyad from the store.
    pub(crate) unsafe fn note_memory_left(&mut self, place: DyadPtr) {
        self.note_left_in(place, output_type(self.types, place), None);
    }

    /// [`Self::note_memory_left`] of the place [`Self::note_ended_in`] names.
    ///
    /// # Safety
    /// As that function's.
    unsafe fn note_left_in(&mut self, within: DyadPtr, ty: DyadPtr, field: Option<DyadPtr>) {
        if !self.is_heard() {
            return;
        }
        let ty = crate::identities::gate::under(ty);
        if drop_model::teardown_of_type(self.types, ty) == drop_model::Teardown::Nothing {
            return;
        }
        let Holders { roots, last, .. } = self.holders_of(within);
        let last = field.map(LastStep::Field).or(last);
        for root in roots {
            self.note_moves(Moves { root, ty, last });
        }
    }

    /// The code being read ends a value `teardown` ends: it may end what each `free` that runs
    /// does.
    ///
    /// # Safety
    /// `teardown` must be an answer of `teardown_of_type` or `teardown_of`.
    pub(super) unsafe fn note_end(&mut self, teardown: drop_model::Teardown) {
        use drop_model::{walk_end, AtParse, EndStep};
        let mut shows = false;
        let ended = walk_end(self.types, teardown, AtParse, &mut |step, _| {
            match step {
                EndStep::Free(free) => {
                    shows |= self.shows(free);
                    self.note_call_moves(free, Hands::Nothing);
                }
                EndStep::Dyad => {
                    shows = true;
                    self.note_moves(Moves::of_dyad(self.types));
                }
                EndStep::Block => {}
            }
            Ok::<(), std::convert::Infallible>(())
        });
        ended.unwrap_or_else(|never| match never {});
        if shows {
            self.note_fact(Fact::Effect(EFFECT_ENDS));
        }
    }

    /// Whether `f` does what a caller sees, or may come to, as far as known.
    ///
    /// # Safety
    /// `f` must be a dyad from the store.
    unsafe fn shows(&self, f: DyadPtr) -> bool {
        fn_effect(f) != 0 || self.is_unfinished(f)
    }

    /// The code being read hands `value` where only it, or a function it calls, calls what is
    /// there: it may end what each function `value` hands on does. A function its own caller handed
    /// it is that caller's to answer for.
    ///
    /// # Safety
    /// `value` must be a reduced dyad from the store.
    pub(super) unsafe fn note_handed_moves(&mut self, value: DyadPtr) {
        if !self.is_heard() {
            return;
        }
        for leaf in self.functions_in(value) {
            if crate::identities::meta::is_function(leaf) {
                self.note_call_moves(leaf, Hands::Unknown);
            } else if self.is_own_function_place(leaf) {
                self.note_argument_calls(leaf, Hands::Unknown);
            } else {
                self.note_moves(Moves::UNKNOWN);
            }
        }
    }

    /// Whether `place` is a place of the innermost open function's own, or of the code that runs
    /// there now, that holds a function: what is written into it is noted there, and what a caller
    /// hands on, by the caller.
    ///
    /// # Safety
    /// `place` must be a dyad from the store.
    pub(super) unsafe fn is_own_function_place(&self, place: DyadPtr) -> bool {
        crate::identities::fn_mod::place_signature(self.types, place).is_some()
            && (self.made_there.contains(&place)
                || self.hearing().is_some_and(|f| self.lies_in_frame(f, place)))
    }

    /// Each value `value` may hand on, a function where the parse knows it.
    ///
    /// # Safety
    /// `value` must be a reduced dyad from the store.
    unsafe fn functions_in(&self, value: DyadPtr) -> Vec<DyadPtr> {
        let (mut todo, mut leaves) = (vec![value], Vec::new());
        while let Some(value) = todo.pop() {
            match crate::identities::group::members(self.types, value) {
                Some((_, a, b)) => todo.extend([b, a]),
                None => drop_model::handed_leaves(self.types, value, &mut leaves),
            }
        }
        leaves.into_iter().map(|leaf| self.types.through(leaf)).collect()
    }

    /// The call `call` of `args` is refused where what it runs may end the memory of a value it
    /// uses by where that lies: the value the callee works on, once every argument is taken, or
    /// where the pass has read it already, before them, and each argument the call has no copy of
    /// its own of, once that one is. Gives the uses the call is let through with, since what the
    /// function called or one handed to it may end is not known ([`KeptUses::keep`]).
    ///
    /// # Errors
    /// The first that may, as far as known.
    ///
    /// # Safety
    /// The callee and `args` must be reduced dyads from the store.
    pub(super) unsafe fn refuse_ended(
        &mut self,
        call: &Calls<'_>,
        args: &[DyadPtr],
    ) -> Result<Vec<Kept>, ParseError> {
        use crate::identities::{array, fn_mod, gate, hashmap, hole, meta};
        let types = self.types;
        let listed = &args[usize::from(call.receives).min(args.len())..];
        let list = self.taken_list(listed);
        let deeds = match &list[..] {
            [first, .., last] if !call.receives => first.deeds..last.deeds,
            [first, ..] if call.receives => first.before..list[list.len() - 1].deeds,
            _ => 0..0,
        };
        let f = call.callee;
        let (mut asked, mut kept) = (Vec::new(), Vec::new());
        if let Some((input, out)) = fn_mod::call_parts(types, f) {
            let known =
                !meta::is_function(f) || self.is_unfinished(f) || !fn_moves(types, f).is_empty();
            if known {
                asked.push((f, call.name.to_string(), By::Called, out != types.void_));
            }
            let params = array::items(meta::record_fields_of(input));
            for (&param, &arg) in params.iter().zip(args) {
                if fn_mod::signature_under(types, hole::type_in(param)).is_none() {
                    continue;
                }
                let named = dyad::ty(arg) == types.binding_;
                let spelled = if named { Binding::spelling(arg) } else { String::new() };
                for leaf in self.functions_in(arg) {
                    let gives = fn_mod::call_parts(types, leaf);
                    let gives = gives.is_none_or(|(_, out)| out != types.void_);
                    asked.push((leaf, spelled.clone(), By::Handed, gives));
                }
            }
        }
        if asked.is_empty() && deeds.is_empty() {
            return Ok(kept);
        }
        let own_set = hashmap::value_of_set(types, f).is_some();
        let shared: Rc<[DyadPtr]> = args.into();
        for (used, &arg) in args.iter().enumerate() {
            let works_on = call.receives && used == 0;
            // A function that uses no field of its value works on none.
            let reads_none = meta::is_function(f) && fn_receiver(f) == 0;
            if works_on && reads_none && !self.is_unfinished(f) {
                continue;
            }
            if !works_on && by_copy::is_own_copy(types, arg) {
                continue;
            }
            let itself = by_copy::shares(types, gate::under(output_type(types, arg)));
            let holders = self.holders_of(arg);
            // A map's own `set` finds the map again after each `free` it runs.
            let found_again = works_on && own_set && self.is_found_again(arg, &holders);
            let (Some(last), [first, ..]) = (holders.within.last(), &holders.roots[..]) else {
                continue;
            };
            let own_place = holders.roots.len() == 1
                && !first.is_null()
                && drop_model::is_parameter(types, *first)
                && gate::under(types.type_of(*first)) == last.ty;
            let part = used.checked_sub(usize::from(call.receives)).and_then(|i| list.get(i));
            let at = part.map_or(call.at, |part| part.at);
            let places = match part {
                Some(part) => places_written(self.text_of(part), None),
                None => places_written(path_around(self.cx.source, at), Some(call.name)),
            };
            let mut in_use = InUse {
                args: shared.clone(),
                used,
                itself,
                lent: self.asks_inside(f, used),
                parameter: if own_place { *first } else { std::ptr::null_mut() },
                holders: Rc::new(holders),
                by: By::Called,
                function: String::new(),
                gives: true,
                called: call.name.to_string(),
                works_on,
                places: places.unwrap_or_default(),
            };
            for (g, function, by, gives) in
                asked.iter().filter(|_| !found_again && (works_on || !own_set))
            {
                (in_use.function, in_use.by, in_use.gives) = (function.clone(), *by, *gives);
                let known = self.moves_known(*g);
                let in_use = self.refuse_or_await(*g, &in_use, &known, at)?;
                kept.extend(in_use.map(|in_use| Kept { g: *g, in_use }));
            }
            let mut done = match part {
                Some(part) => part.deeds,
                None if works_on && self.reads_ahead(arg)? => deeds.start,
                None => continue,
            };
            in_use.gives = true;
            let from = done;
            for later in list.iter().filter(|later| later.deeds > from) {
                in_use.function = self.text_of(later).to_string();
                for k in done..later.deeds {
                    let Deed { does, by } = self.cx.lists.deeds[k];
                    let (g, hands, known) = match does {
                        Does::Ends(moves) => (std::ptr::null_mut(), Hands::Nothing, vec![moves]),
                        Does::Calls(g, hands) => (g, hands, self.moves_known(g)),
                    };
                    in_use.by = By::Argument(hands);
                    let let_through = self.refuse_or_await(g, &in_use, &known, at)?;
                    if let Some(in_use) = let_through.filter(|_| !by.is_null()) {
                        self.kept.keep(by, &[Kept { g, in_use }]);
                    }
                }
                done = later.deeds;
            }
        }
        Ok(kept)
    }

    /// `value[key]`, `value` written at `at`, is a call that works on `value` and takes `key`
    /// ([`Self::refuse_ended`]).
    ///
    /// # Errors
    /// Where what `key` runs may end the memory of `value`.
    ///
    /// # Safety
    /// `value` and `key` must be reduced dyads from the store.
    pub(super) unsafe fn refuse_ended_by_index(
        &mut self,
        value: DyadPtr,
        key: DyadPtr,
        at: usize,
    ) -> Result<(), ParseError> {
        let callee = std::ptr::null_mut();
        let call = Calls { callee, name: "[…]", at, receives: true };
        self.refuse_ended(&call, &[value, key]).map(|_| ())
    }

    /// Whether the value `arg` the callee works on was read, from a place that holds it, before the
    /// arguments run: by the pass, which read a `dyad` for it, or by the call.
    ///
    /// # Safety
    /// `arg` must be a reduced dyad from the store.
    unsafe fn reads_ahead(&mut self, arg: DyadPtr) -> Result<bool, ParseError> {
        use crate::identities::{dyad_place, read};
        let types = self.types;
        let Some(node) = dyad_place::quoted(types, arg) else { return Ok(false) };
        let node = read::on_path(self.rt.store, types, node).map_err(ParseError::Run)?;
        Ok(read::reads_ahead(types, node, &self.kept.places))
    }

    /// Whether `f` may call a function it was handed while it uses something inside its argument
    /// `i`. What a type makes calls none.
    ///
    /// # Safety
    /// `f` must be a reduced dyad from the store.
    unsafe fn asks_inside(&self, f: DyadPtr, i: usize) -> bool {
        let asked = |m: &Moves| {
            let any = m.root.is_null() || parameter_of(f, m.root) == Some(i);
            any && m.asks_inside(self.types)
        };
        match crate::identities::meta::is_function(f) {
            true => self.is_unfinished(f) || self.moves_of(f).iter().any(asked),
            false => crate::identities::fn_mod::place_signature(self.types, f).is_some(),
        }
    }

    /// The code being read takes the address of `place`. Where that lies in memory a value may move,
    /// the function read uses something inside that value for as long as the address is held.
    ///
    /// # Safety
    /// `place` must be a reduced dyad from the store.
    pub(super) unsafe fn note_address(&mut self, place: DyadPtr) {
        if self.hearing().is_none() {
            return;
        }
        let types = self.types;
        let Holders { within, roots, .. } = self.holders_of(place);
        if within.iter().any(|held| may_grow(types, held.ty)) {
            let inside = roots.into_iter().map(|r| Fact::Moves(Moves::asked_inside(types, r)));
            self.note_facts(inside);
        }
    }

    /// The memory a call of `g` may end, as far as known: any, where `g` is no function node.
    ///
    /// # Safety
    /// `g` must be a dyad from the store.
    unsafe fn moves_known(&self, g: DyadPtr) -> Vec<Moves> {
        match crate::identities::meta::is_function(g) {
            true => self.moves_of(g),
            false => vec![Moves::UNKNOWN],
        }
    }

    /// The list read last whose values are `args`, taken: its parts, or none.
    ///
    /// # Safety
    /// `args` must be reduced dyads from the store.
    unsafe fn taken_list(&mut self, args: &[DyadPtr]) -> Vec<Part> {
        if args.is_empty() {
            return Vec::new();
        }
        let holds = |&(list, ref parts): &(DyadPtr, Vec<Part>)| {
            let lines = crate::identities::scope::exprs_of(list).unwrap_or_default();
            parts.len() == args.len()
                && lines.iter().filter(|&&line| self.is_value_line(line)).eq(args)
        };
        let Some(at) = self.cx.lists.read.iter().rposition(holds) else { return Vec::new() };
        self.cx.lists.read.split_off(at).swap_remove(0).1
    }

    /// `part` as it is written.
    fn text_of(&self, part: &Part) -> &'a str {
        let mut text = self.cx.source.get(part.from..part.to).unwrap_or_default().trim();
        while text.starts_with('#') {
            text = text.split_once('\n').map_or("", |(_, after)| after.trim_start());
        }
        text.strip_suffix(',').unwrap_or(text).trim_end()
    }

    /// The use `in_use`, written at `at`, is refused where `g`, which may do `known`, ends its
    /// memory, or comes to. Gives it where what `g` may end is not known here.
    ///
    /// # Errors
    /// Where it does already.
    ///
    /// # Safety
    /// `g` must be null or a dyad from the store, the function `in_use` names.
    unsafe fn refuse_or_await(
        &mut self,
        g: DyadPtr,
        in_use: &InUse,
        known: &[Moves],
        at: usize,
    ) -> Result<Option<Rc<InUse>>, ParseError> {
        if let Some(error) = self.ends_in_use(g, in_use, known) {
            return Err(self.fail_at(at, error));
        }
        let awaited = self.is_unfinished(g);
        let unknown = awaited || known.contains(&Moves::UNKNOWN);
        let shares = self.hearing().filter(|&f| self.may_share(f));
        if !unknown && shares.is_none() {
            return Ok(None);
        }
        let used = UseAt { in_use: Rc::new(in_use.clone()), spot: self.spot(at) };
        let in_use = used.in_use.clone();
        if awaited {
            self.unfinished.refuse_moves(g, used.clone());
        }
        if let Some(f) = shares {
            let ends = known.first().copied().filter(|_| g.is_null());
            self.unfinished.let_by(f, LetThrough { g, used, ends });
        }
        Ok(unknown.then_some(in_use))
    }

    /// [`crate::identities::read::is_found_again`], as far as known.
    ///
    /// # Safety
    /// As that function's.
    unsafe fn is_found_again(&mut self, node: DyadPtr, holders: &Holders) -> bool {
        use crate::identities::read;
        let mut ends = std::mem::take(&mut self.rt.store.ends);
        let shows = |f| self.shows(f);
        let found = read::is_found_again(&mut ends, self.types, node, holders, shows);
        self.rt.store.ends = ends;
        found
    }

    /// A write at `at` that ends what `place` holds is refused where the path there keeps an address
    /// and a `free` the write runs may end the memory it points into: the new value would land there.
    ///
    /// # Errors
    /// The first `free` that may, as far as known.
    ///
    /// # Safety
    /// `place` must be a reduced dyad from the store.
    pub(crate) unsafe fn refuse_ended_address(
        &mut self,
        place: DyadPtr,
        at: usize,
    ) -> Result<(), ParseError> {
        use crate::identities::{gate, read};
        use drop_model::{walk_end, AtParse, EndStep};
        let types = self.types;
        let mut ending = Vec::new();
        let ty = gate::under(read::output_type(types, place));
        let ended =
            walk_end(types, drop_model::teardown_of_type(types, ty), AtParse, &mut |step, _| {
                match step {
                    EndStep::Free(free) => ending.push((free, self.moves_of(free))),
                    EndStep::Dyad => {
                        ending.push((std::ptr::null_mut(), vec![Moves::of_dyad(types)]))
                    }
                    EndStep::Block => {}
                }
                Ok::<(), std::convert::Infallible>(())
            });
        ended.unwrap_or_else(|never| match never {});
        ending.retain(|(free, moves)| !moves.is_empty() || self.is_unfinished(*free));
        if ending.is_empty() {
            return Ok(());
        }
        let mut ends = std::mem::take(&mut self.rt.store.ends);
        let kept = read::addresses_kept(&mut ends, types, place, |f| self.shows(f));
        self.rt.store.ends = ends;
        for pointer in kept.unwrap_or_default() {
            let holders = read::may_hold(&mut self.rt.store.ends, types, pointer);
            let anywhere = holders.is_none();
            let holders = holders.unwrap_or_default();
            if !anywhere
                && (holders.within.is_empty()
                    || holders.roots.is_empty()
                    || self.is_block_of_name(&holders))
            {
                continue;
            }
            let in_use = InUse {
                args: Rc::new([]),
                used: 0,
                holders: Rc::new(holders),
                itself: false,
                lent: false,
                parameter: std::ptr::null_mut(),
                by: By::Write { anywhere },
                function: String::new(),
                gives: false,
                called: String::new(),
                works_on: false,
                places: Vec::new(),
            };
            for (free, moves) in &ending {
                self.refuse_or_await(*free, &in_use, moves, at)?;
            }
        }
        Ok(())
    }

    /// Whether `holders` is the block that a name which is never written owns, or owned until it was
    /// moved: while the name holds it, only a line that reads the name may end it.
    ///
    /// # Safety
    /// `holders` must hold names of the store.
    unsafe fn is_block_of_name(&self, holders: &Holders) -> bool {
        let types = self.types;
        let holds = |&root: &DyadPtr| {
            !root.is_null()
                && drop_model::is_owning_place(types, root)
                && !drop_model::is_parameter(types, root)
                && !crate::identities::gate::name_has(types, root, types.mut_)
        };
        holders.written.len() == 1 && holders.roots.iter().all(holds)
    }

    /// The first use of `f` that is refused now that it may do `moves`, where there is one.
    pub(super) fn refused_in_use(
        &mut self,
        f: DyadPtr,
        uses: &[UseAt<'a>],
        moves: &[Moves],
    ) -> Option<(bodies::Spot<'a>, ParseError)> {
        uses.iter().find_map(|used| {
            // SAFETY: `f` is a function the uses were kept for, their arguments its call's.
            let error = unsafe { self.ends_in_use(f, &used.in_use, moves) }?;
            Some((used.spot.clone(), error))
        })
    }

    /// The line being parsed as it runs may do `moves`. What a call through a place may end was
    /// asked where the line was held.
    pub(super) fn note_line_ends(&mut self, moves: Moves) {
        let asks = moves == Moves::UNKNOWN || moves.asks_inside(self.types);
        if let Some(ends) = self.line_ends.as_mut().filter(|_| !asks) {
            if !ends.moves.contains(&moves) {
                ends.moves.push(moves);
            }
        }
    }

    /// `parse`, which reads what `ends` is of as it runs: refused before it runs where it ends what
    /// a call running now uses ([`Self::refuse_line_ends`]).
    pub(super) fn parse_as_it_runs<T, E>(
        &mut self,
        ends: LineEnds<'a>,
        parse: impl FnOnce(&mut Self) -> Result<T, E>,
    ) -> Result<Result<T, E>, RunError> {
        let around = self.line_ends.replace(ends);
        let built = parse(self);
        let told = self.line_ends.as_ref().is_some_and(|ends| ends.refused.is_some());
        let refused = if built.is_ok() || told { self.refuse_line_ends() } else { Ok(()) };
        self.line_ends = around;
        refused.map(|()| built)
    }

    /// The line being parsed as it runs, or the part of it about to run, is refused where what it
    /// may end is in use by a call running now: each is asked by the uses it was let through with,
    /// the innermost first.
    ///
    /// # Errors
    /// The first such use, as the line's own failure.
    pub(super) fn refuse_line_ends(&mut self) -> Result<(), RunError> {
        let Some(ends) = &self.line_ends else { return Ok(()) };
        if let Some(told) = &ends.refused {
            return Err((ends.fails)(Box::new(told.clone())));
        }
        let (text, title, fails, asked) = (ends.text, ends.title, ends.fails, ends.moves.len());
        if ends.asked < asked && !self.kept.uses.is_empty() {
            let moves = ends.moves[ends.asked..].to_vec();
            // SAFETY: `moves` holds dyads from the store.
            if let Some(mut error) = unsafe { self.ended_while_running(moves) } {
                if let ParseError::EndsInUse(ends) = &mut error {
                    ends.line = Some(text.trim().to_string());
                }
                let told = crate::report::parse_message(&error);
                let told = crate::report::render(title, text, 0, &told);
                if let Some(ends) = &mut self.line_ends {
                    ends.refused = Some(told.clone());
                }
                return Err(fails(Box::new(told)));
            }
        }
        if let Some(ends) = &mut self.line_ends {
            ends.asked = asked;
        }
        Ok(())
    }

    /// How `moves`, done by the code that runs now, end what a call around it uses, where they do.
    ///
    /// # Safety
    /// `moves` must hold dyads from the store.
    unsafe fn ended_while_running(&mut self, mut moves: Vec<Moves>) -> Option<ParseError> {
        use crate::identities::meta::is_function;
        let mut within: Vec<DyadPtr> = Vec::new();
        // What was asked since `moves` or `within` last changed, each function by the node that runs
        // it.
        let mut asked: Vec<(DyadPtr, DyadPtr)> = Vec::new();
        let mut running = self.rt.innermost_running();
        while let Some(at) = running {
            let (f, node) = (at.f, at.node);
            // SAFETY: nothing returned since `innermost_running` gave the first.
            running = at.around();
            if asked.contains(&(f, node)) {
                continue;
            }
            // What `f` ends as its caller sees it, and as that caller does it, where one of its own
            // names tells them apart.
            let named = !f.is_null() && moves.iter().any(|moves| self.is_named_by(f, moves.root));
            let apart = named.then(|| {
                let told: Vec<Moves> = moves.iter().flat_map(|&m| self.told_by(f, m)).collect();
                let hands = [self.handed_to(f, node)];
                let callers: HashSet<Moves> =
                    told.iter().flat_map(|&m| self.moves_through(f, &hands, m)).collect();
                (told, callers.into_iter().collect::<Vec<Moves>>())
            });
            let (told, callers) = match &apart {
                Some((told, callers)) => (told, callers),
                None => (&moves, &moves),
            };
            if told.is_empty() {
                return None;
            }
            let uses = self.kept.uses.get(&node).cloned().unwrap_or_default();
            #[cfg(test)]
            USES_ASKED.with(|n| n.set(n.get() + uses.len()));
            for Kept { g, in_use } in uses {
                let handed =
                    g.is_null() || matches!(in_use.by, By::Handed | By::Argument(Hands::Unknown));
                let error = if f.is_null() || g == f || !handed {
                    self.ends_in_use(f, &in_use, told)
                } else if within.contains(&g) || !is_function(g) && !within.is_empty() {
                    // What runs may be what the place `g` holds.
                    self.ends_in_use(std::ptr::null_mut(), &in_use, callers)
                } else {
                    None
                };
                if error.is_some() {
                    return error;
                }
            }
            asked.push((f, node));
            if !f.is_null() && !within.contains(&f) {
                within.push(f);
                asked.clear();
            }
            if let Some((_, callers)) = apart {
                moves = callers;
                asked.clear();
            }
        }
        None
    }

    /// Whether a caller of `f` sees what is done to `name` another way than `f` does: a name of
    /// `f`'s own, or a parameter given a value another place holds.
    ///
    /// # Safety
    /// `f` must be a function node, and `name` null or a dyad from the store.
    unsafe fn is_named_by(&self, f: DyadPtr, name: DyadPtr) -> bool {
        !name.is_null()
            && (self.lies_in_frame(f, name)
                || self.kept.is_shared(name)
                || parameter_of(f, name).is_some())
    }

    /// What `node`, which runs `f`, gives the parameters of `f`.
    ///
    /// # Safety
    /// `f` must be a function node, and `node` null or the node whose run calls it.
    unsafe fn handed_to(&self, f: DyadPtr, node: DyadPtr) -> Hands {
        if node.is_null() {
            return if is_teardown(f) { Hands::Nothing } else { Hands::Unknown };
        }
        // Through a place, a call hands no value to the function that works on one.
        let callee = self.types.through(dyad::ty(node));
        let placed = crate::identities::fn_mod::place_signature(self.types, dyad::ty(node));
        match callee == f || placed.is_some() && !takes_value(f) {
            true if (*(dyad::value(node) as *const DyadPtr)).is_null() => Hands::Nothing,
            true => Hands::Call(node),
            false => Hands::Unknown,
        }
    }

    /// How `f`, which may do `moves`, ends the memory the value of `in_use` lies in; `None` where it
    /// does not.
    ///
    /// # Safety
    /// `f` must be null or a dyad from the store, the function `in_use` names.
    unsafe fn ends_in_use(
        &mut self,
        f: DyadPtr,
        in_use: &InUse,
        moves: &[Moves],
    ) -> Option<ParseError> {
        let types = self.types;
        let known = |moves: &&Moves| {
            **moves != Moves::UNKNOWN && !moves.is_hidden(types) && !moves.asks_inside(types)
        };
        let mut ended = None;
        for &moves in moves.iter().filter(known) {
            // The end of what lies furthest out ends all it holds.
            ended = ended.max(self.ends_holder(f, in_use, moves));
        }
        let hides = |hidden: Moves| moves.contains(&hidden);
        // The caller answers for the place of a parameter, and what is not known here is asked of
        // what may move the value as it grows, not of the value itself. The node a `dyad` holds
        // stays where it is as what holds the `dyad` grows.
        // A write lands where its address leads, which whatever holds that place may end.
        let within = &in_use.holders.within;
        let written = matches!(in_use.by, By::Write { .. });
        let anywhere = in_use.by == By::Write { anywhere: true };
        let asked = within.len() - usize::from(!self.answered_for(in_use).is_null());
        let in_block = within[..asked]
            .iter()
            .take_while(|held| held.ty != types.dyad_)
            .skip(usize::from(in_use.itself))
            .any(|held| may_grow(types, held.ty));
        let ended = match ended {
            Some(k) => Ok(k),
            None if moves.iter().filter(known).any(|&m| self.ends_inside(f, in_use, m)) => {
                Err(Ends::Inside)
            }
            None if hides(Moves::UNKNOWN) && self.is_asked_where_handed(f, in_use) => return None,
            None if !in_block && !written => return None,
            None if hides(Moves::UNKNOWN) => Err(Ends::Unknown),
            None if hides(Moves::of_foreign(types)) => Err(Ends::Unknown),
            None if hides(Moves::of_dyad(types)) => Err(Ends::Dyad),
            None if anywhere && moves.iter().any(|&m| self.ends_owner(f, m)) => Err(Ends::Grows),
            None => return None,
        };
        Some(in_use.refused(ended))
    }

    /// Whether `f` ends by `moves` what owns memory, other than the value it is called on.
    ///
    /// # Safety
    /// As [`Self::ends_in_use`].
    unsafe fn ends_owner(&self, f: DyadPtr, moves: Moves) -> bool {
        parameter_of(f, moves.root) != Some(0)
            && drop_model::teardown_of_type(self.types, moves.ty) != drop_model::Teardown::Nothing
    }

    /// Whether `f`, a function the call hands on beside the value of `in_use`, ends by `moves`
    /// something that value owns, which the function called may use while it calls `f`.
    ///
    /// # Safety
    /// As [`Self::ends_in_use`].
    unsafe fn ends_inside(&self, f: DyadPtr, in_use: &InUse, moves: Moves) -> bool {
        let Holders { within, roots, .. } = &*in_use.holders;
        in_use.by == By::Handed
            && in_use.itself
            && in_use.lent
            && parameter_of(f, moves.root).is_none()
            && roots.iter().any(|&root| self.may_meet(moves.root, root))
            && within
                .first()
                .is_some_and(|own| reaches(self.types, own.ty, false, |t| t == moves.ty))
    }

    /// Whether the caller of the open function answers for what `f` does to the argument `in_use`:
    /// `f` is a parameter of it, the value a place of its own, and `f` is handed nothing the value
    /// lies in. That caller then asks, also where the value is the one the callee works on.
    ///
    /// # Safety
    /// As [`Self::ends_in_use`].
    unsafe fn is_asked_where_handed(&mut self, f: DyadPtr, in_use: &InUse) -> bool {
        let types = self.types;
        let handed_in =
            !f.is_null() && dyad::ty(f) == types.binding_ && drop_model::is_parameter(types, f);
        if !handed_in {
            return false;
        }
        let frame = Binding::read(f).storage(types);
        let Holders { within, roots, .. } = &*in_use.holders;
        let parameter = self.answered_for(in_use);
        let own = |&root: &DyadPtr| {
            !root.is_null()
                && dyad::ty(root) == types.binding_
                && Binding::read(root).storage(types) == frame
                && (root == parameter
                    || !drop_model::is_parameter(types, root)
                    || !Binding::read(root).receiver.is_null())
        };
        if !roots.iter().all(own) {
            return false;
        }
        let handed = match in_use.by {
            By::Called | By::Handed | By::Write { .. } => &in_use.args[..],
            By::Argument(Hands::Nothing) => &[],
            By::Argument(Hands::Call(call)) => null_terminated(dyad::value(call) as *const DyadPtr),
            By::Argument(Hands::Unknown) => return false,
        };
        let asked = handed.iter().all(|&arg| {
            let other = self.holders_of(arg);
            other.within.len() >= within.len() || !other.roots.iter().any(|r| roots.contains(r))
        });
        // The end of a parameter's whole value is asked where it is handed in, whatever is used.
        let whole = !parameter.is_null() && within.len() == 1;
        if asked && !whole {
            let inside = roots.iter().map(|&root| Fact::Moves(Moves::asked_inside(types, root)));
            self.note_facts(inside);
        }
        asked && !in_use.works_on
    }

    /// Which of the holders of `in_use` `f` ends by `moves`, as a place in `Holders::within`, one
    /// past the last for one further out than the path is known.
    ///
    /// # Safety
    /// As [`Self::ends_in_use`].
    unsafe fn ends_holder(&mut self, f: DyadPtr, in_use: &InUse, moves: Moves) -> Option<usize> {
        let types = self.types;
        let roots = match (parameter_of(f, moves.root), in_use.by) {
            (None, _) => vec![moves.root],
            // What the value itself owns lies no further out than it.
            (Some(i), By::Called) if i == in_use.used => return None,
            (Some(_), By::Write { .. }) => return None,
            (Some(i), By::Called) => self.holders_of(*in_use.args.get(i)?).roots,
            (Some(_), By::Handed) => vec![std::ptr::null_mut()],
            (Some(_), By::Argument(hands)) => {
                let seen = self.moves_through(f, &[hands], moves);
                seen.into_iter().map(|moves| moves.root).collect()
            }
        };
        let Holders { within, roots: held_by, last, forks, .. } = &*in_use.holders;
        let open = held_by.iter().any(|&root| stands_for_any(types, root));
        if !roots.iter().any(|&root| held_by.iter().any(|&held| self.may_meet(root, held))) {
            return None;
        }
        let at = within.iter().position(|held| held.ty == moves.ty);
        // The end of another element or field than the value ends nothing of the value's.
        let of_value = at == Some(0) && in_use.itself;
        let apart = last.zip(moves.last).is_some_and(|(last, other)| last.is_apart(other));
        // Nor does the end of one end a name's own place.
        let of_name = at.is_some_and(|at| at + 1 == within.len())
            && moves.last.is_some_and(|step| step != LastStep::Name)
            && held_by.iter().all(|&root| {
                !stands_for_any(types, root)
                    && crate::identities::gate::under(types.type_of(root)) == moves.ty
            });
        if of_name || of_value && apart && !holds_its_own(types, moves.ty) {
            return None;
        }
        // What holds a step of the path from outside it holds the outermost.
        let outermost = &within[if *forks { 0 } else { within.len().saturating_sub(1) }..];
        let holds = |ty| outermost.iter().any(|held| held.ty == ty);
        let at = at
            .or_else(|| (open && reaches(types, moves.ty, false, holds)).then_some(within.len()))?;
        let parameter = self.answered_for(in_use);
        let callers = !parameter.is_null() && at + 1 >= within.len() && !roots.contains(&parameter);
        (!callers).then_some(at)
    }
}

impl InUse {
    /// The call refused, where `ended`, a place in `Holders::within` or one past the last, is what
    /// its function ends, or else why that is not known.
    fn refused(&self, ended: Result<usize, Ends>) -> ParseError {
        // SAFETY: a holder's type is a type node from the store.
        let is_block = |ty: DyadPtr| unsafe { crate::identities::numtype::is_pointer_type(ty) };
        let Holders { within, written, kept_pointer, .. } = &*self.holders;
        // The owner of a block is the place written around the pointer to it.
        let grown =
            |held: &Holder| is_block(held.ty) && written.get(held.further_in) != Some(&held.ty);
        let own = within.first().filter(|_| self.itself);
        let (does, held) = match ended.map(|k| within.get(k)) {
            Err(Ends::Inside) => (Ends::Inside, own),
            Err(why) => (why, within.iter().find(|held| grown(held)).or(own)),
            Ok(Some(held)) if grown(held) => (Ends::Grows, Some(held)),
            Ok(held) => (Ends::Replaces, held),
        };
        let further_in = held
            .filter(|held| does != Ends::Replaces || written.get(held.further_in) == Some(&held.ty))
            .map(|held| held.further_in);
        let place = further_in
            .and_then(|further_in| self.places.len().checked_sub(further_in + 1))
            .and_then(|at| self.places.get(at).cloned());
        ParseError::EndsInUse(Box::new(EndsInUse {
            does,
            itself: held.is_some_and(|held| own.is_some_and(|own| std::ptr::eq(held, own))),
            works_on: self.works_on,
            function: self.function.clone(),
            line: None,
            by: match self.by {
                By::Called => EndsBy::Called,
                By::Handed => EndsBy::Handed { kept: self.gives && self.works_on },
                By::Argument(_) => EndsBy::Argument,
                By::Write { .. } => EndsBy::Write,
            },
            kept_pointer: match ended {
                Err(_) => *kept_pointer,
                Ok(_) => held.map_or(*kept_pointer, |held| held.kept_pointer),
            },
            called: self.called.clone(),
            place,
            value: self.places.last().cloned(),
        }))
    }
}
