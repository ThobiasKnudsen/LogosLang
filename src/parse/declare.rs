// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! Declarations: `:=`, `?`, `dyad`, the binding, what a write must be granted by, ownership
//! marks, and the unwritten-fields rule.

use std::rc::Rc;

use super::*;
use crate::dyad;
use crate::identities::drop_model::{teardown_of, teardown_of_type, ExitItem, Teardown};
use crate::identities::gate::{self, Gates};
use crate::identities::start::Start;

/// What follows a member in a path, which decides whether the path reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Next {
    /// `=`: the path is written.
    Write,
    /// `.` and another member; `checked_after` where that step checks the path again.
    Dot { checked_after: bool },
    /// `(`: the member is called.
    Call,
    /// Anything else: the place is read.
    Read,
}

/// A declaration's right side as parsed: its cell, where it starts, and how many comments its line
/// had lifted before it.
pub(super) struct DeclaredRead {
    cell: Cell,
    from: usize,
    prose: usize,
}

/// What `:=` makes of a right side ([`Parser::settle_declared`]): the cell, the right side with
/// its attributes on it, the value that lands without them, and those attributes, the one read of
/// what the declaration is.
pub(super) struct Settled {
    cell: Cell,
    rhs: DyadPtr,
    value: DyadPtr,
    gates: Gates,
    typed_at_run: bool,
    unwritten: bool,
}

impl Settled {
    /// The cell the right side gave, as `:=` makes it, the value that lands without its
    /// attributes, and those attributes.
    pub(super) fn parts(&self) -> (Cell, DyadPtr, Gates) {
        (self.cell, self.value, self.gates)
    }

    /// The right side as written, its attributes on it.
    pub(super) fn rhs(&self) -> DyadPtr {
        self.rhs
    }

    /// This declaration with its value replaced by `value`, what it became on landing in the
    /// place's type.
    pub(super) fn landed(self, value: DyadPtr) -> Self {
        Self { value, ..self }
    }

    /// Whether the declaration is `static`, as the attributes its value carries say, whatever
    /// word wrote them (›A type's attributes are one relation node, its type: `x := mut i32 5`;
    /// the binding holds none‹ [[R381]]).
    pub(super) fn is_static(&self, types: &Core) -> bool {
        // SAFETY: `gates` came from this store.
        unsafe { crate::identities::gate::words_of(self.gates) }.contains(&types.static_)
    }
}

/// Why a place of the type `t` has no layout.
///
/// # Safety
/// `t` must be a type node from the store.
unsafe fn no_place(t: DyadPtr) -> ParseError {
    use crate::identities::meta;
    if meta::kind_of(t).is_some() && !meta::built(t) && !meta::given_up(t) {
        ParseError::TypeNotBuilt
    } else {
        ParseError::NonNumericDeclaredType
    }
}

impl<'a> Parser<'a> {
    /// A write into a name is granted by its own binding, and into a place reached by a path by
    /// every binding along it; the constructor's fill of its fresh node is granted; a write of a
    /// name's `lex_rank` is decided by the scope it is written from; a place reached no such way
    /// passes here.
    pub(crate) fn check_write(&self, target: &Cell) -> Result<(), ParseError> {
        use crate::identities::read::{place_of, Place};
        use crate::identities::this;
        let node = target.value(self.types);
        // SAFETY: `target` holds a reduced dyad from the store and a null or `array` path; a
        // fill's binding and an `x.:f` read's are binding dyads.
        unsafe {
            if let Some(binding) = self.types.binding_read_of(node) {
                if crate::identities::read::is_lex_rank_field(self.types, node) {
                    return self.check_lex_write(binding);
                }
            }
            let fill = this::is_field_read(self.types, node) && this::is_fill(self.types, node);
            if fill || this::is_named(self.types, node) {
                return Ok(());
            }
            if target.path.is_null() && dyad::ty(node) == self.types.binding_ {
                return self.check_gates(&[node]);
            }
            // A call's place lies behind the dereference its body ends in, so the path before the
            // call grants nothing (›`a[k]` is an application, exactly as `a(k)`‹ [[R227]]).
            if let Some(Place::Call(_)) = place_of(self.types, node) {
                return self.check_through_pointer(node);
            }
            let path = self.path_of(target);
            let entry = usize::from(self.access_entry(node));
            self.check_gates(&path[entry.min(path.len())..])?;
            self.check_through_pointer(node)
        }
    }

    /// Whether `node` is a field of the value the `read` or `write` slot being read runs on,
    /// written with the entry its line starts with (›Fields start writable by the type's own
    /// code‹ [[R126]]).
    ///
    /// # Safety
    /// `node` must be a reduced dyad from the store.
    unsafe fn access_entry(&self, node: DyadPtr) -> bool {
        use crate::identities::this;
        let Some(def) = self.about_value().filter(|d| d.in_access) else {
            return false;
        };
        let mut at = node;
        while let Some((into, _)) = this::field_step(self.types, at) {
            at = into;
        }
        at != node && at == def.this_param
    }

    /// A write into a place a path reaches from a dereference, `p@ = …` or `p@.f.g = …`, is
    /// granted by what the pointer points at, as each field after it grants its own step
    /// (›An access along a path needs every gate on the path to grant it‹ [[R122]]), but for the
    /// first write of the cell past a type's last element ([`Self::is_slot_past_size`]). A call
    /// that ends in a dereference, `a[0]`, is that dereference (›`a[k]` is an application,
    /// exactly as `a(k)`‹ [[R227]]).
    ///
    /// # Safety
    /// `node` must be null or a reduced dyad from the store.
    unsafe fn check_through_pointer(&self, node: DyadPtr) -> Result<(), ParseError> {
        use crate::identities::read::{place_of, Place};
        use crate::identities::{pointer, this};
        let types = self.types;
        let mut at = node;
        while !at.is_null() {
            // A field reached through its type's slots lies in the place the path names.
            if let Some(place) = crate::identities::slots::place_beneath(types, at) {
                at = place;
                continue;
            }
            if let Some(Place::Call(call)) = place_of(types, at) {
                at = call.tail();
                continue;
            }
            if dyad::ty(at) == types.deref_ {
                let into_result = crate::identities::union::member_of_place(types, at)
                    .is_some_and(|place| self.is_result_place(place));
                let first_write = at == node && self.is_slot_past_size(at);
                if into_result || first_write || pointer::writes_through(types, at) {
                    return Ok(());
                }
                return Err(ParseError::PointeeNotMutable);
            }
            let Some((into, _)) = this::field_step(types, at) else { break };
            at = into;
        }
        Ok(())
    }

    /// A write at a name's lex level, admitted from the scope that declares it and the scopes
    /// below; `mut` guards the value and has no part in it. ›Two levels: the binding
    /// is the lex level, the dyad is the value level‹ [[R284]]
    ///
    /// # Safety
    /// `binding` must be a binding dyad from the store.
    unsafe fn check_lex_write(&self, binding: DyadPtr) -> Result<(), ParseError> {
        if self.cx.scopes.is_open(Binding::read(binding).scope) {
            Ok(())
        } else {
            Err(ParseError::LexOutsideScope(Box::new(Binding::spelling(binding))))
        }
    }

    /// `value`, written into `place`: where `place` is a name whose type its declaring line gives
    /// when it runs, `value` landed in the type of the node it holds now, as into a place
    /// declared with that type (›A type known only when the program runs still works; what needs
    /// it is parsed when its line runs‹ [[R377]]); any other value as it is. The pass knows no
    /// such type, so there the write is the checked error: its line waits for the run.
    ///
    /// # Safety
    /// `place` and `value` must be reduced dyads from the store.
    pub(crate) unsafe fn land_in_run_type(
        &mut self,
        place: DyadPtr,
        value: DyadPtr,
    ) -> Result<DyadPtr, ParseError> {
        let types = self.types;
        if !crate::binding::typed_at_run(types, place) {
            return Ok(value);
        }
        let held = self.settled_type(place);
        if held == place {
            return Err(self.known_at_run());
        }
        crate::identities::land(self.rt.store, types, value, dyad::ty(held))
    }

    /// An `=` into `place`, read before its right side, where the place's type is known only when
    /// the program runs and the write waits for it: in a body, before the right side is parsed,
    /// so the write is held from its `=`, with the place it writes ([`Self::land_in_run_type`]).
    pub(crate) fn write_waits(&self, place: &Cell) -> Result<(), ParseError> {
        let target = place.value(self.types);
        // SAFETY: a read target holds a reduced dyad from the store.
        let waits = self.waits_here()
            && unsafe {
                crate::binding::typed_at_run(self.types, target)
                    && self.settled_type(target) == target
            };
        if waits {
            return Err(ParseError::WaitsForRun(Some(Box::new(*place))));
        }
        Ok(())
    }

    /// The bindings a write into the cell's node must be granted by: the cell's path, or
    /// for a field read outside the type's own parse the field's binding and those of the fields
    /// it is read through, `p.x` both `p`'s and `x`'s.
    pub(super) fn path_of(&self, cell: &Cell) -> Vec<DyadPtr> {
        use crate::identities::this;
        // SAFETY: a cell's path is null or an `array` node, its dyad null or a dyad from the
        // store, and a field read's binding operand null or a binding dyad.
        unsafe {
            if !cell.path.is_null() {
                return crate::identities::array::items(cell.path).to_vec();
            }
            let node = cell.value(self.types);
            if node.is_null()
                || !this::is_field_read(self.types, node)
                || this::is_fill(self.types, node)
            {
                return Vec::new();
            }
            self.fields_to(node).1
        }
    }

    /// The bindings a write into what `node` reads must be granted by: the name it starts at, but
    /// for the value a body is about, which has none, then each field.
    ///
    /// # Safety
    /// `node` must be a reduced dyad from the store.
    unsafe fn path_to(&self, node: DyadPtr) -> Vec<DyadPtr> {
        let (root, mut path) = self.fields_to(node);
        let about = self.cx.definitions.iter().any(|d| d.this_param == root);
        if !root.is_null() && dyad::ty(root) == self.types.binding_ && !about {
            path.insert(0, root);
        }
        path
    }

    /// What the fields `node` is read through start at, and those fields' bindings in order.
    ///
    /// # Safety
    /// `node` must be a reduced dyad from the store.
    unsafe fn fields_to(&self, node: DyadPtr) -> (DyadPtr, Vec<DyadPtr>) {
        let (mut at, mut path) = (node, Vec::new());
        while let Some((into, binding)) = crate::identities::this::field_step(self.types, at) {
            if !binding.is_null() {
                path.push(binding);
            }
            at = into;
        }
        path.reverse();
        (at, path)
    }

    /// Whether a line can write the place a path starts at, the name or `static` member `root`,
    /// after it is declared: without `mut` there, nothing along the path is ever written (›An
    /// access along a path needs every gate on the path to grant it‹ [[R122]]). A path that
    /// starts at no name, such as `p@.a`, can be written.
    ///
    /// # Safety
    /// `root` must be null or a dyad from the store.
    pub(super) unsafe fn place_changes(&self, root: DyadPtr) -> bool {
        root.is_null()
            || dyad::ty(root) != self.types.binding_
            || Binding::read(root).is_field()
            || crate::identities::gate::name_has(self.types, root, self.types.mut_)
    }

    fn check_gates(&self, path: &[DyadPtr]) -> Result<(), ParseError> {
        // The body writes its own result, and a member of a `T!` one, which no caller may, but
        // not its tag (›A scope's value is what it evaluates to, and `return` is an optional early
        // exit from the enclosing function‹ [[R207]]); what lies inside grants as it does anywhere.
        let path = match path {
            [place, rest @ ..] if self.is_result_place(*place) => {
                use crate::identities::union;
                // SAFETY: a result place is a binding dyad laid out with its type.
                let ty = unsafe { Binding::read(*place).dyad };
                // SAFETY: `ty` is a union type where `is_union` holds.
                let member = |line: &DyadPtr| unsafe {
                    union::is_union(self.types, ty) && union::member_bindings(ty).contains(line)
                };
                match rest {
                    [line, inside @ ..] if member(line) => inside,
                    _ => rest,
                }
            }
            _ => path,
        };
        for &binding in path {
            // SAFETY: the path holds binding dyads from the store.
            unsafe {
                if !crate::identities::gate::name_has(self.types, binding, self.types.mut_) {
                    return Err(ParseError::NotMutable(Box::new(Binding::spelling(binding))));
                }
            }
        }
        Ok(())
    }

