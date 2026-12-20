// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! A `binding`: one per declared name, the trie entry itself. The dyad the name
//! denotes, the scope it was declared in, its range of life, its spelling and its lex
//! rank. Not the `static`-member record a type carries (`meta`).
//! `#[repr(C)]`, so the `binding` type's field offsets are the struct's.

use crate::dyad::DyadPtr;
use crate::store::Store;

use super::{Core, Cx};
use crate::dyad;

/// The rank a declared spelling has until one is written on it.
pub const DEFAULT_LEX_RANK: f64 = 0.0;

thread_local! {
    static ENDS_WRITTEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// A stamp that changes each time a name dies or lives again, so an answer about which names
/// have ended holds while it stays the same.
pub fn ends_written() -> u64 {
    ENDS_WRITTEN.get()
}

/// One per name, never per identity: `x := type i32` binds a second name to i32's own
/// dyad, so `x := pub type i32` gates what `x` points at through a gate node of its own,
/// never i32 itself.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Binding {
    /// What the name stands for: the type of its bytes for a name laid out in a frame, a
    /// field's `?` node, else the node it denotes. In the record itself this word may point
    /// at a gate node over that ([`super::gate`]); [`Binding::read`] gives what stands under
    /// it, and [`Binding::gated`] the word as it stands.
    pub dyad: DyadPtr,
    /// The enclosing scope, not the declaration node: a dyad has no parent pointer, and
    /// keying by scope makes liveness an O(1) test against the open scopes.
    pub scope: DyadPtr,
    /// The body item of `scope` that declares the name; null until the parser fills it, and at
    /// top level.
    pub start: DyadPtr,
    /// The body item holding the `move` or `free` that made the name dead (the node itself
    /// while that item is still parsing); null while the name is alive.
    pub end: DyadPtr,
    /// The spelling as a string node; a pattern identity's pattern text. Null only on a
    /// binding a test builds by hand.
    pub name: DyadPtr,
    /// `0` by default; the two fresh-spelling patterns carry `-1`. Read by the lexer at every
    /// match.
    pub lex_rank: f64,
    /// The closed-off identity whose instance holds the name's bytes: the root scope for
    /// the program frame, a `fn` node for its call frame, a type for a field's offset in
    /// each value; null for a name that denotes `dyad` itself.
    /// DESIGN ›A scope lays out its declarations; a use reaches the offset through its binding‹.
    pub frame: DyadPtr,
    pub offset: usize,
    /// The fields of a `T ?` name not yet written, an `array` node of the record's field
    /// dyads; null while none wait.
    pub unwritten: DyadPtr,
    /// The field paths under the name that a `move` or `free` reached, an `array` of bindings,
    /// each with the field as its `dyad`, its own `end` and the paths under it; null until a
    /// partial move.
    pub paths: DyadPtr,
    /// The record this one copies, an imported `pub` name's in the file; null on a name's
    /// own record. A copy holds its own `scope` and `start` alone: every other field of it is
    /// read and written on this record.
    pub origin: DyadPtr,
    /// On the spelling-less place an `x.:f` read lays over `x`'s record, `x`'s binding; null on
    /// every other binding.
    pub over: DyadPtr,
    /// On the unnamed value a type's function works on, a `static` function's, a `{ … }` entry's
    /// and a `free`'s first parameter, which a call hands where it stands: the scope of the body
    /// the function is written in, whose values it works on; null on every other binding.
    pub receiver: DyadPtr,
    /// Declared outside any function in a body the pass does not run in parse order, a loop
    /// or a branch: at parse the name holds no value yet.
    pub unmade: bool,
    /// The spelling is a pattern, keyed in the trie as the recognizer it is; any other
    /// spelling is keyed escaped, so it stands for itself.
    pub pattern: bool,
    /// Declared without a value and not yet written: a read is refused until a write fills it
    /// (›Reading a place before its first write is refused at parse‹ [[R104]]).
    pub unread: bool,
    /// Its line gives its type when it runs, and a write converts into that type.
    pub typed_at_run: bool,
    /// Its `:=`, field line or parameter line is building its value, and no `fn` or `type (…)`
    /// literal has pointed it at its node yet: no read may take it (›Every name of a scope is
    /// seen from anywhere in it; written order counts in four cases only‹ [[R372]]).
    pub building: bool,
    /// The binding site made the name the owner of the node it holds (›Holding is decided at
    /// the binding site, parameters included‹ [[R61]]).
    pub holds: bool,
    /// What its `:=` bound the name to without running it, kept where the line lands.
    pub bound: Bound,
}

