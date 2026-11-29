// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! A held `type ( … )`'s key in `type_mint`. Its first build records, as the parser reads the code
//! that runs when the type is constructed, the reads in it that can change and where its last line
//! with an effect ends; `type_mint` keeps that record at the place the held body reaches, and each
//! later reach is found by the record and those reads' values (›Every type is minted by its
//! contents through `type_mint`; the name that holds a `type ( … )` gives it its identity‹
//! [[R383]]).

use std::collections::HashMap;

use super::*;
use crate::binding::Frame;
use crate::dyad;
use crate::identities::drop_model::{teardown_of_type, Teardown};
use crate::identities::read::{place_layout, Read};
use crate::identities::type_mint::{self, KeyPart};
use crate::identities::{array, held_type, hole, is_type_value, meta, NumType};

/// What a held `type ( … )` reached again asks of its top body's build; stand-in for R383.
#[derive(Debug, Default)]
pub(super) enum PlaceKey {
    /// Built whole, with no key of its place.
    #[default]
    None,
    /// Nothing is recorded at this place yet: the build records its construction and keeps the
    /// record here.
    First(u64),
    /// Once the lines that end at or before byte `stop` of the text have run, the `static`
    /// members they made join `key`, which then finds the mint or the place to keep the build at.
    Pending { stop: usize, key: Vec<KeyPart> },
    /// The mint kept for the key at this place, so the rest of the body is not built.
    Found(u64, DyadPtr),
    /// No mint is kept for the key: the build is kept at this place.
    Missed(u64),
}

/// What the first build of a held `type ( … )` hears of its construction while the parser reads
/// it: the code that runs when the type is constructed, but no body of a `fn` written in it, which
/// runs later and is heard only through a call of it.
pub(super) struct Recording {
    /// The place in `type_mint` the record is kept at.
    place: u64,
    /// The depth of the first scope the type body opens: a scope open below it is outside the type.
    below: usize,
    /// The function frames open as the build begins; one more is a `fn` body read in the type.
    open: usize,
    /// The name the type's declaration gives it, which its lines read as the type itself.
    own: DyadPtr,
    /// The reads that can change, in the order the key reads them.
    reads: Vec<DyadPtr>,
    /// The key part of each read's value where it was first heard.
    values: Vec<KeyPart>,
    /// Each function folded in so far, with whether a call of it has an effect.
    folded: HashMap<DyadPtr, bool>,
    /// The line being read has an effect.
    line_effect: bool,
    /// Where the last line with an effect ends, with the key of the `static` members made by
    /// then; `None` in it where one of them holds a value with no key.
    effect: Option<(usize, Option<Vec<KeyPart>>)>,
    /// A read was first heard after a line with an effect ran, so its value then may not be the
    /// one the reach began with.
    late: bool,
    /// The construction does or reads what the parser does not record, so it is built at every
    /// reach.
    unseen: bool,
}

impl Recording {
    /// Whether `binding` is the type's own name or is declared inside the type, in a scope of its
    /// body or of a body written in it.
    ///
    /// # Safety
    /// `binding` must be a binding dyad from the store.
    unsafe fn inside(&self, p: &Parser, binding: DyadPtr) -> bool {
        if binding == self.own {
            return true;
        }
        let mut at = Binding::read(binding).scope;
        while !at.is_null() {
            if let Some(depth) = p.cx.scopes.position(at) {
                return depth >= self.below;
            }
            at = crate::identities::scope::parent_of(at);
        }
        false
    }

