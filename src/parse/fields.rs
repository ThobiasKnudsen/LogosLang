// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! Member reads: `.` over a value, a node, `tape[0]` or a type, the finder `:`, `[`, `@`, `&`,
//! and the `.:` reads of the lex level.

use std::collections::BTreeSet;

use super::*;
use crate::dyad;
use crate::identities::dyad_place::only_read;
use crate::identities::tape::{NodeMember, TypeRead};
use crate::identities::type_member::Recorded;

/// A word `:` finds with: `x:type` is `type.of(x)` (›`:` is the finder: `x:word` is
/// `word.of(x)`, and the words `type`, `attributes`, `gives` and `value` are written in Logos over
/// `.:`‹ [[R406]]). The four are Rust, stand-in for #919.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Word {
    Type,
    Gives,
    Attributes,
    Value,
}

impl Word {
    fn spelled(spelling: &str) -> Option<Self> {
        match spelling {
            "type" => Some(Self::Type),
            "gives" => Some(Self::Gives),
            "attributes" => Some(Self::Attributes),
            "value" => Some(Self::Value),
            _ => None,
        }
    }
}

/// The member right of `.`, or the word right of `:`: the name's span in the source, and the
/// `[i]` or `(…)` cell some reads take after it.
#[derive(Clone)]
struct Member {
    /// The word a `:` finds with; none for `.`.
    word: Option<Word>,
    start: usize,
    len: usize,
    index: Option<usize>,
    key: Option<DyadPtr>,
    call: Option<Vec<DyadPtr>>,
    /// The member read is the left side of `=`.
    writes: bool,
    /// The member read is the left side of `=` over a line of a bracket the parse takes, which
    /// the parse may write (›Fields start writable by the type's own code‹ [[R126]]).
    writes_line: bool,
    /// The read is the stamp `tape[k].type = T`, whose `tape[k]` stays the cell;
    /// stand-in for #910.
    stamps: bool,
}

/// The value a member read reached first, which a function written in its type's body works on.
#[derive(Clone, Copy)]
enum Receiver {
    /// The node the read reached, handed on as it stands.
    Node(DyadPtr),
    /// A value read through its type: a record laid out in bytes, in a frame, behind a pointer
    /// or given by an expression, by the address of its bytes, any other value by a `dyad` view,
    /// as a `dyad ?` parameter takes a node.
    Value(DyadPtr),
}

/// A side of `==` that stands for a node.
#[derive(Clone, Copy)]
pub(super) enum NodeSide {
    /// The node itself, put in a `dyad` once every side is known to stand for one.
    Bare(DyadPtr),
    /// Already a node in a `dyad`, as a `dyad` place's held node is read.
    Viewed(DyadPtr),
}

/// Whether what `p` gives is read whole, a scalar, a pointer, or bytes a record or a run-time
/// rational keeps: an address of it can be handed out.
///
/// # Safety
/// `p` must be a reduced dyad from the store.
unsafe fn has_address(types: &crate::Core, p: DyadPtr) -> bool {
    use crate::identities::read::{output_type, place_kind, Read};
    matches!(
        place_kind(types, output_type(types, p)),
        Read::Scalar(_) | Read::Pointer(_) | Read::Aggregate | Read::Behind(_) | Read::Rational
    )
}

/// Whether a value of `t` is a record kept behind a pointer of its own, so a field of it is read
/// through the address its place holds.
///
/// # Safety
/// `t` must be null or a valid dyad from the store.
unsafe fn behind(types: &crate::Core, t: DyadPtr) -> bool {
    use crate::identities::read::{place_layout, Read};
    matches!(place_layout(types, t), Some((Read::Behind(_), _)))
}

/// The slot of an operator node of type `ty`'s field `name`, never one of the seed's own.
///
/// # Safety
/// `ty` must be an operator type node, its record a tuple's or a list's.
pub(crate) unsafe fn role_index(ty: DyadPtr, name: &str) -> Option<usize> {
    use crate::identities::meta;
    meta::field_slots(ty)
        .find(|&i| crate::reflect::text_of(meta::role_of(ty, i)) == name.as_bytes())
}

/// What a path of names reaches, as the scan of a line follows it before the line is parsed.
#[derive(Clone, Copy)]
pub(super) struct Scanned {
    /// The dyad the path's last name yields.
    pub(super) node: DyadPtr,
    /// The binding of the name or `static` member whose place the path lies in; null where the
    /// path starts at no name.
    pub(super) root: DyadPtr,
}

/// The slot `parse` as a type spells it for the tape written in Logos: stand-in for #1100.
const PARSE_ON: &str = "parse_on";

impl<'a> Parser<'a> {
    /// The cell before is an unbuilt `.`, `:` or `.:`, whose right side is a spelling.
    pub(super) fn after_tight_read(&self, tape: &ParsingTape) -> bool {
        tape.last().is_some_and(|l| self.is_unbuilt_tight_read(l))
    }

    pub(super) fn is_unbuilt_tight_read(&self, cell: &Cell) -> bool {
        !cell.constructed && {
            let id = self.cell_identity(cell);
            self.types.reads_member(Some(id)) || id == self.types.raw_read_
        }
    }

    /// The gate read of `binding`, a member reached from the scope the line is read in
    /// ([`crate::identities::gate::grants_read`]): outside the scope it is declared in, only a
    /// `pub` name is read.
    ///
    /// # Safety
    /// `binding` must be a binding dyad from the store.
    pub(crate) unsafe fn read_gate(&self, binding: DyadPtr) -> Result<(), ParseError> {
        self.read_gate_from(binding, self.cx.scopes.current().unwrap_or(std::ptr::null_mut()))
    }

    /// [`Self::read_gate`] for a line in the scope `from`.
    ///
    /// # Safety
    /// As [`Self::read_gate`]; `from` null or a scope node from the store.
    unsafe fn read_gate_from(&self, binding: DyadPtr, from: DyadPtr) -> Result<(), ParseError> {
        if crate::identities::gate::grants_read(self.types, binding, from) {
            return Ok(());
        }
        Err(ParseError::NotPub(Box::new(Binding::spelling(binding))))
    }

    /// The innermost open definition with a value its body is about: a parse's node, a `free`'s
    /// or a `static` function's value.
    fn value_def(&self) -> Option<&OpenType> {
        self.cx.definitions.last().filter(|d| !d.this_param.is_null())
    }

    /// Whether the line being read reaches `def`'s value: a parameter of the body it is about, so
    /// reached as that body's locals are.
    fn reach_value(&self, def: &OpenType) -> Result<(), ParseError> {
        // SAFETY: `this_param` is a parameter's binding dyad from the store, laid out in its frame.
        self.reach_frame(unsafe { Binding::read(def.this_param) }.frame)
    }

    /// The open definition while the line being read is about its value. A function written
    /// inside that body, or a value made once in it, is about none (›A bare call of a `static`
    /// function works on the value the calling body is about‹ [[R238]]).
    pub(super) fn about_value(&self) -> Option<&OpenType> {
        self.value_def().filter(|d| self.reach_value(d).is_ok())
    }

    /// Whether `cell`, a name read bare where `next` follows it, is bound to a field of the value
    /// a `free`, a `static` function or a `{ … }` entry is about, which it reads (›Fields are read
    /// with a dot outside their type, and bare inside it‹ [[R234]]). Where the line does not reach
    /// the value it is refused as the body's locals are, and inside a parse, whose fields go
    /// through `tape[0]`. Where the line is about no value of the field's type, the name stands
    /// for the field's declaration, read only through `.` or `:` (`x:type` in a signature), and a
    /// bare read of it is refused. A name `:=` declares is no read.
    pub(super) fn own_field(&self, cell: &Cell, next: Option<DyadPtr>) -> Result<bool, ParseError> {
        let types = self.types;
        let binding = cell.binding(types);
        if cell.constructed || binding.is_null() || next == Some(types.declare_) {
            return Ok(false);
        }
        let identity = cell.identity(types);
        // SAFETY: a lexed cell's binding is a binding dyad from the store.
        let scope = unsafe { Binding::read(binding) }.scope;
        let Some(def) = self
            .cx
            .definitions
            .iter()
            .rev()
            .find(|d| d.block.0 == scope && d.block.1.contains(&identity))
        else {
            return Ok(false);
        };
        let name = || Box::new(cell.spelling().trim_start_matches('.').to_string());
        if !self.value_def().is_some_and(|about| std::ptr::eq(about, def)) {
            if types.reads_member(next) {
                return Ok(false);
            }
            return Err(ParseError::FieldWithoutValue(name()));
        }
        self.reach_value(def)?;
        if def.in_parse {
            return Err(ParseError::BareFieldInParse(name()));
        }
        Ok(true)
    }

    /// `tape[0]` inside a parse body: the cell the parse was woken on, holding its node.
    fn is_node_cell(&self, lhs: DyadPtr) -> bool {
        let Some(def) = self.cx.definitions.last().filter(|d| d.in_parse) else {
            return false;
        };
        // SAFETY: `lhs` is a reduced dyad from the store; a slot node carries `[tape, k]`.
        unsafe {
            crate::identities::tape::is_cell_read(self.types, lhs)
                && crate::identities::tape::cell_key(self.types, lhs).is_some_and(|(t, k, l)| {
                    t == def.tape_param && k == 0 && l == crate::identities::tape::Line::Cell
                })
        }
    }

    /// What answers `.name` after `lhs`, where `lhs` is a read of a tape node or of its type
    /// word (`tape::node_member`); `None` for any other value.
    fn tape_node_member(&self, lhs: DyadPtr, name: &str) -> Option<NodeMember> {
        use crate::identities::tape;
        // SAFETY: `lhs` is a reduced dyad from the store.
        let read = unsafe { tape::node_read(self.types, lhs, || self.is_node_cell(lhs)) }?;
        Some(tape::node_member(read, name))
    }

    /// What the tape holds where `lhs`, the cell at `tape[-1]`, is a read of a tape node or of
    /// its type word and `.name` is a member that read does not answer itself: the member is
    /// that node's or that type's, the node read as a node a path reaches is (›`.` reads the
    /// fields a value's type declares and `:type` its type, each with every mark seen through;
    /// `.:` follows the graph one stored field at a time‹ [[R279]]). It is known where
    /// the pass has reached the line, once what stands before the read has run, so in a body the
    /// read waits for the run ([`Self::known_at_run`]), as one of a `dyad` name does
    /// ([`Self::held_now`]). `None` for any other read.
    ///
    /// # Safety
    /// `lhs` must be a reduced dyad from the store.
    unsafe fn held_tape_node(
        &mut self,
        tape: &mut ParsingTape,
        lhs: DyadPtr,
        name: &str,
    ) -> Result<Option<DyadPtr>, ParseError> {
        if self.tape_node_member(lhs, name) != Some(NodeMember::Held) {
            return Ok(None);
        }
        if !self.in_pass_order() {
            return Err(self.known_at_run());
        }
        let at = tape.at(-1).map_or(self.cx.pos, |c| c.start);
        self.run_first(tape, at)?;
        let held = crate::identities::tape::held_now(&mut self.rt, lhs).map_err(ParseError::Run)?;
        self.cx.each_pass_read |= self.cx.each_pass;
        self.path_starts_at(self.types.tape.parsing_tape);
        Ok(Some(self.path_operand(held)))
    }

    /// `tape[0].type = T`: a fresh node of `T` placed in the parse's own cell, from where its
    /// fields are written by name, `tape[0].x` (›Fields are read with a dot outside their type,
    /// and bare inside it‹ [[R234]]). The type being defined has its node made before
    /// the parse runs; any other `T`, such as a mint a function chooses (›The v0.1.0 demo: a
    /// user-defined power operator `^`‹ [[R366]]), when the stamp runs.
    ///
    /// # Safety
    /// `target` must be a stamp's place ([`crate::identities::tape::is_stamp_place`]); `value` a
    /// reduced dyad.
    pub(crate) unsafe fn stamp(
        &mut self,
        target: DyadPtr,
        value: DyadPtr,
    ) -> Result<DyadPtr, ParseError> {
        use crate::identities::tape;
        let types = self.types;
        let ops = dyad::value(target) as *const DyadPtr;
        let cell = tape::build_slot(self.rt.store, types, *ops, *ops.add(1))?;
        if !self.is_node_cell(cell) || !(*ops.add(2)).is_null() {
            return Err(ParseError::StampOutsideParse);
        }
        // The type a `dyad` holds is known where its line runs (›A `dyad ?` place is
        // transparent: a placeholder for a new node of any type‹ [[R293]]), so the node's later
        // fields are read by name.
        if crate::identities::dyad_place::known_only_at_run(types, value) {
            let def = self.cx.definitions.last_mut().expect("is_node_cell found a parse body");
            def.note_stamp(std::ptr::null_mut());
            return Err(self.known_at_run());
        }
        let def = self.cx.definitions.last_mut().expect("is_node_cell found a parse body");
        if types.through(value) == def.self_type {
            return tape::build_write(self.rt.store, types, cell, def.this_param);
        }
        if crate::identities::read::output_type(types, value) != types.type_ {
            return Err(ParseError::StampNeedsType);
        }
        let stamped = crate::identities::type_identity_of(types, value);
        def.note_stamp(stamped.unwrap_or(std::ptr::null_mut()));
        Ok(tape::build_stamp(self.rt.store, types, cell, value))
    }

    /// A bare call of a `static` function that works on a value takes the value the calling body
    /// is about (›A bare call of a `static` function works on the value the calling body is
    /// about‹ [[R238]]): a `run`'s node, a `free`'s or `static` function's own, the
    /// scope a `{ … }` builds ([`Parser::open_scope_receiver`]); anywhere else, a parse and the
    /// body of another type than the function's included, the call has none
    /// ([`Parser::on_no_value`]). `cell` is the call's callee as written.
    ///
    /// # Safety
    /// `callee` must be a reduced dyad from the store.
    pub(super) unsafe fn with_receiver(
        &mut self,
        callee: DyadPtr,
        cell: &Cell,
        args: Vec<DyadPtr>,
    ) -> Result<Vec<DyadPtr>, ParseError> {
        let f = self.types.through(callee);
        if !self.takes_this(f) {
            // A call through a place has no value to hand on: the call hands the held function
            // the no-value word where it takes one, and what was written into the place or
            // handed to it uses none ([`Parser::refuse_needs_value`]).
            return Ok(args);
        }
        if is_teardown(f) {
            return Err(ParseError::TeardownUse);
        }
        if let Some(receiver) = self.open_scope_receiver(f, cell)? {
            let mut with = vec![receiver];
            with.extend(args);
            return Ok(with);
        }
        let body = crate::identities::receiver_body(f);
        let receiver = match self.about_value() {
            Some(def) => (!def.in_parse && def.scope == body).then_some(def.this_param),
            None => {
                let here = self.cx.run_fields.as_ref().is_some_and(|(ty, _, spec)| {
                    self.reach_frame(*spec).is_ok() && crate::identities::meta::body_of(*ty) == body
                });
                self.cx.run_fields.as_ref().filter(|_| here).map(|(ty, places, _)| {
                    crate::identities::this::build_pack(self.rt.store, self.types, *ty, places)
                })
            }
        };
        let receiver = match receiver {
            Some(value) => {
                self.note_receiver_call(f)?;
                value
            }
            None => self.on_no_value(f, cell.spelling(), self.is_member_name(cell))?,
        };
        let mut with = vec![receiver];
        with.extend(args);
        Ok(with)
    }

    /// What a call of `f` hands on when `f` is a `fn` entry of a `{ … }` whose lines are still
    /// being read; `None` for any other callee, and in an entry's own body, which hands on its
    /// value. In the `{ … }`'s own lines the call is about the scope being built (›`{ … }` outside
    /// text is a scope kept as a value, read with `.`‹ [[R374]]): it hands on no value, and each
    /// field `f` reads is that name, where it lies. Inside a function those names lie in its frame,
    /// which `f`'s own call cannot reach, as a nested function cannot read an outer one's local. A
    /// function written in those lines may run once the names are gone, so a call from its body
    /// has no value to hand on.
    ///
    /// # Safety
    /// `f` must be a function node from the store that takes a value.
    unsafe fn open_scope_receiver(
        &mut self,
        f: DyadPtr,
        cell: &Cell,
    ) -> Result<Option<DyadPtr>, ParseError> {
        let body = crate::identities::receiver_body(f);
        let Some(kept) = self.open_kept(body) else {
            return Ok(None);
        };
        let (depth, in_program_frame) = (kept.depth, kept.in_program_frame);
        if self.about_value().is_some_and(|d| d.scope == body) {
            return Ok(None);
        }
        if fn_receiver(f) != 0 {
            if depth != (self.cx.frames.len(), self.cx.definitions.len()) {
                return self.on_no_value(f, cell.spelling(), false).map(Some);
            }
            if !in_program_frame {
                return Err(ParseError::CapturedLocal);
            }
        }
        Ok(Some(self.rt.store.alloc_head(self.types.dyad_, std::ptr::null_mut())))
    }

    /// What a call of the `static` function `f` works on where it has no value: through the type,
    /// `t.k()`, by another name, `f := t.k, f()`, through a value of another type that holds it,
    /// or bare from a parse or from the body of another type (›A bare call of a `static` function
    /// works on the value the calling body is about‹ [[R238]]).
    /// Only a function that uses no field of its value is called so. `name` is the function as
    /// the call spells it, `member` whether that is the name of the member holding it.
    ///
    /// # Safety
    /// `f` must be a function node from the store.
    unsafe fn on_no_value(
        &mut self,
        f: DyadPtr,
        name: &str,
        member: bool,
    ) -> Result<DyadPtr, ParseError> {
        let uses = fn_receiver(f) != 0;
        if uses || self.is_unfinished(f) {
            let name = Box::new(name.to_string());
            let refused = ParseError::StaticFnNeedsValue { name, member };
            if uses {
                return Err(refused);
            }
            self.refuse_if_uses(f, RECEIVER_READS | RECEIVER_WRITES, refused)?;
        }
        Ok(crate::identities::no_value(self.rt.store, self.types))
    }

    /// The callee as written names a `static` member of a type being defined, so `v.name(…)`
    /// reaches what it names; an alias, `f := t.k`, does not.
    fn is_member_name(&self, cell: &Cell) -> bool {
        let binding = cell.binding(self.types);
        if binding.is_null() {
            return false;
        }
        // SAFETY: a non-null cell binding is a binding dyad from the store.
        let scope = unsafe { Binding::read(binding) }.scope;
        self.cx.definitions.iter().any(|d| d.scope == scope)
    }

    /// `x.m(…)`, the call after a member read: what `m` holds, applied to the arguments.
    /// `receiver` is the value the read reached, after the scope of its type's body; `None` where
    /// the call is through a type. A function that works on a value takes that one first where it
    /// is written in that body, meeting the gates a write through `left` meets, and otherwise
    /// passes [`Parser::on_no_value`]; any other function takes the arguments alone. `None` when
    /// `m` holds no function. A call for a type runs where it is built, so what stands on `tape`
    /// before the read runs first.
    ///
    /// # Safety
    /// `member` and the arguments must be reduced dyads from the store.
    unsafe fn call_member(
        &mut self,
        tape: &mut ParsingTape,
        member: DyadPtr,
        name: &str,
        left: &Cell,
        receiver: Option<(DyadPtr, Receiver)>,
        args: Vec<DyadPtr>,
    ) -> Result<Option<DyadPtr>, ParseError> {
        let types = self.types;
        let f = types.through(member);
        if !crate::identities::meta::is_function(f) {
            return Ok(None);
        }
        if is_teardown(f) {
            return Err(ParseError::TeardownUse);
        }
        let mut with = Vec::with_capacity(args.len() + 1);
        if self.takes_this(f) {
            let own = crate::identities::receiver_body(f);
            with.push(match receiver.filter(|&(body, _)| body == own) {
                None => self.on_no_value(f, name, true)?,
                Some((_, Receiver::Node(node))) => {
                    self.check_receiver_write(left, member)?;
                    node
                }
                Some((_, Receiver::Value(value))) => {
                    self.check_receiver_write(left, member)?;
                    let output = crate::identities::read::output_type(types, value);
                    let writes = fn_receiver(f) & RECEIVER_WRITES != 0 || self.is_unfinished(f);
                    if writes && crate::identities::this::receives_block(types, value) {
                        let block =
                            crate::identities::this::build_block(self.rt.store, types, value);
                        crate::identities::by_copy::build_out(self.rt.store, types, block)
                    } else if types.is_storage(value)
                        || dyad::ty(value) == types.deref_
                        || crate::identities::this::is_plain(output)
                    {
                        crate::identities::by_copy::build_out(self.rt.store, types, value)
                    } else {
                        self.rt.store.alloc_head(types.dyad_, value.cast())
                    }
                }
            });
        }
        with.extend(args);
        let receives = self.takes_this(f);
        let call = in_use::Calls { callee: f, name, at: left.start, receives };
        let uses = self.refuse_ended(&call, &with)?;
        if self.in_pass_order() && self.returns_type(f) {
            self.run_first(tape, left.start)?;
        }
        // The call's result is no member: the path was the member's own.
        self.cx.member_path.clear();
        let around = self.kept.about_to_call(uses);
        let call = self.build_fn_call(f, &with);
        self.kept.about_to_call(around);
        call.map(Some)
    }