/// What a name's `:=` bound it to without running it (›Reading a path runs nothing‹ [[R273]]),
/// kept so that a later line naming it reads the answer in one step (›Reading a program takes time
/// in step with its size; no walk runs once per path‹ [[R170]]).
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bound {
    Nothing,
    /// The node its line holds in a `dyad` ([`super::declare::bound_node`]).
    Node,
    /// That node, taken from a name whose node is read only when the program runs
    /// ([`super::dyad_place::node_read_at_run`]).
    NodeReadAtRun,
}

/// The frame a place's bytes lie in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Frame {
    /// The program's one frame, based at the store's arena.
    Root,
    /// A call of the `fn` node, based at the activation.
    Call(DyadPtr),
}

impl Frame {
    /// The frame the record's `frame` word names, the root scope's or a `fn` node's; `None` for
    /// a type, which lays a field out inside each value, and where no frame is given.
    ///
    /// # Safety
    /// `frame` must be null or a dyad from the store.
    unsafe fn of(types: &Core, frame: DyadPtr) -> Option<Frame> {
        if frame.is_null() {
            None
        } else if frame == types.root_scope {
            Some(Frame::Root)
        } else if crate::identities::meta::is_function(frame) {
            Some(Frame::Call(frame))
        } else {
            None
        }
    }
}

/// Where the bytes of a place lie and the type they are read by, as its binding says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Storage {
    pub frame: Frame,
    pub offset: usize,
    pub ty: DyadPtr,
}

/// What reading a node leads to: the one walk whose answer every question of one read of the node
/// takes (›Reading a program takes time in step with its size; no walk runs once per path‹
/// [[R170]]). It is a copy, good for this one read, until any other node runs or is parsed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Denoted {
    /// What the walk's first step gives, that of [`denoted`] or of [`denoted_unmarked`].
    pub node: DyadPtr,
    /// Where the walk ends, under every binding, mark and path: the node that is read.
    pub end: DyadPtr,
    /// Where `end` lies, where it is a place.
    pub storage: Option<Storage>,
}

impl Binding {
    pub fn new(dyad: DyadPtr, scope: DyadPtr, name: DyadPtr) -> Self {
        Binding {
            dyad,
            scope,
            start: std::ptr::null_mut(),
            end: std::ptr::null_mut(),
            name,
            lex_rank: DEFAULT_LEX_RANK,
            frame: std::ptr::null_mut(),
            offset: 0,
            unwritten: std::ptr::null_mut(),
            paths: std::ptr::null_mut(),
            origin: std::ptr::null_mut(),
            over: std::ptr::null_mut(),
            receiver: std::ptr::null_mut(),
            unmade: false,
            pattern: false,
            unread: false,
            typed_at_run: false,
            building: false,
            holds: false,
            bound: Bound::Nothing,
        }
    }

    pub fn is_dead(&self) -> bool {
        !self.end.is_null()
    }

    /// The trie key `spelling` enters under: the one place a spelling's key is decided.
    pub fn key(&self, spelling: &str) -> String {
        if self.pattern {
            spelling.to_string()
        } else {
            regex::escape(spelling)
        }
    }

    /// The name's bytes are in a frame of its own: a type as the frame lays a field out
    /// inside each value instead. A type identity is the one node typed by a self-typed node.
    ///
    /// # Safety
    /// `frame` must be null or a dyad from the store.
    pub unsafe fn is_storage(&self) -> bool {
        if self.frame.is_null() {
            return false;
        }
        let ty = dyad::ty(self.frame);
        dyad::ty(ty) != ty
    }

    /// Whether the name is a field, laid out inside each value of the type that is its frame.
    ///
    /// # Safety
    /// As `is_storage`.
    pub unsafe fn is_field(&self) -> bool {
        !self.frame.is_null() && !self.is_storage()
    }

