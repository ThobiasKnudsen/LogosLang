// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! What code reads from outside it, and whether that can change ([`outer_read`], [`can_change`]),
//! asked for three things. A held `type ( … )`'s key in `type_mint` (›Every type is minted by its contents
//! through `type_mint`; the name that holds a `type ( … )` gives it its identity‹ [[R383]]): each
//! build records the reads in its construction that can change, kept at its place, and a reach
//! finds a mint by a record whose reads hold its values and by what its lines with an effect built.
//! Whether a function gives the same value whenever it runs ([`same_whenever_run`]), so that a node
//! over literals may run while the program is read. And whether a line a `parse` places may keep
//! what a node over the parse's own values gives now ([`crate::identities::frozen`]).

use std::collections::HashMap;

use super::*;
use crate::binding::Frame;
use crate::dyad;
use crate::identities::drop_model::{teardown_of_type, Teardown};
use crate::identities::read::{place_layout, Read};
use crate::identities::type_mint::{self, KeyPart};
use crate::identities::{array, gate, held_type, hole, is_type_value, meta, NumType};

/// What a held `type ( … )` reached again asks of its top body's build; stand-in for R383.
#[derive(Debug, Default)]
pub(super) enum PlaceKey {
    /// No record kept at its place matches: built whole.
    #[default]
    None,
    /// Once the lines that end at or before byte `stop` of the text have run, what they built
    /// joins `key`, which may then find the mint; where it does not, the build goes on whole.
    Pending { stop: usize, key: Vec<KeyPart> },
    /// The mint kept for the key at this place, so the rest of the body is not built.
    Found(u64, DyadPtr),
}

/// What a name declared outside some code is to the code that reads it.
enum OuterRead {
    /// A read that can give another value at another time.
    Changes,
    /// What the parser knows: a value that cannot change and holds no address, or a word or a type
    /// that does nothing it does not hear.
    Known,
    /// A function, whose body is asked in turn.
    Calls(DyadPtr),
    /// Anything else.
    Unseen,
}

/// What the store keeps of [`same_whenever_run`] for a function, and for a name a body
/// reads once it is the first: the list of a function holds its callees' names too.
#[derive(Clone, Copy)]
pub(crate) enum SameRun {
    /// Nothing a call of it, or a read of the name, reads or does can change.
    Same,
    /// What stands against that, a binding its body reads or a function it calls, perhaps itself:
    /// the answer holds while that does.
    Not(DyadPtr),
    /// Being asked, its place among the functions asked with it.
    Asked(usize),
}