    /// A `static` function that writes a field of its value meets the gates `receiver.f = …`
    /// would, and one called on a value just made the gates of that value's type (›A `static`
    /// function writes the value it is called on, and respects `mut`‹ [[R239]]).
    ///
    /// # Safety
    /// `member` must be a reduced dyad from the store.
    pub(super) unsafe fn check_receiver_write(
        &mut self,
        receiver: &Cell,
        member: DyadPtr,
    ) -> Result<(), ParseError> {
        let f = self.types.through(member);
        let writes = fn_receiver(f) & RECEIVER_WRITES != 0;
        if !writes && !self.is_unfinished(f) {
            return Ok(());
        }
        match self.receiver_writable(receiver) {
            Err(refused) if !writes => self.refuse_if_uses(f, RECEIVER_WRITES, refused),
            writable => writable,
        }
    }

    /// # Safety
    /// `receiver` must hold null or a reduced dyad from the store.
    unsafe fn receiver_writable(&mut self, receiver: &Cell) -> Result<(), ParseError> {
        use crate::identities::gate;
        use crate::identities::read::{self, unheld, Unheld};
        let node = receiver.path_node(self.types);
        match unheld(&mut self.rt.store.ends, self.types, node) {
            Some(Unheld::Within) => return Err(ParseError::UnheldTarget),
            Some(Unheld::Value)
                if gate::has(gate::marked_type(self.types, node), self.types.mut_) =>
            {
                return Ok(())
            }
            Some(Unheld::Value) => return Err(ParseError::MadeNotMutable),
            None => {}
        }
        let holder = crate::identities::hashmap::outermost_map(self.types, node);
        // stand-in for #1153
        if holder != node && read::output_type(self.types, node) == self.types.dyad_ {
            return Err(ParseError::BadAssignTarget);
        }
        // A map kept in another is written through the place that holds the outer one.
        let path = if holder == node { self.path_of(receiver) } else { self.path_to(holder) };
        if !path.is_empty() {
            self.check_gates(&path)?;
        } else if !self.cx.member_root.is_null() {
            self.check_gates(&[self.cx.member_root])?;
        }
        self.check_through_pointer(receiver.value(self.types))
    }

    /// `=` over a field of the value a `static` function is reading.
    ///
    /// # Errors
    /// As [`Self::note_receiver_use`]'s.
    ///
    /// # Safety
    /// `target` must be a reduced dyad from the store.
    pub(crate) unsafe fn note_receiver_write(&mut self, target: DyadPtr) -> Result<(), ParseError> {
        let target = self.types.through(target);
        if !crate::identities::this::is_field_read(self.types, target) {
            return Ok(());
        }
        let own_field = crate::identities::this::field_step(self.types, target);
        // A field reached through another, `p.x`, lies in the value too.
        let mut this = target;
        while let Some((into, _)) = crate::identities::this::field_step(self.types, this) {
            this = into;
        }
        let here = self.cx.scopes.current();
        let Some(def) = self.cx.definitions.last_mut() else { return Ok(()) };
        // Writing the field frees the block moved out of, where the move's scopes still stand.
        if let Some((_, field)) = own_field.filter(|&(into, _)| into == def.this_param) {
            def.moved_out
                .retain(|(f, _, open)| *f != field || !here.is_some_and(|s| open.contains(&s)));
        }
        if this.is_null() || this != def.this_param {
            return Ok(());
        }
        self.note_receiver_use(RECEIVER_WRITES)
    }

    pub(super) fn mint_binding(
        &mut self,
        identity: DyadPtr,
        scope: DyadPtr,
        spelling: &[u8],
    ) -> DyadPtr {
        let name =
            crate::identities::string::build_text(self.rt.store, self.types.string_, spelling);
        let mut rec = Binding::new(identity, scope, name);
        rec.unmade = self.cx.runtime_depth > 0 && !self.in_fn_body();
        Binding::alloc(self.rt.store, self.types.binding_, rec)
    }

    /// One binding per declared name, a dyad of type `binding` (›One binding per declared
    /// name‹ [[R119]]); an error is reported at `at`, the name's own offset, so the caret lands
    /// on the name.
    pub(crate) fn declare_name(
        &mut self,
        name: &str,
        identity: DyadPtr,
        at: usize,
    ) -> Result<DyadPtr, ParseError> {
        self.declare_spelling(name, false, identity, at)
    }

    /// `declare_name` for a spelling that is a name or, with `pattern`, a pattern.
    pub(crate) fn declare_spelling(
        &mut self,
        spelling: &str,
        pattern: bool,
        identity: DyadPtr,
        at: usize,
    ) -> Result<DyadPtr, ParseError> {
        let scope = self.cx.scopes.current().expect("declare needs an open scope");
        let binding = self.mint_binding(identity, scope, spelling.as_bytes());
        // SAFETY: `binding` was minted by `Binding::alloc` just above.
        unsafe { Binding::set_pattern(binding, pattern) };
        if self.in_type_body_lines() {
            return self.declare_member(scope, spelling, binding, at);
        }
        self.enter_binding(spelling, binding, at)
    }

    /// The line being read is one of a type body's own, whose names are its `static` members.
    pub(super) fn in_type_body_lines(&self) -> bool {
        self.cx.definitions.last().is_some_and(|def| self.cx.scopes.current() == Some(def.scope))
    }

    /// `binding`, a member of the type `scope` is a scope of, entered under `spelling` there and
    /// checked against its siblings alone: in a type body, every member its fields' scope and its
    /// own scope hold, which are one scope's declarations (›Name resolution: a bare name is the
    /// innermost declaration of its spelling, each leading dot skips one more outward, and a
    /// spelling is declared again only in another scope‹ [[R335]]). A failure is reported at `at`.
    pub(super) fn declare_member(
        &mut self,
        scope: DyadPtr,
        spelling: &str,
        binding: DyadPtr,
        at: usize,
    ) -> Result<DyadPtr, ParseError> {
        let siblings = match self.cx.definitions.last() {
            Some(def) if def.block.0 == scope || def.scope == scope => vec![def.block.0, def.scope],
            _ => vec![scope],
        };
        self.declare_into(spelling, binding, scope, &siblings, at)
    }

    /// [`ScopeStack::declare_in`], refused also below a use in `scope` that read the spelling
    /// further out (stand-in for #356); a failure is reported at `at`.
    fn declare_into(
        &mut self,
        spelling: &str,
        binding: DyadPtr,
        scope: DyadPtr,
        siblings: &[DyadPtr],
        at: usize,
    ) -> Result<DyadPtr, ParseError> {
        let scopes = &mut self.cx.scopes;
        let types = self.types;
        // SAFETY: the caller hands a binding dyad from the store.
        let declared = unsafe {
            if scopes.read_above(self.trie, spelling, binding, scope, siblings, at) {
                Err(ResolveError::ReadAbove(spelling.to_string()))
            } else {
                scopes.declare_in_with_brackets(
                    self.trie,
                    spelling,
                    binding,
                    scope,
                    siblings,
                    &|id| types.is_bracket(id),
                )
            }
        };
        if let Err(e) = declared {
            self.cx.pos = at;
            return Err(ParseError::Resolve(e));
        }
        Ok(binding)
    }

    /// Enter a minted binding under its spelling in the open scope, refused where the spelling is
    /// live in one of [`Self::declaring_scopes`]. A failure is reported at `at`.
    pub(crate) fn enter_binding(
        &mut self,
        spelling: &str,
        binding: DyadPtr,
        at: usize,
    ) -> Result<DyadPtr, ParseError> {
        let scope = self.cx.scopes.current().expect("declare needs an open scope");
        let siblings = self.declaring_scopes();
        self.declare_into(spelling, binding, scope, &siblings, at)
    }

    /// The scopes a name declared here meets: the open scope, and where that is a function's body,
    /// its parameters, as one scope with them: stand-in for Question 387.
    pub(crate) fn declaring_scopes(&self) -> Vec<DyadPtr> {
        let scopes = &self.cx.scopes;
        let scope = scopes.current().expect("declare needs an open scope");
        let params = self
            .cx
            .frames
            .last()
            .filter(|f| scopes.depth() == f.below + 2)
            .and_then(|f| scopes.open.get(f.below).copied());
        std::iter::once(scope).chain(params).collect()
    }

    /// Checked against its siblings alone; a failure is reported at `at`.
    pub(super) fn declare_field_name(
        &mut self,
        name: &str,
        identity: DyadPtr,
        at: usize,
    ) -> Result<DyadPtr, ParseError> {
        let scope = self.cx.scopes.current().expect("declare needs an open scope");
        let binding = self.mint_binding(identity, scope, name.as_bytes());
        // SAFETY: `binding` was minted by `Binding::alloc` just above.
        if let Err(e) = unsafe { self.cx.scopes.declare(self.trie, name, binding) } {
            self.cx.pos = at;
            return Err(ParseError::Resolve(e));
        }
        Ok(binding)
    }

    /// Whether `d` is a read of a field that owns what it holds (`copy::is_owning_read`), for
    /// `=`, `move` and `free` to consult.
    pub(crate) fn is_owning_read(&self, d: DyadPtr) -> bool {
        // SAFETY: `d` is null or a reduced dyad from the store.
        !d.is_null() && unsafe { crate::identities::copy::is_owning_read(self.types, d) }
    }

    /// Whether the name owns the node it holds, as its binding site decided.
    ///
    /// # Safety
    /// `binding` must be a binding dyad from the store.
    pub(crate) unsafe fn owns_node(&self, binding: DyadPtr) -> bool {
        Binding::read(binding).holds
    }

    /// As [`crate::identities::drop_model::name_holds`].
    ///
    /// # Safety
    /// `binding` must be a binding dyad from the store.
    pub(crate) unsafe fn name_holds(&self, binding: DyadPtr) -> bool {
        crate::identities::drop_model::name_holds(self.types, binding)
    }

    /// The binding site of a node whose type fills the instances' `free`: the name owns it
    /// and its scope holds it.
    ///
    /// # Safety
    /// `binding` must be the binding dyad being declared, laid out as a node's place.
    unsafe fn hold_node(&mut self, binding: DyadPtr) {
        Binding::set_holds(binding);
        self.hold(binding);
    }

    /// The binding site made `binding` an owner: the scope that holds it runs its value's
    /// teardown at its end (DESIGN ›Holding is decided at the binding site, parameters
    /// included‹). That scope is the name's own, or the program for a `static` place, which
    /// lives as long as the program.
    pub(super) fn hold(&mut self, binding: DyadPtr) {
        let types = self.types;
        let once = self.cx.once_at == Some(self.cx.frames.len())
            && self.cx.once_open == self.cx.open.len();
        let (open, from) = if once {
            let program = self.program_scope();
            // The line the pass runs now makes it, which may be one read before the last.
            let from = program.ran + 1;
            (program, from)
        } else {
            let open = self.cx.open.last_mut().expect("a name is declared in an open scope");
            let from = open.lines + 1;
            (open, from)
        };
        let item = ExitItem { what: binding, from, end: None };
        // SAFETY: a binding site holds a binding dyad from the store.
        unsafe { open.exit.push(types, item) };
    }

    /// The program's own scope, whichever sub-parses are open over it.
    pub(super) fn program_scope(&mut self) -> &mut OpenScope {
        std::iter::once(&mut self.cx)
            .chain(&mut self.outer)
            .filter_map(|cx| cx.open.first_mut())
            .find(|open| open.program)
            .expect("the program's scope is open")
    }