    /// What a use of the name yields: the storage itself, or the dyad the name denotes.
    ///
    /// # Safety
    /// As `is_storage`; `this` must be the binding dyad these fields were read from.
    pub unsafe fn names(&self, this: DyadPtr) -> DyadPtr {
        if self.is_storage() {
            this
        } else {
            self.dyad
        }
    }

    /// Which frame: the root scope's or a `fn` node's.
    ///
    /// # Safety
    /// `frame` must be null or a dyad from the store.
    pub unsafe fn storage(&self, types: &Core) -> Option<Frame> {
        Frame::of(types, self.frame)
    }

    /// Where the bytes of the name `dyad` lie, read from its record's own words; `None` where the
    /// name is laid out in no frame.
    ///
    /// # Safety
    /// As [`Binding::read`].
    unsafe fn laid_out(types: &Core, dyad: DyadPtr) -> Option<Storage> {
        let rec = Self::shared(dyad);
        let frame = Frame::of(types, (*rec).frame)?;
        Some(Storage { frame, offset: (*rec).offset, ty: super::gate::under((*rec).dyad) })
    }

    /// Lay the name out: its bytes are `T` at `offset` in `frame`.
    ///
    /// # Safety
    /// As `Binding::read`; `ty` null or a type node, `frame` a scope, `fn` or type node.
    pub unsafe fn lay_out(dyad: DyadPtr, ty: DyadPtr, frame: DyadPtr, offset: usize) {
        let f = Self::shared(dyad);
        (*f).dyad = ty;
        (*f).frame = frame;
        (*f).offset = offset;
    }

    /// A field's offset inside each value of `ty`; the binding's `dyad` stays the field node.
    ///
    /// # Safety
    /// As `Binding::read`; `ty` a type node.
    pub unsafe fn set_field_offset(dyad: DyadPtr, ty: DyadPtr, offset: usize) {
        let f = Self::shared(dyad);
        (*f).frame = ty;
        (*f).offset = offset;
    }

    /// Store `rec` and return its dyad, the value every trie entry is and every use of the name
    /// points at.
    pub fn alloc(store: &mut Store, binding_ty: DyadPtr, rec: Binding) -> DyadPtr {
        store.alloc_binding(binding_ty, rec)
    }

    /// A copy of the record `dyad` keeps, for one more scope to enter: the same name, one record
    /// wherever it is entered (›Importing is dropping the text there, wrapped in its own scope‹
    /// [[R306]]).
    ///
    /// # Safety
    /// As `Binding::read`.
    pub unsafe fn copy_of(store: &mut Store, binding_ty: DyadPtr, dyad: DyadPtr) -> DyadPtr {
        let origin = Self::origin_of(dyad);
        let scope = (*Self::fields(origin)).scope;
        let rec =
            Binding { origin, ..Binding::new(std::ptr::null_mut(), scope, std::ptr::null_mut()) };
        Self::alloc(store, binding_ty, rec)
    }

    /// The name's own record: `dyad` itself, or the one it is a copy of.
    ///
    /// # Safety
    /// As `Binding::read`.
    pub unsafe fn origin_of(dyad: DyadPtr) -> DyadPtr {
        let origin = (*Self::fields(dyad)).origin;
        if origin.is_null() {
            dyad
        } else {
            origin
        }
    }

    /// The fields a copy holds itself, by offset, each a pointer; every other field is its
    /// origin's.
    const OWN: [usize; 3] = [
        std::mem::offset_of!(Binding, scope),
        std::mem::offset_of!(Binding, start),
        std::mem::offset_of!(Binding, origin),
    ];

    /// A copy, never a reference: a reference minted from the raw pointer would alias
    /// whatever reference a caller up the chain still holds. Each field from the record that
    /// holds it ([`Binding::holder`]).
    ///
    /// # Safety
    /// `dyad` must be a binding dyad from the store (its type the `binding` identity, its
    /// value from `Binding::alloc`).
    pub unsafe fn read(dyad: DyadPtr) -> Binding {
        let own = Self::fields(dyad);
        let mut rec = std::ptr::read(Self::shared(dyad));
        let into = std::ptr::addr_of_mut!(rec) as *mut u8;
        for offset in Self::OWN {
            *(into.add(offset) as *mut DyadPtr) =
                *((own as *const u8).add(offset) as *const DyadPtr);
        }
        rec.dyad = super::gate::under(rec.dyad);
        rec
    }