    /// A name declared outside the type, read where it is built (`built`) or in the body of a
    /// function the construction calls: a read where it can change; where it cannot, a value with
    /// no address, a function whose body is folded in, or what [`Self::known`] knows. Anything
    /// else is unseen. True where it has an effect.
    ///
    /// # Safety
    /// `binding` must be a binding dyad from the store, its place readable by the innermost call.
    unsafe fn outer(&mut self, p: &Parser, binding: DyadPtr, built: bool) -> bool {
        let types = p.types;
        if p.can_change(binding) {
            if !self.reads.contains(&binding) {
                match p.read_value_key(binding) {
                    Some(part) => {
                        self.reads.push(binding);
                        self.values.push(part);
                        self.late |= self.effect.is_some();
                    }
                    None => self.unseen = true,
                }
            }
            return false;
        }
        if types.is_storage(binding) {
            self.unseen |= !p.holds_no_address(types.type_of(binding));
            return false;
        }
        let held = types.through(binding);
        if !held.is_null() && dyad::ty(held) == types.fn_type {
            return self.fold(p, held);
        }
        self.unseen |= !self.known(p, held, built);
        false
    }

    /// A call of the function `f`: the outer names its body reads are the construction's, each
    /// read as [`Self::outer`] reads one in a body it calls, and its effect is the line's. A
    /// function whose body is still being read, or does or reads what the parser does not record,
    /// is unseen.
    ///
    /// # Safety
    /// `f` must be a `fn` node from the store.
    unsafe fn fold(&mut self, p: &Parser, f: DyadPtr) -> bool {
        let bits = fn_effect(p.types, f);
        if p.cx.frames.iter().any(|open| open.frame == f) || bits & EFFECT_UNSEEN != 0 {
            self.unseen = true;
            return false;
        }
        if let Some(&effect) = self.folded.get(&f) {
            return effect;
        }
        self.folded.insert(f, false);
        let mut effect = bits & EFFECT_RUNS != 0;
        for &binding in fn_outer(f) {
            if !self.inside(p, binding) {
                effect |= self.outer(p, binding, false);
            }
        }
        self.folded.insert(f, effect);
        effect
    }

    /// Whether the recording knows what `id`, held by a name that cannot change, does where it is
    /// read: a value with no address, a word [`known_word`] names, or a type whose values run no
    /// code written in Logos there. In a body the construction calls (`!built`), a type with a
    /// `parse` or a `run` written in Logos is known too: the `parse` ran when the body was read,
    /// and the `run` is a call the function's slots hold.
    ///
    /// # Safety
    /// `id` must be null or a dyad from the store.
    unsafe fn known(&self, p: &Parser, id: DyadPtr, built: bool) -> bool {
        let types = p.types;
        if id.is_null() {
            return false;
        }
        if !is_type_value(types, id) {
            return p.holds_no_address(dyad::ty(id));
        }
        if p.is_gate_word(id) || known_word(types, id) {
            return true;
        }
        if !matches!(teardown_of_type(types, id), Teardown::Nothing | Teardown::Dyad) {
            return false;
        }
        if written_code(types, id) {
            return !built;
        }
        id == types.void_ || place_layout(types, id).is_some()
    }
}

/// The words the recording knows: those that build from what they are given alone, the machine
/// instructions among them, and `print`, `alloc`, `=`, `@` and `&`, whose effect or place the
/// parser reports where it reads them.
fn known_word(t: &Core, id: DyadPtr) -> bool {
    t.instructions.contains(id)
        || [
            t.open_,
            t.close_,
            t.open_sq_,
            t.close_sq_,
            t.open_curly_,
            t.close_curly_,
            t.sep_,
            t.declare_tok,
            t.declare_,
            t.dot_,
            t.unknown,
            t.arrow_,
            t.fn_type,
            t.union.union,
            t.own_,
            t.offset,
            t.if_,
            t.else_,
            t.while_,
            t.for_,
            t.in_,
            t.of_,
            t.dotdot_,
            t.return_,
            t.quote_,
            t.hash_,
            t.comment_,
            t.lt,
            t.gt,
            t.eq,
            t.le,
            t.ge,
            t.ne,
            t.and_,
            t.or_,
            t.not_,
            t.minus,
            t.negate,
            t.subset,
            t.print.print,
            t.alloc_,
            t.assign,
            t.at_,
            t.amp_,
        ]
        .contains(&id)
}