    /// The open scope whose end holds `place`, innermost first.
    pub(super) fn holder_of(&self, place: DyadPtr) -> Option<usize> {
        self.held_by(place).map(|(holder, _)| holder)
    }

    /// The open scope whose end holds `place`, innermost first, and the item there that holds it.
    pub(super) fn held_by(&self, place: DyadPtr) -> Option<(usize, exit_list::At)> {
        // SAFETY: held places and `place` are dyads from the store.
        let keys = unsafe { exit_list::place_keys(self.types, place) };
        let mut open = self.cx.open.iter().enumerate().rev();
        open.find_map(|(depth, s)| s.exit.find(&keys).map(|at| (depth, at)))
    }

    /// `node` has emptied `ended`'s place: its name is dead from here on (DESIGN ›`move` and
    /// `free` are static: the parse marks the name dead‹). Each scope from the one that held it
    /// inward settles, when its line closes, that it holds the name up to that line, and an
    /// `if` reads which of its arms ended it.
    pub(crate) fn mark_dead(&mut self, ended: Ended, node: DyadPtr) {
        if self.cx.dropping > 0 {
            return;
        }
        if !ended.is_name() {
            // SAFETY: `ended` holds the name's binding and the field bindings its path reads.
            unsafe {
                self.end_held_path(&ended);
                self.end_path(ended, node);
            }
            return;
        }
        // SAFETY: `ended.binding` is the binding the resolver returned for the operand.
        unsafe { self.cx.scopes.mark_dead(ended.binding, node) };
        // A borrow ends its name alone.
        // SAFETY: as above.
        if unsafe { self.name_holds(ended.binding) } {
            self.note_ended(ended.binding);
        }
    }

    /// The held `place` ended here: each scope from the one that holds it inward settles that
    /// at its line's close, and the log tells an `if` which arm ended it. Two arms of an `if`
    /// may each end it, so each line notes it once.
    fn note_ended(&mut self, place: DyadPtr) {
        let note = |list: &mut Vec<DyadPtr>| {
            if !list.contains(&place) {
                list.push(place);
            }
        };
        let holder = self.holder_of(place).unwrap_or_else(|| {
            // An owner no open scope holds is an earlier REPL line's, whose items the
            // session's scope keeps: held from outside everything this line opened.
            note(&mut self.cx.open[0].ended_earlier);
            0
        });
        for open in &mut self.cx.open[holder..] {
            note(&mut open.ended);
        }
        self.cx.ended_log.push((place, holder));
    }

    /// The field path `ended` reaches an entry of a `{ … }` value an open scope holds: that entry
    /// ends here as a held name does, so the value's end ends only its other entries (›`move` and
    /// `free` take a field path too‹ [[R75]]). Nothing for any other path.
    ///
    /// # Safety
    /// `ended.binding` must be a name's binding dyad and `ended.path` field bindings.
    unsafe fn end_held_path(&mut self, ended: &Ended) {
        use crate::identities::{drop_model, instance};
        if !self.name_holds(ended.binding) {
            return;
        }
        let mut place = ended.binding;
        for &field in &ended.path {
            if !drop_model::ends_entry(self.types, place, field) {
                return;
            }
            place = match self.held_entry(place, field) {
                Some(entry) => entry,
                // Held by an earlier REPL line: the session splits its hold when the line ends.
                None => instance::build_field(self.rt.store, self.types, place, field),
            };
        }
        self.note_ended(place);
    }

    /// The place of entry `field` of `place` as an open scope holds it: the hold of a `{ … }`
    /// value held whole first becomes one hold per entry with an end, in written order where the
    /// value's stood, so the scope's end still ends them last declared first, and a `return`
    /// that would end the value ends those entries. `None` where no open scope holds the entry.
    ///
    /// # Safety
    /// `place` must be a name's binding or an entry place this returned, `field` an entry of its
    /// value with an end ([`crate::identities::drop_model::ends_entry`]).
    unsafe fn held_entry(&mut self, place: DyadPtr, field: DyadPtr) -> Option<DyadPtr> {
        use crate::identities::{drop_model, instance};
        let types = self.types;
        if let Some(entry) = self.cx.open.iter().find_map(|s| s.exit.entry_of(place, field)) {
            return Some(entry);
        }
        let (holder, at) = self.held_by(place)?;
        let whole = *self.cx.open[holder].exit.get(at);
        let entries = drop_model::held_entries(self.rt.store, types, place)?;
        let items = entries.iter().map(|&what| ExitItem { what, from: whole.from, end: None });
        self.cx.open[holder].exit.split(types, at, items);
        for r in self.cx.frames.iter_mut().flat_map(|f| &mut f.returns) {
            if let Some(k) = r.live.iter().position(|&n| n == whole.what) {
                r.live.splice(k..=k, entries.iter().copied());
            }
        }
        entries.into_iter().find(|&e| instance::field_parts(e).1 == field)
    }

    /// `node` has ended the field path `ended`: each path binding along it under the name's
    /// entry, made on the first end that reaches it, and the last is dead from here, so the name
    /// and every path above the last are dead as a whole (DESIGN ›`move` and `free` take a field
    /// path too‹).
    ///
    /// # Safety
    /// `ended.binding` must be a name's binding dyad and `ended.path` field bindings; `node` a
    /// `move` or `free` node over the path's place.
    unsafe fn end_path(&mut self, ended: Ended, node: DyadPtr) {
        let mut path = ended.binding;
        for &field in &ended.path {
            path = self.path_below(ended.binding, path, field);
        }
        self.cx.scopes.mark_dead(path, node);
    }

    /// The path binding under `path`, the name `name` or a path binding under it, that ends at the
    /// field binding `field`, made the first time a path reaches it.
    ///
    /// # Safety
    /// `name` must be a name's binding dyad, `path` it or a path binding under it.
    unsafe fn path_below(&mut self, name: DyadPtr, path: DyadPtr, field: DyadPtr) -> DyadPtr {
        let identity = Binding::read(field).dyad;
        let below = Binding::path(path, identity);
        if !below.is_null() {
            return below;
        }
        let name = Binding::read(name);
        let spelled = format!("{}.{}", Binding::spelling(path), Binding::spelling(field));
        let below = self.mint_binding(identity, name.scope, spelled.as_bytes());
        Binding::set_start(below, name.start);
        Binding::add_path(self.rt.store, self.types.array_, path, below);
        below
    }

    /// The path binding a field path `lhs` from the name `root` reaches under its entry, null
    /// where it is no field path or no `move` or `free` reached it.
    ///
    /// # Safety
    /// `lhs` must be a reduced dyad from the store; `root` null or a binding dyad.
    unsafe fn reached_path(&self, lhs: DyadPtr, root: DyadPtr) -> DyadPtr {
        use crate::identities::this::{field_path, FieldPath};
        let held = self.settled_type(root);
        let FieldPath::From(name, fields) = field_path(self.types, lhs, root, held) else {
            return std::ptr::null_mut();
        };
        let mut path = name;
        for field in fields {
            if path.is_null() {
                break;
            }
            path = Binding::path(path, Binding::read(field).dyad);
        }
        path
    }

    /// `?`'s entry on a binding refuses every read of the value until it is
    /// written: the target of `x = …` passes, and so does `x.:…`, which reads
    /// the binding (DESIGN ›Declarations are immutable by default‹). A name with an ended path
    /// is dead as a whole: only `x.…` and `x.:…` pass (DESIGN ›`move` and `free` take a field
    /// path too‹).
    pub(super) fn check_unwritten(&mut self, cell: &Cell) -> Result<(), ParseError> {
        self.check_read(cell.binding(self.types), cell.start)
    }

    /// [`Self::check_unwritten`] of a use of `binding` written at `at`, the cursor after it.
    fn check_read(&mut self, binding: DyadPtr, at: usize) -> Result<(), ParseError> {
        if binding.is_null() {
            return Ok(());
        }
        let types = self.types;
        let next = self.next_identity();
        let next_is = |id: DyadPtr| next == Some(id);
        // SAFETY: a non-null cell binding is a binding dyad from the store.
        if unsafe { Binding::has_ended_path(binding) }
            && !next_is(types.dot_)
            && !next_is(types.raw_read_)
        {
            self.cx.pos = at;
            // SAFETY: as above.
            let name = unsafe { Binding::spelling(binding) };
            return Err(ParseError::Resolve(ResolveError::Dead(name)));
        }
        if !next_is(types.assign) && !next_is(types.declare_) && !next_is(types.raw_read_) {
            self.note_fallible_read(binding, at);
        }
        // SAFETY: as above.
        if !unsafe { Binding::read(binding) }.unread
            || next_is(types.assign)
            || next_is(types.raw_read_)
        {
            return Ok(());
        }
        // `v.f` or `v:word`: the field read or write decides, one field at a time.
        // SAFETY: as above.
        if !unsafe { Binding::read(binding) }.unwritten.is_null() && types.reads_member(next) {
            return Ok(());
        }
        self.cx.pos = at;
        if self.is_result_place(binding) {
            return Err(ParseError::ResultUnwritten);
        }
        // SAFETY: as above.
        Err(ParseError::Unwritten(Box::new(unsafe { Binding::spelling(binding) })))
    }

    /// `binding`, just declared at `at`, holds a `T!`, which a read must reach before its scope
    /// closes (›Target: errors are values (`T!`), handled by `if`, passed on by `try`…‹ [[R140]]).
    fn note_fallible_name(&mut self, binding: DyadPtr, at: usize) {
        let open = self.cx.open.last_mut().expect("a name is declared inside an open scope");
        let name = FallibleName { binding, at, read_at: None, read_again: false };
        open.fallible_names.push(name);
        self.fallible.insert(binding);
    }

    /// The note of `binding` as a name that holds a `T!`, in this parse or one it interrupted.
    fn fallible_name(&mut self, binding: DyadPtr) -> Option<&mut FallibleName> {
        if !self.fallible.contains(&binding) {
            return None;
        }
        let outer = self.outer.iter_mut().rev().map(|cx| &mut cx.open);
        std::iter::once(&mut self.cx.open)
            .chain(outer)
            .flat_map(|open| open.iter_mut().rev())
            .flat_map(|scope| scope.fallible_names.iter_mut())
            .find(|name| name.binding == binding)
    }

    /// A read of `binding` written at `at` reaches the `T!` it holds.
    fn note_fallible_read(&mut self, binding: DyadPtr, at: usize) {
        if let Some(name) = self.fallible_name(binding) {
            match name.read_at {
                None => name.read_at = Some(at),
                Some(first) if first != at => name.read_again = true,
                Some(_) => {}
            }
        }
    }

    /// Whether the read written at `at` is the only one that reached the `T!` `binding` holds.
    pub(crate) fn only_read_at(&mut self, binding: DyadPtr, at: usize) -> bool {
        self.fallible_name(binding).is_some_and(|n| n.read_at == Some(at) && !n.read_again)
    }

    /// A name of the innermost open scope whose `T!` nothing read is refused where it is
    /// declared: an error must be handled.
    pub fn check_fallible_names_read(&mut self) -> Result<(), ParseError> {
        let open = self.cx.open.last().expect("a scope is open");
        let Some(name) = open.fallible_names.iter().find(|n| n.read_at.is_none()) else {
            return Ok(());
        };
        let (binding, at) = (name.binding, name.at);
        self.cx.pos = at;
        // SAFETY: a noted name's binding is a binding dyad from the store.
        Err(ParseError::FallibleNameUnread(Box::new(unsafe { Binding::spelling(binding) })))
    }