    /// The `dyad` word as the record holds it: a gate node where the name's value is gated.
    ///
    /// # Safety
    /// As `Binding::read`.
    pub unsafe fn gated(dyad: DyadPtr) -> DyadPtr {
        (*Self::shared(dyad)).dyad
    }

    /// The record whose bytes hold the field at `offset` of the name `dyad`: the copy's own for
    /// the fields it holds itself, its origin's for every other.
    ///
    /// # Safety
    /// As `Binding::read`.
    pub unsafe fn holder(dyad: DyadPtr, offset: usize) -> DyadPtr {
        if Self::OWN.contains(&offset) {
            dyad
        } else {
            Self::origin_of(dyad)
        }
    }

    /// The raw place; the setters write one field through it and no reference is created.
    ///
    /// # Safety
    /// As `Binding::read`.
    unsafe fn fields(dyad: DyadPtr) -> *mut Binding {
        dyad::value(dyad) as *mut Binding
    }

    /// The raw place of every field a copy does not hold itself: the origin's.
    ///
    /// # Safety
    /// As `Binding::read`.
    unsafe fn shared(dyad: DyadPtr) -> *mut Binding {
        Self::fields(Self::origin_of(dyad))
    }

    /// # Safety
    /// As `Binding::read`.
    pub unsafe fn set_scope(dyad: DyadPtr, scope: DyadPtr) {
        (*Self::fields(dyad)).scope = scope;
    }

    /// # Safety
    /// As `Binding::read`.
    pub unsafe fn set_dyad(dyad: DyadPtr, identity: DyadPtr) {
        (*Self::shared(dyad)).dyad = identity;
    }

    /// # Safety
    /// As `Binding::read`.
    pub unsafe fn set_start(dyad: DyadPtr, item: DyadPtr) {
        (*Self::fields(dyad)).start = item;
    }

    /// # Safety
    /// As [`Binding::replace_end`].
    pub unsafe fn set_end(dyad: DyadPtr, item: DyadPtr) {
        Self::replace_end(dyad, item);
    }

    /// # Safety
    /// As `Binding::read`; the binding's `name` must be null or a string node.
    pub unsafe fn replace_end(dyad: DyadPtr, item: DyadPtr) -> DyadPtr {
        let f = Self::shared(dyad);
        let prev = (*f).end;
        (*f).end = item;
        if prev.is_null() != item.is_null() {
            ENDS_WRITTEN.set(ENDS_WRITTEN.get() + 1);
            // A dead name gives way to a shorter one where text is cut.
            if !(*f).name.is_null() {
                crate::regex_trie::spelling_changed(super::string::text((*f).name), (*f).pattern);
            }
        }
        prev
    }

    /// # Safety
    /// As `Binding::read`; the binding's `name` must be null or a string node.
    pub unsafe fn set_lex_rank(dyad: DyadPtr, rank: f64) {
        let f = Self::shared(dyad);
        (*f).lex_rank = rank;
        let (name, off_default) = if (*f).name.is_null() {
            (None, false)
        } else {
            let name = super::string::text((*f).name);
            let fresh =
                (*f).pattern && std::str::from_utf8(name).is_ok_and(super::fresh::is_fresh_key);
            (Some(name), rank != DEFAULT_LEX_RANK && !fresh)
        };
        crate::regex_trie::rank_changed(name, (*f).pattern, off_default);
    }

    /// # Safety
    /// As `Binding::read`.
    pub unsafe fn set_pattern(dyad: DyadPtr, pattern: bool) {
        (*Self::shared(dyad)).pattern = pattern;
    }

    /// # Safety
    /// As `Binding::read`; `body` a scope node from the store.
    pub unsafe fn set_receiver(dyad: DyadPtr, body: DyadPtr) {
        (*Self::shared(dyad)).receiver = body;
    }

    /// # Safety
    /// As `Binding::read`; `fields` null or an `array` node from the store.
    pub unsafe fn set_unwritten(dyad: DyadPtr, fields: DyadPtr) {
        (*Self::shared(dyad)).unwritten = fields;
    }