/// Whether the type `id` has a `parse` or a `run` written in Logos.
///
/// # Safety
/// `id` must be a type node from the store.
unsafe fn written_code(types: &Core, id: DyadPtr) -> bool {
    meta::is_record_type(id)
        && (!meta::written_parse_of(id, types.fn_type).is_null()
            || !meta::run_body_of(id).is_null())
}

impl<'a> Parser<'a> {
    /// Runs `hear` over the recording while the code being read is a held build's construction,
    /// until it is unseen.
    fn hear(&mut self, hear: impl FnOnce(&Self, &mut Recording)) {
        let Some(mut rec) = self.cx.recording.take() else {
            return;
        };
        if rec.open == self.cx.frames.len() && !rec.unseen {
            hear(self, &mut rec);
        }
        self.cx.recording = Some(rec);
    }

    /// The construction reads `binding` where it is built.
    ///
    /// # Safety
    /// `binding` must be a binding dyad from the store.
    pub(super) unsafe fn hear_read(&mut self, binding: DyadPtr) {
        // SAFETY: as this function's.
        self.hear(|p, rec| unsafe {
            if !rec.inside(p, binding) {
                rec.outer(p, binding, true);
            }
        });
    }

    /// The construction does what `bits`, [`EFFECT_RUNS`] and [`EFFECT_UNSEEN`], say.
    pub(super) fn hear_effect(&mut self, bits: u64) {
        self.hear(|_, rec| {
            rec.line_effect |= bits & EFFECT_RUNS != 0;
            rec.unseen |= bits & EFFECT_UNSEEN != 0;
        });
    }

    /// The construction calls `callee`.
    ///
    /// # Safety
    /// `callee` must be null or a dyad from the store.
    pub(super) unsafe fn hear_call(&mut self, callee: DyadPtr) {
        if callee.is_null() || dyad::ty(callee) != self.types.fn_type {
            return;
        }
        // SAFETY: `callee` is a `fn` node.
        self.hear(|p, rec| rec.line_effect |= unsafe { rec.fold(p, callee) });
    }

    /// The construction writes a place in the bytes of `owner`, or, where it is `None`, one
    /// reached through a pointer or an index: an effect unless the place is the type's own.
    ///
    /// # Safety
    /// `owner` must be a binding dyad from the store.
    pub(super) unsafe fn hear_write(&mut self, owner: Option<DyadPtr>) {
        // SAFETY: as this function's.
        self.hear(|p, rec| rec.line_effect |= !owner.is_some_and(|o| unsafe { rec.inside(p, o) }));
    }

    /// The construction takes the address of `place`: one a call's frame holds outside the type is
    /// another at another call, so the construction is unseen.
    ///
    /// # Safety
    /// `place` must be a dyad from the store.
    pub(super) unsafe fn hear_address(&mut self, place: DyadPtr) {
        let types = self.types;
        let mut root = place;
        while !root.is_null() && dyad::ty(root) == types.field_ {
            root = types.through(crate::identities::instance::field_parts(root).0);
        }
        if root.is_null() || dyad::ty(root) != types.binding_ {
            return;
        }
        // SAFETY: `root` is a binding dyad from the store.
        self.hear(|p, rec| unsafe {
            let frame = Binding::read(root).storage(types);
            rec.unseen |= matches!(frame, Some(Frame::Call(_))) && !rec.inside(p, root);
        });
    }

    /// Whether a read of `binding` can give another value at another reach of a `type ( … )` that
    /// reads it from outside: a parameter, local or loop variable of an enclosing body, a `mut`
    /// name, or one not yet written.
    ///
    /// # Safety
    /// `binding` must be a binding dyad from the store.
    unsafe fn can_change(&self, binding: DyadPtr) -> bool {
        let types = self.types;
        let fields = Binding::read(binding);
        fields.unread
            || fields.unmade
            || crate::identities::gate::name_has(types, binding, types.mut_)
            || matches!(fields.storage(types), Some(Frame::Call(_)))
    }