    /// A use of `binding` in a line held for the run, written at `at` with the cursor after it,
    /// and a field `v.f` read after it: checked where the line is written as the lexer and `.`
    /// check them, since a line that writes after it changes the binding before the held line
    /// runs (›A binding's fields are read at elaboration, at the line of the read; running code
    /// never reads a binding‹ [[R286]]).
    pub(super) fn check_held_read(
        &mut self,
        binding: DyadPtr,
        at: usize,
    ) -> Result<(), ParseError> {
        self.check_read(binding, at)?;
        if !self.consume_token(self.types.dot_) {
            return Ok(());
        }
        let Some((start, len)) = self.lex_spelling() else { return Ok(()) };
        let source = self.cx.source;
        // No later step of a held line is checked where it is written, so this one checks for them.
        let next = match self.next_identity() {
            Some(id) if id == self.types.assign => Next::Write,
            Some(id) if id == self.types.dot_ => Next::Dot { checked_after: false },
            Some(id) if id == self.types.open_ => Next::Call,
            _ => Next::Read,
        };
        // SAFETY: `binding` is a binding dyad from the store, which `.` reads as its own place.
        unsafe {
            self.check_name_field(
                binding,
                std::ptr::null_mut(),
                binding,
                Some(&source[start..start + len]),
                next,
                std::ptr::null_mut(),
            )
        }
        .map(|_| ())
        .inspect_err(|_| self.cx.pos = start)
    }

    /// The `=` just built, or the line just held whose `=` writes when it runs, with the place it
    /// writes as `=` read it: the item the sibling rule reads.
    pub(crate) fn note_write(&mut self, node: DyadPtr, place: &Cell) {
        let ids = &self.types.this;
        // SAFETY: `node` is the `=` node or the held line just built.
        let ty = unsafe { dyad::ty(node) };
        if ty == self.types.tape.write {
            self.forget_narrowed();
        } else if ty == ids.write || ty == ids.store {
            // SAFETY: a field write keeps the value and the field's index first.
            let key = unsafe { crate::identities::this::field_key(self.types, node) };
            for s in &mut self.cx.open {
                s.narrowed.retain(|n| Some(n.0) != key);
            }
        }
        let scope = self.cx.scopes.current().unwrap_or(std::ptr::null_mut());
        // A path is the place's when every step of it was a member by name, from a name.
        // SAFETY: a cell's path is null or an `array` node.
        let from_name = !place.root.is_null()
            && !place.path.is_null()
            && unsafe { crate::identities::array::items(place.path) }.first() == Some(&place.root);
        let path = if from_name { place.path } else { std::ptr::null_mut() };
        self.cx.last_write =
            LastWrite { node, scope, place: place.value(self.types), fill: place.target, path };
    }

    /// The type a check has narrowed the cell, line or field to, the innermost check first.
    pub(super) fn narrowed_to(&self, key: CellKey) -> Option<DyadPtr> {
        self.cx
            .open
            .iter()
            .rev()
            .flat_map(|s| s.narrowed.iter().rev())
            .find(|n| n.0 == key)
            .map(|n| n.1)
    }

    /// `read`, a tape cell or line read, as the value a check narrowed it to, or as it stands.
    ///
    /// # Safety
    /// `read` must be a slot node or a line node the tape file built.
    pub(super) unsafe fn narrowed_read(&mut self, read: DyadPtr) -> DyadPtr {
        use crate::identities::tape;
        let types = self.types;
        let Some(ty) = tape::cell_key(types, read).and_then(|k| self.narrowed_to(k)) else {
            return read;
        };
        if ty == types.type_ {
            tape::build_cell_value(self.rt.store, types, read)
        } else if crate::identities::meta::is_node_valued(ty) {
            tape::build_cell_node(self.rt.store, types, read, ty)
        } else {
            tape::build_cell_number(self.rt.store, types, read, ty)
        }
    }

    /// After a tape edit a checked index may name another cell.
    pub(super) fn forget_narrowed(&mut self) {
        for s in &mut self.cx.open {
            s.narrowed.clear();
        }
        self.cx.narrow_next = None;
    }

    /// A statement `x = …` in the block that declared `x := T ?`, built or held for the run,
    /// lifts `?`'s read veto from that line on; a write nested in a group, an `if`, a loop or a
    /// `fn` body is no statement of that block, so it does not.
    ///
    /// # Safety
    /// `item` must be a reduced dyad from the store.
    pub unsafe fn fill_if_sibling_write(&mut self, item: DyadPtr) {
        let LastWrite { node, scope, place, fill, path } = self.cx.last_write;
        if item.is_null() || item != node {
            return;
        }
        let (name, fields) = if path.is_null() {
            (fill.0, vec![fill.1])
        } else {
            let path = crate::identities::array::items(path);
            (path[0], path[1..].to_vec())
        };
        if !name.is_null() {
            if self.fills_from(name, scope) {
                self.fill_path(name, &fields);
            }
            return;
        }
        if place.is_null()
            || dyad::ty(place) != self.types.binding_
            || !Binding::read(place).unread
            || !self.fills_from(place, scope)
        {
            return;
        }
        Binding::set_unread(place, false);
        Binding::set_unwritten(place, std::ptr::null_mut());
    }

    /// Whether a statement written in `scope` fills `binding`: one of the block that declared it
    /// does. Every copy of a file's name shares its record's mark, so only the outermost open
    /// scope that holds a copy of it fills it: stand-in for #692.
    ///
    /// # Safety
    /// `binding` must be a binding dyad from the store, and `scope` null or a scope node from it.
    unsafe fn fills_from(&self, binding: DyadPtr, scope: DyadPtr) -> bool {
        if Binding::read(binding).scope != scope {
            return false;
        }
        let Some(depth) = self.cx.scopes.position(scope) else { return true };
        if !self.imports.is_file_name(self.types, binding) {
            return true;
        }
        let origin = Binding::origin_of(binding);
        let key = Binding::read(binding).key(&Binding::spelling(binding));
        !self.trie.bindings_for_key(&key).is_some_and(|copies| {
            self.cx.scopes.open[..depth]
                .iter()
                .filter(|s| !s.is_null())
                .flat_map(|&s| copies.in_scope(s))
                .any(|&r| Binding::origin_of(r) == origin)
        })
    }

    /// What the place of the name `name` started with, its `v := T` line or a result place.
    ///
    /// # Safety
    /// `name` must be the binding dyad of a name with fields unwritten.
    unsafe fn start_of(&self, name: DyadPtr) -> Rc<Start> {
        if self.is_result_place(name) {
            Rc::new(Start::Nothing)
        } else {
            crate::identities::start::of_type(
                &self.rt.store.starts,
                self.types,
                self.types.type_of(name),
            )
        }
    }

    /// A sibling write of the place the field bindings `fields` reach from the name `name`: each
    /// place along it still unwritten under the one above is tracked by its own path binding, with
    /// what its start left unwritten from the first write into it; the last field is filled, and each
    /// place it completes is filled in the place above it (›A value of several fields is filled
    /// one field at a time‹ [[R105]]). A place already written is left as it is.
    ///
    /// # Safety
    /// `name` must be a name's binding dyad; `fields` field bindings along its value.
    unsafe fn fill_path(&mut self, name: DyadPtr, fields: &[DyadPtr]) {
        let Some((&last, through)) = fields.split_last() else { return };
        let mut places = vec![name];
        let whole = self.start_of(name);
        let mut start = &*whole;
        for &field in through {
            let place = *places.last().expect("starts with the name");
            let identity = Binding::read(field).dyad;
            let unwritten = Binding::read(place).unwritten;
            if unwritten.is_null()
                || !crate::identities::array::items(unwritten).contains(&identity)
            {
                return;
            }
            start = start.part(identity);
            let below = self.path_below(name, place, field);
            if Binding::read(below).unwritten.is_null() {
                let ty = crate::identities::hole::type_in(identity);
                if !crate::identities::meta::is_record_type(ty) {
                    return;
                }
                self.leave_unwritten(below, ty, start);
            }
            places.push(below);
        }
        for (&place, &field) in
            places.iter().rev().zip(std::iter::once(&last).chain(through.iter().rev()))
        {
            if !self.fill_field(place, field) {
                return;
            }
        }
    }

    /// Fills the field `field` of the place `place` tracks, or every field of a union, which is one
    /// place: a write of any member fills it. Whether the place is now written whole.
    ///
    /// # Safety
    /// `place` must be a binding dyad from the store, `field` a field binding of its value.
    unsafe fn fill_field(&mut self, place: DyadPtr, field: DyadPtr) -> bool {
        let unwritten = Binding::read(place).unwritten;
        if unwritten.is_null() {
            return true;
        }
        let whole = crate::identities::union::is_union(self.types, Binding::read(field).frame);
        let identity = Binding::read(field).dyad;
        let left: Vec<DyadPtr> = crate::identities::array::items(unwritten)
            .iter()
            .copied()
            .filter(|&f| !whole && f != identity)
            .collect();
        if left.is_empty() {
            Binding::set_unwritten(place, std::ptr::null_mut());
            Binding::set_unread(place, false);
            return true;
        }
        let arr = crate::identities::array::build(self.rt.store, self.types.array_, &left);
        Binding::set_unwritten(place, arr);
        false
    }

    /// What `start` leaves unwritten of the place `place` of type `t` waits for a sibling write,
    /// each field by itself.
    ///
    /// # Safety
    /// `place` must be a name's binding dyad or a path binding under one; `t` a type node, and
    /// `start` what a place of it starts with, or [`Start::Nothing`].
    unsafe fn leave_unwritten(&mut self, place: DyadPtr, t: DyadPtr, start: &Start) {
        if start.is_whole() {
            return;
        }
        Binding::set_unread(place, true);
        if !crate::identities::meta::is_record_type(t) {
            return;
        }
        let unwritten = start.left(t);
        if !unwritten.is_empty() {
            let arr = crate::identities::array::build(self.rt.store, self.types.array_, &unwritten);
            Binding::set_unwritten(place, arr);
        }
    }

    /// `v.f`, or `v:word` with no `name`, where `v` is a name, `root`, or a field path from the
    /// name `chain`, `left_path` the bindings it was reached by, the name first: the name and the
    /// field's binding it reaches when `v` is a name, nulls otherwise. A read of a field still
    /// unwritten is refused at the path's last step, a write let through: no step of a write path
    /// is a read, and the call `v.k()` of a function that works on `v` uses `v` whole, as an
    /// argument does (›A value of several fields is filled one field at a time‹ [[R105]]). Where a
    /// path under `v` ended, `v.f` is refused if `f`'s did, and so is `v.f` read whole, with no
    /// `.` after it, if a path under it did; a member that is no field, which takes `v` whole, is
    /// refused too.
    ///
    /// # Safety
    /// `root` and `chain` must be null or binding dyads from the store; `lhs` a reduced dyad;
    /// `left_path` null or an `array` of binding dyads.
    pub(super) unsafe fn check_name_field(
        &self,
        root: DyadPtr,
        chain: DyadPtr,
        lhs: DyadPtr,
        name: Option<&str>,
        next: Next,
        left_path: DyadPtr,
    ) -> Result<(DyadPtr, DyadPtr), ParseError> {
        let dotted = matches!(next, Next::Dot { .. });
        let none = (std::ptr::null_mut(), std::ptr::null_mut());
        let parent = if root.is_null() { self.reached_path(lhs, chain) } else { root };
        let t = if root.is_null() {
            crate::identities::read::output_type(self.types, lhs)
        } else {
            self.types.type_of(lhs)
        };
        let field = if !crate::identities::meta::is_record_type(t) {
            None
        } else {
            let mut scope = ScopeStack::new();
            scope.push(crate::identities::meta::record_scope_of(t));
            let fields =
                crate::identities::array::items(crate::identities::meta::record_fields_of(t));
            name.and_then(|name| scope.resolve(self.trie, name).ok())
                .filter(|r| fields.contains(&r.identity))
        };
        if !parent.is_null() && Binding::has_ended_path(parent) {
            let dead = match &field {
                None => Some(Binding::spelling(parent)),
                Some(r) => {
                    let path = Binding::path(parent, r.identity);
                    let ended = !path.is_null()
                        && (Binding::read(path).is_dead()
                            || !dotted && Binding::has_ended_path(path));
                    ended.then(|| Binding::spelling(path))
                }
            };
            if let Some(dead) = dead {
                return Err(ParseError::Resolve(ResolveError::Dead(dead)));
            }
        }
        // The name the path starts at and the fields it steps through, this one last; a member
        // that is no field takes the place before it whole.
        let mut fields = Vec::new();
        let from = if root.is_null() {
            let before = if left_path.is_null() {
                &[][..]
            } else {
                crate::identities::array::items(left_path)
            };
            match before.split_first() {
                Some((&first, rest)) if !chain.is_null() && first == chain => {
                    fields.extend_from_slice(rest);
                    chain
                }
                _ => std::ptr::null_mut(),
            }
        } else {
            root
        };
        fields.extend(field.as_ref().map(|f| f.binding));
        let reads = match (&field, next) {
            (None, _) if fields.is_empty() => {
                next == Next::Call && name.is_some_and(|name| self.works_on(t, name))
            }
            (None, _) | (Some(_), Next::Read | Next::Call) => true,
            (Some(_), Next::Write) => false,
            (Some(_), Next::Dot { checked_after }) => !checked_after,
        };
        if reads && !from.is_null() {
            if let Some(path) = self.unwritten_along(from, &fields) {
                let result = fields.is_empty() && self.is_result_place(from);
                return Err(if result {
                    ParseError::ResultUnwritten
                } else {
                    ParseError::Unwritten(Box::new(path))
                });
            }
        }
        match field.filter(|_| !root.is_null()) {
            Some(field) => Ok((root, field.binding)),
            None => Ok(none),
        }
    }