    /// # Safety
    /// As `Binding::read`.
    pub unsafe fn set_unread(dyad: DyadPtr, unread: bool) {
        (*Self::shared(dyad)).unread = unread;
    }

    /// # Safety
    /// As `Binding::read`.
    pub unsafe fn set_typed_at_run(dyad: DyadPtr) {
        (*Self::shared(dyad)).typed_at_run = true;
    }

    /// # Safety
    /// As `Binding::read`.
    pub unsafe fn set_building(dyad: DyadPtr, building: bool) {
        (*Self::shared(dyad)).building = building;
    }

    /// # Safety
    /// As `Binding::read`.
    pub unsafe fn set_holds(dyad: DyadPtr) {
        (*Self::shared(dyad)).holds = true;
    }

    /// # Safety
    /// As `Binding::read`.
    pub unsafe fn set_bound(dyad: DyadPtr, bound: Bound) {
        (*Self::shared(dyad)).bound = bound;
    }

    /// The binding of the path under the name that ends at `field`, null while no `move` or
    /// `free` reached it.
    ///
    /// # Safety
    /// As `Binding::read`.
    pub unsafe fn path(dyad: DyadPtr, field: DyadPtr) -> DyadPtr {
        let paths = (*Self::shared(dyad)).paths;
        if paths.is_null() {
            return std::ptr::null_mut();
        }
        super::array::items(paths)
            .iter()
            .copied()
            .find(|&p| (*Self::shared(p)).dyad == field)
            .unwrap_or(std::ptr::null_mut())
    }

    /// # Safety
    /// As `Binding::read`; `array_ty` the `array` identity, `path` a binding dyad from the store.
    pub unsafe fn add_path(store: &mut Store, array_ty: DyadPtr, dyad: DyadPtr, path: DyadPtr) {
        let paths = (*Self::shared(dyad)).paths;
        let mut items =
            if paths.is_null() { Vec::new() } else { super::array::items(paths).to_vec() };
        items.push(path);
        (*Self::shared(dyad)).paths = super::array::build(store, array_ty, &items);
    }

    /// Whether a path under the name has ended, at any depth, so the name is dead as a whole.
    ///
    /// # Safety
    /// As `Binding::read`.
    pub unsafe fn has_ended_path(dyad: DyadPtr) -> bool {
        let paths = (*Self::shared(dyad)).paths;
        !paths.is_null()
            && super::array::items(paths)
                .iter()
                .any(|&p| !(*Self::shared(p)).end.is_null() || Self::has_ended_path(p))
    }

    /// # Safety
    /// As `Binding::read`; the binding's `name` must be null or a string node.
    pub unsafe fn spelling(dyad: DyadPtr) -> String {
        let name = (*Self::shared(dyad)).name;
        if name.is_null() {
            String::new()
        } else {
            String::from_utf8_lossy(super::string::text(name)).into_owned()
        }
    }
}

/// What reading the node a path reached gives, again while that is a reached node too
/// (›Reading a path runs nothing‹ [[R273]]); a binding stands as it is.
///
/// # Safety
/// `p` must be null or a valid dyad from the store.
pub unsafe fn reached_through(types: &Core, mut p: DyadPtr) -> DyadPtr {
    while let Some(read) = super::dyad_place::reached_read(types, p) {
        p = read;
    }
    p
}

/// A binding read as a value yields what the dyad it names yields, and a binding laid out
/// in a frame is the storage itself, so it stands; a node a path reached yields what reading
/// that node gives (›Reading a path runs nothing‹ [[R273]]); anything else passes unchanged.
/// `:` is the one read that does not hop.
///
/// # Safety
/// `p` must be null or a valid dyad from the store.
pub unsafe fn through(types: &Core, p: DyadPtr) -> DyadPtr {
    hop(types, p).0
}

/// [`through`], with the storage of a name laid out in a frame, which the hop reads to know that
/// the name stands.
///
/// # Safety
/// As [`through`].
#[inline]
unsafe fn hop(types: &Core, p: DyadPtr) -> (DyadPtr, Option<Storage>) {
    let (named, storage) = named(types, reached_through(types, p));
    match super::dyad_place::reached_read(types, named) {
        Some(read) => (read, None),
        None => (named, storage),
    }
}

