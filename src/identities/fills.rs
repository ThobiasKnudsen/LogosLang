// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! Which fields of a place still wait for a write (›A value of several fields is filled one field
//! at a time‹ [[R105]]). One rule, [`Fill::after`], says what a write fills, whether a line writes
//! a field or a default does: every field that lies completely inside the bytes written.

use std::collections::HashMap;

use super::binding::Binding;
use super::start::{self, First, Held, Part, Start};
use super::{array, by_copy, hole, instance, meta, this, union};
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::store::Store;
use crate::Core;

/// What waits for a write in a place. A name's `unwritten`, and each array in it, holds this as a
/// word per field of the place's type, in the order of its lines: null for [`Waits::Nothing`], the
/// field's hole for [`Waits::All`], and an `array` of the same form for [`Waits::Part`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Waits {
    Nothing,
    All,
    Part(DyadPtr),
}

impl Waits {
    /// # Safety
    /// `word` must be a name's `unwritten` or a word of an array it holds.
    pub(crate) unsafe fn read(types: &Core, word: DyadPtr) -> Waits {
        if word.is_null() {
            Waits::Nothing
        } else if dyad::ty(word) == types.array_ {
            Waits::Part(word)
        } else {
            Waits::All
        }
    }

    fn word(self, hole: DyadPtr) -> DyadPtr {
        match self {
            Waits::Nothing => std::ptr::null_mut(),
            Waits::All => hole,
            Waits::Part(fields) => fields,
        }
    }

    /// The `unwritten` of a name whose place is of type `t`: null where nothing waits, and where
    /// the place has no fields to wait each by itself.
    ///
    /// # Safety
    /// `t` must be a type node from the store.
    pub(crate) unsafe fn unwritten(self, t: DyadPtr) -> DyadPtr {
        let fields = match self {
            Waits::Part(fields) => fields,
            Waits::All if meta::is_record_type(t) => meta::record_fields_of(t),
            Waits::Nothing | Waits::All => return std::ptr::null_mut(),
        };
        if array::items(fields).is_empty() {
            return std::ptr::null_mut();
        }
        fields
    }

    /// What waits in the field `field` of the place.
    ///
    /// # Safety
    /// `field` must be the binding of a field of the place's type.
    pub(crate) unsafe fn in_field(self, types: &Core, field: DyadPtr) -> Waits {
        let Waits::Part(words) = self else { return self };
        let field = Binding::read(field);
        let holes = array::items(meta::record_fields_of(field.frame));
        let word = holes.iter().zip(array::items(words)).find(|(&hole, _)| hole == field.dyad);
        word.map_or(Waits::Nothing, |(_, &word)| Waits::read(types, word))
    }
}

/// What waits in a new place of type `t`: what no default in it writes. Kept from the first time
/// it is asked of a type that is defined.
///
/// # Safety
/// `t` must be a type node from the store.
pub(crate) unsafe fn in_new(store: &mut Store, types: &Core, t: DyadPtr) -> Waits {
    if let Some(&waits) = store.starts.waits.borrow().get(&t) {
        return waits;
    }
    let start = start::of_type(&store.starts, types, t);
    let waits = match &start.first {
        First::Nothing => Waits::All,
        First::Default(..) | First::EmptyMap => Waits::Nothing,
        First::Node { held, .. } => in_new_node(store, types, t, held),
        First::Record { parts, .. } => in_new_record(store, types, t, parts),
    };
    if meta::is_record_type(t) && meta::defined(t) {
        store.starts.waits.borrow_mut().insert(t, waits);
    }
    waits
}

/// [`in_new`] of a place of type `t` that starts as `first`, a field's own.
///
/// # Safety
/// As [`in_new`].
unsafe fn in_started(store: &mut Store, types: &Core, t: DyadPtr, first: &First) -> Waits {
    match first {
        First::Nothing => Waits::All,
        First::Default(..) | First::EmptyMap => Waits::Nothing,
        First::Node { t, held } => in_new_node(store, types, *t, held),
        First::Record { .. } => in_new(store, types, t),
    }
}