#[cfg(test)]
thread_local! {
    /// How many outer names [`same_whenever_run`] asked of on this thread.
    pub(crate) static SAME_RUN_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// What a build of a held `type ( … )` hears of its construction while the parser reads it: the
/// code that runs when the type is constructed, but no body of a `fn` written in it, which runs
/// later and is heard only through a call of it.
pub(super) struct Recording {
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
    /// Where the last line with an effect ends, with the key of what the body had built by then;
    /// `None` in it where a value it holds has no key.
    effect: Option<(usize, Option<Vec<KeyPart>>)>,
    /// A read was first heard after a line with an effect ran, so its value then may not be the
    /// one the reach began with.
    late: bool,
    /// The construction declares a writable `static`, so the type is new at every reach.
    writable: bool,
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
    /// function the construction calls: a read where it can change, a function folded in, or
    /// unseen. True where it has an effect.
    ///
    /// # Safety
    /// `binding` must be a binding dyad from the store, its place readable by the innermost call.
    unsafe fn outer(&mut self, p: &Parser, binding: DyadPtr, built: bool) -> bool {
        match outer_read(p.types, binding, built) {
            OuterRead::Known => {}
            OuterRead::Calls(f) => return self.fold(p, f),
            OuterRead::Unseen => self.unseen = true,
            OuterRead::Changes if self.reads.contains(&binding) => {}
            OuterRead::Changes => match p.read_value_key(binding) {
                Some(part) => {
                    self.reads.push(binding);
                    self.values.push(part);
                    self.late |= self.effect.is_some();
                }
                None => self.unseen = true,
            },
        }
        false
    }

    /// A call of the function `f`: the outer names its body reads and the writable `static`s it
    /// declares are the construction's, each read as [`Self::outer`] reads one in a body it
    /// calls, and its effect is the line's.
    ///
    /// # Safety
    /// `f` must be a `fn` node from the store.
    unsafe fn fold(&mut self, p: &Parser, f: DyadPtr) -> bool {
        let bits = if p.is_unfinished(f) { EFFECT_UNSEEN } else { call_effect(f) };
        if bits & EFFECT_UNSEEN != 0 {
            self.unseen = true;
            return false;
        }
        if let Some(&effect) = self.folded.get(&f) {
            return effect;
        }
        self.folded.insert(f, false);
        let mut effect = bits & EFFECT_RUNS != 0;
        for &binding in fn_outer(f).iter().chain(fn_statics(f)) {
            if !self.inside(p, binding) {
                effect |= self.outer(p, binding, false);
            }
        }
        self.folded.insert(f, effect);
        effect
    }
}

/// The [`fn_effect`] bits of a call of `f`, unseen while `f` has no code: its other slots are
/// filled when its body has been read.
///
/// # Safety
/// `f` must be a `fn` node from the store.
unsafe fn call_effect(f: DyadPtr) -> u64 {
    if fn_built(f) {
        fn_effect(f)
    } else {
        EFFECT_UNSEEN
    }
}

/// The words [`known`] knows: those that build from what they are given alone, the machine
/// instructions and the operations a carried file writes, with their native versions, among them,
/// `macro` and `inline`, whose operands the construction reads as its own lines, `print`, `alloc`,
/// `=`, `@` and `&`, whose effect or place the parser reports where it reads them, and `error.X`,
/// `abort` and `try`, which end the run that reaches them or give what they are given.
fn known_word(t: &Core, id: DyadPtr) -> bool {
    t.instructions.contains(id)
        || t.written.get().iter().any(|both| id == both.written || id == both.native)
        || [
            t.open_,
            t.close_,
            t.open_sq_,
            t.close_sq_,
            t.open_curly_,
            t.close_curly_,
            t.sep_,
            t.declare_,
            t.dot_,
            t.unknown,
            t.arrow_,
            t.fn_type,
            t.extern_,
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
            t.macro_,
            t.inline.inline,
            t.print.print,
            t.alloc_,
            t.assign,
            t.at_,
            t.amp_,
            t.error.get().error,
            t.abort.abort,
            t.try_.try_,
        ]
        .contains(&id)
}

/// Whether the type `id` has a `parse` or a `run` written in Logos.
///
/// # Safety
/// `id` must be a type node from the store.
unsafe fn written_code(id: DyadPtr) -> bool {
    meta::is_record_type(id)
        && (!meta::written_parse_of(id).is_null() || !meta::run_body_of(id).is_null())
}

/// Whether a call of the function `f` gives the same value whenever it runs and does nothing a
/// caller sees, so it may run while the program is read (›The pass runs only as far as it
/// must, in order, and never twice‹ [[R288]]): neither it nor a function it calls has an
/// effect, is unseen, or reads what can change. Each function's answer is kept, so a later
/// question asks it again only once what stood against it no longer does.
///
/// # Safety
/// `f` must be a `fn` node from the store.
pub(crate) unsafe fn same_whenever_run(store: &mut Store, types: &Core, f: DyadPtr) -> bool {
    // The functions asked and not answered: each is on `path`, or calls back one that is, and
    // so shares its answer. `path` holds the place of each in `asked`, the lowest place it
    // reaches, and the names left to ask of.
    let mut asked: Vec<DyadPtr> = Vec::new();
    let mut path = Vec::new();
    let mut next = f;
    let against = 'ask: loop {
        match store.same_run.get(&next).copied() {
            Some(SameRun::Same) => {}
            Some(SameRun::Asked(place)) => {
                let (_, lowest, _) = path.last_mut().expect("a function asked is on the path");
                *lowest = place.min(*lowest);
            }
            Some(SameRun::Not(against)) if stands_against(types, against) => break Some(against),
            _ => {
                let place = asked.len();
                store.same_run.insert(next, SameRun::Asked(place));
                asked.push(next);
                if call_effect(next) != 0 {
                    break Some(next);
                }
                path.push((place, place, fn_outer(next).iter().chain(fn_statics(next))));
            }
        }
        next = loop {
            let Some((place, lowest, names)) = path.last_mut() else {
                break 'ask None;
            };
            if let Some(&binding) = names.next() {
                if same_kept(store, binding) {
                    continue;
                }
                #[cfg(test)]
                SAME_RUN_READS.with(|n| n.set(n.get() + 1));
                match outer_read(types, binding, false) {
                    OuterRead::Known => {}
                    OuterRead::Calls(g) if same_kept(store, g) => {}
                    OuterRead::Calls(g) => break g,
                    OuterRead::Changes | OuterRead::Unseen => break 'ask Some(binding),
                }
                store.same_run.insert(binding, SameRun::Same);
                continue;
            }
            let (place, lowest) = (*place, *lowest);
            path.pop();
            if lowest == place {
                for g in asked.drain(place..) {
                    store.same_run.insert(g, SameRun::Same);
                }
            } else if let Some((_, under, _)) = path.last_mut() {
                *under = lowest.min(*under);
            }
        };
    };
    if let Some(against) = against {
        for g in asked {
            store.same_run.insert(g, SameRun::Not(against));
        }
    }
    against.is_none()
}