    /// Whether the member `name` of the type `t` is a function that works on a value of `t`, which
    /// a call through one hands it; not its `free`, whose call ends the value.
    ///
    /// # Safety
    /// `t` must be a type identity node from the store.
    pub(super) unsafe fn works_on(&self, t: DyadPtr, name: &str) -> bool {
        let Ok(Some((identity, _))) = self.static_member_of(t, name) else { return false };
        let f = self.types.through(identity);
        name != SlotKind::Free.spelling()
            && self.takes_this(f)
            && crate::identities::receiver_body(f) == crate::identities::meta::body_of(t)
    }

    /// The slot of the node being built that the field `f` names: `f`
    /// resolves in the fields' own scope alone, and its index among the fields
    /// declared above is the slot.
    pub(super) fn this_field(&mut self, name: &str, at: usize) -> Result<DyadPtr, ParseError> {
        let def = self.cx.definitions.last().expect("this_param is set inside a definition");
        let (this, body) = (def.this_param, def.scope);
        let (scope, items) = (def.block.0, def.block.1.clone());
        let mut field_scope = ScopeStack::new();
        field_scope.push(scope);
        let resolved = field_scope.resolve(self.trie, name).ok();
        let field = resolved.as_ref().map(|r| r.identity);
        let index = field.and_then(|f| items.iter().position(|&x| x == f));
        let Some(index) = index else {
            // A `static` member is one place read through every node, so
            // `tape[0].element_type` is the member itself, known here.
            if let Some((identity, _)) =
                self.member_in(&[body], name).map_err(|e| self.fail_at(at, e))?
            {
                return Ok(identity);
            }
            self.cx.pos = at;
            let name = Box::new(name.to_string());
            return Err(match Word::spelled(&name) {
                Some(Word::Type | Word::Gives) => ParseError::WordAsField(name),
                _ => ParseError::NoSuchField(name),
            });
        };
        self.note_receiver_use(RECEIVER_READS)?;
        let k = self.scalar_value(crate::identities::numtype::NumType::U64, index as i64);
        let binding = resolved.as_ref().map_or(std::ptr::null_mut(), |r| r.binding);
        // Only the type's own parse fills a field through its default entry.
        let in_parse = self.cx.definitions.last().is_some_and(|d| d.in_parse);
        let fill = if in_parse { self.types.this.fill } else { std::ptr::null_mut() };
        let owner = self.cx.definitions.last().expect("read inside a definition").self_type;
        // SAFETY: the field is a type's field declaration or a `{ … }`'s name, its type null or a
        // type node.
        let node = unsafe {
            crate::identities::this::build_field_read(
                self.rt.store,
                self.types,
                this,
                k,
                self.types.type_of(items[index]),
                binding,
                fill,
                owner,
            )
        }
        .map_err(ParseError::Run)?;
        // A `dyad` field a check narrowed reads as a number of the type it was checked against, as
        // a tape cell does (›A tape read checked against a number type reads as that number‹
        // [[R229]]).
        // SAFETY: `node` is the field read just built.
        let narrowed = unsafe { crate::identities::this::field_key(self.types, node) }
            .and_then(|key| self.narrowed_to(key))
            // SAFETY: a narrowed type is a type node.
            .filter(|&ty| unsafe { crate::identities::numtype::is_scalar_type(ty) });
        Ok(match narrowed {
            Some(ty) => crate::identities::this::build_load(
                self.rt.store,
                self.types,
                this,
                k,
                ty,
                binding,
                fill,
                owner,
            ),
            _ => node,
        })
    }

    /// A field of a node reached by path, itself reached (DESIGN ›The dyad's
    /// read surface‹: a node's fields get you more nodes): a scope's `dyads`
    /// and `dyads[k]`, an array's `size`, an `offset` instance's `bit`. `None` leaves the read
    /// to [`Self::node_member`].
    ///
    /// # Safety
    /// `node` must be a node from the store.
    unsafe fn reached_member(
        &mut self,
        node: DyadPtr,
        name: &str,
        key: Option<DyadPtr>,
    ) -> Result<Option<(DyadPtr, usize)>, ParseError> {
        use crate::identities::{array, gate, numtype::NumType, scope};
        let types = self.types;
        let ty = dyad::ty(node);
        // An element of `dyads` is a line of the scope.
        let (arr, lines_of) = if ty == types.scope && name == "dyads" {
            (scope::dyads(self.rt.store, types.array_, node), Some(node))
        } else if ty == types.array_ && name == "size" {
            let size = array::items(node).len() as i64;
            return Ok(Some((self.scalar_value(NumType::U64, size), 0)));
        } else if ty == types.offset && name == "bit" {
            let bits = gate::start_in(node).bits() as i64;
            return Ok(Some((self.scalar_value(NumType::U64, bits), 0)));
        } else {
            return Ok(None);
        };
        self.array_read(arr, lines_of, key).map(Some)
    }

    /// `arr`, an array of nodes the parse knows, read whole or at the `[key]` after it
    /// ([`Self::element_read`]), with the count of cells that read consumed.
    ///
    /// # Safety
    /// `arr` must be null or an `array` node from the store; `lines_of` null or a scope; `key` a
    /// reduced dyad from the store.
    unsafe fn array_read(
        &mut self,
        arr: DyadPtr,
        lines_of: Option<DyadPtr>,
        key: Option<DyadPtr>,
    ) -> Result<(DyadPtr, usize), ParseError> {
        if arr.is_null() {
            return Err(ParseError::BadReflectRead);
        }
        match key {
            Some(key) => Ok((self.element_read(arr, key, lines_of)?, 1)),
            None => Ok((self.reach(arr)?, 0)),
        }
    }

    /// `x:word`, where `lhs` is what `x` stands for as `.` reads it and `name` the word as written
    /// at its offset: the fact the word finds there (›`:` is the finder: `x:word` is `word.of(x)`,
    /// and the words `type`, `attributes`, `gives` and `value` are written in Logos over `.:`‹
    /// [[R406]]). `attributes` finds a relation node's marks; `value` finds nothing yet.
    ///
    /// # Safety
    /// `lhs` must be a reduced dyad from the store; `reached` a node from the store.
    #[allow(clippy::too_many_arguments)]
    unsafe fn find(
        &mut self,
        lhs: DyadPtr,
        reached: Option<DyadPtr>,
        left: &Cell,
        word: Word,
        (at, name): (usize, &str),
        key: Option<DyadPtr>,
    ) -> Result<(DyadPtr, usize), ParseError> {
        use crate::identities::{array, gate};
        let nothing = |p: &mut Self| p.fail_at(at, ParseError::NothingFound(Box::new(name.into())));
        match word {
            Word::Type => Ok((self.find_type(lhs, reached, left, TypeRead::Own)?, 0)),
            Word::Gives => Ok((self.find_type(lhs, reached, left, TypeRead::Gives)?, 0)),
            Word::Attributes => {
                // A type is its own relation node; anything else is handed as it is stored, its
                // marks kept, which `.` sees through.
                let node = match reached {
                    Some(node) => node,
                    None => match self.type_known_now(lhs) {
                        Ok(t) => t,
                        Err(e) if e.type_given_by_running() => return Err(e),
                        Err(_) => left.read_node(self.types),
                    },
                };
                let relation = gate::relation_of(self.types, node);
                if relation.is_null() {
                    return Err(nothing(self));
                }
                let arr =
                    array::build(self.rt.store, self.types.array_, gate::attributes(relation));
                self.array_read(arr, None, key)
            }
            Word::Value => Err(self.fail_at(at, ParseError::ValueNotBuilt)),
        }
    }

    /// The type `x:type` or `x:gives` finds, every mark seen through on `type`'s.
    ///
    /// # Safety
    /// `lhs` must be a reduced dyad from the store; `reached` a node from the store.
    unsafe fn find_type(
        &mut self,
        lhs: DyadPtr,
        reached: Option<DyadPtr>,
        left: &Cell,
        which: TypeRead,
    ) -> Result<DyadPtr, ParseError> {
        if which == TypeRead::Gives {
            return self.type_read(lhs, reached, which);
        }
        // A value a gate word gave stands with its relation node for its type word, which
        // reducing it to its operand hops: `(mut i32 5):type` is `i32`, as `x:type` is; a node
        // read as a node is the one `.` reads. A read whose run checks is run under its marks.
        let node = reached.unwrap_or_else(|| left.read_node(self.types));
        let marked = left.constructed && crate::identities::gate::is_value(node);
        let t = if marked && !crate::identities::tape::gives_type(self.types, node) {
            dyad::ty(node)
        } else {
            self.type_read(lhs, reached, which)?
        };
        crate::identities::read::seen_through(self.rt.store, self.types, t).map_err(ParseError::Run)
    }

    /// `arr[key]`, `arr` an array of nodes the parse knows, however it was reached (›`a[k]` is an
    /// application, exactly as `a(k)`‹ [[R227]]): the read of its element, run where it stands,
    /// and where the index is a literal, what that run gives, by the one rule both read by
    /// ([`array::element`]). An element a literal index reads is a line of the scope `lines_of`,
    /// reached as an item of it, or else its address ([`Self::reach`]). An index that is a
    /// negative or fractional literal, or no integer, is refused.
    ///
    /// # Safety
    /// `arr` must be an `array` node from the store, `key` a reduced dyad from the store, and
    /// `lines_of` none or the scope `arr` lists.
    unsafe fn element_read(
        &mut self,
        arr: DyadPtr,
        key: DyadPtr,
        lines_of: Option<DyadPtr>,
    ) -> Result<DyadPtr, ParseError> {
        use crate::identities::{array, numtype::NumType};
        let types = self.types;
        let index = if dyad::ty(key) == types.rational {
            let k = self.literal_index(key).ok_or(ParseError::BadReflectRead)?;
            if let Ok(item) = array::element(arr, k as i64, false) {
                return match lines_of {
                    Some(scope) => Ok(self.path_item(item, scope)),
                    None => self.reach(item),
                };
            }
            let u64_ = types.numtypes[NumType::U64 as usize];
            crate::identities::land_rational(self.rt.store, types, key, u64_)?
        } else if array::index_sign(types, key).is_some() {
            key
        } else {
            return Err(ParseError::BadReflectRead);
        };
        let array = self.reach(arr)?;
        let element =
            array::build_element(self.rt.store, types, array, index).map_err(ParseError::Run)?;
        if let Some(scope) = lines_of {
            self.cx.member_reached = (element, Reached { scope, ..Reached::NONE });
        }
        Ok(element)
    }

    /// `value[key]` where `value`, or the name `root`, stands for an array of nodes the parse
    /// knows ([`Self::element_read`]). `None` where `value` stands for no such array.
    ///
    /// # Safety
    /// `value` must be a reduced dyad from the store, `root` null or a binding dyad, and `key`
    /// null or a reduced dyad from the store.
    unsafe fn known_array_element(
        &mut self,
        value: DyadPtr,
        root: DyadPtr,
        key: DyadPtr,
    ) -> Result<Option<DyadPtr>, ParseError> {
        let known = crate::identities::dyad_place::known_node(self.types, value, root);
        let Some(arr) = known.filter(|&node| dyad::ty(node) == self.types.array_) else {
            return Ok(None);
        };
        if key.is_null() {
            return Err(ParseError::BadReflectRead);
        }
        self.element_read(arr, key, None).map(Some)
    }

    /// The slot of a node's field `name` and the type the field is declared with: an operator
    /// node's by its role, its type null, a run type's in declaration order. `None` when the
    /// node's type defines no such field.
    ///
    /// # Safety
    /// `node` must be a node from the store.
    unsafe fn node_slot(
        &mut self,
        node: DyadPtr,
        name: &str,
    ) -> Result<Option<(usize, DyadPtr)>, ParseError> {
        use crate::identities::{array, meta};
        let ty = dyad::ty(node);
        if self.types.is_storage(node) {
            return Ok(None);
        }
        Ok(match meta::kind_of(ty) {
            Some(meta::TUPLE_TAG | meta::LIST_TAG) => {
                role_index(ty, name).map(|i| (i, std::ptr::null_mut()))
            }
            // The fields are the first words of every node a Logos-written `parse` built.
            Some(meta::RECORD_TAG)
                if !meta::run_body_of(ty).is_null() || self.is_logos_ctor(ty) =>
            {
                let mut fields = ScopeStack::new();
                fields.push(meta::record_scope_of(ty));
                let items = array::items(meta::record_fields_of(ty));
                let found = fields
                    .resolve(self.trie, name)
                    .ok()
                    .and_then(|r| Some((items.iter().position(|&f| f == r.identity)?, r.binding)));
                if let Some((_, binding)) = found {
                    self.read_gate(binding)?;
                }
                found.map(|(i, _)| (i, self.types.type_of(items[i])))
            }
            _ => None,
        })
    }

    /// Field `name` of a node, as [`Parser::path_operand`] yields it.
    ///
    /// # Safety
    /// `node` must be a node from the store.
    unsafe fn node_field(
        &mut self,
        node: DyadPtr,
        name: &str,
    ) -> Result<Option<DyadPtr>, ParseError> {
        let Some((i, _)) = self.node_slot(node, name)? else {
            return Ok(None);
        };
        let field = *(dyad::value(node) as *const DyadPtr).add(i);
        if field.is_null() {
            return Err(ParseError::BadReflectRead);
        }
        Ok(Some(self.path_operand(field)))
    }

    /// `node.name = …`: the slot of `node`'s field `name`, written when the line runs (›Reading a
    /// path runs nothing‹ [[R273]]) as the parse fills its own node's field, the operand landed in
    /// the field's declared type (›A field is filled at run, per evaluation; its type decides how
    /// the operand is used‹ [[R193]]), a built-in line's in the type of the operand it holds now,
    /// but a `:=` line's. The read names no field's binding, which marks it as a line's side
    /// ([`this::is_line_side`]). `None` where `node` has no such field; refused are the slot where
    /// the line takes a place ([`meta::place_slot_of`]), a side holding the free of the value its
    /// `=` displaces (›`=` sits beside `:=`, and returns nothing‹ [[R277]]), a side of a line that
    /// ended a held name and a `return`'s value, whose line frees on its way out what it was read
    /// to free (›`move` and `free` are static: the parse marks the name dead‹ [[R70]]), and a side
    /// whose type is not known, but a `:=` line's right side.
    ///
    /// # Safety
    /// `node` must be a node from the store.
    unsafe fn line_place(
        &mut self,
        node: DyadPtr,
        name: &str,
    ) -> Result<Option<DyadPtr>, ParseError> {
        use crate::identities::{meta, numtype::NumType, read, this};
        let ty = dyad::ty(node);
        let Some((i, declared)) = self.node_slot(node, name)? else {
            return Ok(None);
        };
        // Where a line takes a place, the side that frees what `=` displaces, a side whose line
        // frees on its way out what the old side left it, and a side of no known type are not
        // written: stand-in for #885.
        let types = self.types;
        if meta::place_slot_of(ty) == Some(i) {
            return Err(ParseError::LineTargetWritten);
        }
        let built_in = matches!(meta::kind_of(ty), Some(meta::TUPLE_TAG | meta::LIST_TAG));
        let declaration = ty == types.declare_;
        if ty == types.return_ || self.ended_held.contains(&node) {
            return Err(ParseError::LineSideEnds);
        }
        let held = *(dyad::value(node) as *const DyadPtr).add(i);
        if !held.is_null() && dyad::ty(held) == types.displace_ {
            return Err(ParseError::LineSideFrees);
        }
        let declared =
            if built_in && !declaration { read::output_type(types, held) } else { declared };
        if declared.is_null() && !declaration {
            return Err(ParseError::LineSideUnchecked);
        }
        let at = self.rt.store.alloc_head(types.dyad_, node.cast());
        let k = self.scalar_value(NumType::U64, i as i64);
        let (none, fill) = (std::ptr::null_mut(), types.this.fill);
        let place = this::build_field_read(self.rt.store, types, at, k, declared, none, fill, ty);
        place.map(Some).map_err(ParseError::Run)
    }

    /// `node.name`, the member written at `member`, where the parse knows `node` as a node: a
    /// `pub` name of a file's scope, used as a name is or applied as a name of a function or a
    /// type is; a scope's lines or an attribute ([`Self::reached_member`]); else
    /// [`Self::node_member`]. `None` when none has the name.
    ///
    /// # Safety
    /// `node` must be a node from the store.
    #[allow(clippy::too_many_arguments)]
    unsafe fn known_member(
        &mut self,
        tape: &mut ParsingTape,
        node: DyadPtr,
        left: &Cell,
        member: (usize, usize),
        key: Option<DyadPtr>,
        call: Option<Vec<DyadPtr>>,
    ) -> Result<Option<(DyadPtr, usize)>, ParseError> {
        let (nstart, nlen) = member;
        let source = self.cx.source;
        let name = &source[nstart..nstart + nlen];
        if let Some(found) = self.file_member(node, name) {
            let found = found.inspect_err(|_| self.cx.pos = nstart)?;
            let callee = self.stands_for(found, self.types.through(found));
            let bracket = tape.at(2).filter(|c| c.is_bracket()).copied();
            let Some(bracket) = bracket.filter(|_| self.is_identity_node(callee)) else {
                return Ok(Some((found, 0)));
            };
            if self.in_pass_order() && self.returns_type(callee) {
                self.run_first(tape, left.start)?;
            }
            let applied = self.construct_applied(callee, found, member, bracket)?;
            let Some(applied) = applied else { return Ok(Some((found, 0))) };
            return Ok(Some((applied.value(self.types), 1)));
        }
        if let Some(read) = self.reached_member(node, name, key)? {
            return Ok(Some(read));
        }
        self.node_member(tape, node, left, name, call)
    }

    /// `node.name`, where `.` reads `node` as itself: a field of the node, else a `static` member
    /// of its type, the place `t.name` reads through the type (›A type body describes one level‹
    /// [[R222]]). `None` when neither has `name`.
    ///
    /// # Safety
    /// `node` must be a node from the store.
    unsafe fn node_member(
        &mut self,
        tape: &mut ParsingTape,
        node: DyadPtr,
        left: &Cell,
        name: &str,
        call: Option<Vec<DyadPtr>>,
    ) -> Result<Option<(DyadPtr, usize)>, ParseError> {
        use crate::identities::{mint, read};
        if let Some(field) = self.node_field(node, name)? {
            return Ok(Some((field, 0)));
        }
        let member = self.static_member_access(tape, node, left, dyad::ty(node), name, call)?;
        if member.is_none()
            && name == mint::STATIC_FIELD
            && read::stores_no_output(self.types, node)
        {
            return Ok(Some((read::gives(self.types, node)?, 0)));
        }
        Ok(member)
    }

    /// Whether a read of `t`'s field `name` moves a whole value of its declared type
    /// ([`crate::identities::this::reads_whole`]).
    ///
    /// # Safety
    /// `t` must be a record type from the store.
    unsafe fn reads_whole(&self, t: DyadPtr, name: &str) -> bool {
        self.field_type(t, name)
            .is_some_and(|ty| crate::identities::this::reads_whole(self.types, ty))
    }