/// [`in_new`] of `t`, a type whose values are nodes, the fields `held` started in the node.
///
/// # Safety
/// As [`in_new`].
unsafe fn in_new_node(store: &mut Store, types: &Core, t: DyadPtr, held: &[Held]) -> Waits {
    let mut started = Vec::with_capacity(held.len());
    for part in held {
        let ty = hole::type_in(array::items(meta::record_fields_of(t))[part.slot]);
        started.push((part.slot, in_started(store, types, ty, &part.start.first)));
    }
    Fill::new(store, types).each_field(t, Waits::All, |_, field, waits| {
        // SAFETY: a field's hole is one from the store.
        if !unsafe { hole::default_in(field.hole) }.is_null() {
            return Waits::Nothing;
        }
        started.iter().find(|(slot, _)| *slot == field.index).map_or(waits, |&(_, waits)| waits)
    })
}

/// [`in_new`] of the plain record `t`, whose fields start as `parts`: what the start of each field
/// leaves of it, less what the start of each other field on its bytes fills.
///
/// # Safety
/// As [`in_new`].
unsafe fn in_new_record(store: &mut Store, types: &Core, t: DyadPtr, parts: &[Part]) -> Waits {
    let fields = array::items(meta::record_fields_of(t));
    let mut waits = Vec::with_capacity(parts.len());
    for (&field, part) in fields.iter().zip(parts) {
        waits.push(in_started(store, types, hole::type_in(field), &part.start.first));
    }
    let mut by_byte: Vec<usize> = (0..parts.len()).collect();
    by_byte.sort_by_key(|&k| parts[k].byte);
    let mut fill = Fill::new(store, types);
    for (i, &first) in by_byte.iter().enumerate() {
        let end = parts[first].byte + parts[first].length;
        for &next in by_byte[i + 1..].iter().take_while(|&&k| parts[k].byte < end) {
            for (k, by) in [(first, next), (next, first)] {
                let write = Write::start_of(&parts[by]).seen_from(parts[k].byte);
                waits[k] = fill.after(hole::type_in(fields[k]), waits[k], write);
            }
        }
    }
    fill.each_field(t, Waits::All, |_, field, _| waits[field.index])
}

/// What is left of `waits`, what waits in a place, once a line writes what the field bindings
/// `path` reach from it.
///
/// # Safety
/// `path` must be field bindings along the place's value.
pub(crate) unsafe fn after_write(
    store: &mut Store,
    types: &Core,
    waits: Waits,
    path: &[DyadPtr],
) -> Waits {
    match path.split_first() {
        Some((&step, rest)) => Fill::new(store, types).along(waits, step, rest).0,
        None => waits,
    }
}

/// Bytes that are written, seen from the first byte of a place.
#[derive(Clone, Copy)]
struct Write<'a> {
    at: isize,
    length: isize,
    /// Where a new place's start is what writes: each default in it is a write of its own.
    start: Option<&'a Start>,
}

impl<'a> Write<'a> {
    fn start_of(part: &'a Part) -> Write<'a> {
        Write { at: part.byte as isize, length: part.length as isize, start: Some(&part.start) }
    }

    /// The same bytes, seen from the byte `byte`.
    fn seen_from(self, byte: usize) -> Write<'a> {
        Write { at: self.at - byte as isize, ..self }
    }
}

/// A field as [`Fill::each_field`] hands it on.
struct Field {
    index: usize,
    hole: DyadPtr,
    byte: usize,
}

/// A question [`Fill::after`] was asked: the type of the place, what waited in it, and the write.
type Asked = (DyadPtr, Waits, isize, isize, *const Start);

struct Fill<'a> {
    store: &'a mut Store,
    types: &'a Core,
    /// The answers that opened a type (›Reading a program takes time in step with its size; no walk
    /// runs once per path‹ [[R170]]).
    seen: HashMap<Asked, Waits>,
}