/// Whether no name the body of `f` reads outside it can change, itself or through a function it
/// calls, whose names its list holds too. What `type_mint` keeps counts as such: one key finds one
/// mint, whenever it is asked for (›Every type is minted by its contents through `type_mint`; the
/// name that holds a `type ( … )` gives it its identity‹ [[R383]]).
///
/// # Safety
/// `f` must be a `fn` node from the store.
pub(super) unsafe fn reads_what_stays(types: &Core, f: DyadPtr) -> bool {
    let mint = types.type_mint.get();
    // SAFETY: `type_mint` is a type, once read.
    let keeper = mint.is_read().then(|| unsafe { meta::body_of(mint.identity) });
    // SAFETY: a function's lists hold binding dyads from the store.
    fn_outer(f).iter().chain(fn_statics(f)).all(|&name| unsafe {
        !can_change(types, name) || keeper == Some(Binding::read(name).scope)
    })
}

/// Whether the function or the name `asked` is kept as [`SameRun::Same`].
fn same_kept(store: &Store, asked: DyadPtr) -> bool {
    matches!(store.same_run.get(&asked), Some(SameRun::Same))
}

/// Whether `against`, which a [`SameRun::Not`] names, still has an effect, is unseen or can
/// change: a body is read to its end, and a name is written, after a function is asked.
///
/// # Safety
/// `against` must be a `fn` node or a binding dyad from the store.
unsafe fn stands_against(types: &Core, against: DyadPtr) -> bool {
    if meta::is_function(against) {
        return call_effect(against) != 0;
    }
    matches!(outer_read(types, against, false), OuterRead::Changes | OuterRead::Unseen)
}

/// What `binding`, declared outside the code that reads it, is to that code: a held type's
/// construction (`built`), or the body of a function called.
///
/// # Safety
/// `binding` must be a binding dyad from the store.
unsafe fn outer_read(types: &Core, binding: DyadPtr, built: bool) -> OuterRead {
    if can_change(types, binding) {
        return OuterRead::Changes;
    }
    let known = if types.is_storage(binding) {
        holds_no_address(types, types.type_of(binding))
    } else {
        let held = types.through(binding);
        if meta::is_function(held) {
            return OuterRead::Calls(held);
        }
        known(types, held, built)
    };
    if known {
        OuterRead::Known
    } else {
        OuterRead::Unseen
    }
}

