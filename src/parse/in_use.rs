// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! A call that works on a value lying in memory another value owns, as an element of a `vec`
//! does, and that may end that memory while it runs (›An element of a `vec` or an `array` is
//! written where it lies‹ [[R239]]). What a function may end is one of its facts.

use super::facts::Fact;
use super::*;
use crate::dyad;
use crate::identities::drop_model;
use crate::identities::read::{holders, Holder, Holders};
use std::rc::Rc;

/// The memory a function may end: what a place of the type `ty` owns, which it frees or
/// writes over, reached from the name `root`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Moves {
    /// An outer name, or a parameter of the function; null where a pointer leads there.
    pub(super) root: DyadPtr,
    pub(super) ty: DyadPtr,
}

impl Moves {
    /// Any memory: what a function does that is known only when it runs.
    pub(super) const UNKNOWN: Moves =
        Moves { root: std::ptr::null_mut(), ty: std::ptr::null_mut() };

    /// Any memory: what the end of a `dyad` does, by the type of what it holds at run.
    pub(super) fn of_dyad(types: &Core) -> Moves {
        Moves { root: std::ptr::null_mut(), ty: types.dyad_ }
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

/// A call of a member on a value that lies in memory another value owns, or a write into one.
pub(super) struct InUse<'a> {
    /// What the call hands on, the value it works on first, and what holds that one.
    args: Rc<[DyadPtr]>,
    holders: Rc<Holders>,
    /// Whether nothing says what holds that value, so whatever owns memory may.
    anywhere: bool,
    /// The function that may end the memory, as the call spells it, and whether the call hands it
    /// to the member rather than calls it.
    function: String,
    handed: bool,
    /// Whether that function gives a value.
    gives: bool,
    /// The member called; empty for a write.
    member: String,
    /// Each place on the path to the value as written, the name first; empty where the path is
    /// written another way.
    places: Vec<String>,
    spot: bodies::Spot<'a>,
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

/// Whether a value of the type `ty` owns, at any depth, a place of one of the types `within`.
///
/// # Safety
/// `ty` must be null or a type node from the store.
unsafe fn reaches(types: &Core, ty: DyadPtr, within: &[Holder]) -> bool {
    use crate::identities::{array, gate, hole, meta, numtype};
    let (mut todo, mut seen) = (vec![ty], HashSet::new());
    while let Some(ty) = todo.pop() {
        let ty = gate::under(ty);
        if ty.is_null() || !seen.insert(ty) {
            continue;
        }
        if within.iter().any(|held| held.ty == ty) {
            return true;
        }
        if numtype::is_pointer_type(ty) {
            if !meta::destructor_of(ty).is_null() {
                todo.push(numtype::pointee_of(ty));
            }
        } else if drop_model::teardown_of_type(types, ty) != drop_model::Teardown::Nothing
            && meta::is_record_type(ty)
        {
            let fields = array::items(meta::record_fields_of(ty)).iter();
            todo.extend(fields.map(|&field| hole::type_in(field)));
        }
    }
    false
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

/// The path that starts `text` and that the call of `member` ends, after each of its places: a
/// name, then each `.f` and `[…]`; `None` where one is written another way.
fn places_written(text: &str, member: &str) -> Option<Vec<String>> {
    let word = |from: usize| {
        let rest = &text[from..];
        let letter = |c: char| c.is_alphanumeric() || c == '_';
        from + rest.find(|c| !letter(c)).unwrap_or(rest.len())
    };
    let mut ends = vec![Some(word(0)).filter(|&end| end > 0)?];
    loop {
        let from = *ends.last()?;
        let end = match text[from..].chars().next()? {
            '.' => {
                let end = word(from + 1);
                if text[end..].starts_with('(') {
                    let called = &text[from + 1..end] == member;
                    return called
                        .then(|| ends.into_iter().map(|end| text[..end].to_string()).collect());
                }
                end
            }
            '[' => {
                let mut depth = 0;
                let closer = text[from..].char_indices().find(|&(_, c)| {
                    depth += i32::from(c == '[') - i32::from(c == ']');
                    depth == 0
                })?;
                from + closer.0 + 1
            }
            _ => return None,
        };
        ends.push(end);
    }
}

impl<'a> Parser<'a> {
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

    /// The memory `f` may end, as far as known.
    ///
    /// # Safety
    /// `f` must be null or a resolved dyad from the store.
    pub(super) unsafe fn moves_of(&self, f: DyadPtr) -> Vec<Moves> {
        match self.unfinished.moves(f) {
            Some(moves) => moves.to_vec(),
            None => fn_moves(f),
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
        match crate::identities::dyad_place::quoted(self.types, node) {
            Some(node) => holders(&mut self.rt.store.ends, self.types, node),
            None => Holders::default(),
        }
    }

    /// The code being read ends what `place` owns, by a `free` or a write over it.
    ///
    /// # Safety
    /// `place` must be a reduced dyad from the store.
    pub(crate) unsafe fn note_memory_ended(&mut self, place: DyadPtr) {
        self.note_ended_in(place, crate::identities::read::output_type(self.types, place));
    }

    /// [`Self::note_memory_ended`] of the place of type `ty` that is `within` or reached from it.
    ///
    /// # Safety
    /// `within` must be a reduced dyad from the store, and `ty` null or a type node.
    pub(super) unsafe fn note_ended_in(&mut self, within: DyadPtr, ty: DyadPtr) {
        if self.hearing().is_none() {
            return;
        }
        let ty = crate::identities::gate::under(ty);
        let roots = self.holders_of(within).roots;
        self.note_facts(roots.into_iter().map(|root| Fact::Moves(Moves { root, ty })));
        self.note_end(drop_model::teardown_of_type(self.types, ty));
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
                    self.note_fact(Fact::Moves(Moves::of_dyad(self.types)));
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
        if self.hearing().is_none() {
            return;
        }
        for leaf in self.functions_in(value) {
            if crate::identities::meta::is_function(leaf) {
                self.note_call_moves(leaf, Hands::Unknown);
            } else if !self.is_own_function_place(leaf) {
                self.note_fact(Fact::Moves(Moves::UNKNOWN));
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

    /// The call of the member `f`, spelled `name`, on the value `args` starts with, whose path is
    /// written at `at`, is refused where `f`, or a function the call hands it, may end the memory
    /// that value lies in.
    ///
    /// # Errors
    /// The first of them that may, as far as known.
    ///
    /// # Safety
    /// `f` must be a function that takes a value, and `args` reduced dyads, from the store.
    pub(super) unsafe fn refuse_ended_under(
        &mut self,
        f: DyadPtr,
        name: &str,
        at: usize,
        args: &[DyadPtr],
    ) -> Result<(), ParseError> {
        use crate::identities::{array, fn_mod, hole, meta};
        let types = self.types;
        // A function that uses no field of its value works on none.
        if fn_receiver(f) == 0 && !self.is_unfinished(f) {
            return Ok(());
        }
        let input = *(dyad::value(f) as *const DyadPtr).add(FN_INPUT);
        let params = array::items(meta::record_fields_of(input));
        let mut asked = vec![(f, name.to_string(), false)];
        for (&param, &arg) in params.iter().zip(args).skip(1) {
            if fn_mod::signature_under(types, hole::type_in(param)).is_none() {
                continue;
            }
            for leaf in self.functions_in(arg) {
                let named = dyad::ty(arg) == types.binding_;
                let spelled = if named { Binding::spelling(arg) } else { String::new() };
                asked.push((leaf, spelled, true));
            }
        }
        let quiet = asked.len() == 1
            && !self.is_unfinished(f)
            && fn_moves(f).iter().all(|m| parameter_of(f, m.root) == Some(0));
        if quiet {
            return Ok(());
        }
        let holders = Rc::new(self.holders_of(args[0]));
        if holders.within.is_empty() || holders.roots.is_empty() {
            return Ok(());
        }
        // A map's own `set` finds the map again after each `free` it runs.
        if crate::identities::hashmap::value_of_set(types, f).is_some()
            && self.is_found_again(args[0], &holders)
        {
            return Ok(());
        }
        let places = places_written(path_around(self.cx.source, at), name).unwrap_or_default();
        let args: Rc<[DyadPtr]> = args.into();
        for (g, function, handed) in asked {
            let in_use = Rc::new(InUse {
                args: args.clone(),
                holders: holders.clone(),
                anywhere: false,
                function,
                handed,
                gives: fn_mod::call_parts(types, g).is_none_or(|(_, out)| out != types.void_),
                member: name.to_string(),
                places: places.clone(),
                spot: self.spot(at),
            });
            let known = match meta::is_function(g) {
                true => self.moves_of(g),
                false => vec![Moves::UNKNOWN],
            };
            if let Some(error) = self.ends_in_use(g, &in_use, &known) {
                return Err(self.fail_at(at, error));
            }
            self.unfinished.refuse_moves(g, in_use);
        }
        Ok(())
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
        let mut ends = std::mem::take(&mut self.rt.store.ends);
        let kept = read::addresses_kept(&mut ends, types, place, |f| self.shows(f));
        self.rt.store.ends = ends;
        let kept = kept.unwrap_or_default();
        if kept.is_empty() {
            return Ok(());
        }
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
        for pointer in kept {
            let holders = read::may_hold(&mut self.rt.store.ends, types, pointer);
            let anywhere = holders.is_none();
            let holders = Rc::new(holders.unwrap_or_default());
            if !anywhere && (holders.within.is_empty() || holders.roots.is_empty()) {
                continue;
            }
            let in_use = Rc::new(InUse {
                args: Rc::new([]),
                holders,
                anywhere,
                function: String::new(),
                handed: false,
                gives: false,
                member: String::new(),
                places: Vec::new(),
                spot: self.spot(at),
            });
            for (free, moves) in &ending {
                if let Some(error) = self.ends_in_use(*free, &in_use, moves) {
                    return Err(self.fail_at(at, error));
                }
                // One that calls a function still being read may come to.
                self.unfinished.refuse_moves(*free, in_use.clone());
            }
        }
        Ok(())
    }

    /// The first use of `f` that is refused now that it may do `moves`, where there is one.
    pub(super) fn refused_in_use(
        &mut self,
        f: DyadPtr,
        uses: &[Rc<InUse<'a>>],
        moves: &[Moves],
    ) -> Option<(bodies::Spot<'a>, ParseError)> {
        uses.iter().find_map(|in_use| {
            // SAFETY: `f` is a function the uses were kept for, their arguments its call's.
            let error = unsafe { self.ends_in_use(f, in_use, moves) }?;
            Some((in_use.spot.clone(), error))
        })
    }

    /// How `f`, which may do `moves`, ends the memory the value of `in_use` lies in; `None` where it
    /// does not.
    ///
    /// # Safety
    /// `f` must be a dyad from the store, the function `in_use` calls or hands on.
    unsafe fn ends_in_use(
        &mut self,
        f: DyadPtr,
        in_use: &InUse<'a>,
        moves: &[Moves],
    ) -> Option<ParseError> {
        let of_dyad = Moves::of_dyad(self.types);
        let mut ended = None;
        for &moves in moves.iter().filter(|&&moves| moves != Moves::UNKNOWN && moves != of_dyad) {
            // The end of what lies furthest out ends all it holds.
            ended = ended.max(self.ends_holder(f, in_use, moves));
        }
        let ended = match ended {
            Some(k) => Ok(k),
            None if moves.contains(&Moves::UNKNOWN) => Err(Ends::Unknown),
            None if moves.contains(&of_dyad) => Err(Ends::Dyad),
            None if in_use.anywhere && moves.iter().any(|&moves| self.ends_owner(f, moves)) => {
                Err(Ends::Grows)
            }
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

    /// Which of the holders of `in_use` `f` ends by `moves`, as a place in `Holders::within`, one
    /// past the last for one further out than the path is known.
    ///
    /// # Safety
    /// As [`Self::ends_in_use`].
    unsafe fn ends_holder(
        &mut self,
        f: DyadPtr,
        in_use: &InUse<'a>,
        moves: Moves,
    ) -> Option<usize> {
        let types = self.types;
        let roots = match parameter_of(f, moves.root) {
            None => vec![moves.root],
            Some(_) if in_use.handed => vec![std::ptr::null_mut()],
            // What the value itself owns lies no further out than it.
            Some(0) => return None,
            Some(i) => self.holders_of(*in_use.args.get(i)?).roots,
        };
        let any = |root: DyadPtr| crate::identities::read::stands_for_any(types, root);
        let Holders { within, roots: held_by, .. } = &*in_use.holders;
        let open = held_by.iter().any(|&root| any(root));
        if !open && !roots.iter().any(|&root| any(root) || held_by.contains(&root)) {
            return None;
        }
        let at = within.iter().position(|held| held.ty == moves.ty);
        at.or_else(|| (open && reaches(types, moves.ty, within)).then_some(within.len()))
    }
}

impl InUse<'_> {
    /// The call refused, where `ended`, a place in `Holders::within` or one past the last, is what
    /// its function ends, or else why that is not known.
    fn refused(&self, ended: Result<usize, Ends>) -> ParseError {
        // SAFETY: a holder's type is a type node from the store.
        let is_block = |ty: DyadPtr| unsafe { crate::identities::numtype::is_pointer_type(ty) };
        let Holders { within, written, kept_pointer, .. } = &*self.holders;
        // The owner of a block is the place written around the pointer to it.
        let grown =
            |held: &Holder| is_block(held.ty) && written.get(held.further_in) != Some(&held.ty);
        let (does, held) = match ended.map(|k| within.get(k)) {
            Err(why) => (why, within.iter().find(|held| grown(held))),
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
            function: self.function.clone(),
            handed: self.handed,
            gives: self.gives,
            kept_pointer: match ended {
                Err(_) => *kept_pointer,
                Ok(_) => held.map_or(*kept_pointer, |held| held.kept_pointer),
            },
            member: self.member.clone(),
            place,
            value: self.places.last().cloned(),
        }))
    }
}