    /// The declared type of `t`'s field `name`, resolved in the record's own scope alone; `None`
    /// where `t` is no record or has no such field.
    ///
    /// # Safety
    /// `t` must be null or a valid dyad from the store.
    pub(super) unsafe fn field_type(&self, t: DyadPtr, name: &str) -> Option<DyadPtr> {
        use crate::identities::{array, meta};
        if t.is_null() || !meta::is_record_type(t) {
            return None;
        }
        let mut fields = ScopeStack::new();
        fields.push(meta::record_scope_of(t));
        let field = fields.resolve(self.trie, name).ok()?.identity;
        array::items(meta::record_fields_of(t))
            .contains(&field)
            .then(|| crate::identities::hole::type_in(field))
    }

    /// `lhs.f` where `lhs` yields a value of `t` only when the program runs, a place of the
    /// type or a call returning it: the field read through the address of the node or the
    /// record's bytes when it runs, or a `static` member, a type body's `fn` called with `lhs` as
    /// its value.
    ///
    /// # Safety
    /// `lhs` must be a reduced dyad from the store and `t` a type `is_node_valued` accepts or a
    /// record laid out in bytes.
    unsafe fn run_node_member(
        &mut self,
        tape: &mut ParsingTape,
        lhs: DyadPtr,
        left: Cell,
        t: DyadPtr,
        name: &str,
        call: Option<Vec<DyadPtr>>,
    ) -> Result<Option<(DyadPtr, usize)>, ParseError> {
        use crate::identities::{array, meta, this};
        let types = self.types;
        let mut fields = ScopeStack::new();
        fields.push(meta::record_scope_of(t));
        let items = array::items(meta::record_fields_of(t));
        let found = fields
            .resolve(self.trie, name)
            .ok()
            .and_then(|r| Some((items.iter().position(|&f| f == r.identity)?, r.binding)));
        if let Some((i, binding)) = found {
            self.read_gate(binding)?;
            self.cx.member_path = self.field_path(&left, binding);
            let k = self.scalar_value(crate::identities::numtype::NumType::U64, i as i64);
            let ty = crate::identities::hole::type_in(items[i]);
            // Where the left is a name or a path that settled to the node it holds, the read keeps
            // the name or path: that is what holds the node a write goes into. A `dyad` place
            // holds the node behind one more step, which only a reach takes.
            let stood = left.path_node(types);
            let settled = self.settled_dyad(stood) == lhs && !self.is_dyad_place(stood);
            let from = if settled { stood } else { lhs };
            let null = std::ptr::null_mut();
            let node = this::build_field_read(self.rt.store, types, from, k, ty, binding, null, t)
                .map_err(ParseError::Run)?;
            return Ok(Some((node, 0)));
        }
        let Some(member) = self.static_member_read(t, name)? else {
            return Ok(None);
        };
        if let Some(args) = call {
            let receiver =
                if this::is_plain(t) { Receiver::Value(lhs) } else { Receiver::Node(lhs) };
            let receiver = Some((meta::body_of(t), receiver));
            if let Some(call) = self.call_member(tape, member, name, &left, receiver, args)? {
                return Ok(Some((call, 1)));
            }
        }
        Ok(Some((member, 0)))
    }

    /// A node reached by path, which is the node itself, every read seeing through to it, and of
    /// which a `dyad ?` place takes a copy (›Reading a path runs nothing‹ [[R273]]), noted for the
    /// cell the read places ([`Self::reached_by`]).
    pub(super) fn path_operand(&mut self, node: DyadPtr) -> DyadPtr {
        self.reached_in(node, None)
    }

    /// `item`, an item of `scope`, reached by path ([`Self::path_operand`]) as the item a path
    /// went through last.
    pub(super) fn path_item(&mut self, item: DyadPtr, scope: DyadPtr) -> DyadPtr {
        self.reached_in(item, Some(scope))
    }

    /// Clears the note a step of a path leaves ([`Self::reached_by`]) but for what the path starts
    /// at ([`Reached::start`]).
    fn path_starts_at(&mut self, start: DyadPtr) {
        self.cx.member_reached = (std::ptr::null_mut(), Reached { start, ..Reached::NONE });
    }

    fn reached_in(&mut self, node: DyadPtr, scope: Option<DyadPtr>) -> DyadPtr {
        use crate::identities::dyad_place;
        if node.is_null() {
            return node;
        }
        let start = self.cx.member_reached.1.start;
        // SAFETY: a node a path reached is a dyad from the store.
        let (value, node) = unsafe {
            let node = dyad_place::path_reached(self.types, node).unwrap_or(node);
            (dyad_place::build_reached(self.rt.store, self.types, node, start), node)
        };
        let reached = match scope {
            Some(scope) => Reached { node, scope, item: node, start },
            None => Reached { node, start, ..Reached::NONE },
        };
        self.cx.member_reached = (value, reached);
        value
    }

    /// The node a path reached where `placed`, what a `.` or `.:` read gives, is the value
    /// [`Self::path_operand`] gave for it, else none ([`Cell::reached`]); a step that went
    /// through no item keeps the item `from`, what the read stepped from, went through, and so does
    /// every step from a line only the run picks. The note is spent.
    fn reached_by(&mut self, placed: DyadPtr, from: Reached) -> Reached {
        let none = (std::ptr::null_mut(), Reached::NONE);
        let (value, reached) = std::mem::replace(&mut self.cx.member_reached, none);
        if value != placed {
            if from.item_picked_at_run() {
                Reached { node: std::ptr::null_mut(), ..from }
            } else {
                Reached::NONE
            }
        } else if reached.scope.is_null() {
            Reached { scope: from.scope, item: from.item, ..reached }
        } else {
            reached
        }
    }

    /// The node `lhs`, read off `left`, stands as: the node `left` stands for as a node
    /// ([`Self::node_of_cell`]), where `lhs` gives it, whatever its kind (›Reading a path runs
    /// nothing‹ [[R273]]); `None` for any other operand.
    ///
    /// # Safety
    /// `lhs` must be a dyad from the store.
    pub(super) unsafe fn stands_as_node(&self, left: &Cell, lhs: DyadPtr) -> Option<DyadPtr> {
        let node = self.node_of_cell(left)?;
        crate::identities::dyad_place::reads_as(self.types, lhs, node).then_some(node)
    }

    /// The node `.` and `.:` read `lhs` as, where it is an operator, a declaration or a block: a
    /// name, literal or place is read as its value (›Four readers: `.` a field the value's type
    /// declares, its marks seen through; `:` a fact a word finds; `::` one field of a binding;
    /// `.:` one stored field, raw‹ [[R283]]).
    ///
    /// # Safety
    /// `lhs` must be a dyad from the store.
    pub(super) unsafe fn read_as_node(&self, left: &Cell, lhs: DyadPtr) -> Option<DyadPtr> {
        use crate::identities::{dyad_place::node_read_at_run, read::runs_when_read};
        let name = if left.reached.is_null() { left.node() } else { left.reached.node };
        if node_read_at_run(self.types, name) {
            return None;
        }
        self.stands_as_node(left, lhs).filter(|&node| runs_when_read(self.types, node))
    }

    /// The node `cell` stands for as a node, every mark seen through (›`.` reads the fields a
    /// value's type declares and `:type` its type, each with every mark seen through; `.:` follows
    /// the graph one stored field at a time‹ [[R279]]).
    pub(super) fn node_of_cell(&self, cell: &Cell) -> Option<DyadPtr> {
        use crate::identities::dyad_place::node_stood_for;
        if !cell.reached.is_null() {
            // A name a path reached stands for the node it was bound to, as the name read does.
            // SAFETY: a cell's reached node is a dyad from the store.
            return Some(unsafe {
                let node = crate::identities::gate::value_under(cell.reached.node);
                node_stood_for(self.types, node).unwrap_or(node)
            });
        }
        // A name read stands on the tape as its binding, a built cell's too.
        let read = if cell.ran.is_null() { cell.node() } else { cell.ran };
        // SAFETY: a cell's node and the node it ran for are null or dyads from the store.
        unsafe { node_stood_for(self.types, read) }
    }

    /// The node the side `cell`, read as `read`, stands for, in whichever form it came, for `==`
    /// and `!=`; `None` where it stands for none.
    pub(super) fn node_side(&mut self, cell: &Cell, read: DyadPtr) -> Option<NodeSide> {
        use crate::identities::read::{read_kind, Read};
        let types = self.types;
        // SAFETY: a node a cell stands for is a node from the store, `read` a reduced dyad from
        // the store and a cell's binding null or a binding dyad.
        let node = unsafe {
            self.node_of_cell(cell).or_else(|| {
                // A type behind an `@dyad` is what `&` of its name hands out: stand-in for #731.
                crate::identities::dyad_place::known_node(self.types, read, cell.binding(types))
                    .filter(|&node| !crate::identities::is_type_value(types, node))
            })
        };
        if let Some(node) = node {
            return Some(NodeSide::Bare(node));
        }
        // SAFETY: as above.
        (unsafe { read_kind(types, read) } == Read::Address).then_some(NodeSide::Viewed(read))
    }

    /// # Safety
    /// `lhs` must be a valid dyad from the store.
    unsafe fn field_access_each(
        &mut self,
        tape: &mut ParsingTape,
        lhs: DyadPtr,
        left: Cell,
        member: Member,
    ) -> Result<(DyadPtr, usize), ParseError> {
        let Some((connective, a, b)) = crate::identities::group::members(self.types, lhs) else {
            return self.field_access(tape, lhs, left, member);
        };
        // A member reads as `.`'s left operand does, through its name, and stands where the group
        // does.
        let (a, b) =
            (self.settled_type(self.types.through(a)), self.settled_type(self.types.through(b)));
        let standing = |d: DyadPtr| {
            let mut cell = Cell::built(d);
            cell.start = left.start;
            cell
        };
        let (a, consumed) = self.field_access_each(tape, a, standing(a), member.clone())?;
        let (b, _) = self.field_access_each(tape, b, standing(b), member)?;
        let joined = crate::identities::group::join(self.rt.store, self.types, connective, a, b)?;
        Ok((joined, consumed))
    }

    /// `lhs.name` to a place: a numeric node over the instance's storage at
    /// the field's byte offset (DESIGN ›Resolution is one rule‹). The field
    /// name resolves in the record type's own scope alone.
    ///
    /// # Safety
    /// `lhs` must be a valid dyad from the store.
    unsafe fn field_access(
        &mut self,
        tape: &mut ParsingTape,
        lhs: DyadPtr,
        left: Cell,
        member: Member,
    ) -> Result<(DyadPtr, usize), ParseError> {
        let Member {
            word,
            start: nstart,
            len: nlen,
            index,
            key,
            call,
            writes,
            writes_line,
            stamps,
        } = member;
        let unit_call = matches!(call, Some(ref a) if a.is_empty());
        let handed = lhs;
        let reached = self.read_as_node(&left, handed);
        let lhs = match reached {
            Some(node) => node,
            None => crate::identities::read::on_path(self.rt.store, self.types, handed)
                .map_err(ParseError::Run)?,
        };
        // The member name is read as its raw spelling: right of `.` it names a member of the
        // value, so what the driver resolved it to is beside the point. `index` and
        // `unit_call` are the reads that take one more cell; the count consumed is returned.
        {
            // `source` is `&'a str` (Copy), independent of the `&mut self` the
            // member reads then need.
            let source = self.cx.source;
            let name = &source[nstart..nstart + nlen];
            if let Some(word) = word {
                return self.find(lhs, reached, &left, word, (nstart, name), key);
            }
            if stamps && crate::identities::tape::is_cell_read(self.types, lhs) {
                let types = self.types;
                let place = crate::identities::tape::build_stamp_place(self.rt.store, types, lhs);
                return Ok((place, 0));
            }
            // A name whose node only the run reads has none of its fields here (›Reading a path
            // runs nothing‹ [[R273]]).
            if crate::identities::dyad_place::stands_for_node_at_run(
                self.types,
                self.cx.member_root,
            ) {
                let name = Box::new(name.to_string());
                return Err(self.fail_at(nstart, ParseError::NotAField(name)));
            }
            // A member the read of a tape node answers where it is written; any other one the
            // caller read through to the node the tape holds ([`Self::held_tape_node`]).
            if self.tape_node_member(lhs, name) == Some(NodeMember::Own) {
                // `tape[0].f` inside a parse body: a field of the node the parse builds or reads
                // (›Fields are read with a dot outside their type, and bare inside it‹
                // [[R234]]).
                if let Some(def) = self.cx.definitions.last().filter(|d| d.stamps_at_run) {
                    use crate::identities::{this, type_mod};
                    let (types, stamped) = (self.types, def.stamped);
                    let declared = (!stamped.is_null())
                        .then(|| type_mod::declared_field(types, stamped, name))
                        .flatten()
                        .unwrap_or(std::ptr::null_mut());
                    let scope = self.cx.scopes.current().unwrap_or(std::ptr::null_mut());
                    let read = this::build_named(self.rt.store, types, lhs, name, scope, declared);
                    return Ok((read.map_err(ParseError::Run)?, 0));
                }
                let def = self.cx.definitions.last().expect("a parse body is open");
                let receiver = Some((def.scope, Receiver::Node(def.this_param)));
                let member = self.this_field(name, nstart)?;
                if let Some(args) = call {
                    let called = self.call_member(tape, member, name, &left, receiver, args)?;
                    if let Some(call) = called {
                        return Ok((call, 1));
                    }
                }
                return Ok((member, 0));
            }
            {
                use crate::identities::tape;
                let lines = self.tape_node_member(lhs, name) == Some(NodeMember::Lines);
                let (types, store) = (self.types, &mut *self.rt.store);
                // A scope cell's lines, read when the constructor runs.
                if lines && dyad::ty(lhs) == types.tape.slot {
                    let Some(i) = key else {
                        let dyads = tape::build_cell_dyads(store, types, lhs);
                        return Ok((dyads.map_err(ParseError::Run)?, 0));
                    };
                    let line = tape::build_cell_dyad_at(store, types, lhs, i)?;
                    return Ok((self.narrowed_read(line), 1));
                }
                if dyad::ty(lhs) == types.tape.cell_dyads && name == "size" {
                    return Ok((tape::build_cell_dyads_size(store, types, lhs), 0));
                }
                // A bracket parameter, holding the bracket a node's field holds: its lines, read
                // as a tape cell's are, when the body runs.
                let bare = self.types.storage_type(lhs) == Some(std::ptr::null_mut());
                if bare && name == "dyads" {
                    let Some(i) = key else {
                        let dyads = tape::build_bracket_dyads(store, types, lhs);
                        return Ok((dyads.map_err(ParseError::Run)?, 0));
                    };
                    let line = tape::build_bracket_line(store, types, lhs, i)?;
                    return Ok((self.narrowed_read(line), 1));
                }
            }
            // `here.scope`, `caller.scope` (DESIGN ›Meta-navigation‹): `here`
            // knows its scope at the appearance, so the read folds; `caller`
            // reads the pass, so its `.scope` is a node run inside a constructor.
            let h = self.types.here;
            if dyad::ty(lhs) == h.here || dyad::ty(lhs) == h.caller {
                if name != "scope" {
                    return Err(ParseError::BadReflectRead);
                }
                let node = if dyad::ty(lhs) == h.here {
                    self.reach(crate::identities::here::scope_of_here(lhs))?
                } else {
                    crate::identities::here::build_caller_scope(self.rt.store, self.types)
                        .map_err(ParseError::Run)?
                };
                return Ok((node, 0));
            }
            // A node a path reached is read as the node, before what it is or gives (›Reading a
            // path runs nothing‹ [[R273]]); a scope's link up is read off its address.
            if reached.is_some() {
                if writes_line {
                    if let Some(place) = self.line_place(lhs, name)? {
                        return Ok((place, 0));
                    }
                }
                let read =
                    self.known_member(tape, lhs, &left, (nstart, nlen), key, call.clone())?;
                if let Some(read) = read {
                    return Ok(read);
                }
                if name == "back" && dyad::ty(lhs) == self.types.scope {
                    let address = self.reach(lhs)?;
                    let node =
                        crate::identities::here::build_back(self.rt.store, self.types, address);
                    return Ok((node.map_err(ParseError::Run)?, 0));
                }
                let name = Box::new(name.to_string());
                return Err(self.fail_at(nstart, ParseError::NotAField(name)));
            }
            // An operator expression is read through its own type alone, never through what it
            // gives.
            if let Some(node) = crate::identities::read::operator_node(self.types, lhs) {
                return self
                    .node_member(tape, node, &left, name, call)?
                    .ok_or(ParseError::BadReflectRead);
            }
            // A field whose declared type gives a value is read when the code runs, even through a
            // node the parse knows: the node it holds may be replaced before then, and gives that
            // value only when it runs (›A field is filled at run, per evaluation; its type decides
            // how the operand is used‹ [[R193]]).
            if let Some(t) = crate::identities::node_output(self.types, lhs) {
                if self.reads_whole(t, name) {
                    if let Some(read) = self.run_node_member(tape, lhs, left, t, name, None)? {
                        return Ok(read);
                    }
                }
            }
            if let Some(node) =
                crate::identities::dyad_place::known_node(self.types, lhs, self.cx.member_root)
            {
                let read =
                    self.known_member(tape, node, &left, (nstart, nlen), key, call.clone())?;
                if let Some(read) = read {
                    return Ok(read);
                }
            }
            if crate::identities::read::read_kind(self.types, lhs)
                != crate::identities::read::Read::Node
            {
                if let Some(t) = crate::identities::node_output(self.types, lhs) {
                    let read = self.run_node_member(tape, lhs, left, t, name, call.clone())?;
                    if let Some(read) = read {
                        return Ok(read);
                    }
                }
            }
            if dyad::ty(lhs) == self.types.dyad_ {
                return self.view_member(lhs, name).map(|n| (n, 0));
            }
            // A scope's link up is `.back`; `.scope` is the scope of a spot, a call or a name.
            if name == "back" && crate::identities::here::yields_scope_address(self.types, lhs) {
                let node = crate::identities::here::build_back(self.rt.store, self.types, lhs);
                return Ok((node.map_err(ParseError::Run)?, 0));
            }
            // A type's fields are its identity's; a value that is no type has its node's.
            match self.type_known_now(lhs) {
                Ok(t) => {
                    if let Some(read) = self.reached_member(t, name, key)? {
                        return Ok(read);
                    }
                    // A relation node's other members are the type's it marks:
                    // `(mut i32).size_bytes` is `i32`'s (›A type's attributes are one relation
                    // node, its type: `x := mut i32 5`; the binding holds none‹ [[R381]]).
                    let t = crate::identities::gate::under(t);
                    if let Some(args) = call {
                        if let Some(key) = self.type_mint_call(t, name, &args)? {
                            return Ok((key, 1));
                        }
                        if let Some(mint) = self.chosen_mint(t, name, &args)? {
                            return Ok((mint, 1));
                        }
                        let member = if t == self.types.cranelift {
                            self.cranelift_called(name, &args)?
                        } else {
                            self.static_member_read(t, name)?
                        };
                        if let Some(member) = member {
                            let called = self.call_member(tape, member, name, &left, None, args)?;
                            if let Some(call) = called {
                                return Ok((call, 1));
                            }
                        }
                    }
                    let n = self.logos_member(t, name, index)?;
                    return Ok((n, usize::from(name == "roles")));
                }
                Err(e) if e.type_given_by_running() => return Err(e),
                Err(_) => {}
            }
            // A node that is the value has its type's fields; a call stands for what it returns,
            // so its node's own fields are never read (DESIGN ›Reading a path runs nothing‹).
            let runs = matches!(
                crate::identities::read::read_kind(self.types, lhs),
                crate::identities::read::Read::Executable(_)
            );
            if !runs {
                if let Some(field) = self.node_field(lhs, name)? {
                    return Ok((field, 0));
                }
            }
            // `.compile` is the fn type's `static` member (DESIGN ›Execution is
            // function application‹); the name-compare stands in for resolution
            // through the type's scope. The leaf is minted now, entry zero; the run patches it in.
            if &self.cx.source[nstart..nstart + nlen] == "compile"
                && crate::identities::meta::is_function(lhs)
            {
                if !unit_call {
                    return Err(ParseError::ExpectedOpen);
                }
                let code = crate::identities::callable::mint(
                    self.rt.store,
                    self.types.callable_,
                    0,
                    self.types.conv_container,
                );
                let types = self.types;
                let ops = [lhs, code, types.ops.compile_];
                return Ok((self.rt.store.alloc_words(types.compile_, &ops), 1));
            }
        }
        // A tape's natives, members of `parsing_tape`'s scope that are not
        // laid-out fields, are built as a call with the receiver's address first.
        let recv = crate::identities::tape::receiver_addr(self.rt.store, self.types, lhs);
        if let Some(recv) = recv.map_err(ParseError::Run)? {
            let name = &self.cx.source[nstart..nstart + nlen];
            if let Some((op, leaf)) = crate::identities::tape::member(&self.types.tape, name) {
                let types = self.types;
                if op == types.tape.is_constructed || op == types.tape.spelling {
                    let k = key.ok_or(ParseError::ExpectedIndexBracket)?;
                    let node = crate::identities::tape::build_member(
                        self.rt.store,
                        types,
                        recv,
                        op,
                        leaf,
                        &[k],
                    )?;
                    return Ok((node, 1));
                }
                let args = call.ok_or(ParseError::ExpectedOpen)?;
                // Every member called with brackets edits the tape.
                self.forget_narrowed();
                let node = crate::identities::tape::build_member(
                    self.rt.store,
                    types,
                    recv,
                    op,
                    leaf,
                    &args,
                )?;
                return Ok((node, 1));
            }
        }
        // A union's member is read through its tag, wherever the union's value lies, and from
        // outside it with no `pub` (›A union holds one of its members at a time: `union ( a :=
        // T, b := U )`‹ [[R379]]); a union made for this read gives its member up.
        let value_type = crate::identities::read::output_type(self.types, lhs);
        if !self.types.is_hole(lhs) && crate::identities::union::is_union(self.types, value_type) {
            use crate::identities::drop_model::{teardown_of, Teardown};
            use crate::identities::union::{self, Access};
            let (member, binding) = self.find_field(value_type, nstart, nlen)?;
            self.cx.member_path = self.field_path(&left, binding);
            let types = self.types;
            if union::is_tag_line(value_type, member) {
                let tag = union::build_tag_read(self.rt.store, types, lhs, value_type, binding);
                return Ok((tag.map_err(ParseError::Run)?, 0));
            }
            // SAFETY: `lhs` is a reduced dyad from the store.
            let made = unsafe { teardown_of(types, lhs) } != Teardown::Nothing;
            let access = match (writes, made) {
                (true, _) => Access::Write,
                (false, true) => Access::Take,
                (false, false) => Access::Read,
            };
            let place = union::build_member(self.rt.store, types, lhs, value_type, member, access);
            return Ok((place.map_err(ParseError::Run)?, 0));
        }
        if let Some(place) = self.slot_field(lhs, &left, value_type, nstart, nlen)? {
            return Ok((place, 0));
        }
        // Through a record pointer, `p@.x` folds the field offset into the deref; a cell holding a
        // record's address has the field read through that address, as a name holding one does.
        if dyad::ty(lhs) == self.types.deref_ {
            let (ptr_expr, pointee, base_off) = crate::identities::pointer::deref_parts(lhs);
            if pointee.is_null() || !crate::identities::meta::is_record_type(pointee) {
                return Err(ParseError::UnsupportedOperands);
            }
            if behind(self.types, pointee) {
                let name = &self.cx.source[nstart..nstart + nlen];
                if let Some(read) = self.run_node_member(tape, lhs, left, pointee, name, call)? {
                    return Ok(read);
                }
                self.resolve_field(pointee, nstart, nlen)?;
                return Err(ParseError::ExpectedField);
            }
            let (field, offset, binding) = match self.resolve_field(pointee, nstart, nlen) {
                Ok(found) => found,
                Err(e) => {
                    let name = &self.cx.source[nstart..nstart + nlen];
                    let read = self.static_member_access(tape, lhs, &left, pointee, name, call)?;
                    return read.ok_or(e);
                }
            };
            self.cx.member_path = self.field_path(&left, binding);
            let types = self.types;
            return Ok((
                crate::identities::pointer::build_field_deref(
                    self.rt.store,
                    types,
                    ptr_expr,
                    crate::identities::hole::type_in(field),
                    base_off as usize + offset,
                    binding,
                ),
                0,
            ));
        }
        // A `static` member of the record's type, or a field: the field's offset inside the
        // record's storage, read through the record's binding and the field's. A record value no
        // name lays out, a bare field of the body's value or what a call returns, has the field read
        // off what it gives when it runs (›Reading a path runs nothing‹ [[R273]]), as has a record
        // a place keeps behind its pointer (›`free` and `move` end a name; no drop flag‹ [[R60]]).
        let storage = self.types.is_storage(lhs);
        if (!storage || behind(self.types, self.types.type_of(lhs))) && !self.types.is_hole(lhs) {
            let t = crate::identities::read::output_type(self.types, lhs);
            if crate::identities::this::is_plain(t)
                && crate::identities::read::carry_of(self.types, t).is_some()
            {
                let name = &self.cx.source[nstart..nstart + nlen];
                if let Some(read) = self.run_node_member(tape, lhs, left, t, name, call)? {
                    return Ok(read);
                }
                // The error the same name gives through a name of the type.
                self.resolve_field(t, nstart, nlen)?;
                return Err(ParseError::ExpectedField);
            }
        }
        if !storage && self.types.is_hole(lhs) {
            return Err(ParseError::UnsupportedOperands);
        }
        let record_logos = self.types.type_of(lhs);
        if record_logos.is_null() || !crate::identities::meta::is_record_type(record_logos) {
            let name = Box::new(self.cx.source[nstart..nstart + nlen].to_string());
            return Err(self.fail_at(nstart, ParseError::NotAField(name)));
        }
        let (_, _, binding) = match self.resolve_field(record_logos, nstart, nlen) {
            Ok(found) => found,
            Err(e) => {
                let name = &self.cx.source[nstart..nstart + nlen];
                let read = self.static_member_access(tape, lhs, &left, record_logos, name, call)?;
                return read.ok_or(e);
            }
        };
        // A field is bytes inside storage; a node's fields are read above, through its slots.
        if !storage {
            return Err(ParseError::UnsupportedOperands);
        }
        let node =
            crate::identities::instance::build_field(self.rt.store, self.types, lhs, binding);
        self.cx.member_path = self.field_path(&left, binding);
        Ok((node, 0))
    }