    /// The first place along the path from the name `from` through the field bindings `fields`
    /// that sibling writes have not filled, spelled `v.a.b`: one still unwritten under the place
    /// above it, or the last, `from` itself where `fields` is empty, written only in part; `None`
    /// where the path reaches written bytes.
    ///
    /// # Safety
    /// `from` must be a binding dyad from the store, `fields` field bindings along its value.
    unsafe fn unwritten_along(&self, from: DyadPtr, fields: &[DyadPtr]) -> Option<String> {
        let unwritten = Binding::read(from).unwritten;
        if unwritten.is_null() {
            return None;
        }
        let whole = self.start_of(from);
        let mut start = &*whole;
        let mut left = crate::identities::array::items(unwritten).to_vec();
        // Null once no write has reached the place, which is as its start left it.
        let mut place = from;
        let mut spelled = Binding::spelling(from);
        for &field in fields {
            let identity = Binding::read(field).dyad;
            if !left.contains(&identity) {
                return None;
            }
            spelled.push('.');
            spelled.push_str(&Binding::spelling(field));
            start = start.part(identity);
            if !place.is_null() {
                place = Binding::path(place, identity);
            }
            left = if !place.is_null() && !Binding::read(place).unwritten.is_null() {
                crate::identities::array::items(Binding::read(place).unwritten).to_vec()
            } else if matches!(start, Start::Nothing) {
                return Some(spelled);
            } else {
                start.left(crate::identities::hole::type_in(identity))
            };
        }
        Some(spelled)
    }

    /// `name := value`, or `name := static value`: one place for every context
    /// that reaches the line, every call of the function around it and every
    /// pass of the loop around it, its value made once here at the definition;
    /// the line itself then only names it.
    pub(crate) fn construct_decl(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        // A type body's member is made as its line is read, with the type.
        if self.in_type_body_lines() || !self.static_ahead() {
            return self.declare_here(tape);
        }
        let built = self.parse_in_pass(|p| p.declare_here(tape));
        if !matches!(built?, Constructed::Placed) {
            return Ok(Constructed::Decline);
        }
        let node = tape.at(0).expect("the declaration was just placed").value(self.types);
        // A name bound to a reached node holds the node, so its line runs nothing, `static` as
        // any other (›Reading a path runs nothing‹ [[R273]]).
        // SAFETY: `node` is the declare node just built.
        if unsafe { crate::identities::declare::bound_node(self.types, node) }.is_some() {
            return Ok(Constructed::Placed);
        }
        self.drain()?;
        let depth = self.cx.open.len() - 1;
        let mark = self.rt.stack_mark();
        // SAFETY: `node` is the declare node just built, its binding a binding dyad from the store.
        unsafe {
            self.run_held(depth, node, |p| p.run_on_pass(node).map_err(ParseError::Run))?;
            let binding = crate::identities::declare::binding_of(node);
            let named = self.types.through(binding);
            crate::identities::declare::set_declared(node, named);
            if crate::identities::gate::name_has(self.types, binding, self.types.mut_) {
                for frame in &mut self.cx.frames {
                    frame.statics.push(binding);
                }
            }
        }
        self.rt.stack_release(mark);
        Ok(Constructed::Placed)
    }

    /// A function body's own lines, not a type's built inside it at run.
    fn in_fn_body(&self) -> bool {
        self.cx.frames.len() > self.cx.held_depth
    }

    /// The bytes a declaration lays out belong to the program frame: outside every
    /// function, in a held `type (…)` body built at run, in a `static` initializer.
    pub(super) fn in_program_frame(&self) -> bool {
        !self.in_fn_body() || self.cx.once_at == Some(self.cx.frames.len())
    }

    /// The name's storage, laid out on the binding itself: `width` bytes of `ty` in the
    /// program frame, or the next bytes of the open function's frame. Returns the binding,
    /// what every reader of the name goes through.
    ///
    /// # Safety
    /// `binding` must be a binding dyad from the store; `ty` null or a type node.
    pub(super) unsafe fn place_for(
        &mut self,
        binding: DyadPtr,
        ty: DyadPtr,
        width: usize,
    ) -> DyadPtr {
        let (frame, offset) = if self.in_program_frame() {
            (self.types.root_scope, self.rt.store.arena_alloc(width))
        } else {
            let frame = self.cx.frames.last_mut().expect("in_program_frame saw an open function");
            let offset = frame.size;
            frame.size += width;
            (frame.frame, offset)
        };
        Binding::lay_out(binding, ty, frame, offset);
        binding
    }

    /// The result place of the function being read, the word `return` at `at` read as a name
    /// (›A scope's value is what it evaluates to, and `return` is an optional early exit from the
    /// enclosing function‹ [[R207]]): a place of its result type in its call frame, declared the
    /// first time the body reads it, unwritten until a write fills it, and held by the body, so
    /// a `return X` or a raise after a write ends what it holds.
    pub(super) fn result_place(&mut self, at: usize) -> Result<DyadPtr, ParseError> {
        match self.receiver() {
            Receiver::CommandLine => {
                return Err(self.fail_at(at, ParseError::ReturnOutsideFunction))
            }
            Receiver::Deferred => return Err(self.fail_at(at, ParseError::ReturnInDefer)),
            Receiver::Caller { .. } | Receiver::Nobody => {}
        }
        let depth = self.cx.frames.len();
        if self.cx.once_at == Some(depth) {
            return Err(self.fail_at(at, ParseError::OnceReadsUnmade));
        }
        // A line held for the run is read over stand-ins for the frames open where it was written.
        if depth <= self.cx.held_depth {
            return Err(self.fail_at(at, ParseError::ResultPlaceInHeldLine));
        }
        let types = self.types;
        let frame = self.cx.frames.last_mut().expect("a caller is a function's");
        // SAFETY: an open frame is a `fn` node, its signature written before its body parses.
        let output = unsafe { *(dyad::value(frame.frame) as *const DyadPtr).add(super::FN_OUTPUT) };
        if output == types.void_ {
            return Err(self.fail_at(at, ParseError::ResultPlaceOfVoid));
        }
        // SAFETY: a function's result is a type node from the store.
        if unsafe { crate::identities::meta::is_node_valued(output) } {
            return Err(self.fail_at(at, ParseError::ResultPlaceOfNode));
        }
        if !frame.result.is_null() {
            let place = frame.result;
            // SAFETY: a result place is a binding dyad from the store.
            if unsafe { Binding::read(place) }.is_dead() {
                let dead = ResolveError::Dead("return".into());
                return Err(self.fail_at(at, ParseError::Resolve(dead)));
            }
            return Ok(place);
        }
        let body = frame.open_below;
        let scope = self.cx.open[body].scope.expect("a function body is a block");
        let binding = self.mint_binding(output, scope, b"return");
        // SAFETY: `output` is the function's result type, a type node from the store, and
        // `binding` the binding just minted.
        unsafe {
            let width = crate::identities::by_copy::place_width(types, output);
            let frame = self.cx.frames.last_mut().expect("read above");
            Binding::lay_out(binding, output, frame.frame, frame.size);
            frame.size += width;
            frame.result = binding;
            self.leave_unwritten(binding, output, &Start::Nothing);
            let ends = teardown_of_type(types, output);
            if ends != Teardown::Nothing {
                if ends.of_record() {
                    Binding::set_holds(binding);
                }
                // The frame starts zeroed, whose end runs nothing, so it is held from this line on.
                let open = &mut self.cx.open[body];
                open.exit.push(types, ExitItem { what: binding, from: open.lines, end: None });
            }
        }
        Ok(binding)
    }

    /// Whether the lexed `cell` is the word `return` read as a name, the result place: a read
    /// `.` or `holds`, or a write `=`, stands after it, where `return X` would take a value.
    pub(super) fn reads_result_place(&mut self, cell: &Cell) -> bool {
        let types = self.types;
        self.cell_identity(cell) == types.return_
            && matches!(self.next_identity(),
                Some(id) if id == types.dot_ || id == types.union.holds || id == types.assign)
    }

    /// Whether `binding` is the result place of a function being read.
    pub(super) fn is_result_place(&self, binding: DyadPtr) -> bool {
        !binding.is_null() && self.cx.frames.iter().any(|f| f.result == binding)
    }

    /// The gates of the value the name `binding` took, written before it, are the gates of the
    /// name's type (›Gates are type nodes: `x := mut i32 5`; the record holds no gates‹
    /// [[R381]]).
    pub(super) fn gate_name(&mut self, binding: DyadPtr, gates: Gates) -> Result<(), ParseError> {
        // SAFETY: `binding` is a binding dyad from the store.
        unsafe { crate::identities::gate::add_to_name(self.rt.store, self.types, binding, gates) }
            .map_err(ParseError::Run)
    }

    /// Whether the cell at the center is the first of the value being read, only gate words
    /// standing before it.
    pub(crate) fn opens_value(&self, tape: &ParsingTape) -> bool {
        let mut k = -1;
        while let Some(cell) = tape.at(k) {
            if cell.constructed || !self.is_gate_word(cell.identity(self.types)) {
                return false;
            }
            k -= 1;
        }
        true
    }

    /// Whether `cell` is the `:=` written where it stands, pointing at the spelling's own binding,
    /// as opposed to a name or a value that holds `:=`, `b.:start:type` read off a declaration.
    pub(super) fn is_written_declare(&self, cell: &Cell) -> bool {
        cell.binding(self.types) == self.types.declare_binding
    }

    /// The gate words that open the value at the cursor, as written, and where they end; nothing
    /// is consumed.
    pub(super) fn gates_ahead(&mut self) -> (Vec<DyadPtr>, usize) {
        let at = self.cx.pos;
        let (mut words, mut end) = (Vec::new(), at);
        loop {
            let word = self.lex_spelling().and_then(|(start, len)| {
                let source = self.cx.source;
                self.cx.scopes.resolve(self.trie, &source[start..start + len]).ok()
            });
            match word.map(|r| r.identity) {
                Some(id) if self.is_gate_word(id) => {
                    words.push(id);
                    end = self.cx.pos;
                }
                _ => break,
            }
        }
        self.cx.pos = at;
        (words, end)
    }

    /// The gate words that open the value at the cursor include `static`; nothing is consumed.
    pub(super) fn static_ahead(&mut self) -> bool {
        self.gates_ahead().0.contains(&self.types.static_)
    }