    /// Whether a place of type `ty` holds no address, so a name that cannot change holds a value
    /// that cannot change: a number, a type, a text, or a record a `type ( … )` with no `parse`
    /// declares of such.
    ///
    /// # Safety
    /// `ty` must be null or a type node from the store.
    unsafe fn holds_no_address(&self, ty: DyadPtr) -> bool {
        let types = self.types;
        match place_layout(types, ty) {
            Some((Read::Scalar(_) | Read::Rational, _)) => true,
            Some((Read::Container(t), _)) => t == types.type_ || t == types.string_,
            Some((Read::Aggregate, _)) => {
                let fields = array::items(meta::record_fields_of(ty));
                meta::constructor_of(ty).is_null()
                    && fields.iter().all(|&field| self.holds_no_address(hole::type_in(field)))
            }
            _ => false,
        }
    }

    /// The key part of the value `binding` holds now: a number by its bits, a type or a function by
    /// its address; `None` for any other value. Stand-in for Question 306.
    ///
    /// # Safety
    /// `binding` must be a binding dyad from the store, its place readable by the innermost call.
    unsafe fn value_key(&self, binding: DyadPtr) -> Option<KeyPart> {
        let types = self.types;
        let held = types.through(Binding::read(binding).names(binding));
        if held.is_null() {
            return None;
        }
        if !types.is_storage(held) {
            let node = is_type_value(types, held) || dyad::ty(held) == types.fn_type;
            return node.then_some(KeyPart::Node(held));
        }
        let at = self.rt.place_addr(held)?;
        match place_layout(types, types.type_of(held))? {
            (Read::Scalar(nt), _) => {
                Some(KeyPart::Word(crate::identities::numtype::read_scalar_nt(nt, at) as u64))
            }
            (Read::Container(t), _) if t == types.type_ => {
                Some(KeyPart::Node(std::ptr::read_unaligned(at as *const DyadPtr)))
            }
            _ => None,
        }
    }

    /// The key part of the value a read that can change holds now, as [`Self::value_key`] gives
    /// it; `None` where it holds a function, or a type whose values run code written in Logos,
    /// since what that code reads and does was not recorded with it.
    ///
    /// # Safety
    /// As [`Self::value_key`].
    unsafe fn read_value_key(&self, binding: DyadPtr) -> Option<KeyPart> {
        let types = self.types;
        let part = self.value_key(binding)?;
        if let KeyPart::Node(node) = part {
            let code = dyad::ty(node) == types.fn_type
                || is_type_value(types, node)
                    && (written_code(types, node)
                        || !matches!(
                            teardown_of_type(types, node),
                            Teardown::Nothing | Teardown::Dyad
                        ));
            if code {
                return None;
            }
        }
        Some(part)
    }

    /// The key of the reads that can change, by their values now; `None` where one holds a value
    /// [`Self::read_value_key`] gives none for.
    ///
    /// # Safety
    /// As [`Self::value_key`], for each of `reads`.
    unsafe fn read_key(&self, reads: &[DyadPtr]) -> Option<Vec<KeyPart>> {
        reads.iter().map(|&binding| self.read_value_key(binding)).collect()
    }

    /// The `static` members the open type body has made so far, each by its spelling and value, a
    /// function written in the body by nothing more, since each build writes it the same; `None`
    /// where one holds a value with no key.
    ///
    /// # Safety
    /// The open definition's statics must be binding dyads of the body being built.
    unsafe fn statics_key(&self) -> Option<Vec<KeyPart>> {
        let types = self.types;
        let def = self.cx.definitions.last()?;
        let mut key = Vec::new();
        for &binding in &def.statics {
            key.push(KeyPart::Name(Binding::spelling(binding)));
            let held = types.through(Binding::read(binding).names(binding));
            if !held.is_null() && dyad::ty(held) == types.fn_type && self.written_in(held, def) {
                continue;
            }
            key.push(self.value_key(binding)?);
        }
        Some(key)
    }