    /// The field named at `nstart` of the place `lhs`, of the type `ty` that declares `read` or
    /// `write`, read from outside `ty`'s own code: reached through the slot node that runs them
    /// (›A type may fill the slots `read` and `write`, which run when one of its fields is read or
    /// written from outside; the union fills them‹ [[R389]]). `None` where `ty` declares neither,
    /// the line stands in `ty`'s own code, or `ty` is a `{ … }` value's, whose entries are
    /// ordinary names (›`{ … }` outside text is a scope kept as a value, read with `.`‹ [[R374]]).
    /// `SlotBehind` where `ty` is no record kept in its bytes; `SlotUnplaced` where `lhs` is
    /// neither a name's place nor a dereference, so has no address a slot runs on;
    /// `ExpectedField` where `ty`'s record lacks the field, so it has no number to give.
    ///
    /// # Safety
    /// `lhs` must be a reduced dyad from the store and `ty` its output type.
    unsafe fn slot_field(
        &mut self,
        lhs: DyadPtr,
        left: &Cell,
        ty: DyadPtr,
        nstart: usize,
        nlen: usize,
    ) -> Result<Option<DyadPtr>, ParseError> {
        use crate::identities::{array, gate, hole, instance, meta, this};
        let types = self.types;
        if types.is_hole(lhs) || !meta::is_record_type(ty) || instance::keeps_scope(types, ty) {
            return Ok(None);
        }
        let Ok((field, binding)) = self.find_field(ty, nstart, nlen) else {
            return Ok(None);
        };
        let from = self.cx.scopes.current().unwrap_or(std::ptr::null_mut());
        if gate::within(from, Binding::read(binding).scope) {
            return Ok(None);
        }
        let mut slots = [std::ptr::null_mut(); 2];
        for (slot, name) in slots.iter_mut().zip(["read", "write"]) {
            if let Some((f, _)) = self.static_member_of(ty, name)? {
                *slot = types.through(f);
            }
        }
        if slots.iter().all(|f| f.is_null()) {
            return Ok(None);
        }
        if !this::in_bytes(types, ty) {
            let name = Box::new(Binding::spelling(binding));
            return Err(self.fail_at(nstart, ParseError::SlotBehind(name)));
        }
        if !types.is_storage(lhs) && dyad::ty(lhs) != types.deref_ {
            let name = Box::new(Binding::spelling(binding));
            return Err(self.fail_at(nstart, ParseError::SlotUnplaced(name)));
        }
        let fields = array::items(meta::record_field_bindings_of(ty));
        let Some(member) = fields.iter().position(|&f| f == binding) else {
            return Err(self.fail_at(nstart, ParseError::ExpectedField));
        };
        self.read_gate(binding)?;
        self.cx.member_path = self.field_path(left, binding);
        let at = (binding, hole::type_in(field), instance::field_byte(binding));
        let of = (ty, member as u64);
        let built = crate::identities::slots::build_field(self.rt.store, types, lhs, of, slots, at);
        // SAFETY: a slot is null or a function from the store.
        unsafe { self.note_call_effect(slots[0], Hands::Unknown) };
        built.map(Some).map_err(ParseError::Run)
    }

    /// `node`, the read of the member named at `nstart` off `lhs`, which ends a path; where it reads
    /// a field through a `read` that gives `void!`, the field type's `T!`, which that `read`'s
    /// error fills or else the field's value (›A type may fill the slots `read` and `write`, which
    /// run when one of its fields is read or written from outside; the union fills them‹ [[R389]]).
    /// Refused where the read goes on past such a field, by a member or a bracket, or the field
    /// has an end.
    ///
    /// # Safety
    /// `node` and `lhs` must be reduced dyads from the store, `node` read off `lhs`.
    unsafe fn failing_read(
        &mut self,
        node: DyadPtr,
        lhs: DyadPtr,
        plain: bool,
        (nstart, nlen): (usize, usize),
    ) -> Result<DyadPtr, ParseError> {
        use crate::identities::{drop_model, read, slots};
        let types = self.types;
        let source = self.cx.source;
        let name = || Box::new(source[nstart..nstart + nlen].to_string());
        let beneath = slots::fails_within(types, lhs);
        let own = !beneath && slots::reads_failing(types, node);
        if beneath || own && !plain || !own && slots::fails_within(types, node) {
            return Err(self.fail_at(nstart, ParseError::SlotReadGoesOn(name())));
        }
        if !own {
            return Ok(node);
        }
        let field = read::output_type(types, node);
        if drop_model::has_end(types, field) {
            return Err(self.fail_at(nstart, ParseError::SlotReadEnds(name())));
        }
        let union = self.fallible_of(field, nstart)?;
        let read = slots::build_fails(self.rt.store, types, node, union);
        self.check_end_reads(read)?;
        Ok(read)
    }

    /// The bindings a write into the field `binding` of `left` must be granted by: the path
    /// `left` was reached by, or the name it is, then the field (›An access along a path needs
    /// every gate on the path to grant it‹ [[R122]]). A dereference's cell is reached by
    /// nothing and is no name, so a path read through `p@` starts at the `@`, and holds that node
    /// first only where it grants no write ([`only_read`]).
    fn field_path(&self, left: &Cell, binding: DyadPtr) -> Vec<DyadPtr> {
        let mut path = self.path_of(left);
        if path.is_empty() && !self.cx.member_root.is_null() {
            path.push(self.cx.member_root);
        } else if path.is_empty() {
            let base = left.path_node(self.types);
            // SAFETY: a cell's dyad is null or a reduced dyad from the store.
            if !base.is_null() && unsafe { only_read(self.types, base) } {
                path.push(base);
            }
        }
        path.push(binding);
        path
    }

    /// `.`'s constructor: the member read of `tape[-1]` named by the cell to
    /// the right, plus the `[i]` or `()` cell some reads take (see
    /// [`Parser::field_access`]); every consumed cell is spliced out.
    pub(crate) fn construct_field_access(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        self.construct_member_read(tape, false)
    }

    /// `:`'s constructor: the fact the word to the right finds on `tape[-1]`, read through
    /// `tape[-1]` as `.` reads it ([`Parser::find`]).
    pub(crate) fn construct_finder(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        self.construct_member_read(tape, true)
    }

    /// The word spelled at `start`, `len` long, right of a `:`: a name that is none of the built-in
    /// words is refused, whether or not it has a member `of`, and so is a spelling no open scope
    /// declares.
    fn finder_word(&mut self, start: usize, len: usize) -> Result<Word, ParseError> {
        let spelling = &self.cx.source[start..start + len];
        if let Some(word) = Word::spelled(spelling) {
            return Ok(word);
        }
        self.cx.pos = start;
        // stand-in for #821
        if spelling == ":" {
            return Err(ParseError::BindingReaderNotBuilt);
        }
        let named = self.cx.scopes.resolve(self.trie, spelling);
        Err(match named {
            Ok(r) if self.is_number(r.identity) => {
                ParseError::NumberIsNoWord(Box::new(spelling.to_string()))
            }
            Ok(_) => ParseError::NotAWord(Box::new(spelling.to_string())),
            Err(e) => ParseError::Resolve(e),
        })
    }

    /// Whether `id` is the plain number's identity, a value written out rather than a name.
    fn is_number(&self, id: DyadPtr) -> bool {
        use crate::identities::meta;
        // SAFETY: a resolved identity is a dyad from the store.
        let kind = unsafe { meta::kind_of(id) };
        kind == Some(meta::FRACTION_TAG) && self.precedence_of_cell(id) == meta::prec::LITERAL
    }

    /// The member read `.` and the finder `:` share: `finds` for `:`.
    fn construct_member_read(
        &mut self,
        tape: &mut ParsingTape,
        finds: bool,
    ) -> Result<Constructed, ParseError> {
        // The left is read as it stands: an identity's fields are read off the
        // token before its own constructor wakes (DESIGN ›Text is the quote‹),
        // so a callable to the left is the identity itself, not a call in waiting.
        let Some(left) = tape.at(-1).copied() else {
            return Err(ParseError::MissingOperand);
        };
        let read = self.read_operand(left)?;
        let (lhs, root) = (self.settled_dyad(read), left.binding(self.types));
        // The member is read by its spelling at the offset it was lexed at, so a
        // keyword there (`:type`, `.error`) reads as a name and never wakes.
        self.cx.member_asleep = true;
        let member = self.cell_at(tape, 1).map(|m| {
            let save = std::mem::replace(&mut self.cx.pos, m?.start);
            let member = self.lex_spelling();
            self.cx.pos = save;
            member
        });
        self.cx.member_asleep = false;
        let Some((nstart, nlen)) = member? else {
            return Err(ParseError::ExpectedField);
        };
        let word = if finds { Some(self.finder_word(nstart, nlen)?) } else { None };
        // The optional `[i]` or `(…)` after the member, lexed on demand; a
        // bracket is the member's argument list, read before the member it calls.
        self.read_arguments(tape, 2, None)?;
        let index = self.index_at(tape, 2);
        let bracket = tape.at(2).filter(|c| c.is_bracket()).map(|c| c.node());
        // SAFETY: a bracket cell is a node from the store.
        let call = bracket.map(|d| unsafe { self.args_of(d) });
        let key = self.index_node_at(tape, 2);
        let plain = index.is_none() && key.is_none() && bracket.is_none();
        let next = match tape.at(2) {
            Some(c) => (!c.constructed).then(|| self.cell_identity(c)),
            None => self.next_identity(),
        };
        let (writes, dotted) = (
            !finds && plain && next == Some(self.types.assign),
            plain && next == Some(self.types.dot_),
        );
        let source = self.cx.source;
        let stamps = writes && &source[nstart..nstart + nlen] == "type";
        // A name its value's parse woke stands constructed, and is what the cell stands for.
        let woke = tape
            .at(-1)
            .filter(|c| c.constructed)
            .map(|c| c.path_node(self.types))
            .filter(|d| !d.is_null());
        // SAFETY: a constructed cell's dyad is a dyad from the store.
        let named = woke.filter(|&d| unsafe { dyad::ty(d) } == self.types.binding_).unwrap_or(root);
        let path_root = if named.is_null() { left.root } else { named };
        // A `dyad` name or field stands as its place, which the read below goes through, not as the
        // node `settled_dyad` settled it to.
        // SAFETY: `named` is null or a binding dyad from the store, `read` a reduced dyad.
        let place = unsafe {
            let place = self.types.through(named);
            if !named.is_null() && self.is_dyad_place(place) {
                place
            } else if self.is_dyad_place(read) {
                read
            } else {
                lhs
            }
        };
        let next = if writes {
            super::declare::Next::Write
        } else if dotted {
            super::declare::Next::Dot { checked_after: true }
        } else if bracket.is_some() {
            super::declare::Next::Call
        } else {
            super::declare::Next::Read
        };
        // SAFETY: `named` and the left cell's root are null or binding dyads; `place` a reduced
        // dyad off the tape; the left cell's path null or an `array` of bindings.
        let reached = match unsafe {
            let member = (!finds).then(|| &source[nstart..nstart + nlen]);
            self.check_name_field(named, left.root, place, member, next, left.path)
        } {
            Ok(reached) => reached,
            Err(e) => {
                self.cx.pos = nstart;
                return Err(e);
            }
        };
        let reads = !finds && !writes && index.is_none() && key.is_none();
        let frees = &source[nstart..nstart + nlen] == "free";
        if reads && !(frees && matches!(call.as_deref(), Some([]))) {
            let operand = (lhs, place, named);
            // SAFETY: `lhs` and `place` are reduced dyads off the tape, as each argument is.
            let read = unsafe {
                self.member_at_run(&left, operand, &source[nstart..nstart + nlen], call.as_deref())
            }?;
            if let Some(read) = read {
                for _ in 0..(1 + usize::from(call.is_some())) {
                    tape.remove(1);
                }
                tape.remove(-1);
                tape.place(read);
                return Ok(Constructed::Gave);
            }
        }
        if reads && frees {
            // SAFETY: `lhs` is a reduced dyad off the tape.
            let ended = unsafe { self.teardown_member(tape, lhs, call.as_deref(), nstart) }?;
            if let Some(ended) = ended {
                return Ok(ended);
            }
        }
        self.cx.member_root = named;
        self.cx.member_path.clear();
        // A member of a `dyad` value is the member of the node it holds, `:type` included, and a
        // record a `dyad` place holds is reached through the place each time the line runs, so
        // it is written in place (›A `dyad ?` place is transparent: a placeholder for a new node
        // of any type‹ [[R293]]). A place read through to nothing stands as `lhs`.
        // SAFETY: `place` and `lhs` are reduced dyads off the tape.
        let read = unsafe { self.reached_through(tape, place, lhs) };
        // SAFETY: the value read through is a reduced dyad off the tape or a node.
        let read = read.and_then(|read| unsafe {
            // `type` and `gives` find a tape node's type, which is the cell's, never the node's.
            let held = if stamps || matches!(word, Some(Word::Type | Word::Gives)) {
                None
            } else {
                self.held_tape_node(tape, read, &source[nstart..nstart + nlen])?
            };
            let line = held.is_some() && crate::identities::tape::is_cell_line(self.types, read);
            Ok(held.map_or((read, read != lhs, false), |held| (held, true, line)))
        });
        let (lhs, through, line) = match read {
            Ok(read) => read,
            Err(e) => {
                self.cx.member_root = std::ptr::null_mut();
                return Err(e);
            }
        };
        // The node the tape holds is read as a node a path reached ([`Self::held_tape_node`]).
        let mut left = left;
        if through {
            left.reached = self.reached_by(lhs, left.reached);
        }
        let writes_line = writes && line;
        let member = Member {
            word,
            start: nstart,
            len: nlen,
            index,
            key,
            call,
            writes,
            writes_line,
            stamps,
        };
        self.path_starts_at(left.reached.start);
        // SAFETY: `lhs` is a reduced dyad off the tape.
        let access = unsafe { self.field_access_each(tape, lhs, left, member) };
        // A member the gate read refuses, or one still building its value, is refused where its
        // name is written.
        let access = access.map_err(|e| match e {
            ParseError::NotPub(_) | ParseError::Resolve(ResolveError::Unbuilt(_)) => {
                self.fail_at(nstart, e)
            }
            e => e,
        });
        self.cx.member_root = std::ptr::null_mut();
        let path = std::mem::take(&mut self.cx.member_path);
        let (node, consumed) = access?;
        let reached_node = self.reached_by(node, left.reached);
        if writes {
            // SAFETY: `node` is the place just built.
            unsafe {
                let mut selected = Vec::new();
                crate::identities::union::select_along(self.types, node, &mut selected);
                selected.extend(crate::identities::slots::writes_along(self.types, node));
                for &union in &selected {
                    self.refuse_ended_address(union, left.start)?;
                }
                for union in selected {
                    self.note_memory_ended(union);
                }
                for write in crate::identities::slots::written_by(self.types, node) {
                    self.note_call_effect(write, Hands::Unknown);
                }
            }
        }
        if let Some(key) = key.filter(|_| consumed == 0) {
            // SAFETY: `node` is the read just built and `key` the index right of it.
            unsafe { self.refuse_ended_by_index(node, key, left.start) }?;
        }
        let node = if writes || dotted {
            node
        } else {
            // SAFETY: `node` is the read just built off `lhs`, a reduced dyad off the tape.
            unsafe { self.failing_read(node, lhs, plain, (nstart, nlen))? }
        };
        for _ in 0..(1 + consumed) {
            tape.remove(1);
        }
        tape.remove(-1);
        let path = if path.is_empty() {
            std::ptr::null_mut()
        } else {
            crate::identities::array::build(self.rt.store, self.types.array_, &path)
        };
        tape.place(node);
        let cell = tape.at_mut(0).expect("placed above");
        cell.path = path;
        cell.reached = reached_node;
        if plain && !through {
            cell.target = reached;
            cell.root = path_root;
        }
        Ok(Constructed::Gave)
    }