    /// A word that gates the value to its right.
    pub(super) fn is_gate_word(&self, id: DyadPtr) -> bool {
        crate::identities::gate::is_word(self.types, id)
    }

    /// `name := value`: the binding is made before the value parses and points at the
    /// value's node once it exists (a `fn` publishes it before its body). Legal only
    /// opening its expression; anywhere else it declines.
    fn declare_here(&mut self, tape: &mut ParsingTape) -> Result<Constructed, ParseError> {
        // The name is the cell to the left: a word or a fresh spelling, the node `regex «…»`
        // placed, whose text is a pattern, or the node `lex «…»` placed, whose whole text is one
        // spelling (›A pattern identity is declared `regex «…» := type (…)`‹ [[R256]]); any
        // other node declines, and any other spelling is refused.
        let Some(tok) = tape.at(-1).copied() else {
            return Ok(Constructed::Decline);
        };
        // Only the `:=` written here declares. A value that gives `:=`, `void == b.:start:type`,
        // wakes this parse where it stands and is declined, and a declined node stands as its
        // own value (›A constructor's outcome is read off its own node; no holding, no
        // re-invocation‹ [[R261]]).
        if !tape.at(0).is_some_and(|c| self.is_written_declare(c)) {
            return Ok(Constructed::Decline);
        }
        let (name, pattern): (String, bool) = if tok.constructed {
            // SAFETY: a constructed cell holds a node from the store; a `regex` node's value
            // is a text blob.
            let quoted = unsafe {
                if dyad::ty(tok.value(self.types)) == self.types.regex_ {
                    Some((crate::identities::string::text(tok.value(self.types)), true))
                } else {
                    crate::identities::lex::quoted(self.types, tok.value(self.types))
                        .map(|text| (text, false))
                }
            };
            let Some((text, pattern)) = quoted else {
                return Ok(Constructed::Decline);
            };
            (String::from_utf8_lossy(text).into_owned(), pattern)
        } else {
            self.refuse_unnamed(tok.spelling(), tok.is_fresh(self.types), tok.start)?;
            (tok.spelling().to_string(), false)
        };
        if name.is_empty() {
            self.cx.pos = tok.start;
            return Err(ParseError::EmptySpelling);
        }
        // The name is read as its text, so a `lex «…»` node there never runs.
        if let Some(at) = tape.at(0).map(|c| c.start) {
            self.runs_inside(tok.start, at);
        }
        let node = self.declare_value(&name, pattern, tok.start)?;
        tape.remove(-1); // the name token, consumed
        tape.place(node);
        Ok(Constructed::Placed)
    }

    /// A spelling written bare left of `:=`, at `at`, is a name: a word, or a spelling no
    /// declaration has yet; an operator, a bracket or a leading dot is refused, since a spelling
    /// of other characters is declared quoted, `lex «+» := …` (›A pattern identity is declared
    /// `regex «…» := type (…)`‹ [[R256]]), and `.x` reads a declaration further out, which no
    /// declaration makes.
    pub(super) fn refuse_unnamed(
        &mut self,
        spelling: &str,
        fresh: bool,
        at: usize,
    ) -> Result<(), ParseError> {
        let skips = spelling.starts_with('.');
        if !skips && (fresh || crate::identities::fresh::is_word(spelling)) {
            return Ok(());
        }
        self.cx.pos = at;
        Err(ParseError::NotAName(Box::new(spelling.to_string())))
    }

    /// `name := value` read from after its `:=`, the name written at `at` as the spelling it
    /// declares, or with `pattern` the pattern: the declaration's node.
    pub(super) fn declare_value(
        &mut self,
        name: &str,
        pattern: bool,
        at: usize,
    ) -> Result<DyadPtr, ParseError> {
        // The binding is the name's home before its node exists (DESIGN ›An unknown spelling is
        // a node of type `unknown_name`; `:=` makes the binding, and the node comes with the
        // value‹ [[R251]]).
        let declared = self.declare_spelling(name, pattern, std::ptr::null_mut(), at);
        let binding = match declared {
            Ok(binding) => binding,
            Err(e) => {
                // The stuck point is the name itself (it is what shadows).
                self.cx.pos = at;
                return Err(e);
            }
        };
        let read = self.read_declared(binding)?;
        let settled = self.settle_declared(read)?;
        self.land_declared(binding, settled, at)
    }

    /// The right side of the declaration of `binding`, read from the cursor.
    pub(super) fn read_declared(&mut self, binding: DyadPtr) -> Result<DeclaredRead, ParseError> {
        // A `fn` literal opening the value points the binding at its node before its body
        // parses; the binding is also the one a `lex_rank = …` line in the value writes.
        self.cx.pending_binding = binding;
        // SAFETY: `binding` is a binding dyad from the store, being declared.
        unsafe { self.cx.scopes.begin_building(binding, Some(self.cx.pos)) };
        self.skip_whitespace();
        let (from, prose) = (self.cx.pos, self.cx.open.last().map(OpenScope::prose_mark));
        let cell = self.parse_expression_cell();
        self.cx.scopes.end_building();
        self.cx.pending_binding = std::ptr::null_mut();
        Ok(DeclaredRead { cell: cell?, from, prose: prose.unwrap_or_default() })
    }

    /// What `:=` makes of the right side `read`: a type with nothing after it gives the place
    /// [`Self::declared_value`] makes, and a line whose type only the run gives is held for it. The
    /// attributes the right side carries are read here once, off the value, whatever word wrote
    /// them (›A type's attributes are one relation node, its type: `x := mut i32 5`; the binding
    /// holds none‹ [[R381]]).
    pub(super) fn settle_declared(&mut self, read: DeclaredRead) -> Result<Settled, ParseError> {
        use crate::identities::type_value;
        let DeclaredRead { cell: value, from, prose } = read;
        // A line held for the run is what the gate words over it gave: the held line keeps those
        // gates for the name.
        let node = value.value(self.types);
        // SAFETY: a built cell holds a reduced dyad from the store.
        let (under, written) = unsafe { gate::declared_parts(self.rt.store, self.types, node) }
            .unwrap_or((node, Gates::NONE));
        let mut held = value;
        held.set_node(under);
        // SAFETY: as above.
        let (typed_at_run, unwritten) = match unsafe { self.held_lays_out(under) } {
            Some(lays_out) => (true, lays_out),
            None => match self.hold_bare_type(from, prose, held)? {
                Some(line) => {
                    held = line;
                    (true, true)
                }
                None => (false, false),
            },
        };
        if typed_at_run {
            // SAFETY: a right side typed at run is a line held for it, which has not run.
            unsafe { self.hold_as_right_side(held.value(self.types)) };
        }
        let held_gates = if typed_at_run { written } else { Gates::NONE };
        let copied = !value.reached.is_null();
        let cell = if typed_at_run { held } else { self.declared_value(value)? };
        let rhs = cell.value(self.types);
        let (store, types) = (&mut *self.rt.store, self.types);
        // A value a path reached, a name read or a call is a copy: its marks were written in
        // another declaration, so the name keeps only those a copy keeps.
        // SAFETY: a parsed cell holds a reduced dyad from the store.
        let (value, gates) = unsafe {
            match gate::declared_parts(store, types, rhs) {
                Some((value, marks)) if copied => (value, gate::kept(store, types, marks)),
                Some((value, written)) => (value, Ok(written)),
                None if typed_at_run || type_value::is_row(types, rhs) => (rhs, Ok(held_gates)),
                None => (rhs, gate::kept_by_copy(store, types, rhs)),
            }
        };
        let gates = gates.map_err(ParseError::Run)?;
        // SAFETY: as above.
        let value = unsafe { type_value::held(types, value) }.unwrap_or(value);
        Ok(Settled { cell, rhs, value, gates, typed_at_run, unwritten })
    }

    /// The right side of a parameter or a union's member declaring `binding`, read from the cursor
    /// as a field's type: a type with nothing after it gives the place [`Self::declared_value`]
    /// makes, with the attributes its value carries.
    pub(super) fn read_field_value(&mut self, binding: DyadPtr) -> Result<Settled, ParseError> {
        // SAFETY: `binding` is a binding dyad from the store, being declared.
        unsafe { self.cx.scopes.begin_building(binding, None) };
        let cell = self.parse_expression_cell().and_then(|c| self.declared_value(c));
        self.cx.scopes.end_building();
        let cell = cell?;
        let rhs = cell.value(self.types);
        // SAFETY: a parsed cell holds a reduced dyad from the store.
        let (value, gates) = unsafe {
            let (value, gates) = gate::value_parts(rhs).unwrap_or((rhs, Gates::NONE));
            let held = crate::identities::type_value::held(self.types, value);
            (held.unwrap_or(value), gates)
        };
        Ok(Settled { cell, rhs, value, gates, typed_at_run: false, unwritten: false })
    }

    /// A `static` member's `T ?` is a place of its own, so its type must lay one out, where a
    /// field's names the field's type alone (`field_hole`).
    pub(super) fn refuse_unplaced(&mut self, settled: &Settled) -> Result<(), ParseError> {
        let types = self.types;
        // SAFETY: a settled value is a reduced dyad from the store, and a hole's type a type node.
        let unplaced = unsafe {
            use crate::identities::{gate, hole, read};
            types
                .is_hole(settled.value)
                .then(|| gate::under(hole::declared_type(types.unknown, settled.value)))
                .filter(|&t| read::place_layout(types, t).is_none())
                .map(|t| no_place(t))
        };
        if let Some(error) = unplaced {
            return Err(self.fail_at(settled.cell.start, error));
        }
        Ok(())
    }

    /// The declaration of `binding`, its name written at `at`, over the right side `settled`: the
    /// value lands at the binding, and the attributes it carried are the name's; the declaration's
    /// node.
    pub(super) fn land_declared(
        &mut self,
        binding: DyadPtr,
        settled: Settled,
        at: usize,
    ) -> Result<DyadPtr, ParseError> {
        let Settled { cell, rhs, value, gates, typed_at_run, unwritten } = settled;
        if self.is_bare_unknown(&cell) {
            return Err(self.untyped(at, false));
        }
        // SAFETY: `gates` came from this store.
        let written =
            unsafe { crate::identities::gate::words_of(gates) }.contains(&self.types.mut_);
        // A node the right side stands for as a node is what the name denotes, read as the right
        // side reads, and the declaration runs nothing: it holds the node in a `dyad` (›Reading a
        // path runs nothing‹ [[R273]]).
        let bound = (!typed_at_run && !cell.hole && !value.is_null())
            // SAFETY: `value` is a reduced dyad from the store.
            .then(|| unsafe { self.stands_as_node(&cell, value) })
            .flatten();
        let declared = match bound {
            Some(node) => {
                // SAFETY: `binding` is the binding just declared; `value` a dyad from the store.
                unsafe {
                    let read = crate::identities::gate::value_under(self.types.through(value));
                    Binding::set_dyad(binding, read);
                }
                self.node_view(node)
            }
            None => {
                // SAFETY: `binding` is the binding just declared; `value` a reduced dyad from
                // the store.
                unsafe { self.land_at_binding(binding, value, cell.hole, written, cell.start) }?
            }
        };
        // SAFETY: `binding` is the binding just declared; `rhs` a reduced dyad from the store.
        unsafe {
            use crate::identities::binding::Bound;
            // A node a path reached stays where the path found it, a `mut` name's binding too.
            let moves = cell.reached.is_null()
                && crate::identities::dyad_place::node_read_at_run(self.types, rhs);
            let kept = match bound {
                None => Bound::Nothing,
                Some(_) if moves => Bound::NodeReadAtRun,
                Some(_) => Bound::Node,
            };
            Binding::set_bound(binding, kept);
        }
        let member = self
            .cx
            .definitions
            .last()
            .is_some_and(|def| self.cx.scopes.current() == Some(def.scope));
        // SAFETY: as above.
        let fallible = || unsafe { crate::identities::flow::dropped(self.types, value) }.is_err();
        if !cell.hole && !member && fallible() {
            self.note_fallible_name(binding, at);
        }
        self.gate_name(binding, gates)?;
        // A place whose type its line gives when it runs keeps that type, which a write converts
        // into ([`Self::land_in_run_type`]); one laid out then holds no value until a write fills
        // it, as one declared `T ?` does.
        // SAFETY: `binding` is the binding just declared.
        unsafe {
            if typed_at_run {
                Binding::set_typed_at_run(binding);
            }
            if unwritten {
                Binding::set_unread(binding, true);
            }
        }
        // The node's `rhs` is the right side as written, its attributes on it (›A `:=` node's
        // fields are `lhs` and `rhs`‹ [[R274]]), the node a path reached in place of the path; a
        // name written there stays, so what is known of its node follows the name.
        // SAFETY: `rhs` is a reduced dyad from the store.
        let marks = unsafe { crate::identities::gate::is_value(rhs).then(|| dyad::ty(rhs)) };
        // SAFETY: as above.
        let named =
            unsafe { dyad::ty(crate::identities::gate::value_under(rhs)) } == self.types.binding_;
        let rhs = match (bound.filter(|_| !named), marks) {
            (Some(node), Some(marks)) => self.rt.store.alloc_head(marks, node.cast()),
            (Some(node), None) => node,
            (None, _) => rhs,
        };
        Ok(crate::identities::declare::build(self.rt.store, self.types, binding, rhs, declared))
    }