impl<'a> Fill<'a> {
    fn new(store: &'a mut Store, types: &'a Core) -> Fill<'a> {
        Fill { store, types, seen: HashMap::new() }
    }

    /// What is left of `waits`, what waits in a place of type `t`, once `write` is made.
    ///
    /// # Safety
    /// `t` must be a type node from the store, `waits` what waits in a place of it.
    unsafe fn after(&mut self, t: DyadPtr, waits: Waits, write: Write) -> Waits {
        let end = write.at + write.length;
        if waits == Waits::Nothing || end <= 0 {
            return waits;
        }
        // A type still being read takes no bytes yet, so only a write of its own is known to fill it.
        let length = by_copy::place_width(self.types, t) as isize;
        if length == 0 || write.at >= length {
            return waits;
        }
        let parts: Option<&[Part]> = match write.start.map(|start| &start.first) {
            None | Some(First::Default(..) | First::EmptyMap) => None,
            Some(First::Record { behind: None, parts }) => Some(parts),
            // No byte of the place is a default's: what is written lies behind a pointer.
            Some(First::Nothing | First::Node { .. } | First::Record { .. }) => return waits,
        };
        let opens = this::in_bytes(self.types, t);
        if parts.is_none() {
            if write.at <= 0 && end >= length {
                return Waits::Nothing;
            }
            if !opens {
                return waits;
            }
        }
        let start = write.start.map_or(std::ptr::null(), |start| start as *const Start);
        let asked = (t, waits, write.at, write.length, start);
        if let Some(&left) = self.seen.get(&asked) {
            return left;
        }
        let left = match parts {
            // Of the start and the place the wider is opened, down to one default and one field.
            Some(parts) if !opens || write.length > length => {
                parts.iter().fold(waits, |waits, part| {
                    let part = Write::start_of(part);
                    // SAFETY: the caller's contract.
                    unsafe { self.after(t, waits, Write { at: write.at + part.at, ..part }) }
                })
            }
            _ => self.each_field(t, waits, |fill, field, waits| {
                // SAFETY: a field's hole is one from the store.
                unsafe { fill.after(hole::type_in(field.hole), waits, write.seen_from(field.byte)) }
            }),
        };
        self.seen.insert(asked, left);
        left
    }

    /// What is left of `waits`, what waits in a place whose field `step` is, once a line writes
    /// what the field bindings `rest` reach from that field, and the bytes of the place the line
    /// writes: none where the value it writes is kept elsewhere.
    ///
    /// # Safety
    /// `step` and `rest` must be field bindings along the place's value.
    unsafe fn along<'w>(
        &mut self,
        waits: Waits,
        step: DyadPtr,
        rest: &[DyadPtr],
    ) -> (Waits, Option<Write<'w>>) {
        let types = self.types;
        let Binding { dyad: hole, frame: t, .. } = Binding::read(step);
        let own = hole::type_in(hole);
        let (left_of_step, write) = match rest.split_first() {
            None => {
                let length = by_copy::place_width(types, own) as isize;
                (Waits::Nothing, Some(Write { at: 0, length, start: None }))
            }
            Some((&next, rest)) => {
                let (left, write) = self.along(waits.in_field(types, step), next, rest);
                (left, write.filter(|_| this::in_bytes(types, own)))
            }
        };
        // A node keeps each field in a slot of its own.
        let write = write
            .filter(|_| this::is_plain(t))
            .map(|write| Write { at: write.at + instance::field_byte(step) as isize, ..write });
        let left = self.each_field(t, waits, |fill, field, waits| match write {
            _ if field.hole == hole => left_of_step,
            // SAFETY: a field's hole is one from the store.
            Some(write) => unsafe {
                fill.after(hole::type_in(field.hole), waits, write.seen_from(field.byte))
            },
            None => waits,
        });
        // A union holds one member, so it is written once one is.
        let whole = left_of_step == Waits::Nothing && union::is_union(types, t);
        (if whole { Waits::Nothing } else { left }, write)
    }

    /// `waits`, what waits in a place of the record type `t`, with `left`'s answer in place of
    /// what waits in each field.
    ///
    /// # Safety
    /// As [`Self::after`].
    unsafe fn each_field(
        &mut self,
        t: DyadPtr,
        waits: Waits,
        mut left: impl FnMut(&mut Self, Field, Waits) -> Waits,
    ) -> Waits {
        #[cfg(test)]
        start::START_STEPS.with(|n| n.set(n.get() + 1));
        let types = self.types;
        let holes = array::items(meta::record_fields_of(t));
        let mut words = match waits {
            Waits::Nothing => vec![std::ptr::null_mut(); holes.len()],
            Waits::All => holes.to_vec(),
            Waits::Part(fields) => array::items(fields).to_vec(),
        };
        let mut changed = false;
        for ((index, (hole, byte)), word) in instance::field_offsets(t).enumerate().zip(&mut words)
        {
            let before = Waits::read(types, *word);
            let after = left(self, Field { index, hole, byte }, before);
            if after != before {
                *word = after.word(hole);
                changed = true;
            }
        }
        if words.iter().all(|word| word.is_null()) {
            Waits::Nothing
        } else if changed {
            Waits::Part(array::build(self.store, types.array_, &words))
        } else {
            waits
        }
    }
}