    /// Whether the function `f` is written in the type body `def` is reading.
    ///
    /// # Safety
    /// `f` must be a `fn` node from the store.
    pub(super) unsafe fn written_in(&self, f: DyadPtr, def: &OpenType) -> bool {
        let input = *(dyad::value(f) as *const DyadPtr).add(FN_INPUT);
        let mut at = meta::record_scope_of(input);
        while !at.is_null() && at != def.scope {
            at = crate::identities::scope::parent_of(at);
        }
        !at.is_null()
    }

    /// At a line boundary of a held build's top body. Where the build records and the line that
    /// ends here has an effect, the lines read so far run and the key of the `static` members they
    /// made is noted with where the line ends. Where a later reach's key waits for its last line
    /// with an effect, past it the lines read so far run and the key their `static` members
    /// complete is looked up: true where it finds a mint and the build stops there, as it does
    /// outside a test, which builds the rest to compare it with the mint.
    pub(super) fn place_check(&mut self) -> Result<bool, ParseError> {
        if self.cx.definitions.len() != 1 {
            return Ok(false);
        }
        if let Some(rec) = self.cx.recording.as_mut() {
            if std::mem::take(&mut rec.line_effect) && !rec.unseen {
                self.drain_body()?;
                // SAFETY: the open definition is the held body being built; its statics are its own.
                let statics = unsafe { self.statics_key() };
                let end = self.cx.pos;
                if let Some(rec) = self.cx.recording.as_mut() {
                    rec.effect = Some((end, statics));
                }
            }
            return Ok(false);
        }
        let due = match self.cx.place_key {
            PlaceKey::Pending { stop, .. } => self.cx.pos >= stop,
            _ => false,
        };
        if !due {
            return Ok(false);
        }
        let PlaceKey::Pending { mut key, .. } = std::mem::take(&mut self.cx.place_key) else {
            return Ok(false);
        };
        self.drain_body()?;
        // SAFETY: as above.
        let Some(statics) = (unsafe { self.statics_key() }) else {
            return Ok(false);
        };
        key.extend(statics);
        let types = self.types;
        // SAFETY: the held node's text is a string node; the key's nodes are dyads from the store.
        let (place, kept) = unsafe {
            let former = held_type::parts(self.cx.held).text;
            type_mint::find(self.rt.store, types, former, &key).map_err(ParseError::Run)?
        };
        self.cx.place_key = match kept {
            Some(kept) => PlaceKey::Found(place, kept),
            None => PlaceKey::Missed(place),
        };
        Ok(kept.is_some() && !cfg!(test))
    }

    /// The key a held `type ( … )` reached now is found by: [`PlaceKey::First`] where `type_mint`
    /// keeps no record at its place yet, and otherwise the record and the values of the reads it
    /// names. With no effect it is looked up here; with one, the build completes it once the
    /// lines with the effect have run. Stand-in for R383.
    ///
    /// # Safety
    /// `node` must be a held type node from the store; the call it was written in must be the
    /// innermost activation.
    pub(super) unsafe fn reach_key(
        &mut self,
        node: DyadPtr,
    ) -> Result<PlaceKey, crate::run::RunError> {
        let text = held_type::parts(node).text;
        let (place, record) = type_mint::find(self.rt.store, self.types, text, &[])?;
        let Some(record) = record else {
            return Ok(PlaceKey::First(place));
        };
        let items = array::items(record);
        let word = std::ptr::read_unaligned(dyad::value(items[0]) as *const u64);
        if word == 0 {
            return Ok(PlaceKey::None);
        }
        let Some(values) = self.read_key(&items[1..]) else {
            return Ok(PlaceKey::None);
        };
        let mut key = vec![KeyPart::Node(record)];
        key.extend(values);
        if word > 1 {
            return Ok(PlaceKey::Pending { stop: (word - 2) as usize, key });
        }
        let (place, kept) = type_mint::find(self.rt.store, self.types, text, &key)?;
        Ok(match kept {
            Some(kept) => PlaceKey::Found(place, kept),
            None => PlaceKey::Missed(place),
        })
    }