    /// What `:=` makes of its right side, read as a type and the value after it, for a name, a
    /// field and a parameter alike (›`?` is one value, the unknown; `key := T` declares without a
    /// value, and `key := T ?` is refused‹ [[R103]]): a type with nothing after it gives the place
    /// `T ?` makes of it, a type a line computes too; a type written as a value
    /// ([`crate::identities::type_value`]) holds the type [`Self::held_type`] reads its node as; any
    /// other value stands as it is.
    pub(super) fn declared_value(&mut self, cell: Cell) -> Result<Cell, ParseError> {
        let Some((node, gates)) = self.declared_place(cell)? else { return Ok(cell) };
        // SAFETY: `node` is a node just built.
        let node = unsafe { gate::give(self.rt.store, self.types, gates, node) }
            .map_err(|e| self.fail_at(cell.start, e))?;
        let mut cell = cell;
        cell.set_node(node);
        if !cell.holds_type(self.types) {
            cell.hole = true;
            cell.constructed = true;
        }
        Ok(cell)
    }

    /// The node [`Self::declared_value`] makes of `cell`, the place of the type it gives or the
    /// type it holds as a value, with the gates it is given; `None` where `cell` stands as it is.
    pub(super) fn declared_place(
        &mut self,
        cell: Cell,
    ) -> Result<Option<(DyadPtr, Gates)>, ParseError> {
        use crate::identities::type_value;
        if cell.hole {
            return Ok(None);
        }
        // A type a line computes, gated: the place is made of the type, with both sets of gates.
        // SAFETY: a parsed cell holds a reduced dyad from the store.
        let (value, written) =
            unsafe { gate::declared_parts(self.rt.store, self.types, cell.value(self.types)) }
                .unwrap_or((cell.value(self.types), Gates::NONE));
        // SAFETY: as above; `held_type` gives a reduced dyad.
        let made = match unsafe { type_value::held(self.types, value) } {
            Some(held) => self.held_type(held).map(|landed| {
                // SAFETY: `t` gives a type.
                let row =
                    landed.map(|t| unsafe { type_value::build(self.rt.store, self.types, t) });
                row.map(|row| (row, Gates::NONE))
            }),
            None => self.empty_place_of(value),
        };
        let Some((node, own)) = made.map_err(|e| self.fail_at(cell.start, e))? else {
            return Ok(None);
        };
        // SAFETY: both sets of gates came from this store.
        let gates = unsafe { gate::union(self.rt.store, self.types, written, own) }
            .map_err(|e| self.fail_at(cell.start, ParseError::Run(e)))?;
        Ok(Some((node, gates)))
    }

    /// The type a type held as a value holds, read from its node `value` as `type` takes its
    /// operand ([`Self::construct_type`]), whoever built the cell: a node that is no type the pass
    /// knows lands in `type`, so a tape's cell or line is checked when the parse runs (›A tape read
    /// checked against a number type reads as that number‹ [[R229]]), a `dyad` whose node only
    /// the run gives asks its line to wait for the run (›A type known only when the program runs
    /// still works; what needs it is parsed when its line runs‹ [[R377]]), and a value that is no
    /// type is refused. `None` where the node stands as it is.
    fn held_type(&mut self, value: DyadPtr) -> Result<Option<DyadPtr>, ParseError> {
        let types = self.types;
        // SAFETY: a parsed value is a reduced dyad from the store, and `type` a type node.
        unsafe {
            if value.is_null() || crate::identities::type_identity_of(types, value).is_some() {
                return Ok(None);
            }
            let landed = crate::identities::land(self.rt.store, types, value, types.type_)?;
            Ok((landed != value).then_some(landed))
        }
    }

    /// The place `T ?` makes of the type `value` gives, read as `?` reads the type to its left,
    /// with the gates of a gated `T`; `None` for a value whose own type is not `type`, and for `?`
    /// itself.
    pub(super) fn empty_place_of(
        &mut self,
        value: DyadPtr,
    ) -> Result<Option<(DyadPtr, Gates)>, ParseError> {
        let types = self.types;
        // SAFETY: a parsed value is null or a reduced dyad from the store.
        let gives_type = unsafe {
            !value.is_null()
                && !dyad::is_unknown(types, types.through(value))
                && crate::identities::read::output_type(types, value) == types.type_
        };
        if !gives_type {
            return Ok(None);
        }
        let t = self.type_known_now(value)?;
        self.valueless_place(t).map(Some)
    }

    /// `type`, a word of the one rank (›Every identity has a `parse_rank`, and `(` works in two
    /// steps‹ [[R259]]): the `( … )` right after it is its own, the body of a new type
    /// ([`Self::parse_type_body`]); `type ?` is the valueless `type` place; `type T` takes `T` as
    /// a type takes a value ([`Self::type_operand`]) and gives the type `T` as a value of `type`,
    /// as `i32 1` is a value of `i32`, so a name given it holds `T` itself (›The ground is one
    /// identity, spelled `type`; `logos` is a language‹ [[R134]]): `type @i32`, `type pick(1)`.
    /// A box the pass has filled gives what it holds; a type known only when the program runs
    /// stays the value it is, which lands in a `type` place. With nothing to take, `type` stands
    /// as itself.
    pub(crate) fn construct_type(
        &mut self,
        id: DyadPtr,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        if let Some(body) = self.own_bracket(tape) {
            let node = self.read_own_bracket(tape, body, |p| p.parse_type_body(id))?;
            self.place_type_value(tape, node);
            return Ok(Constructed::Placed);
        }
        let Some(operand) = self.type_operand(tape, 1)? else {
            return Ok(Constructed::Decline);
        };
        if self.takes_unknown(tape, &operand, id)? {
            return Ok(Constructed::Placed);
        }
        let value = self.as_operand(operand)?;
        tape.remove(1);
        let types = self.types;
        // The gates a gate word put on a type a place holds join the type's own.
        // SAFETY: `value` is a reduced dyad from the store.
        let (value, gates) =
            unsafe { crate::identities::gate::value_parts(value) }.unwrap_or((value, Gates::NONE));
        // SAFETY: `value` is a reduced dyad from the store, and `type` a type node.
        let landed = unsafe { crate::identities::land(self.rt.store, types, value, types.type_) }
            .map_err(|e| self.fail_at(operand.start, e))?;
        // SAFETY: `landed` is a reduced dyad from the store.
        let known = unsafe {
            let read = self.settled_type(types.through(landed));
            crate::identities::type_identity_of(types, read)
        };
        let held = match known {
            // SAFETY: `t` is a type node.
            Some(t) => unsafe { crate::identities::gate::gated(self.rt.store, types, gates, t) }
                .map_err(ParseError::Run)?,
            None if gates.is_none() => landed,
            None => return Err(self.fail_at(operand.start, ParseError::TypeKnownOnlyAtRun)),
        };
        self.place_type_value(tape, held);
        Ok(Constructed::Placed)
    }

    /// The center of `tape` takes `held`, a type or the node that gives one when it runs, as a type
    /// written as a value ([`crate::identities::type_value`]).
    pub(super) fn place_type_value(&mut self, tape: &mut ParsingTape, held: DyadPtr) {
        // SAFETY: `held` is a reduced dyad from the store.
        let row = unsafe { crate::identities::type_value::build(self.rt.store, self.types, held) };
        tape.place(row);
    }

    /// A declaration's right side is `?` alone, with no type to its left.
    pub(super) fn is_bare_unknown(&self, cell: &Cell) -> bool {
        // SAFETY: a parsed cell holds a reduced dyad from the store.
        !cell.hole
            && unsafe { dyad::is_unknown(self.types, self.types.through(cell.value(self.types))) }
    }

    /// A new name, field or parameter written without its type, the checked error where it is
    /// written (DESIGN ›`?` is one value, the unknown; `key := T ?` declares without a value‹
    /// [[R103]]); a field's error also names the code that builds the mints.
    pub(super) fn untyped(&mut self, at: usize, field: bool) -> ParseError {
        self.cx.pos = at;
        if field {
            ParseError::FieldNeedsType
        } else {
            ParseError::NameNeedsType
        }
    }