/// Whether the parser knows what `id`, held by a name that cannot change, does where it is
/// read: a value with no address, a word [`known_word`] names, or a type whose values run no
/// code written in Logos there. In the body of a function called (`!built`), a type with a
/// `parse` or a `run` written in Logos is known too: the `parse` ran when the body was read,
/// and the `run` is a call the function's slots hold.
///
/// # Safety
/// `id` must be null or a dyad from the store.
unsafe fn known(types: &Core, id: DyadPtr, built: bool) -> bool {
    if id.is_null() {
        return false;
    }
    if !is_type_value(types, id) {
        return holds_no_address(types, dyad::ty(id));
    }
    if gate::is_word(types, id) || known_word(types, id) {
        return true;
    }
    if !matches!(teardown_of_type(types, id), Teardown::Nothing | Teardown::Dyad) {
        return false;
    }
    if written_code(id) {
        return !built;
    }
    id == types.void_ || place_layout(types, id).is_some()
}

/// Whether a read of `binding` from outside the code that declares it can give another value at
/// another time: a parameter, local or loop variable of an enclosing body, a `mut` name, or one
/// not yet written.
///
/// # Safety
/// `binding` must be a binding dyad from the store.
pub(crate) unsafe fn can_change(types: &Core, binding: DyadPtr) -> bool {
    let fields = Binding::read(binding);
    fields.unread
        || fields.unmade
        || gate::name_has(types, binding, types.mut_)
        || matches!(fields.storage(types), Some(Frame::Call(_)))
}