    /// `x.free()`, the call of `x`'s teardown, ends `x`; `x.free` reads the teardown and runs
    /// nothing: a type's declared `free` as any member, `?` where `x`'s type has no end. `None`
    /// where the member is read as any other: on a type value, through a `{ … }` entry named
    /// `free`, or with arguments.
    ///
    /// # Safety
    /// `lhs` must be a reduced dyad off the tape, the value `tape[-1]` gives.
    unsafe fn teardown_member(
        &mut self,
        tape: &mut ParsingTape,
        lhs: DyadPtr,
        call: Option<&[DyadPtr]>,
        nstart: usize,
    ) -> Result<Option<Constructed>, ParseError> {
        use crate::identities::{drop_model, instance, meta, read};
        let types = self.types;
        if crate::identities::is_type_value(types, lhs) {
            return Ok(None);
        }
        let ty = read::output_type(types, lhs);
        if instance::keeps_scope(types, ty) && self.static_member_of(ty, "free")?.is_some() {
            return Ok(None);
        }
        match call {
            Some([]) => {
                let node = drop_model::free_operand(self, tape, drop_model::FreeSpelling::Member)?;
                tape.remove(1);
                tape.remove(1);
                tape.place(node);
                Ok(Some(Constructed::Placed))
            }
            Some(_) => Ok(None),
            None if meta::is_record_type(ty) && !meta::instances_free_of(ty).is_null() => Ok(None),
            // stand-in for #602
            None if meta::is_record_type(ty) || drop_model::is_owning_place(types, lhs) => {
                Err(self.fail_at(nstart, ParseError::DefaultSlotRead(SlotKind::Free)))
            }
            None => {
                tape.remove(1);
                tape.remove(-1);
                tape.place(types.unknown);
                Ok(Some(Constructed::Placed))
            }
        }
    }

    /// `holds`'s constructor: whether the union value of `tape[-1]` holds the member the cell to
    /// the right names, read by its spelling as `.` reads a member's (›A union holds one of its
    /// members at a time: `union ( a := T, b := U )`‹ [[R379]]).
    pub(crate) fn construct_holds(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        let Some(left) = tape.at(-1).copied() else {
            return Err(ParseError::MissingOperand);
        };
        let at = self.cx.pos;
        let lhs = self.operand_dyad(left)?;
        // SAFETY: `lhs` is a reduced dyad off the tape, and its output type null or a type node.
        let (union, asks_union) = unsafe {
            let union = crate::identities::read::output_type(self.types, lhs);
            let is =
                !self.types.is_hole(lhs) && crate::identities::union::is_union(self.types, union);
            (union, is)
        };
        if !asks_union {
            return Err(self.fail_at(left.start, ParseError::HoldsNeedsUnion));
        }
        self.cx.member_asleep = true;
        let member = self.cell_at(tape, 1).map(|m| {
            let save = std::mem::replace(&mut self.cx.pos, m?.start);
            let member = self.lex_spelling();
            self.cx.pos = save;
            member
        });
        self.cx.member_asleep = false;
        let Some((nstart, nlen)) = member? else {
            return Err(self.fail_at(at, ParseError::HoldsNeedsMember));
        };
        // SAFETY: `union` is a union type, whose lines are holes with bindings.
        let node = unsafe {
            use crate::identities::union;
            let found = self.find_field(union, nstart, nlen).ok().map(|(line, _)| line);
            let Some(member) = found.filter(|&line| !union::is_tag_line(union, line)) else {
                let name = self.cx.source[nstart..nstart + nlen].to_string();
                let members = union::member_bindings(union);
                let members = members.iter().map(|&b| Binding::spelling(b)).collect();
                let e = ParseError::NotAMember(Box::new((name, members)));
                return Err(self.fail_at(nstart, e));
            };
            union::build_holds(self.rt.store, self.types, lhs, union, member)
                .map_err(ParseError::Run)?
        };
        tape.remove(1);
        tape.remove(-1);
        tape.place(node);
        Ok(Constructed::Gave)
    }

    /// `is`'s constructor builds nothing: the word to its right checks the left side through its
    /// own parse, which takes `is` (›`x is c` is membership‹ [[R281]]). With a side missing `is`
    /// stands as itself, so a parse can name it, `tape[-1] == is`; with a value on each side here,
    /// nothing to its right took it.
    pub(crate) fn construct_unasked_membership(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        let Some((_, collection)) = self.binary_operands(tape)? else {
            return Ok(Constructed::Decline);
        };
        let right = tape.at(1).expect("`binary_operands` found a right side").start;
        self.type_operand_now(collection, right, ParseError::IsNotTaken)?;
        Err(self.fail_at(right, ParseError::IsNotTaken))
    }

    /// `held`, the node `place` was read through to, as `.` and `[` take it: what a `dyad` place
    /// holds is reached through the place each time the line runs, so a write through the reader
    /// lands in the node the place holds then; what any other operand gave stands as it is (›A
    /// `dyad ?` place is transparent: a placeholder for a new node of any type‹ [[R293]]).
    ///
    /// # Safety
    /// `place` must be a reduced dyad off the tape and `held` a node from the store.
    pub(super) unsafe fn through_place(&mut self, place: DyadPtr, held: DyadPtr) -> DyadPtr {
        if !self.is_dyad_place(place) {
            return held;
        }
        crate::identities::dyad_place::build_reach(self.rt.store, self.types, place, held)
    }

    /// What `[` reads an element of, `lhs` in the cell `left` at `tape[-1]`: the node a `dyad`
    /// place holds, reached through the place ([`Self::through_place`]), where `left` is a `dyad`
    /// name or `lhs` an entry of a `{ … }` a field path reaches; any other value as it is.
    fn element_owner(
        &mut self,
        tape: &mut ParsingTape,
        left: &Cell,
        lhs: DyadPtr,
    ) -> Result<DyadPtr, ParseError> {
        // SAFETY: `lhs` is a reduced dyad off the tape, a cell's binding null or a dyad from the
        // store, and what a place is read through to a node.
        unsafe {
            let named = self.types.through(left.binding(self.types));
            let place = if self.is_dyad_place(lhs) {
                lhs
            } else if self.is_dyad_place(named) {
                named
            } else {
                return Ok(lhs);
            };
            self.reached_through(tape, place, lhs)
        }
    }

    /// The node `place`, the operand at `tape[-1]`, is read through to, as `.` and `[` take it:
    /// reached through the `dyad` place that holds it ([`Self::through_place`]), and `lhs` where
    /// the place was read through to nothing.
    ///
    /// # Safety
    /// `place` and `lhs` must be reduced dyads off the tape.
    unsafe fn reached_through(
        &mut self,
        tape: &mut ParsingTape,
        place: DyadPtr,
        lhs: DyadPtr,
    ) -> Result<DyadPtr, ParseError> {
        let (read, last) = self.read_through_from(tape, -1, place)?;
        // A type a name or an address led to is what is read: no box of its own is reached.
        if read == last && last != place {
            return Ok(read);
        }
        let held = self.held_node(last, read)?;
        Ok(held.map_or(lhs, |held| self.through_place(last, held)))
    }

    /// The node `place` holds where `.` or `[` reaches into it, `read` being what reading it gave:
    /// the node itself, even one whose reading would run, which a read gives in a `dyad`; `None`
    /// where the place was read through to nothing and stands.
    fn held_node(&mut self, place: DyadPtr, read: DyadPtr) -> Result<Option<DyadPtr>, ParseError> {
        let held = self.held_in(place)?.map(|held| self.stood_on(held, place));
        Ok(held.or((read != place).then_some(read)))
    }

    /// The comptime index a `[…]` cell carries when its interior is a
    /// non-negative literal: what the reflection reads fold at parse.
    fn index_at(&self, tape: &ParsingTape, offset: isize) -> Option<usize> {
        self.literal_index(self.index_node_at(tape, offset)?)
    }

    /// `key` as an index when it is a non-negative literal.
    fn literal_index(&self, key: DyadPtr) -> Option<usize> {
        // SAFETY: an index is a node from the store.
        unsafe {
            if dyad::ty(key) != self.types.rational {
                return None;
            }
            let i = crate::identities::rational::mold_to(
                key,
                crate::identities::numtype::NumType::U64,
            )?;
            usize::try_from(i as u64).ok()
        }
    }

    /// The one value a `[…]` cell's `dyads` hold, prose aside: any expression, for the
    /// reads whose natives run it.
    fn index_node_at(&self, tape: &ParsingTape, offset: isize) -> Option<DyadPtr> {
        let c = tape.at(offset)?;
        if !c.constructed {
            return None;
        }
        let d = c.node();
        // SAFETY: a dyad cell is a node from the store; a `square_brackets` node's value
        // holds its `dyads` first, as a scope's does.
        unsafe {
            if dyad::ty(d) != self.types.square_brackets {
                return None;
            }
            let defer_ = self.types.defer_;
            let mut values = crate::identities::scope::exprs_of(d)?.iter().copied().filter(|&e| {
                !crate::identities::numtype::is_comment_type(dyad::ty(e)) && dyad::ty(e) != defer_
            });
            let key = values.next()?;
            values.next().is_none().then_some(key)
        }
    }

    /// Whether the bracket at `tape`'s center is a `[` right after a value, which reads an element
    /// of it as it is lexed, as a call reads its arguments.
    pub(super) fn reads_element(&self, tape: &ParsingTape) -> bool {
        let square = tape.at(0).is_some_and(|c| self.cell_identity(c) == self.types.open_sq_);
        square && self.indexed_cell(tape).is_some_and(|left| self.is_operand_cell(left))
    }