/// [`hop`], the marks a path reached taken off too: the walk of [`Core::through`].
///
/// # Safety
/// As [`through`].
#[inline]
pub(crate) unsafe fn unmarked(types: &Core, mut p: DyadPtr) -> (DyadPtr, Option<Storage>) {
    loop {
        let (named, storage) = named(types, super::gate::value_under(p));
        match super::dyad_place::reached_read(types, named) {
            Some(read) => p = read,
            None => return (named, storage),
        }
    }
}

/// The node that makes what reading `p` gives, by which a line holds it: a path itself, since it
/// makes its value where it is read and not where the node it reached stands, else what
/// [`Core::through`] gives.
///
/// # Safety
/// As [`through`].
pub(crate) unsafe fn maker(types: &Core, p: DyadPtr) -> DyadPtr {
    named(types, super::gate::value_under(p)).0
}

/// The dyad the binding `p` names; `p` itself where it is laid out in a frame, with its storage,
/// and where it is no binding.
///
/// # Safety
/// As [`through`].
#[inline]
unsafe fn named(types: &Core, p: DyadPtr) -> (DyadPtr, Option<Storage>) {
    if p.is_null() || dyad::ty(p) != types.binding_ {
        return (p, None);
    }
    let storage = Binding::laid_out(types, p);
    if storage.is_some() {
        return (p, storage);
    }
    (super::gate::under(Binding::gated(p)), None)
}

/// Everything a read of `p` asks of its bindings, in one walk, its `node` what [`through`] gives.
///
/// # Safety
/// As [`through`].
#[inline]
pub(crate) unsafe fn denoted(types: &Core, p: DyadPtr) -> Denoted {
    to_end(types, p, place(types, p))
}

/// [`denoted`], its `node` what [`Core::through`] gives.
///
/// # Safety
/// As [`through`].
#[inline]
pub(crate) unsafe fn denoted_unmarked(types: &Core, p: DyadPtr) -> Denoted {
    let p = super::gate::value_under(p);
    let (node, storage) = unmarked(types, p);
    to_end(types, p, (node, storage.or_else(|| storage_of(types, node))))
}

/// The walk from its first step to its end: `asked`, the dyad that step read, and what it gave,
/// `node` with its storage.
///
/// # Safety
/// As [`through`].
#[inline]
unsafe fn to_end(
    types: &Core,
    mut asked: DyadPtr,
    (node, mut storage): (DyadPtr, Option<Storage>),
) -> Denoted {
    let mut end = node;
    while storage.is_none() {
        let next = super::gate::value_under(end);
        if next == asked {
            break;
        }
        asked = next;
        (end, storage) = place(types, asked);
    }
    Denoted { node, end, storage }
}

/// [`through`] with the storage of the node it gives, one read of `p` and no mark under it taken
/// off.
///
/// # Safety
/// As [`through`].
#[inline]
pub(crate) unsafe fn place(types: &Core, p: DyadPtr) -> (DyadPtr, Option<Storage>) {
    let (node, storage) = hop(types, p);
    (node, storage.or_else(|| storage_of(types, node)))
}

/// The storage of `p`, a binding laid out in a frame or a `field` node over a place, not read
/// through; `None` for a definition, a field's binding, a literal, any other node.
///
/// # Safety
/// `p` must be null or a valid dyad from the store.
#[inline]
pub(crate) unsafe fn storage_of(types: &Core, p: DyadPtr) -> Option<Storage> {
    if p.is_null() {
        return None;
    }
    let ty = dyad::ty(p);
    if ty == types.binding_ {
        Binding::laid_out(types, p)
    } else if ty == types.field_ {
        let (record, field) = super::instance::field_parts(p);
        let base = types.denoted(record).storage?;
        Some(Storage {
            frame: base.frame,
            offset: base.offset + super::instance::field_byte(field),
            ty: super::hole::type_in(Binding::read(field).dyad),
        })
    } else {
        None
    }
}