/// Whether a place of type `ty` holds no address, so a name that cannot change holds a value
/// that cannot change: a number, a type, a text, or a record of such. Bytes no field declares, as
/// a map's, may be an address.
///
/// # Safety
/// `ty` must be null or a type node from the store.
pub(crate) unsafe fn holds_no_address(types: &Core, ty: DyadPtr) -> bool {
    match place_layout(types, ty) {
        Some((Read::Scalar(_) | Read::Rational, _)) => true,
        Some((Read::Container(t), _)) => t == types.type_ || t == types.string_,
        Some((Read::Aggregate, width)) => {
            let fields = array::items(meta::record_fields_of(ty));
            (width == 0 || !fields.is_empty())
                && fields.iter().all(|&field| holds_no_address(types, hole::type_in(field)))
        }
        _ => false,
    }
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
        if !meta::is_function(callee) {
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

    /// The construction declares the `static` member `binding`.
    ///
    /// # Safety
    /// `binding` must be a binding dyad from the store.
    pub(super) unsafe fn hear_static(&mut self, binding: DyadPtr) {
        let types = self.types;
        // SAFETY: as this function's.
        let writable = unsafe { gate::name_has(types, binding, types.mut_) };
        self.hear(|_, rec| rec.writable |= writable);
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

    /// The key part of the value `binding` holds now: a number by its bits, a type or a function by
    /// its address; `None` for any other value. Stand-in for R383.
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
            let node = is_type_value(types, held) || meta::is_function(held);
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
            let code = meta::is_function(node)
                || is_type_value(types, node)
                    && (written_code(node)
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

    /// What the open type body has built so far, read as its contents are; `None` where a value
    /// in it has no key.
    ///
    /// # Safety
    /// `fields` must be the fields the open definition has built so far and `bindings` their
    /// names; its statics must be binding dyads of the body being built.
    unsafe fn built_key(&self, fields: &[DyadPtr], bindings: &[DyadPtr]) -> Option<Vec<KeyPart>> {
        let contents = self.contents(self.cx.definitions.last()?, fields, bindings);
        contents.exact.then_some(contents.key)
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

    /// At a line boundary of a held build's top body, over the `fields` and their `bindings` it
    /// has built. Where the line that ends here has an effect, the lines read so far run and what
    /// they built is noted with where the line ends. Where the reach's key waits for a record's
    /// last line with an effect, past it what the lines built completes the key: true where it
    /// finds a mint and the build stops there, as it does outside a test, which builds the rest to
    /// compare it with the mint.
    pub(super) fn place_check(
        &mut self,
        fields: &[DyadPtr],
        bindings: &[DyadPtr],
    ) -> Result<bool, ParseError> {
        if self.cx.definitions.len() != 1 {
            return Ok(false);
        }
        let effect = self
            .cx
            .recording
            .as_mut()
            .is_some_and(|rec| std::mem::take(&mut rec.line_effect) && !rec.unseen);
        if effect {
            self.drain_body()?;
            // SAFETY: the open definition is the held body being built, over these fields.
            let built = unsafe { self.built_key(fields, bindings) };
            let end = self.cx.pos;
            if let Some(rec) = self.cx.recording.as_mut() {
                rec.effect = Some((end, built));
            }
        }
        let due =
            matches!(self.cx.place_key, PlaceKey::Pending { stop, .. } if self.cx.pos >= stop);
        if !due {
            return Ok(false);
        }
        let PlaceKey::Pending { mut key, .. } = std::mem::take(&mut self.cx.place_key) else {
            return Ok(false);
        };
        self.drain_body()?;
        // SAFETY: as above.
        let Some(built) = (unsafe { self.built_key(fields, bindings) }) else {
            return Ok(false);
        };
        key.extend(built);
        let types = self.types;
        // SAFETY: the held node's text is a string node; the key's nodes are dyads from the store.
        let (place, kept) = unsafe {
            let former = held_type::parts(self.cx.held).text;
            type_mint::find(self.rt.store, types, former, &key).map_err(ParseError::Run)?
        };
        let Some(kept) = kept else {
            return Ok(false);
        };
        self.cx.place_key = PlaceKey::Found(place, kept);
        Ok(!cfg!(test))
    }

    /// The key a held `type ( … )` reached now is found by: a record kept at its place whose reads
    /// hold now the values a kept build heard in them. With no effect in it that finds the mint
    /// here; with one, the build completes the key once the record's lines with the effect have
    /// run. [`PlaceKey::None`] where no record matches. Stand-in for R383.
    ///
    /// # Safety
    /// `node` must be a held type node from the store; the call it was written in must be the
    /// innermost activation.
    pub(super) unsafe fn reach_key(
        &mut self,
        node: DyadPtr,
    ) -> Result<PlaceKey, crate::run::RunError> {
        let text = held_type::parts(node).text;
        let mut index = 0;
        while let (_, Some(record)) =
            type_mint::find(self.rt.store, self.types, text, &[KeyPart::Word(index)])?
        {
            index += 1;
            let items = array::items(record);
            let Some(values) = self.read_key(&items[1..]) else {
                continue;
            };
            let mut key = vec![KeyPart::Node(record)];
            key.extend(values);
            let (place, kept) = type_mint::find(self.rt.store, self.types, text, &key)?;
            let Some(kept) = kept else {
                continue;
            };
            let word = record_word(record);
            return Ok(if word > 1 {
                PlaceKey::Pending { stop: (word - 2) as usize, key }
            } else {
                PlaceKey::Found(place, kept)
            });
        }
        Ok(PlaceKey::None)
    }

    /// The recording a held build starts, for a type body whose first scope opens at depth
    /// `below` among `open` function frames, named `own`.
    pub(super) fn recording(below: usize, open: usize, own: DyadPtr) -> Recording {
        Recording {
            below,
            open,
            own,
            reads: Vec::new(),
            values: Vec::new(),
            folded: HashMap::new(),
            line_effect: false,
            effect: None,
            late: false,
            writable: false,
            unseen: false,
        }
    }

    /// What the held build that gave `built` gives once its key is settled: the mint its key
    /// found, or the build, kept by what it heard where that is new. A test's build at a found mint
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
        let recording = self.cx.recording.take();
        let (place, kept) = match std::mem::take(&mut self.cx.place_key) {
            PlaceKey::Found(place, kept) => (place, Some(kept)),
            PlaceKey::None | PlaceKey::Pending { .. } => {
                let Some(rec) = recording else {
                    return Ok(built);
                };
                let Some(found) = self.keep_record(rec)? else {
                    return Ok(built);
                };
                found
            }
        };
        if let Some(kept) = kept {
            #[cfg(test)]
            if let Some(kept_contents) = self.rt.store.kept_contents.get(&place) {
                assert_eq!(
                    &contents, kept_contents,
                    "a held `type ( … )` built again at its key's hit differs from its mint"
                );
            }
            return Ok(kept);
        }
        type_mint::keep(self.rt.store, self.types, place, built)?;
        #[cfg(test)]
        self.rt.store.kept_contents.insert(place, contents);
        Ok(built)
    }

    /// Has `type_mint` keep what `rec` heard, and gives the place its build is found at by that,
    /// with the mint kept there already, if any; none where the type is new at every reach: its
    /// construction is unseen, a read was first heard after an effect, a value has no key, or it
    /// declares a writable `static`. With an effect, the record is kept at the reads' values too,
    /// so a reach that finds it there runs the lines with the effect to complete the key.
    ///
    /// # Safety
    /// `rec` must be the recording of the held build that is ending.
    unsafe fn keep_record(
        &mut self,
        rec: Recording,
    ) -> Result<Option<(u64, Option<DyadPtr>)>, crate::run::RunError> {
        if rec.unseen || rec.late || rec.writable {
            return Ok(None);
        }
        let (word, built) = match rec.effect {
            None => (1, None),
            Some((end, Some(built))) => (2 + end as u64, Some(built)),
            Some((_, None)) => return Ok(None),
        };
        let types = self.types;
        let text = held_type::parts(self.cx.held).text;
        let record = self.record_at(text, word, &rec.reads)?;
        let mut key = vec![KeyPart::Node(record)];
        key.extend(rec.values);
        if let Some(built) = built {
            let (place, marked) = type_mint::find(self.rt.store, types, text, &key)?;
            if marked.is_none() {
                type_mint::keep(self.rt.store, types, place, record)?;
            }
            key.extend(built);
        }
        type_mint::find(self.rt.store, types, text, &key).map(Some)
    }

    /// The record of `word` and `reads` at the place of the held text `text`, kept now where none
    /// is: an `array` of a `u64`, `1` where no line has an effect and `2 + end` where the last one
    /// ends at `end`, then the reads that can change in the order they were first heard. The
    /// `n`th record kept there is kept under the word `n`.
    ///
    /// # Safety
    /// `text` must be a held type node's text; each of `reads` a binding dyad from the store.
    unsafe fn record_at(
        &mut self,
        text: DyadPtr,
        word: u64,
        reads: &[DyadPtr],
    ) -> Result<DyadPtr, crate::run::RunError> {
        let types = self.types;
        let mut index = 0;
        loop {
            let (place, kept) =
                type_mint::find(self.rt.store, types, text, &[KeyPart::Word(index)])?;
            let Some(record) = kept else {
                let u64_ty = types.numtypes[NumType::U64 as usize];
                let mut items = vec![self.rt.store.alloc_blob(u64_ty, &word.to_ne_bytes())];
                items.extend_from_slice(reads);
                let record = array::build(self.rt.store, types.array_, &items);
                type_mint::keep(self.rt.store, types, place, record)?;
                return Ok(record);
            };
            if record_word(record) == word && array::items(record)[1..] == *reads {
                return Ok(record);
            }
            index += 1;
        }
    }
}

/// The word a record kept by [`Parser::record_at`] starts with.
///
/// # Safety
/// `record` must be such a record.
unsafe fn record_word(record: DyadPtr) -> u64 {
    std::ptr::read_unaligned(dyad::value(array::items(record)[0]) as *const u64)
}