    /// The recording a held build that reached [`PlaceKey::First`] at `place` starts, for a type
    /// body whose first scope opens at depth `below` among `open` function frames, named `own`.
    pub(super) fn recording(place: u64, below: usize, open: usize, own: DyadPtr) -> Recording {
        Recording {
            place,
            below,
            open,
            own,
            reads: Vec::new(),
            values: Vec::new(),
            folded: HashMap::new(),
            line_effect: false,
            effect: None,
            late: false,
            unseen: false,
        }
    }

    /// What the held build that gave `built` gives once its key is settled: the mint its key
    /// found, or the build, kept at its place where the key is new. A test's build at a found mint
    /// is the type built again, whose contents must be the mint's as they were when it was kept.
    ///
    /// # Safety
    /// `built` must be the type node the held build's top body gave.
    pub(super) unsafe fn settle_key(
        &mut self,
        built: DyadPtr,
    ) -> Result<DyadPtr, crate::run::RunError> {
        #[cfg(test)]
        let contents = std::mem::take(&mut self.cx.built_contents);
        let keep_at = match self.cx.recording.take() {
            Some(rec) => self.keep_record(rec)?,
            None => match std::mem::take(&mut self.cx.place_key) {
                PlaceKey::Found(_place, kept) => {
                    #[cfg(test)]
                    if let Some(kept_contents) = self.rt.store.kept_contents.get(&_place) {
                        assert_eq!(
                            &contents, kept_contents,
                            "a held `type ( … )` built again at its key's hit differs from its mint"
                        );
                    }
                    return Ok(kept);
                }
                PlaceKey::Missed(place) => Some(place),
                PlaceKey::None | PlaceKey::First(_) | PlaceKey::Pending { .. } => None,
            },
        };
        if let Some(place) = keep_at {
            type_mint::keep(self.rt.store, self.types, place, built)?;
            #[cfg(test)]
            self.rt.store.kept_contents.insert(place, contents);
        }
        Ok(built)
    }

    /// Has `type_mint` keep what `rec` heard at its place: an `array` of a `u64`, `0` where the
    /// construction is unseen, `1` where no line has an effect and `2 + end` where the last one
    /// ends at `end`, then the reads that can change. Gives the place the first build is kept at,
    /// found by the key a later reach reads; none where the construction is unseen, the key is
    /// not known, or a record stands there already, kept by a reach this build made.
    ///
    /// # Safety
    /// `rec` must be the recording of the held build that is ending.
    unsafe fn keep_record(&mut self, rec: Recording) -> Result<Option<u64>, crate::run::RunError> {
        let types = self.types;
        let text = held_type::parts(self.cx.held).text;
        if type_mint::find(self.rt.store, types, text, &[])?.1.is_some() {
            return Ok(None);
        }
        let word = match (rec.unseen, &rec.effect) {
            (true, _) => 0,
            (false, None) => 1,
            (false, Some((end, _))) => 2 + *end as u64,
        };
        let u64_ty = types.numtypes[NumType::U64 as usize];
        let mut items = vec![self.rt.store.alloc_blob(u64_ty, &word.to_ne_bytes())];
        if !rec.unseen {
            items.extend_from_slice(&rec.reads);
        }
        let record = array::build(self.rt.store, types.array_, &items);
        type_mint::keep(self.rt.store, types, rec.place, record)?;
        if rec.unseen || rec.late {
            return Ok(None);
        }
        let mut key = vec![KeyPart::Node(record)];
        key.extend(rec.values);
        match rec.effect {
            Some((_, Some(statics))) => key.extend(statics),
            Some((_, None)) => return Ok(None),
            None => {}
        }
        let (place, kept) = type_mint::find(self.rt.store, types, text, &key)?;
        Ok(kept.is_none().then_some(place))
    }
}