    /// The cell a `[` at `tape`'s center indexes: none after a member's name, whose index the
    /// member's own read asks, nor after a spelling nothing has declared.
    fn indexed_cell<'t>(&self, tape: &'t ParsingTape) -> Option<&'t Cell> {
        let member = tape.at(-2).is_some_and(|c| c.reads_member(self.types));
        tape.at(-1).filter(|left| !member && !left.is_fresh(self.types))
    }

    /// `[` is `(` in square brackets: the interior parsed as any bracket's,
    /// closed by its `]`. It lands a `square_brackets` cell (DESIGN ›The
    /// scope's constructor is the driver‹), or right after a tape value the element read
    /// `t[k]`, folded here since a tape value has no constructor of its own yet.
    pub(crate) fn construct_index(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        let (scope, key) = self.parse_block(true, LinesEnd::Closer)?;
        let key = key.value(self.types);
        self.take_closer(self.types.open_sq_)?;
        if let Some(left) = self.indexed_cell(tape) {
            // SAFETY: a cell's value and `key` are reduced dyads from the store.
            unsafe { self.refuse_ended_by_index(left.value(self.types), key, left.start) }?;
        }
        // An index right after a tape value is the element read, a slot node
        // the identity to its left owns; after a `.` it stays a passive cell.
        if self.reads_element(tape) {
            let left = *tape.at(-1).expect("an element read has a value to its left");
            let lhs = self.operand_dyad(left)?;
            let types = self.types;
            // SAFETY: `lhs` is a reduced dyad from the store.
            let recv = unsafe { crate::identities::tape::receiver_addr(self.rt.store, types, lhs) };
            if let Some(recv) = recv.map_err(ParseError::Run)? {
                // SAFETY: `recv` and `key` are reduced dyads from the store.
                let slot = unsafe {
                    crate::identities::tape::build_slot(self.rt.store, types, recv, key)
                }?;
                // SAFETY: `slot` is the slot node just built.
                let node = unsafe { self.narrowed_read(slot) };
                tape.remove(-1);
                tape.place(node);
                return Ok(Constructed::Placed);
            }
            // SAFETY: `lhs` is a reduced dyad off the tape.
            if let Some(node) = unsafe { self.known_array_element(lhs, left.binding(types), key) }?
            {
                tape.remove(-1);
                tape.place(node);
                return Ok(Constructed::Placed);
            }
            let map = self.element_owner(tape, &left, lhs)?;
            // SAFETY: `map` and `key` are reduced dyads from the store.
            let get =
                unsafe { crate::identities::hashmap::build_get(self.rt.store, types, map, key) }?;
            if let Some(node) = get {
                tape.remove(-1);
                tape.place(node);
                return Ok(Constructed::Placed);
            }
        }
        // SAFETY: `scope` is the block `parse_block` minted, closed.
        let dyads =
            unsafe { crate::identities::scope::dyads(self.rt.store, self.types.array_, scope) };
        // A list standing as a value gives back itself.
        let sq = self.types.square_brackets;
        let mut words = [std::ptr::null_mut(); crate::identities::scope::SLOTS];
        words[..3].copy_from_slice(&[dyads, std::ptr::null_mut(), sq]);
        let node = self.rt.store.alloc_words(sq, &words);
        tape.place(node);
        Ok(Constructed::Placed)
    }

    /// The field read where its gates let the line read it, with its offset and binding.
    ///
    /// # Safety
    /// `record_logos` must be a record type node from the store.
    unsafe fn resolve_field(
        &mut self,
        record_logos: DyadPtr,
        nstart: usize,
        nlen: usize,
    ) -> Result<(DyadPtr, usize, DyadPtr), ParseError> {
        let (field, binding) = self.find_field(record_logos, nstart, nlen)?;
        self.read_gate(binding)?;
        Ok((field, crate::identities::instance::field_byte(binding), binding))
    }

    /// Against `record_logos`'s own scope alone: an enclosing binding of the
    /// same spelling can never shadow or double a field.
    ///
    /// # Safety
    /// `record_logos` must be a record type node from the store.
    unsafe fn find_field(
        &self,
        record_logos: DyadPtr,
        nstart: usize,
        nlen: usize,
    ) -> Result<(DyadPtr, DyadPtr), ParseError> {
        let source = self.cx.source;
        let name = &source[nstart..nstart + nlen];
        let mut field_scope = ScopeStack::new();
        field_scope.push(crate::identities::meta::record_scope_of(record_logos));
        let resolved = field_scope.resolve(self.trie, name).map_err(ParseError::Resolve)?;
        let field = resolved.identity;
        let fields = crate::identities::array::items(crate::identities::meta::record_fields_of(
            record_logos,
        ));
        if !fields.contains(&field) {
            return Err(ParseError::ExpectedField);
        }
        Ok((field, resolved.binding))
    }

    /// A function whose declared return type is `type`: it yields a type,
    /// resolved at comptime.
    ///
    /// # Safety
    /// `callee` must be a resolved dyad from the store.
    pub(super) unsafe fn returns_type(&self, callee: DyadPtr) -> bool {
        if !crate::identities::meta::is_function(callee) {
            return false;
        }
        *(dyad::value(callee) as *const DyadPtr).add(FN_OUTPUT) == self.types.type_
    }

    /// The call runs on the pass and the result bits are the produced type
    /// node's address (DESIGN ›Build and run are one self-directing pass‹); an error the call
    /// raised, an `abort` it ran, a mint it failed to build, or a parse it ran refused, is its
    /// own; any other run failure or a non-type result is `NonComptimeTypeCall`.
    ///
    /// # Safety
    /// `call` must be a reduced call node from the store.
    pub(super) unsafe fn eval_type_call(&mut self, call: DyadPtr) -> Result<DyadPtr, ParseError> {
        // What stands before the call runs first, so the call reads committed state.
        self.drain()?;
        let bits = self.run_on_pass(call).map_err(|e| match e {
            crate::run::RunError::Parse(refused) | crate::run::RunError::OnTape(refused) => {
                *refused
            }
            crate::run::RunError::MintFailed(_)
            | crate::run::RunError::Raised(_)
            | crate::run::RunError::Aborted(_)
            | crate::run::RunError::Unwritten(_) => ParseError::Run(e),
            _ => ParseError::NonComptimeTypeCall,
        })?;
        // A call declared `-> type` yields a node's address (DESIGN ›The store is keyed by address‹).
        let node = bits as usize as DyadPtr;
        if !node.is_null() && crate::identities::is_type_value(self.types, node) {
            Ok(node)
        } else {
            Err(ParseError::NonComptimeTypeCall)
        }
    }

    /// The lhs must give back a pointer: a pointer variable or `&x`, a pointer field place,
    /// a pointer step, a call, or another deref whose pointee is a pointer.
    ///
    /// # Safety
    /// `lhs` must be a reduced dyad from the store.
    pub(crate) unsafe fn build_deref(&mut self, lhs: DyadPtr) -> Result<DyadPtr, ParseError> {
        // The pointer expression is stored as it stands (a use of a name is its binding).
        let Some((crate::identities::read::Read::Pointer(pointee), _)) =
            crate::identities::read::place_layout(
                self.types,
                crate::identities::read::output_type(self.types, lhs),
            )
        else {
            return Err(ParseError::UnsupportedOperands);
        };
        // An `@void` says nothing of how its bytes are read (›`undefined`, `?`, `@void` and
        // `native`‹ [[R135]]).
        if pointee == self.types.void_ {
            return Err(ParseError::UnsupportedOperands);
        }
        let types = self.types;
        if pointee == types.dyad_ {
            return Ok(crate::identities::dyad_place::build_pointed(self.rt.store, types, lhs));
        }
        Ok(crate::identities::pointer::build_deref(self.rt.store, types, lhs, pointee, 0))
    }

    /// `&`'s constructor: an `addr` node that resolves the place's address at
    /// run/lower time, so a frame-relative local yields a per-activation
    /// address. Of the places, a frame's and a dereference's cell have an address
    /// to hand out; a value nothing names is held first, in a place of its own. A word to its
    /// right still to be built is started first.
    pub(crate) fn construct_address_of(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        let Some(cell) = self.side_at(tape, 1)? else {
            return Err(ParseError::BadAddressOf);
        };
        let operand = self.as_use(cell)?;
        // SAFETY: `operand` is a dyad from the store.
        let (named, node) =
            unsafe { (dyad::ty(operand) == self.types.binding_, self.types.through(operand)) };
        // SAFETY: `node` is a resolved dyad from the store.
        let addr = unsafe {
            use crate::identities::read::place_node;
            let types = self.types;
            if types.is_hole(node) {
                return Err(ParseError::BadAddressOf);
            }
            match place_node(self.rt.store, types, node).map_err(ParseError::Run)? {
                Some(place) if types.is_storage(place) || dyad::ty(place) == types.deref_ => {
                    // A box's eight bytes hold a node's address, read whole as `@` reads them.
                    if !has_address(types, place) && !self.is_box(place) {
                        return Err(ParseError::BadAddressOf);
                    }
                    let pointee = self.address_pointee(&cell, operand, place)?;
                    if crate::identities::slots::failing_field(types, node).is_some() {
                        self.failing_address(node, place, pointee, cell.start)?
                    } else {
                        self.place_address(types.amp_, place, node, pointee)?
                    }
                }
                // A node's field, a map entry, a tape cell: a place with no address to hand out.
                Some(_) => return Err(ParseError::BadAddressOf),
                // A name with no place that holds a type or a function hands out its dyad's own
                // address: stand-in for #731.
                None if named
                    && (crate::identities::is_type_value(types, node)
                        || crate::identities::meta::is_function(node)) =>
                {
                    self.address_value(types.dyad_, node)?
                }
                // A name names its value already: one that is no place, `x := 5`, has no address.
                None if named => return Err(ParseError::BadAddressOf),
                None => {
                    self.check_capture(node)?;
                    self.address_of_value(node)?
                }
            }
        };
        tape.remove(1);
        tape.place(addr);
        Ok(Constructed::Placed)
    }

    /// The address of a place's bytes, a frame's or a dereference's cell, as `@pointee`, in a node
    /// of `ty`, `&` or `addr`: read when the code runs, so a frame's place gives each activation's
    /// own.
    ///
    /// # Safety
    /// `place` must be a frame's place or a deref node from the store, `node` the operand it was
    /// read from, and `pointee` a type node.
    unsafe fn place_address(
        &mut self,
        ty: DyadPtr,
        place: DyadPtr,
        node: DyadPtr,
        pointee: DyadPtr,
    ) -> Result<DyadPtr, ParseError> {
        self.check_capture(node)?;
        self.hear_address(place);
        self.note_address(place);
        let types = self.types;
        crate::identities::pointer::build_address(
            self.rt.store,
            types,
            ty,
            place,
            std::ptr::null_mut(),
            pointee,
        )
        .map_err(ParseError::Run)
    }

    /// `&` of a field read through a `read` that gives `void!`: the `fails` node `node` that reads
    /// it, made to give the field's address as `@pointee` in its `T!`, so `read` runs first
    /// (›A type may fill the slots `read` and `write`, which run when one of its fields is read or
    /// written from outside; the union fills them‹ [[R389]]). An error is placed at `at`.
    ///
    /// # Safety
    /// `node` must be a `fails` node, `place` the field it reads, and `pointee` a type node.
    unsafe fn failing_address(
        &mut self,
        node: DyadPtr,
        place: DyadPtr,
        pointee: DyadPtr,
        at: usize,
    ) -> Result<DyadPtr, ParseError> {
        self.check_capture(node)?;
        self.hear_address(place);
        self.note_address(place);
        let types = self.types;
        let pointer = crate::identities::pointer::make_pointer_type(self.rt.store, types, pointee)
            .map_err(ParseError::Run)?;
        let union = self.fallible_of(pointer, at)?;
        crate::identities::slots::gives_address(node, union);
        Ok(node)
    }

    /// What `&` of a place points at: the place's type with the gates of the name or field that
    /// holds it, or of the pointer it is read through, keeping `mut` only where `=` into the place
    /// is granted (›A pointer points at a gated type: `&a` of a `mut i32` is `@ mut i32`, and `mut`
    /// before a pointer gates the pointer itself‹ [[R382]], ›An access along a path needs every
    /// gate on the path to grant it‹ [[R122]]). A write through a pointer ends the node a `dyad`
    /// place held, so one into a place whose node is not its own is not granted: stand-in for #256.
    ///
    /// # Safety
    /// `operand` must be `cell`'s reduced dyad and `place` the frame's place or deref node it
    /// reads.
    unsafe fn address_pointee(
        &mut self,
        cell: &Cell,
        operand: DyadPtr,
        place: DyadPtr,
    ) -> Result<DyadPtr, ParseError> {
        use crate::identities::{dyad_place, gate, pointer, read};
        let types = self.types;
        let name = if dyad::ty(operand) == types.binding_ {
            operand
        } else {
            self.path_of(cell).last().copied().unwrap_or(std::ptr::null_mut())
        };
        let leaf = pointer::gated_place_type(types, name, place);
        let ends_its_node = read::output_type(types, place) != types.dyad_
            || dyad_place::holds_its_node(types, place);
        if !gate::has(leaf, types.mut_) || ends_its_node && self.check_write(cell).is_ok() {
            return Ok(leaf);
        }
        let (under, gates) = gate::parts(leaf);
        let gates =
            gate::without(self.rt.store, types, gates, types.mut_).map_err(ParseError::Run)?;
        gate::gated(self.rt.store, types, gates, under).map_err(ParseError::Run)
    }

    /// `&` of a value nothing names: the value lands in an unspelled name of the open scope, as
    /// `:=` lands it, which holds it to the scope's end, and `&` hands out that name's address
    /// (DESIGN ›Holding is decided at the binding site, parameters included‹ [[R61]]).
    ///
    /// # Safety
    /// `value` must be a reduced dyad from the store, no place and no hole.
    unsafe fn address_of_value(&mut self, value: DyadPtr) -> Result<DyadPtr, ParseError> {
        use crate::identities::{operand_of, read::value_type, Operand};
        let types = self.types;
        value_type(types, value)?;
        if !has_address(types, value) {
            return Err(ParseError::BadAddressOf);
        }
        // A literal is a constant that no place holds: held, it is a run-time `rational_number`,
        // as `rational_number 1` makes one (DESIGN ›A plain number is a `rational_number`, and a
        // number type's definition converts it‹).
        let value = if matches!(operand_of(types, value), Operand::Literal) {
            crate::identities::by_copy::build_out(self.rt.store, types, types.through(value))
        } else {
            value
        };
        let scope = self.cx.scopes.current().expect("`&` parses in an open scope");
        let binding = self.mint_binding(std::ptr::null_mut(), scope, b"");
        let declared = self.land_at_binding(binding, value, false, false, self.offset())?;
        // Only a landing that lays out bytes holds the value, so a refusal here holds nothing.
        if !types.is_storage(binding) {
            return Err(ParseError::BadAddressOf);
        }
        self.note_address_hold(binding);
        let held =
            crate::identities::declare::build(self.rt.store, types, binding, value, declared);
        let pointee = crate::identities::read::output_type(types, binding);
        crate::identities::pointer::build_address(
            self.rt.store,
            types,
            types.amp_,
            binding,
            held,
            pointee,
        )
        .map_err(ParseError::Run)
    }

    /// The type to the right, any type identity (›Pointer types are prefix `@T`; dereference is
    /// postfix `x@`; `&x` is address-of‹ [[R162]]), built into the pointer type. What a place of
    /// `@T` reads as never depends on `T`.
    pub(crate) fn construct_pointer_type(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        // The gates before the type gate what this `@` points at, and a further `@` builds its
        // own: `@ mut @ i32` is a pointer to a writable `@i32` (›A pointer points at a gated type:
        // `&a` of a `mut i32` is `@ mut i32`, and `mut` before a pointer gates the pointer
        // itself‹ [[R382]]).
        let was = std::mem::replace(&mut self.cx.type_position, true);
        let built = self.build_right_side(tape);
        self.cx.type_position = was;
        built?;
        let Some(cell) = tape.at(1).copied() else {
            return Err(ParseError::UnsupportedOperands);
        };
        let base = self.operand_dyad(cell)?;
        let base = self.type_operand_now(base, cell.start, ParseError::UnsupportedOperands)?;
        tape.remove(1);
        // SAFETY: `base` is a type node from the store, gated or not.
        let logos = unsafe {
            crate::identities::pointer::make_pointer_type(self.rt.store, self.types, base)
        }
        .map_err(ParseError::Run)?;
        tape.place(logos);
        // The type wakes at its own rank and takes a pointer to its right: `@i32 &a`.
        Ok(Constructed::Gave)
    }

    /// The nodes right of the center up to the first that is a value or a type, built as one
    /// line that ends there, each by its own constructor (›A `tape[k]` read past the lexed
    /// frontier lexes on demand for every constructor‹ [[R231]]), so a gate word before it is
    /// built by the gate's constructor alone: what `@` and `alloc`'s `of` read. A word of which
    /// no value exists, a gate word or a further `@`, reads what comes after it, and a word whose
    /// record names sides on its right before the last, `offset`'s byte, takes a value for each,
    /// with the reads after it, as on a line ([`Self::build_reads_after`]).
    pub(crate) fn build_right_side(&mut self, tape: &mut ParsingTape) -> Result<(), ParseError> {
        let (mut to, mut owed) = (1, 0);
        while let Some(cell) = self.cell_at(tape, to)? {
            to += 1;
            let id = self.cell_identity(&cell);
            if !cell.constructed && self.is_delimiter(id) {
                // SAFETY: a delimiter is an identity carrying a token's record.
                owed += unsafe {
                    let right = crate::identities::meta::arity_of(id)
                        - usize::from(crate::identities::meta::takes_lhs(id));
                    right.saturating_sub(1)
                };
                continue;
            }
            if owed == 0 {
                break;
            }
            self.build_reads_after(tape, to - 1)?;
            owed -= 1;
        }
        if to == 1 {
            return Ok(());
        }
        self.construct_range(tape, 1, to)
    }

    /// The node at `k` right of the center with the reads after it built onto it, each by its own
    /// constructor with the center on it, as the driver builds them at discovery on a line before
    /// a word of the one rank takes the node: a `.`, `.:` or postfix `@` after it (`k.n`, `q@`),
    /// and the bracket a name it holds reads (`f()`, `l[1]`) (›Every identity has a `parse_rank`,
    /// and `(` works in two steps‹ [[R259]]).
    fn build_reads_after(&mut self, tape: &mut ParsingTape, k: isize) -> Result<(), ParseError> {
        use crate::identities::meta::{prec, takes_lhs};
        loop {
            let (Some(node), Some(next)) = (self.cell_at(tape, k)?, self.cell_at(tape, k + 1)?)
            else {
                return Ok(());
            };
            let read = self.cell_identity(&next);
            // SAFETY: an identity with a constructor carries a record.
            let reads_after = !next.constructed
                && self.ctor_of(read).is_some()
                && prec::reads_after_node(self.precedence_of_cell(read))
                && unsafe { takes_lhs(read) };
            let held = self.cell_identity(&node);
            // SAFETY: a built cell holds a dyad from the store.
            let bracket = next.is_bracket()
                || (next.constructed
                    && unsafe { crate::identities::tape::bracket_kind(self.types, next.node()) }
                        .is_some());
            let at = if reads_after {
                k + 1
            } else if !node.constructed && bracket && self.ctor_of(held).is_some() {
                k
            } else {
                return Ok(());
            };
            let id = if at == k { held } else { read };
            let construct = self.ctor_of(id).expect("a constructor was found above");
            let handle = tape.handle_at(at).expect("the cell was read above");
            let (mark, edits) = (tape.mark(), tape.edits());
            tape.center_on(handle);
            let built = self.run_ctor(construct, id, tape, true);
            tape.restore(mark);
            built?;
            if tape.edits() == edits {
                return Ok(());
            }
        }
    }

    /// `.:`'s constructor: one field the thing to the left stores, taken as it stands, never
    /// through the reading rule, a name's from its binding (stand-in for #821); the member is the
    /// raw spelling at the cell to the right.
    pub(crate) fn construct_raw_read(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        let Some(left) = tape.at(-1).copied() else {
            return Err(ParseError::MissingOperand);
        };
        let lhs = self.read_operand(left)?;
        let Some(m) = self.cell_at(tape, 1)? else {
            return Err(ParseError::ExpectedField);
        };
        let save = self.cx.pos;
        self.cx.pos = m.start;
        let member = self.lex_spelling();
        self.cx.pos = save;
        let Some((nstart, nlen)) = member else {
            return Err(ParseError::ExpectedField);
        };
        let dotted = self.cell_at(tape, 2)?.is_some_and(|c| c.reads_member(self.types));
        // A name answers from its own binding, never from the node it stands for; a node a path
        // reached answers from itself as it is, its marks unseen.
        let from = left.reached;
        self.path_starts_at(from.start);
        // The parse answers a path's item, and here only the run knows it (›A constructed node's
        // scope, start and end are facts of the path it was reached by‹ [[R320]]).
        if from.item_picked_at_run()
            && matches!(&self.cx.source[nstart..nstart + nlen], "scope" | "start" | "end")
        {
            return Err(self.fail_at(nstart, ParseError::BadReflectRead));
        }
        // SAFETY: `lhs` is a reduced dyad off the tape.
        let lhs = if from.is_null()
            && unsafe { crate::identities::array::is_element_read(self.types, lhs) }
        {
            // The element's address an element read gives at run answers, as a literal index's
            // does: stand-in for #970.
            self.read_through_value(tape, -1, lhs)?
        } else if from.is_null() {
            lhs
        } else {
            from.node
        };
        // SAFETY: `lhs` is a dyad off the tape, or the node a path reached.
        let node = unsafe { self.binding_read_each(lhs, from, nstart, nlen, dotted)? };
        let reached = self.reached_by(node, from);
        // The `[k]` after the member was left a list, as after `.`'s member: an array the step
        // gave is read by it.
        let element = match self.index_node_at(tape, 2) {
            // SAFETY: `node` is the dyad the step gave, and `key` a node from the store.
            Some(key) => unsafe { self.known_array_element(node, std::ptr::null_mut(), key)? },
            None => None,
        };
        if element.is_some() {
            tape.remove(2);
        }
        tape.remove(1);
        tape.remove(-1);
        tape.place(element.unwrap_or(node));
        if element.is_none() {
            tape.at_mut(0).expect("placed above").reached = reached;
        }
        Ok(Constructed::Placed)
    }

    /// A group's read is each member's; a name reads its own binding, never what it holds.
    /// `from`: how a path reached `lhs`, none where no path did; `dotted`: a `.` follows the
    /// member.
    ///
    /// # Safety
    /// `lhs` must be a valid dyad from the store.
    unsafe fn binding_read_each(
        &mut self,
        lhs: DyadPtr,
        from: Reached,
        nstart: usize,
        nlen: usize,
        dotted: bool,
    ) -> Result<DyadPtr, ParseError> {
        let group = if dyad::ty(lhs) == self.types.binding_ || !from.is_null() {
            None
        } else {
            crate::identities::group::members(self.types, lhs)
        };
        let Some((connective, a, b)) = group else {
            return self.binding_read(lhs, from, nstart, nlen, dotted);
        };
        let a = self.binding_read_each(a, Reached::NONE, nstart, nlen, dotted)?;
        let b = self.binding_read_each(b, Reached::NONE, nstart, nlen, dotted)?;
        crate::identities::group::join(self.rt.store, self.types, connective, a, b)
    }

    /// One `.:` step. A name's binding and a node a path reached answer `.:type`; on a binding,
    /// `start` is the declaring line once it is complete, `dyad` the node the name stands for, and
    /// any other field the instance-field read in `binding`'s own scope; any other value takes its
    /// step from [`Self::node_step`].
    ///
    /// # Safety
    /// `lhs` must be a valid dyad from the store.
    unsafe fn binding_read(
        &mut self,
        lhs: DyadPtr,
        from: Reached,
        nstart: usize,
        nlen: usize,
        dotted: bool,
    ) -> Result<DyadPtr, ParseError> {
        let types = self.types;
        let source = self.cx.source;
        let name = &source[nstart..nstart + nlen];
        let named = dyad::ty(lhs) == types.binding_;
        let reached = if named {
            None
        } else if !from.is_null() {
            Some(from)
        } else {
            let known =
                crate::identities::dyad_place::known_node(self.types, lhs, std::ptr::null_mut());
            known.map(|node| Reached { node, ..Reached::NONE })
        };
        let lhs = reached.map_or(lhs, |r| r.node);
        if crate::identities::tape::is_cell_read(types, lhs) {
            // `t[k].:name`: the spelling of the binding the cell holds.
            if name == "name" {
                return Ok(crate::identities::tape::build_slot_name(self.rt.store, types, lhs));
            }
            return Err(ParseError::ExpectedField);
        }
        // `.:type` is the type word as it stands, a binding's `binding`, reached in turn so the
        // steps chain.
        if name == "type" && (named || reached.is_some()) {
            return Ok(self.path_operand(dyad::ty(lhs)));
        }
        if dyad::ty(lhs) != types.binding_ {
            return self.node_step(lhs, reached, nstart, nlen, dotted);
        }
        if name == "dyad" {
            return self.dyad_read(lhs, dotted);
        }
        // `b.:start`: the declaring line, once it is complete, is a node
        // like any other (DESIGN ›The dyad's read surface‹).
        let binding = Binding::read(lhs);
        if name == "start" && !binding.start.is_null() {
            // A line that binds a node gives that node, which may be another call's, and a path
            // that started on the tape goes on from there.
            if binding.bound == crate::identities::binding::Bound::Nothing
                && from.start != types.tape.parsing_tape
            {
                self.path_starts_at(types.binding_);
            }
            return Ok(self.path_item(binding.start, binding.scope));
        }
        // The binding is a value of type `binding` laid out in the store's arena, the
        // program frame: its field is a place read through two bindings, as `p.x` is.
        let (_, _, field_binding) = self.resolve_field(types.binding_, nstart, nlen)?;
        let at = crate::identities::instance::field_byte(field_binding);
        let record = self.binding_record_place(lhs, at);
        Ok(crate::identities::instance::build_field(self.rt.store, types, record, field_binding))
    }

    /// One `.:` step from a value that is no binding, the graph followed as it is (›`.` reads the
    /// fields a value's type declares and `:type` its type, each with every mark seen through;
    /// `.:` follows the graph one stored field at a time‹ [[R279]]), its `.:type` read by
    /// [`Self::binding_read`]. A node a path reached (`reached`) answers `.:attributes`, a relation
    /// node's array of attributes, and `.:dyad`, a view of the node under its marks. Every value
    /// answers `.:scope`, `.:start` and `.:end`: from the last scope item its path went through,
    /// that item's scope and the item itself (›A constructed node's scope, start and end are facts
    /// of the path it was reached by‹ [[R320]]), else the scope open here and null. A node has no
    /// `.:name` and no other step.
    ///
    /// # Safety
    /// `node` must be a valid dyad from the store.
    unsafe fn node_step(
        &mut self,
        node: DyadPtr,
        reached: Option<Reached>,
        nstart: usize,
        nlen: usize,
        dotted: bool,
    ) -> Result<DyadPtr, ParseError> {
        use crate::identities::{array, binding, gate};
        let types = self.types;
        let source = self.cx.source;
        let within = reached.unwrap_or(Reached::NONE);
        let value = match &source[nstart..nstart + nlen] {
            "attributes" if reached.is_some() && gate::is_node(binding::bare(types, node)) => {
                let marks = gate::attributes(binding::bare(types, node));
                let attributes = array::build(self.rt.store, types.array_, marks);
                return self.reach(attributes);
            }
            // stand-in for R320
            "dyad" if reached.is_some() => return self.dyad_read(gate::value_under(node), dotted),
            "scope" if !within.scope.is_null() => within.scope,
            "scope" => self.cx.scopes.current().unwrap_or(std::ptr::null_mut()),
            "start" | "end" if !within.item.is_null() => {
                return Ok(self.path_item(within.item, within.scope));
            }
            "start" | "end" => std::ptr::null_mut(),
            _ if reached.is_some() => return Err(self.fail_at(nstart, ParseError::BadReflectRead)),
            _ => {
                // Not a field of a binding: the same error a binding read gives.
                self.resolve_field(types.binding_, nstart, nlen)?;
                return Err(ParseError::ExpectedField);
            }
        };
        self.address_value(types.dyad_, value)
    }

    /// `x.:dyad`, as a `dyad`: the node a name stands for (›`.` reads the fields a value's type
    /// declares and `:type` its type, each with every mark seen through; `.:` follows the graph
    /// one stored field at a time‹ [[R279]]), or a node reached by path itself (›A constructed
    /// node's scope, start and end are facts of the path it was reached by‹ [[R320]]). Read by `.`, a
    /// name's view holds its binding, which [`Parser::view_member`] reads; handed on whole, a name
    /// gives the node it denotes, and one whose bytes lie in a frame, or whose node only the run
    /// reads, has none yet.
    ///
    /// # Safety
    /// `lhs` must be a binding dyad or a node from the store.
    unsafe fn dyad_read(&mut self, lhs: DyadPtr, dotted: bool) -> Result<DyadPtr, ParseError> {
        let types = self.types;
        let node = if dyad::ty(lhs) != types.binding_ || dotted {
            lhs
        } else if types.is_storage(lhs)
            || crate::identities::dyad_place::stands_for_node_at_run(types, lhs)
        {
            return Err(ParseError::NoNodeYet);
        } else {
            crate::identities::dyad_place::node_stood_for(types, lhs)
                .unwrap_or(Binding::read(lhs).dyad)
        };
        if node.is_null() {
            return Err(ParseError::BadReflectRead);
        }
        Ok(self.node_view(node))
    }

    /// `node` in a `dyad`, the view `x.:dyad` gives, which runs to the node's address.
    pub(super) fn node_view(&mut self, node: DyadPtr) -> DyadPtr {
        self.rt.store.alloc_head(self.types.dyad_, node.cast())
    }

    /// The binding's own record as storage for its field at `field`: a spelling-less binding over
    /// the bytes of the record that holds that field, which lie in the store's arena, the program
    /// frame.
    ///
    /// # Safety
    /// `binding` must be a binding dyad from the store, its record in the store's arena.
    unsafe fn binding_record_place(&mut self, binding: DyadPtr, field: usize) -> DyadPtr {
        let types = self.types;
        let holder = Binding::holder(binding, field);
        let offset = (dyad::value(holder) as usize) - (self.rt.store.arena_base() as usize);
        let record = Binding::alloc(
            self.rt.store,
            types.binding_,
            Binding {
                over: binding,
                ..Binding::new(types.binding_, types.root_scope, std::ptr::null_mut())
            },
        );
        Binding::lay_out(record, types.binding_, types.root_scope, offset);
        record
    }

    /// A pointer-typed literal with its own eight bytes of storage, read at
    /// run time like any pointer variable.
    fn address_value(&mut self, pointee: DyadPtr, addr: DyadPtr) -> Result<DyadPtr, ParseError> {
        crate::identities::pointer::address_value(self.rt.store, self.types, pointee, addr)
            .map_err(ParseError::Run)
    }

    /// `node` reached by path: as a value its address, so using it runs nothing;
    /// the reads after it fold through [`crate::identities::dyad_place::known_node`].
    pub(super) fn reach(&mut self, node: DyadPtr) -> Result<DyadPtr, ParseError> {
        self.address_value(self.types.dyad_, node)
    }

    /// `:type`, found on every value (›`.` reads the fields a value's type declares and `:type`
    /// its type, each with every mark seen through; `.:` follows the graph one stored field at a
    /// time‹ [[R279]]), its marks still on it, which [`crate::identities::read::seen_through`]
    /// then sees through: a tape cell's when the constructor runs, a field's declared type
    /// through `tape[0]`, a node `.` reads as a node (`reached`, from [`Self::read_as_node`]) or a
    /// name bound to one its own type, whatever kind it is (›Reading a path runs nothing‹
    /// [[R273]]), an operator expression its own type word, a view the viewed node's, a name its
    /// own and a call the type it returns. `:gives` is found on every value the same way, as the
    /// type the node gives when it runs (›`:gives` finds the type a node gives when it runs, on
    /// any node; `:type` stays the node's own type‹ [[R387]]).
    ///
    /// # Safety
    /// `lhs` must be a reduced dyad from the store; `reached` a dyad from the store.
    unsafe fn type_read(
        &mut self,
        lhs: DyadPtr,
        reached: Option<DyadPtr>,
        which: TypeRead,
    ) -> Result<DyadPtr, ParseError> {
        use crate::identities::{dyad_place, read, tape, this};
        let types = self.types;
        // Its line parsed at run would not read the node either.
        if reached.is_none() && dyad_place::stands_for_node_at_run(types, self.cx.member_root) {
            return Err(ParseError::TypeKnownOnlyAtRun);
        }
        if dyad::ty(lhs) == types.tape.cell_dyad_at
            || tape::is_cell_read(types, lhs)
            || tape::gives_type(types, lhs)
        {
            return Ok(tape::build_cell_type(self.rt.store, types, lhs, which));
        }
        // A `dyad` field of the parse's own node has the type of the node it holds, read when
        // the constructor runs (›A `dyad ?` place is transparent: a placeholder for a new node
        // of any type‹ [[R293]]).
        if this::is_field_read(types, lhs) {
            if !this::is_fill(types, lhs) {
                return Err(ParseError::BadReflectRead);
            }
            let declared = crate::identities::hole::type_in(
                Binding::read(this::field_binding_of(types, lhs)).dyad,
            );
            return Ok(if declared == types.dyad_ {
                this::build_field_type(self.rt.store, types, lhs, which)
            } else {
                declared
            });
        }
        if let Some(t) = read::known_type(types, lhs, reached, self.cx.member_root, which) {
            return t;
        }
        if which == TypeRead::Own && dyad::ty(lhs) == types.dyad_ {
            return self.view_member(lhs, "type");
        }
        if dyad_place::known_only_at_run(types, lhs) {
            return Err(self.known_at_run());
        }
        let t = match which {
            TypeRead::Own => read::own_type(types, lhs),
            TypeRead::Gives => read::gives(types, lhs)?,
        };
        if t.is_null() {
            return Err(self.known_at_run());
        }
        Ok(t)
    }

    /// Exactly the cell's two fields, `.type` and `.value` (DESIGN ›The dyad's read surface‹), the
    /// value as the address of its bytes, an `@void` (›`undefined`, `?`, `@void` and `native`‹
    /// [[R135]]); nothing else reads through the view, and nothing here writes. A view of a name's
    /// binding, `x.:dyad`, reads `.type` as `x:type` does, and a name whose bytes lie in a frame
    /// gives their address there, read when the code runs.
    ///
    /// # Safety
    /// `view` must be a node of type `dyad`.
    unsafe fn view_member(&mut self, view: DyadPtr, name: &str) -> Result<DyadPtr, ParseError> {
        let types = self.types;
        let viewed = dyad::head(view) as DyadPtr;
        if viewed.is_null() {
            return Err(ParseError::BadReflectRead);
        }
        let named = dyad::ty(viewed) == types.binding_;
        match name {
            "type" if named => {
                let root = std::mem::replace(&mut self.cx.member_root, viewed);
                let lhs = self.settled_type(types.through(viewed));
                let t = self.type_read(lhs, None, TypeRead::Own);
                self.cx.member_root = root;
                t
            }
            "type" => Ok(dyad::ty(viewed)),
            "value" if named && types.is_storage(viewed) => {
                self.place_address(types.addr_, viewed, viewed, types.void_)
            }
            "value" => {
                let node = if named { types.through(viewed) } else { viewed };
                self.address_value(types.void_, dyad::value(node).cast())
            }
            _ => Err(ParseError::BadReflectRead),
        }
    }

    /// The shared metadata stored once per type: the fields of `type` its record starts with, a
    /// `static` member, its slots among them, `.arity`, `.roles[i]`, `.scope`.
    ///
    /// # Safety
    /// `logos` must be a type identity node from the store.
    unsafe fn logos_member(
        &mut self,
        logos: DyadPtr,
        name: &str,
        index: Option<usize>,
    ) -> Result<DyadPtr, ParseError> {
        use crate::identities::numtype::NumType;
        use crate::identities::{instruction, meta, type_mod};
        if meta::kind_of(logos).is_none() {
            // A type whose body is open here has no record to read through yet, and a member it
            // is still building is refused, as any read of it is.
            if let Some(open) = self.cx.definitions.iter().rev().find(|d| d.self_type == logos) {
                self.member_in(&[open.block.0, open.scope], name)?;
            }
            return Err(ParseError::BadReflectRead);
        }
        let operand_kind = matches!(meta::kind_of(logos), Some(meta::TUPLE_TAG | meta::LIST_TAG));
        if let Some((holds, at)) = meta::type_field(name) {
            // A type stands on the path as a namespace, for its own fields as for its `static`
            // members, so the field's gates decide alone (›An access along a path needs every
            // gate on the path to grant it‹ [[R122]]).
            if let Some(binding) = type_mod::field_binding(self.types, self.types.type_, name) {
                self.read_gate(binding)?;
                self.cx.member_path = vec![binding];
            }
            if name == "body" {
                self.fill_body(logos)?;
            }
            return self.type_field_value(logos, name, holds, at);
        }
        // A member the type's body declares, its slots among them, is read as it is written.
        if let Some(member) = self.static_member_read(logos, name)? {
            return Ok(member);
        }
        match name {
            "arity" if operand_kind => {
                Ok(self.scalar_value(NumType::I64, meta::field_slots(logos).count() as i64))
            }
            "roles" if operand_kind => {
                let i = index.ok_or(ParseError::ExpectedIndexBracket)?;
                let slot = meta::field_slots(logos).nth(i).ok_or(ParseError::BadReflectRead)?;
                Ok(meta::role_of(logos, slot))
            }
            // A built-in operation's chooser, a native leaf read as `.parse` reads one.
            _ if name == crate::identities::mint::MEMBER && !meta::chooser_of(logos).is_null() => {
                Ok(self.rt.store.alloc_head(self.types.dyad_, meta::chooser_of(logos) as *mut u8))
            }
            "scope" if meta::is_record_type(logos) => Ok(self
                .rt
                .store
                .alloc_head(self.types.dyad_, meta::record_scope_of(logos) as *mut u8)),
            _ => {
                if let Some(step) = instruction::member(self.types, logos, name) {
                    return Ok(step);
                }
                if logos == self.types.cranelift {
                    let member = self.cranelift_member(name, None)?;
                    return member.ok_or_else(|| ParseError::NotInCranelift(name.to_string()));
                }
                if self.per_node_field_of(logos, name) {
                    return Err(ParseError::PerNodeThroughType(name.to_string()));
                }
                Err(ParseError::BadReflectRead)
            }
        }
    }

    /// The field `name` of `type` read through the type `logos`, in its record where `type`'s line
    /// for the field lays it: a number, the node the word holds, `?` where it holds none, or the
    /// place of a map.
    ///
    /// # Safety
    /// `logos` must be a type identity node carrying a record; `at` an offset `meta::type_field`
    /// gave.
    unsafe fn type_field_value(
        &mut self,
        logos: DyadPtr,
        name: &str,
        holds: crate::identities::meta::TypeField,
        at: usize,
    ) -> Result<DyadPtr, ParseError> {
        use crate::identities::meta::{self, TypeField};
        use crate::identities::numtype::NumType;
        let word = self.rt.type_word(logos, at).ok_or_else(|| meta::why_unbuilt(logos))?;
        match holds {
            TypeField::U64 => Ok(self.scalar_value(NumType::U64, word as i64)),
            TypeField::Map => {
                let (store, types) = (&mut *self.rt.store, self.types);
                let place = crate::identities::type_mod::map_place(store, types, logos, name, at);
                place.map_err(ParseError::Run)?.ok_or(ParseError::BadReflectRead)
            }
            TypeField::Node if word == 0 => Ok(self.types.unknown),
            TypeField::Node => Ok(self.path_operand(word as usize as DyadPtr)),
        }
    }

    /// `t.mint(T, …)`: the built-in operation `t`'s mint for the field types its arguments name,
    /// which `t`'s chooser makes where none is made yet (›An operation is defined for its operand
    /// types by its mint, named through the operation's chooser‹ [[R312]]). `None` where `t` has
    /// no chooser or `name` is another member.
    ///
    /// # Safety
    /// `t` must be a type identity node and `args` reduced dyads, all from the store.
    unsafe fn chosen_mint(
        &mut self,
        t: DyadPtr,
        name: &str,
        args: &[DyadPtr],
    ) -> Result<Option<DyadPtr>, ParseError> {
        use crate::identities::{meta, mint};
        if name != mint::MEMBER || meta::chooser(t).is_none() {
            return Ok(None);
        }
        let key = args.iter().map(|&a| self.type_known_now(a)).collect::<Result<Vec<_>, _>>()?;
        let mint = mint::of(self.rt.store, self.types, t, &key).map_err(ParseError::Run)?;
        mint.map(Some).ok_or(ParseError::NoMint)
    }

    /// The member `name` of `cr` for a call of it on `args`: where the first is a Logos signature
    /// or a function of one, and the member takes either, the one that does.
    ///
    /// # Safety
    /// As [`Self::chosen_mint`].
    unsafe fn cranelift_called(
        &mut self,
        name: &str,
        args: &[DyadPtr],
    ) -> Result<Option<DyadPtr>, ParseError> {
        use crate::identities::{cranelift, fn_mod, read};
        let types = self.types;
        let mut given = None;
        if let Some(&first) = args.first().filter(|_| cranelift::takes_logos(name)) {
            let of = read::output_type(types, first);
            let of = if of == types.type_ { self.type_known_now(first)? } else { of };
            given = fn_mod::signature_under(types, of);
        }
        self.cranelift_member(name, given)
    }

    /// A call of a member of `type_mint` that the seed answers itself. `type_mint.contents_key(at,
    /// b)`, `at` a place in `type_mint` and `b` a read of the node the tape holds, the body a parse
    /// is handed: the place that body's contents reach from `at`, a `u64`; stand-in for #668.
    /// `type_mint.named(found, line)`, `found` a type and `line` a read of a tape's cell: the type
    /// the line gives, as [`crate::identities::type_mint::NAMED`] says. `None` where `t` is no
    /// `type_mint` or `name` another member.
    ///
    /// # Safety
    /// As [`Self::chosen_mint`].
    unsafe fn type_mint_call(
        &mut self,
        t: DyadPtr,
        name: &str,
        args: &[DyadPtr],
    ) -> Result<Option<DyadPtr>, ParseError> {
        use crate::identities::{numtype::NumType, read, tape, type_mint};
        let types = self.types;
        if t != types.type_mint.get().identity {
            return Ok(None);
        }
        // stand-in for #902.
        if name == type_mint::NAMED {
            let &[found, line] = args else { return Err(ParseError::NamedTakesLine) };
            if read::output_type(types, found) != types.type_ || dyad::ty(line) != types.tape.slot {
                return Err(ParseError::NamedTakesLine);
            }
            let parts = [found, line, types.ops.named_, types.type_];
            return Ok(Some(self.rt.store.alloc_words(types.named, &parts)));
        }
        if name != type_mint::CONTENTS_KEY {
            return Ok(None);
        }
        let &[at, body] = args else { return Err(ParseError::ContentsKeyTakesBody) };
        if !tape::is_line_read(types, body) {
            return Err(ParseError::ContentsKeyTakesBody);
        }
        let u64_ = types.numtypes[NumType::U64 as usize];
        let at = crate::identities::land(self.rt.store, types, at, u64_)?;
        let parts = [at, body, types.ops.contents_key_, u64_];
        Ok(Some(self.rt.store.alloc_words(types.contents_key, &parts)))
    }

    /// A `static` member of `logos`, one place stored with the type, read through the type or a
    /// node alike (›A type body describes one level‹ [[R222]]): the member's own gate decides a
    /// read and a write, since the place is no node's. `None` when `logos` has no such member.
    ///
    /// # Safety
    /// `logos` must be a valid dyad from the store.
    unsafe fn static_member_read(
        &mut self,
        logos: DyadPtr,
        name: &str,
    ) -> Result<Option<DyadPtr>, ParseError> {
        use crate::identities::type_member::TypeMember;
        use crate::identities::{meta, mint};
        if meta::kind_of(logos).is_some() && !meta::built(logos) {
            return Err(meta::why_unbuilt(logos));
        }
        // A built-in operation's mint, a stand-in for [[R301]], keeps its one member in its record,
        // with no scope to resolve it in.
        if name == mint::STATIC_FIELD {
            if let Some(output) = mint::output_type_of(logos).filter(|t| !t.is_null()) {
                return Ok(Some(self.path_operand(output)));
            }
        }
        let from = self.cx.scopes.current().unwrap_or(std::ptr::null_mut());
        Ok(match self.member_of_type(logos, name, from)? {
            None => None,
            Some(TypeMember::Recorded(kept)) => Some(self.recorded_node(kept)),
            Some(TypeMember::Declared(member, binding)) => {
                self.cx.member_path = vec![binding];
                self.note_outer_read(binding);
                Some(member)
            }
        })
    }

    /// What `logos`, a type that is built, has for the `static` member `name`, as a line in the
    /// scope `from` reads it; `None` where it has no such member.
    ///
    /// # Safety
    /// As [`Self::static_member_read`]; `from` null or a scope node from the store.
    unsafe fn member_of_type(
        &mut self,
        logos: DyadPtr,
        name: &str,
        from: DyadPtr,
    ) -> Result<Option<crate::identities::type_member::TypeMember>, ParseError> {
        use crate::identities::type_member::TypeMember;
        let mut found = self.static_member_of(logos, name)?;
        if let Some(kind) = SlotKind::named(name).filter(|_| found.is_none()) {
            found = if self.fill_body(logos)? { self.static_member_of(logos, name)? } else { None };
            if found.is_none() {
                return Ok(self.recorded_slot(logos, kind).map(TypeMember::Recorded));
            }
        }
        // Every word built in Rust answers with one `parse`; the record keeps its Rust constructor
        // for the tape built in Rust: stand-in for #1100.
        let shared = self.types.parse_in_rust.get();
        if found.is_none() && name == PARSE_ON && !shared.is_null() {
            // A function's `parse`, its call, stands in the record of its parameters.
            let called = crate::identities::fn_mod::signature_under(self.types, logos)
                .map(|signature| meta::signature_input_of(signature));
            if self.ctor_of(called.unwrap_or(logos)).is_some() {
                return Ok(Some(shared));
            }
        }
        let Some((identity, binding)) = found else {
            return Ok(None);
        };
        self.build_named(identity)?;
        self.read_gate_from(binding, from)?;
        // The name, as a bare name stands for its value, so what reads its marks finds them.
        let member = if binding.is_null() { identity } else { binding };
        Ok(Some(TypeMember::Declared(member, binding)))
    }

    /// The type of `type`'s own member `name`, where every type has that member in this one form,
    /// so that a line reading it out of a type known only when it runs is parsed where it is
    /// written: a `static` member whose value is one word, or a number each type has a value of its
    /// own for, which only a type itself is asked, `of_type`, since a value answers with a field
    /// of its own first. `None` for a member some types lack, whose read gives `?`, one that is a
    /// place, and one `type` does not declare (›A type known only when the program runs still
    /// works; what needs it is parsed when its line runs‹ [[R377]]).
    pub(super) fn one_form(&self, name: &str, of_type: bool) -> Option<DyadPtr> {
        use crate::identities::meta::{self, TypeField};
        use crate::identities::numtype::NumType;
        use crate::identities::read::{carry_of, output_type, Carry};
        let types = self.types;
        if let Some((holds, _)) = meta::type_field(name) {
            let number = types.numtypes[NumType::U64 as usize];
            return (of_type && holds == TypeField::U64).then_some(number);
        }
        // SAFETY: `type` is a dyad from the store, and so is each member of it.
        unsafe {
            let (member, _) = self.static_member_of(types.type_, name).ok()??;
            let output = output_type(types, member);
            debug_assert!(matches!(carry_of(types, output), Some(Carry::Word(_))));
            Some(output)
        }
    }

    /// Whether the source at `at` is `.` and a member the line reads in its one form
    /// ([`Self::one_form`]) and goes no further into, so it needs no particular type.
    pub(super) fn reads_one_form(&self, at: usize, of_type: bool) -> bool {
        let Some(rest) = self.cx.source.get(at..).and_then(|s| s.strip_prefix('.')) else {
            return false;
        };
        let rest = rest.trim_start();
        let end = rest.find(|c: char| !c.is_alphanumeric() && c != '_').unwrap_or(rest.len());
        let (name, rest) = rest.split_at(end);
        let rest = rest.trim_start().as_bytes();
        let goes_on = !rest.starts_with(b"==") && matches!(rest, [b'=' | b'[' | b'.', ..]);
        !goes_on && self.one_form(name, of_type).is_some()
    }

    /// `owner.name`, or its call with `call`, where `owner`, what `left` gives, is or holds a type
    /// known only when the line runs and `name` has one form in every type: the read, or the call
    /// through it, parsed once here. `None` where the read is any other, or the line has a type to
    /// read it from now.
    ///
    /// # Safety
    /// `read` and `place` must be reduced dyads off the tape, the value `left` gives and the
    /// `dyad` place it stands for or that value again, and each of `call` a reduced dyad.
    unsafe fn member_at_run(
        &mut self,
        left: &Cell,
        (read, place, named): (DyadPtr, DyadPtr, DyadPtr),
        name: &str,
        call: Option<&[DyadPtr]>,
    ) -> Result<Option<DyadPtr>, ParseError> {
        use crate::identities::{dyad_place, fn_mod, type_member};
        let types = self.types;
        if !self.waits_here() || dyad_place::stands_for_node_at_run(types, named) {
            return Ok(None);
        }
        let of_type = self.gives_type_at_run(left);
        let owner = if of_type || self.tape_node_member(read, name) == Some(NodeMember::Held) {
            read
        } else if dyad_place::known_only_at_run(types, place) {
            place
        } else {
            return Ok(None);
        };
        let Some(output) = self.one_form(name, of_type) else { return Ok(None) };
        let scope = self.cx.scopes.current().unwrap_or(std::ptr::null_mut());
        let member = type_member::build(self.rt.store, types, owner, name, scope, output);
        let Some(args) = call else { return Ok(Some(member)) };
        if fn_mod::signature_under(types, output).is_none() {
            return Ok(None);
        }
        self.build_fn_call(member, args).map(Some)
    }

    /// The member `name` a line in the scope `from` reads out of `held`, which its run gave: of the
    /// type `held` is, of an operator's own type, or of the record type a value or a call gives.
    ///
    /// # Safety
    /// `held` must be a live node and `from` null or a scope node, from the store.
    pub(super) unsafe fn member_of_held(
        &mut self,
        held: DyadPtr,
        name: &str,
        from: DyadPtr,
    ) -> Result<crate::identities::type_member::TypeMember, ParseError> {
        use crate::identities::{by_copy, gate, meta, read, type_identity_of};
        let types = self.types;
        let held = self.led_to(held)?;
        let is_type = type_identity_of(types, held);
        // Every type has a rank and a direction, and any other slot it declares none of is the
        // default one: stand-in for #602.
        let lacks = || match SlotKind::named(name) {
            Some(kind) if !matches!(kind, SlotKind::ParseRank | SlotKind::Associativity) => {
                ParseError::DefaultSlotRead(kind)
            }
            _ if is_type.is_some() => ParseError::BadReflectRead,
            _ => ParseError::NotAField(Box::new(name.to_string())),
        };
        let operator = || {
            let ty = dyad::ty(by_copy::carried(types, held));
            (read::runs_when_read(types, held) && meta::kind_of(ty).is_some()).then_some(ty)
        };
        let given = || Some(read::output_type(types, held)).filter(|&t| meta::is_record_type(t));
        let answers = is_type.map(|t| gate::under(t)).or_else(operator).or_else(given);
        let t = answers.ok_or_else(lacks)?;
        if !meta::built(t) {
            return Err(meta::why_unbuilt(t));
        }
        // A leaf of the seed's own stands for the default.
        let kept = SlotKind::named(name).and_then(|kind| self.recorded_slot(t, kind));
        if matches!(kept, Some(Recorded::Leaf(_))) {
            return Err(lacks());
        }
        self.member_of_type(t, name, from)?.ok_or_else(lacks)
    }

    /// The node a running line reads where its run gave `held`: `held`, or where that is a place of
    /// a type or a `dyad`, as a name on the tape may be, what the place holds, through every place
    /// whose name one holds in turn (›`.` reads the fields a value's type declares and `:type` its
    /// type, each with every mark seen through; …‹ [[R279]], ›A `dyad ?` place is transparent: a
    /// placeholder for a new node of any type‹ [[R293]]).
    ///
    /// # Safety
    /// `held` must be a live node from the store.
    unsafe fn led_to(&mut self, held: DyadPtr) -> Result<DyadPtr, ParseError> {
        let (mut last, mut read) = (held, BTreeSet::new());
        while self.is_dyad_place(last) || self.types.storage_type(last) == Some(self.types.type_) {
            if !read.insert(last) {
                return Err(ParseError::TypeKnownOnlyAtRun);
            }
            let next = if self.types.is_storage(last) {
                let at = self.rt.place_addr(last).ok_or(ParseError::TypeKnownOnlyAtRun)?;
                std::ptr::read_unaligned(at as *const DyadPtr)
            } else {
                crate::identities::this::held(&mut self.rt, last).map_err(ParseError::Run)?
            };
            if next.is_null() {
                let name = self.types.denoted(last).end;
                return Err(if dyad::ty(name) == self.types.binding_ {
                    ParseError::Unwritten(Box::new(Binding::spelling(name)))
                } else {
                    ParseError::TypeKnownOnlyAtRun
                });
            }
            last = next;
        }
        Ok(last)
    }

    /// `lhs.name` read as a `static` member of `logos`, the type `lhs` is read through: the
    /// member, or, called, what it holds applied with `lhs` as the value. `None` when `logos` has
    /// no such member.
    ///
    /// # Safety
    /// `lhs` must be a reduced dyad from the store and `logos` a type identity node.
    unsafe fn static_member_access(
        &mut self,
        tape: &mut ParsingTape,
        lhs: DyadPtr,
        left: &Cell,
        logos: DyadPtr,
        name: &str,
        call: Option<Vec<DyadPtr>>,
    ) -> Result<Option<(DyadPtr, usize)>, ParseError> {
        let Some(member) = self.static_member_read(logos, name)? else {
            return Ok(None);
        };
        if let Some(args) = call {
            let receiver = Some((crate::identities::meta::body_of(logos), Receiver::Value(lhs)));
            if let Some(call) = self.call_member(tape, member, name, left, receiver, args)? {
                return Ok(Some((call, 1)));
            }
        }
        Ok(Some((member, 0)))
    }

    /// The element type a type of node values built from a bracket holds; stand-in for #462.
    ///
    /// # Safety
    /// `ty` must be a type identity node from the store.
    pub(super) unsafe fn bracket_element_type(&self, ty: DyadPtr) -> Option<DyadPtr> {
        let (identity, _) = self.static_member_of(ty, "element_type").ok().flatten()?;
        let element = self.settled_type(self.types.through(identity));
        crate::identities::is_type_value(self.types, element).then_some(element)
    }

    /// The identity and binding of `logos`'s `static` member `name`, declared in its body's
    /// scope, as [`Self::member_in`] gives it (›A type keeps its fields in its `body`, the scope it
    /// was written with, in written order, and no list beside it …‹ [[R392]]).
    ///
    /// # Safety
    /// `logos` must be a valid dyad from the store.
    pub(super) unsafe fn static_member_of(
        &self,
        logos: DyadPtr,
        name: &str,
    ) -> Result<Option<(DyadPtr, DyadPtr)>, ParseError> {
        use crate::identities::{gate, meta, scope};
        if logos.is_null() || meta::kind_of(logos).is_none() {
            return Ok(None);
        }
        let body = meta::body_of(logos);
        if body.is_null() {
            return Ok(None);
        }
        // A type body declares the fields each value has in the same scope; a `{ … }`'s entries
        // are its type's own.
        let entries = !scope::kept_as(body).is_null();
        let found = self.member_in(&[body], name)?;
        Ok(found
            .filter(|&(_, field)| entries || gate::name_has(self.types, field, self.types.static_)))
    }

    /// The body of `logos`, a type the seed built with no fields, filled the first time one of its
    /// lines or slots is read or a member is added ([`Self::declare_writer`]), or that of a
    /// function's parameters, which begins with a `:=` line for each, or the version's, once the
    /// start has made its names (›A type keeps its fields in its `body`, the scope it was written
    /// with, in written order, and no list beside it …‹ [[R392]]). Gives whether it was filled now:
    /// the body of any other type with fields has its lines since the type was built.
    ///
    /// # Safety
    /// `logos` must be a type identity node carrying a record.
    pub(super) unsafe fn fill_body(&mut self, logos: DyadPtr) -> Result<bool, ParseError> {
        use crate::identities::{array, meta, scope};
        let types = self.types;
        let body = meta::body_of(logos);
        if body == types.root_scope && scope::exprs_of(body).is_none() {
            if self.start.is_some() {
                return Err(ParseError::TypeNotBuilt);
            }
            let lines = self.version_lines()?;
            scope::set_dyads(self.rt.store, types.array_, body, &lines);
            return Ok(true);
        }
        if !body.is_null() && (scope::exprs_of(body).is_some() || !scope::kept_as(body).is_null()) {
            return Ok(false);
        }
        let body = if body.is_null() {
            scope::mint(self.rt.store, types.scope, std::ptr::null_mut(), 0, 0)
        } else {
            body
        };
        let mut lines = Vec::new();
        if meta::is_record_type(logos) {
            lines = self.declared_lines(array::items(meta::record_field_bindings_of(logos)))?;
        }
        self.write_body(logos, body, lines)?;
        meta::give_body(logos, body);
        Ok(true)
    }

    /// A `:=` line for each name of the version, in the order they were declared (›A version of
    /// Logos is a type, `logos_v0_1_0`: the core files write its fields inside
    /// `logos_v0_1_0 ( … )` …‹ [[R408]]). Its slots have none: a line there would make each a name
    /// every program reads bare.
    ///
    /// # Safety
    /// The start must be read whole: nothing declares a name of the version after it.
    unsafe fn version_lines(&mut self) -> Result<Vec<DyadPtr>, ParseError> {
        let mut names = self.trie.declared_in(self.types.root_scope);
        // The store's arena only grows, so the older of two names stands at the lower address.
        names.sort_unstable_by_key(|&name| Binding::origin_of(name));
        names.dedup();
        self.declared_lines(&names)
    }

    /// A `:=` line for each of `fields`, the bindings of the fields Rust declares in a type or of
    /// the version's names. Its right side is what the name holds given the name's attributes, as
    /// a written line's is (›A gate word reads the nearest value to its right and gives it with
    /// its type gated‹ [[R102]]): the record marks a function it holds with a relation node over
    /// it, which no right side is.
    ///
    /// # Errors
    /// The run error of a mint.
    ///
    /// # Safety
    /// Each of `fields` must be a binding dyad from the store.
    pub(super) unsafe fn declared_lines(
        &mut self,
        fields: &[DyadPtr],
    ) -> Result<Vec<DyadPtr>, ParseError> {
        use crate::identities::{declare, gate};
        let types = self.types;
        let line = |&field: &DyadPtr| {
            let (gates, held) = (gate::parts(Binding::gated(field)).1, Binding::read(field).dyad);
            let rhs = gate::give(self.rt.store, types, gates, held)?;
            Ok(declare::build(self.rt.store, types, field, rhs, held))
        };
        fields.iter().map(line).collect()
    }

    /// Writes the lines of `body`, the body of the type `logos` Rust builds: `lines`, those of its
    /// fields, then one for each slot its record keeps, in the order `SlotKind::ALL` gives. The
    /// record's words stay the slots' one source: their lines are made from them here, once.
    ///
    /// # Errors
    /// The run error of a mint.
    ///
    /// # Safety
    /// `logos` must be a type identity node carrying a record, and `body` a scope from the store
    /// with no lines.
    pub(super) unsafe fn write_body(
        &mut self,
        logos: DyadPtr,
        body: DyadPtr,
        mut lines: Vec<DyadPtr>,
    ) -> Result<(), ParseError> {
        let gates = self.member_gates()?;
        for kind in SlotKind::ALL {
            lines.extend(self.recorded_line(logos, body, kind, gates)?);
        }
        crate::identities::scope::set_dyads(self.rt.store, self.types.array_, body, &lines);
        Ok(())
    }

    /// What `logos`'s record keeps for its slot `kind`; `None` where it keeps nothing for it.
    ///
    /// # Safety
    /// `logos` must be a type identity node carrying a record.
    unsafe fn recorded_slot(&self, logos: DyadPtr, kind: SlotKind) -> Option<Recorded> {
        use crate::identities::meta;
        Some(match kind {
            SlotKind::ParseRank => Recorded::Rank(meta::parse_rank_of(logos)),
            SlotKind::Associativity => Recorded::Node(match meta::assoc_of(logos) {
                Assoc::Left => self.types.left_,
                Assoc::Right => self.types.right_,
            }),
            // The Logos function a body filled the slot with, or a native leaf.
            SlotKind::Parse => match meta::constructor_of(logos) {
                c if c.is_null() => return None,
                c if meta::is_function(c) => Recorded::Node(c),
                c => Recorded::Leaf(c),
            },
            // The held body is no function until a node's field types construct it.
            SlotKind::Run => match meta::run_body_of(logos) {
                held if held.is_null() => return None,
                held => Recorded::Leaf(held),
            },
            _ => return None,
        })
    }

    /// `kept` as a node a line reads, a leaf through a view.
    fn recorded_node(&mut self, kept: Recorded) -> DyadPtr {
        use crate::identities::numtype::NumType;
        match kept {
            Recorded::Rank(rank) => self.scalar_value(NumType::F64, rank.to_bits() as i64),
            Recorded::Node(node) => node,
            Recorded::Leaf(leaf) => self.rt.store.alloc_head(self.types.dyad_, leaf.cast()),
        }
    }

    /// The line of `body`, the body being filled for `logos`, that declares the slot `kind` as a
    /// member with `gates`, `static pub`, holding [`Self::recorded_slot`] (›Every type declares its
    /// own slots as `static` fields; `type`'s parse checks the mandatory ones‹ [[R219]]); `None`
    /// where the record keeps no such slot.
    ///
    /// # Safety
    /// `logos` must be a type identity node carrying a record and `body` a scope from the store.
    unsafe fn recorded_line(
        &mut self,
        logos: DyadPtr,
        body: DyadPtr,
        kind: SlotKind,
        gates: crate::identities::gate::Gates,
    ) -> Result<Option<DyadPtr>, ParseError> {
        let Some(kept) = self.recorded_slot(logos, kind) else { return Ok(None) };
        let value = self.recorded_node(kept);
        self.static_line(body, kind.spelling(), value, gates).map(Some)
    }

    /// The attributes `static pub`, those of each member the seed makes.
    pub(super) fn member_gates(&mut self) -> Result<crate::identities::gate::Gates, ParseError> {
        let types = self.types;
        // SAFETY: both words are attribute words of the core.
        unsafe {
            crate::identities::gate::of_words(self.rt.store, types, &[types.pub_, types.static_])
        }
        .map_err(ParseError::Run)
    }

    /// The line of the type body `body` that declares `name` as `value` with `gates`, those
    /// [`Self::member_gates`] gives, for a member the seed makes: its name entered in that scope,
    /// where a read of the member finds it.
    ///
    /// # Safety
    /// `body` must be a type's body scope and `value` a node, from the store.
    pub(super) unsafe fn static_line(
        &mut self,
        body: DyadPtr,
        name: &str,
        value: DyadPtr,
        gates: crate::identities::gate::Gates,
    ) -> Result<DyadPtr, ParseError> {
        use crate::identities::{declare, gate, string};
        let types = self.types;
        let spelling = string::build_text(self.rt.store, types.string_, name.as_bytes());
        let rec = Binding::new(value, body, spelling);
        let binding = Binding::alloc(self.rt.store, types.binding_, rec);
        self.trie.insert(&rec.key(name), body, binding).expect("a member's spelling is a literal");
        gate::add_to_name(self.rt.store, types, binding, gates).map_err(ParseError::Run)?;
        let rhs = gate::give(self.rt.store, types, gates, value)?;
        Ok(declare::build(self.rt.store, types, binding, rhs, value))
    }

    /// The identity and binding of the member `name` declared in `scopes`, innermost last,
    /// resolved there alone; one still building its value is refused, as any read of it is.
    pub(super) fn member_in(
        &self,
        scopes: &[DyadPtr],
        name: &str,
    ) -> Result<Option<(DyadPtr, DyadPtr)>, ParseError> {
        let mut members = ScopeStack::new();
        for &scope in scopes {
            members.push(scope);
        }
        match members.resolve(self.trie, name) {
            Ok(r) => Ok(Some((r.identity, r.binding))),
            Err(e @ ResolveError::Unbuilt(_)) => Err(ParseError::Resolve(e)),
            Err(_) => Ok(None),
        }
    }

    /// What the `.` before the name at `at`, `len` bytes long, reaches from `owner`: a member of
    /// the type `owner` names or holds a value of, or a field of that value.
    ///
    /// # Safety
    /// `owner` must hold dyads from the store.
    pub(super) unsafe fn scanned_member(
        &self,
        owner: Scanned,
        at: usize,
        len: usize,
    ) -> Option<Scanned> {
        use crate::identities::{gate, meta, type_identity_of};
        let types = self.types;
        let named = type_identity_of(types, self.settled_type(types.through(owner.node)));
        let t = gate::under(named.unwrap_or_else(|| types.type_of(owner.node)));
        if let Some((node, line)) = self.static_member_of(t, &self.cx.source[at..at + len]).ok()? {
            let root = if gate::name_has(types, line, types.static_) { line } else { owner.root };
            return Some(Scanned { node, root });
        }
        if named.is_some() || !meta::is_record_type(t) {
            return None;
        }
        let (node, _) = self.find_field(t, at, len).ok()?;
        Some(Scanned { node, root: owner.root })
    }

    /// Whether the parse needs the type the member `scanned` holds where it is read, so what
    /// stands before it runs first ([`Self::reads_built_box`]).
    ///
    /// # Safety
    /// `scanned` must be what [`Self::scanned_member`] gave.
    pub(super) unsafe fn scans_type_box(&self, scanned: Scanned) -> bool {
        use crate::identities::{hole, read};
        let types = self.types;
        let holds_type = if types.is_hole(scanned.node) {
            hole::type_in(scanned.node) == types.type_
        } else {
            read::read_kind(types, scanned.node) == read::Read::Container(types.type_)
        };
        holds_type && self.place_changes(scanned.root)
    }

    /// # Safety
    /// `logos` must be a type identity node from the store.
    unsafe fn per_node_field_of(&self, logos: DyadPtr, name: &str) -> bool {
        use crate::identities::meta;
        if !meta::is_record_type(logos) {
            return false;
        }
        let mut fields = ScopeStack::new();
        fields.push(meta::record_scope_of(logos));
        fields.resolve(self.trie, name).is_ok()
    }

    /// Fresh storage holding `bits` at `nt`'s width: the reflection counts
    /// and measures are ordinary typed values, comparable with literals.
    pub(super) fn scalar_value(
        &mut self,
        nt: crate::identities::numtype::NumType,
        bits: i64,
    ) -> DyadPtr {
        let ty = self.types.numtypes[nt as usize];
        let width = nt.bytes();
        let bytes = bits.to_ne_bytes();
        self.rt.store.alloc_blob(ty, &bytes[..width])
    }
}