    /// Where `value` lands for `binding`, and whether the open scope holds it: the binding
    /// site's one decision, which `:=` and `&` of a value nothing names both ask (DESIGN
    /// ›Holding is decided at the binding site, parameters included‹ [[R61]]). `written` says the
    /// name's gates let `=` write it after its declaration, and `at` is where `value` is written.
    /// Returns what the declare node runs.
    ///
    /// # Safety
    /// `binding` must be the binding being declared; `value` a reduced dyad from the store.
    pub(super) unsafe fn land_at_binding(
        &mut self,
        binding: DyadPtr,
        value: DyadPtr,
        hole: bool,
        written: bool,
        at: usize,
    ) -> Result<DyadPtr, ParseError> {
        let handed = value;
        let value = if hole {
            value
        } else {
            crate::identities::waiting::lands_in(self.types, value, self.types.dyad_);
            crate::identities::read::value_type(self.types, value)?;
            crate::identities::copy::taken(self.rt.store, self.types, value)
                .map_err(ParseError::Run)?
        };
        // A bare name as the value is its binding (a use); the declaration inspects
        // the dyad behind it and keeps `value` as what the initializer stores.
        let read = self.types.through(value);
        let declared = if hole {
            crate::identities::hole::declared_type(self.types.unknown, value)
        } else {
            std::ptr::null_mut()
        };
        Ok({
            if hole {
                // `x := i32`: the name gets the hole's type at the type's width. Its line writes
                // what a place of the type starts with each time it runs, and `?`'s entry refuses
                // a read of the rest until a sibling write fills it.
                let t = declared;
                let width = crate::identities::by_copy::place_width(self.types, t);
                let place = self.place_for(binding, t, width);
                // What it holds, now or once written, is the name's to end: `a := r` of a record
                // whose body fills `free`, `a := own @T` and `d := dyad`.
                match teardown_of_type(self.types, t) {
                    t if t.of_record() => self.hold_node(binding),
                    Teardown::Nothing => {}
                    _ => self.hold(binding),
                }
                let start = crate::identities::start::of_type(&self.rt.store.starts, self.types, t);
                self.leave_unwritten(binding, t, &start);
                if matches!(*start, Start::Nothing) {
                    return Ok(place);
                }
                crate::identities::start::build(self.rt.store, self.types, place, t)
            } else if dyad::ty(read) == self.types.construct_
                || dyad::ty(read) == self.types.by_copy.result
            {
                // Both make their value into the name's own bytes: the target slot. A record
                // just made or moved out, of a type whose body fills `free` or a `{ … }` whose
                // entries have ends, makes the name its owner.
                let t = crate::identities::read::output_type(self.types, read);
                let width = crate::identities::by_copy::place_width(self.types, t);
                let place = self.place_for(binding, t, width);
                *(dyad::value(read) as *mut DyadPtr) = place;
                if teardown_of(self.types, value).of_record() {
                    self.hold_node(binding);
                }
                value
            } else if crate::identities::read::read_kind(self.types, read)
                == crate::identities::read::Read::Identity
                && !crate::identities::gate::is_node(read)
                && !written
            {
                // A type held, `type i32`, by a name nothing writes: the name is another spelling
                // of it (›Every type is minted by its contents through `type_mint`; the name that
                // holds a `type ( … )` gives it its identity‹ [[R383]]). A `mut` name holds it in a
                // `type` place instead, which `=` writes (›A `type ?` place is a box, written any
                // number of times‹ [[R291]]), and so does a gated type, `type mut i32`, since a
                // gate node where the binding points is the name's own.
                self.cx.scopes.rebind(binding, read);
                read
            } else if crate::identities::meta::is_function(read) && !written {
                // A function held by a name nothing writes: the name is another spelling of it,
                // so a call through it is the function's own (›`fn` is not a primitive: `fn (…)
                // -> T` is a function's type, and its body the value‹ [[R199]]). A `mut` name
                // holds it in a place of its signature, which `=` writes.
                Binding::set_dyad(binding, read);
                read
            } else if let Some(t) = crate::identities::node_output(self.types, value) {
                if crate::identities::read::read_kind(self.types, read)
                    == crate::identities::read::Read::Node
                {
                    // The node the parse already built: the name denotes it.
                    Binding::set_dyad(binding, read);
                    read
                } else {
                    // A node a Logos `parse` builds is held by its address; a value just made,
                    // moved or copied makes the name its owner.
                    let place = self.place_for(binding, t, 8);
                    let init =
                        crate::identities::build_init(self.rt.store, self.types, place, value)?;
                    if let Teardown::Node(_) = teardown_of(self.types, value) {
                        self.hold_node(binding);
                    }
                    init
                }
            } else if let Teardown::Block(_) = teardown_of(self.types, value) {
                // An owning value lands in a place of an owning `@pointee`, which the scope holds,
                // the gates under the pointer kept.
                let ty = crate::identities::read::output_type(self.types, value);
                let ty = crate::identities::type_identity_of(self.types, ty).unwrap_or(ty);
                let owning_ty = crate::identities::pointer::make_owning_pointer_type(
                    self.rt.store,
                    self.types,
                    crate::identities::numtype::gated_pointee_of(ty),
                )
                .map_err(ParseError::Run)?;
                // A pointer is 8 bytes (U64-wide), whatever it points at.
                let place = self.place_for(binding, owning_ty, 8);
                let init = crate::identities::build_init(self.rt.store, self.types, place, value)?;
                self.hold(binding);
                init
            } else if let Some((ty_node, width)) =
                crate::identities::copy_place(self.rt.store, self.types, value)
                    .map_err(ParseError::Run)?
            {
                // A run-time value is a copy (DESIGN ›`:=` decides nothing about copy or
                // reference; the type's reading rule does‹): fresh per-call storage of its type,
                // the name bound to it, the value kept as a re-runnable initializer, so a read is
                // a plain load and a loop-body local re-initializes on entry. A value just made
                // or moved makes the name its owner, as above.
                let place = self.place_for(binding, ty_node, width);
                let init = crate::identities::build_init(self.rt.store, self.types, place, value)?;
                self.note_function_write(binding, handed, at)?;
                match teardown_of(self.types, value) {
                    t if t.of_record() => {
                        self.hold_node(binding);
                    }
                    Teardown::Dyad => {
                        self.hold(binding);
                    }
                    // A `dyad` borrowed from another place lands as a copy of its own.
                    _ if ty_node == self.types.dyad_ => self.hold(binding),
                    _ => {}
                }
                init
            } else if self.types.frame_of(read).is_some() && dyad::ty(read) == self.types.binding_ {
                // `x := y` over storage no rule above copies: the name is a second name for
                // the same bytes.
                let b = Binding::read(read);
                Binding::lay_out(binding, b.dyad, b.frame, b.offset);
                read
            } else {
                // The name denotes the node the value built, never a copy of it.
                Binding::set_dyad(binding, read);
                read
            }
        })
    }

    /// `dyad v`: a new node of the type `v` gives, holding `v`, each time the line runs (›`dyad v`
    /// makes a new node holding `v` each time its line runs …‹ [[R371]]), gated as a gate word gave
    /// `v`; a named `v` lands as a copy, which takes no gate but `own` (›Gates are type nodes: `x
    /// := mut i32 5`; the record holds no gates‹ [[R381]]). It takes what a type a program writes
    /// before a value takes ([`Self::type_operand`]), so `dyad ?` is its valueless place. A bracket
    /// is a scope, so a `,` in it ends a line (›A scope's value is what it evaluates to, and
    /// `return` is an optional early exit from the enclosing function‹ [[R207]]), and a bracket of
    /// any other number of lines is refused; a `defer` or comment line is not counted. A type
    /// written as a value, `dyad type X` or `dyad (type X)`, stands as it is
    /// ([`crate::identities::type_value`]), no new node of X, so no second type. With nothing it
    /// takes to its right, `dyad` stands as its value.
    pub(crate) fn construct_dyad(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        use crate::identities::gate;
        let types = self.types;
        let Some(operand) = self.type_operand(tape, 1)? else {
            return Ok(Constructed::Decline);
        };
        if self.takes_unknown(tape, &operand, types.dyad_)? {
            return Ok(Constructed::Placed);
        }
        let value = if operand.is_bracket() {
            // SAFETY: the bracket cell holds a node from the store.
            let lines = unsafe { self.converted_of(operand.node()) };
            let [value] = lines[..] else {
                return Err(ParseError::DyadTakesOneLine(lines.len()));
            };
            value
        } else {
            self.as_operand(operand)?
        };
        // A line held for the run gives a `dyad` here, whether or not a bracket holds `v`.
        // SAFETY: `value` is a reduced dyad just parsed.
        unsafe { crate::identities::waiting::lands_in(types, value, types.dyad_) };
        // SAFETY: as above.
        if unsafe { crate::identities::type_value::holds_type(types, value) } {
            tape.remove(1);
            tape.place(value);
            return Ok(Constructed::Placed);
        }
        // A node reached by path is the node itself, so `dyad` holds a new copy of it, as a `dyad ?`
        // place takes it; an `if` of such nodes, a copy of the taken arm's.
        // SAFETY: `value` is a reduced dyad from the store.
        let copy = unsafe {
            use crate::identities::dyad_place::{given_copies, reached_copy};
            match reached_copy(self.rt.store, types, value)? {
                None => given_copies(self.rt.store, types, value)?,
                copy => copy,
            }
        };
        if let Some(copy) = copy {
            tape.remove(1);
            tape.place(copy);
            return Ok(Constructed::Placed);
        }
        // The node is made of the type of the node a `dyad` gives, so where that is known only at
        // run, it is read through wherever the line is parsed: in a body the line waits, and where
        // the pass runs it, it runs first.
        // SAFETY: `value` is a reduced dyad from the store.
        let value = if unsafe { crate::identities::dyad_place::known_only_at_run(types, value) } {
            self.read_through_value(tape, 1, value)?
        } else {
            value
        };
        // SAFETY: `value` is a reduced dyad from the store.
        let (node, gates) = unsafe {
            let gates = gate::value_parts(value).map_or(Gates::NONE, |(_, g)| g);
            let ty = match crate::identities::read::value_type(types, value) {
                // Arms of two types give one only when the line runs, and the line does not wait
                // for it: stand-in for #292.
                Err(ParseError::ArmsDiffer) => return Err(ParseError::TypeKnownOnlyAtRun),
                ty => ty?,
            };
            let node =
                crate::identities::dyad_place::build_of_type(self.rt.store, types, ty, value)?;
            // The node holds the value, and ends it with itself.
            (node, gates)
        };
        // SAFETY: `node` is a node just built.
        let node = unsafe { gate::give(self.rt.store, types, gates, node) }?;
        tape.remove(1);
        tape.place(node);
        Ok(Constructed::Placed)
    }

    /// `?`'s constructor (›`?` is one value, the unknown; `key := T` declares without a value, and
    /// `key := T ?` is refused‹ [[R103]]): with a finished value to its left, which must be a type,
    /// that type's valueless place, the cell to the left consumed. Otherwise it declines, so the
    /// unknown, or a place that holds it, stands as it was, and an identity to its left still to
    /// take its turn takes it as its operand and decides what it is there: `x != ?` compares with
    /// it, `i32 ?` is `i32`'s place.
    pub(crate) fn construct_hole(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        let base = match tape.at(-1).copied() {
            // A fresh name to the left is left for the boundary's own report.
            Some(cell) if !cell.is_fresh(self.types) && self.is_operand_cell(&cell) => {
                let d = self.operand_dyad(cell)?;
                Some(self.type_known_now(d)?)
            }
            _ => None,
        };
        let Some(t) = base else { return Ok(Constructed::Decline) };
        // The place of a gated type, `x:type ?`, has that type's gates.
        let node = self.gated_place(t)?;
        tape.remove(-1);
        tape.place(node);
        tape.at_mut(0).expect("placed above").hole = true;
        Ok(Constructed::Placed)
    }

    /// [`Self::valueless_place`] of `t`, gated as `t` is: `mut i32 ?` is `i32 ?` gated `mut`.
    fn gated_place(&mut self, t: DyadPtr) -> Result<DyadPtr, ParseError> {
        use crate::identities::gate;
        let (node, gates) = self.valueless_place(t)?;
        // SAFETY: `node` is a node just built.
        unsafe { gate::give(self.rt.store, self.types, gates, node) }
    }

    /// The type `t` at the center, whose parse takes the value to its right, finding `?` alone
    /// there, `operand`: its valueless place takes both cells (›`?` is one value, the unknown;
    /// `key := T ?` declares without a value‹ [[R103]]). `false`, the tape untouched, for any other
    /// operand.
    pub(crate) fn takes_unknown(
        &mut self,
        tape: &mut ParsingTape,
        operand: &Cell,
        t: DyadPtr,
    ) -> Result<bool, ParseError> {
        if !self.is_bare_unknown(operand) {
            return Ok(false);
        }
        let node = self.gated_place(t)?;
        tape.remove(1);
        tape.place(node);
        tape.at_mut(0).expect("placed above").hole = true;
        Ok(true)
    }

    /// What `T ?` makes of the type `t`, the valueless form a declaration takes, whose type
    /// `hole::declared_type` reads: an empty node of a type whose nodes run (›`array` is a
    /// chooser‹ [[R223]]), else the valueless marker; with the gates of a gated `t`, which
    /// [`Self::gated_place`] gates the place with.
    pub(super) fn valueless_place(&mut self, t: DyadPtr) -> Result<(DyadPtr, Gates), ParseError> {
        let types = self.types;
        // SAFETY: `t` is a type node from the store.
        unsafe {
            let (under, gates) = crate::identities::gate::parts(t);
            if crate::identities::meta::is_record_type(under)
                && !crate::identities::meta::run_body_of(under).is_null()
            {
                return Ok((crate::identities::this::empty_node(self.rt.store, under), gates));
            }
            // The valueless marker `[T][null]`: the name `:=` gives it is laid out at the type's
            // width by the reading rule, so allocation and read cannot disagree.
            let placeless =
                self.cx.field_hole.is_some_and(|list| list.holds_placeless(types, under));
            if crate::identities::read::place_layout(types, under).is_none() && !placeless {
                return Err(no_place(under));
            }
            let hole = crate::identities::hole::build(
                self.rt.store,
                types.unknown,
                t,
                std::ptr::null_mut(),
            );
            Ok((hole, gates))
        }
    }
}