#[cfg(test)]
thread_local! {
    /// How many times a name's `:=` line was looked up on this thread.
    pub(crate) static LINES_FOLLOWED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The `:=` line that declares the name `name`, its origin's for a copy an import made; `None`
/// for any other dyad.
///
/// # Safety
/// `name` must be null or a dyad from the store.
pub(crate) unsafe fn declaring_line(types: &Core, name: DyadPtr) -> Option<DyadPtr> {
    if name.is_null() || dyad::ty(name) != types.binding_ {
        return None;
    }
    #[cfg(test)]
    LINES_FOLLOWED.with(|n| n.set(n.get() + 1));
    // A copy's own `start` is where the import entered it.
    let origin = Binding::origin_of(name);
    let start = Binding::read(origin).start;
    let own = !start.is_null()
        && dyad::ty(start) == types.declare_
        && super::declare::binding_of(start) == origin;
    own.then_some(start)
}

/// Whether `p` is a name whose line gives its type when it runs, so a write into it converts
/// into that type (›A type known only when the program runs still works; what needs it is parsed
/// when its line runs‹ [[R377]]).
///
/// # Safety
/// `p` must be null or a valid dyad from the store.
pub unsafe fn typed_at_run(types: &Core, p: DyadPtr) -> bool {
    !p.is_null() && dyad::ty(p) == types.binding_ && Binding::read(p).typed_at_run
}

/// Whether `p` is a name still building its value, which no read may take yet
/// ([`Binding::building`]).
///
/// # Safety
/// `p` must be null or a valid dyad from the store.
pub unsafe fn building(types: &Core, p: DyadPtr) -> bool {
    !p.is_null() && dyad::ty(p) == types.binding_ && Binding::read(p).building
}

/// Give the `binding` type its layout and spelling at the end of the build: its fields
/// wait for `dyad`, `@`, and `array` to exist. Each is read from outside, so each is `pub`,
/// its type a relation node holding `pub_gates`.
pub(super) fn register_type(
    cx: &mut Cx,
    scope_ty: DyadPtr,
    array_ty: DyadPtr,
    dyad_ty: DyadPtr,
    f64_ty: DyadPtr,
    u64_ty: DyadPtr,
    pub_gates: super::gate::Gates,
) {
    let binding_ = cx.binding_;
    let scope = super::scope::mint(cx.store, scope_ty, std::ptr::null_mut(), 0, 0);
    let mut fields = Vec::with_capacity(8);
    let mut bindings = Vec::with_capacity(8);
    // SAFETY: `dyad_ty` is the type node `Core::build` minted.
    let at_dyad = unsafe { super::pointer::early_pointer_type(cx, dyad_ty) };
    // `name` is a place of type `string`: eight bytes holding the string node's address.
    let typed = [
        ("dyad", at_dyad),
        ("scope", at_dyad),
        ("start", at_dyad),
        ("end", at_dyad),
        ("name", cx.string_),
        ("lex_rank", f64_ty),
        ("frame", at_dyad),
        ("offset", u64_ty),
    ];
    for (i, (name, ty)) in typed.into_iter().enumerate() {
        // SAFETY: `pub_gates` is what `gate::early_gates` gave, and `ty` a type node.
        let gated = unsafe { super::gate::early_over(cx.store, pub_gates, ty) };
        let field = super::hole::build(cx.store, cx.unknown, gated, std::ptr::null_mut());
        let binding = cx.declare_in(scope, name, field);
        // SAFETY: `binding` was just minted by `declare_in`; `binding_` is the type node.
        unsafe { Binding::set_field_offset(binding, binding_, i * 8) };
        fields.push(field);
        bindings.push(binding);
    }
    // The Logos-visible fields come first and are each one word; the rest is the seed's.
    debug_assert_eq!(fields.len() * 8, std::mem::offset_of!(Binding, unwritten));
    let fields_arr = super::array::build(cx.store, array_ty, &fields);
    let bindings = super::array::build(cx.store, array_ty, &bindings);
    let layout = super::meta::record_layout(
        cx.store,
        scope,
        fields_arr,
        bindings,
        super::meta::Extent { size_bytes: (fields.len() * 8) as u64, align: 8 },
        std::ptr::null_mut(),
        super::meta::prec::APPLY,
        crate::parse::Assoc::Left,
        cx.derived_parse,
    );
    // SAFETY: `binding_` is the type node minted at the head of the build.
    unsafe { dyad::set_head(binding_, layout) };
    cx.declare("binding", binding_);
    cx.placings.insert(binding_, super::place::by_frame);
}
