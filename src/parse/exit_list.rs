// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! An open scope's exit list: what its end runs, in line order, with an index from what a place
//! is to the live items that hold it, so which item holds a place is read and never searched
//! (›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]).

use std::collections::hash_map::{Entry, HashMap};

use crate::binding::Frame;
use crate::dyad::{self, DyadPtr};
use crate::identities::drop_model::{self, ExitItem};
use crate::identities::instance;
use crate::Core;

#[cfg(test)]
thread_local! {
    /// How many index entries and exit items were tested on this thread for whether an item
    /// holds a place.
    pub(crate) static HOLD_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn step() {
    #[cfg(test)]
    HOLD_STEPS.with(|n| n.set(n.get() + 1));
}

/// What a place is, for whether an exit item holds it: the two hold the same place when they
/// share a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Key {
    Node(DyadPtr),
    /// The bytes a name is laid out over, as an imported `pub` name is over the file's.
    Bytes(Frame, usize),
    /// An entry of a `{ … }` value: its bytes, read as its type.
    Entry(Frame, usize, DyadPtr),
    /// An entry place by its record and field. No place's keys hold it: only
    /// [`ExitList::entry_of`] reads it.
    Parts(DyadPtr, DyadPtr),
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Keys([Option<Key>; 4]);

impl Keys {
    fn add(&mut self, key: Key) {
        let free = self.0.iter_mut().find(|k| k.is_none()).expect("at most four keys");
        *free = Some(key);
    }

    fn iter(&self) -> impl Iterator<Item = Key> + '_ {
        self.0.iter().flatten().copied()
    }
}

/// The keys an item holding `what` holds under.
///
/// # Safety
/// `what` must be a `defer` node, a binding or a `field` place from the store.
unsafe fn item_keys(types: &Core, what: DyadPtr) -> Keys {
    let mut keys = Keys::default();
    keys.add(Key::Node(what));
    let entry = dyad::ty(what) == types.field_;
    if let Some((frame, at)) = types.frame_of(what) {
        keys.add(Key::Bytes(frame, at));
        if entry {
            keys.add(Key::Entry(frame, at, types.type_of(what)));
        }
    }
    if entry {
        let (record, field) = instance::field_parts(what);
        keys.add(Key::Parts(record, field));
    }
    keys
}

/// The keys an item holds `place` under: the place itself; the bytes it is laid out over, for
/// a name that holds, since a borrow over the same bytes, a plain record's second name, is
/// another name; the entry, for a `field` place.
///
/// # Safety
/// `place` must be a dyad from the store.
pub(super) unsafe fn place_keys(types: &Core, place: DyadPtr) -> Keys {
    let mut keys = Keys::default();
    keys.add(Key::Node(place));
    let ty = dyad::ty(place);
    if ty == types.binding_ && drop_model::name_holds(types, place) {
        if let Some((frame, at)) = types.frame_of(place) {
            keys.add(Key::Bytes(frame, at));
        }
    } else if ty == types.field_ {
        if let Some((frame, at)) = types.frame_of(place) {
            keys.add(Key::Entry(frame, at, types.type_of(place)));
        }
    }
    keys
}

/// Whether the exit item holds `place` still: the same name, or a name that holds over the
/// same bytes, or the same entry of a `{ … }` value. [`ExitList`]'s index answers the same.
///
/// # Safety
/// `item`'s place and `place` must be dyads from the store.
pub(super) unsafe fn holds(types: &Core, item: &ExitItem, place: DyadPtr) -> bool {
    step();
    item.end.is_none() && {
        let held = item_keys(types, item.what);
        place_keys(types, place).iter().any(|k| held.iter().any(|h| h == k))
    }
}

/// Where an item stands in an [`ExitList`]: a split moves no other item, so this stays its place
/// until the list is rebuilt. The order is the list's line order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct At {
    slot: usize,
    entry: usize,
}

#[derive(Debug, Clone, Copy)]
struct Held {
    item: ExitItem,
    /// Its keys while it is live, read from the place as it was held.
    keys: Keys,
}

/// One item as it was pushed, or the entries a split of it made, in their order.
#[derive(Debug)]
enum Slot {
    One(Held),
    Split(Vec<Held>),
}

impl Slot {
    fn as_slice(&self) -> &[Held] {
        match self {
            Slot::One(held) => std::slice::from_ref(held),
            Slot::Split(entries) => entries,
        }
    }

    fn as_mut_slice(&mut self) -> &mut [Held] {
        match self {
            Slot::One(held) => std::slice::from_mut(held),
            Slot::Split(entries) => entries,
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct ExitList {
    /// Names an enclosing scope holds that a line of this one ended before the pass ran it,
    /// the latest first in line order: they lead the list and are never live.
    before: Vec<ExitItem>,
    slots: Vec<Slot>,
    /// Each live item's keys to where it stands, those positions in line order.
    index: HashMap<Key, Vec<At>>,
    len: usize,
}

impl ExitList {
    /// # Safety
    /// Each item's place must be a `defer` node, a binding or a `field` place from the store.
    pub(super) unsafe fn from_items(types: &Core, items: Vec<ExitItem>) -> Self {
        let mut list = Self::default();
        for item in items {
            list.push(types, item);
        }
        list
    }

    /// # Safety
    /// `item`'s place must be a `defer` node, a binding or a `field` place from the store.
    pub(super) unsafe fn push(&mut self, types: &Core, item: ExitItem) {
        let held = Self::held(types, item);
        let at = At { slot: self.slots.len(), entry: 0 };
        self.slots.push(Slot::One(held));
        self.len += 1;
        self.index_at(&held, at);
    }

    /// Puts `item`, already ended, first: it leads every item the list holds.
    pub(super) fn prepend_ended(&mut self, item: ExitItem) {
        debug_assert!(item.end.is_some(), "only an ended item leads the list");
        self.before.push(item);
        self.len += 1;
    }

    pub(super) fn len(&self) -> usize {
        self.len
    }

    pub(super) fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub(super) fn iter(&self) -> impl DoubleEndedIterator<Item = &ExitItem> {
        let slots = self.slots.iter().flat_map(Slot::as_slice).map(|held| &held.item);
        self.before.iter().rev().chain(slots)
    }

    pub(super) fn get(&self, at: At) -> &ExitItem {
        &self.slots[at.slot].as_slice()[at.entry].item
    }

    /// The first live item, in line order, that holds `place`.
    ///
    /// # Safety
    /// `place` must be a dyad from the store.
    pub(super) unsafe fn holding(&self, types: &Core, place: DyadPtr) -> Option<At> {
        self.find(&place_keys(types, place))
    }

    /// Whether a live item holds `name` itself.
    pub(super) fn holds_itself(&self, name: DyadPtr) -> bool {
        step();
        self.index.contains_key(&Key::Node(name))
    }

    /// The live entry place of `record`'s `field` a split made, the first in line order.
    pub(super) fn entry_of(&self, record: DyadPtr, field: DyadPtr) -> Option<DyadPtr> {
        step();
        let at = *self.index.get(&Key::Parts(record, field))?.first()?;
        Some(self.get(at).what)
    }

    /// The item at `at`, live, ends at line `end`.
    pub(super) fn end_at(&mut self, at: At, end: usize) {
        let held = &mut self.slots[at.slot].as_mut_slice()[at.entry];
        debug_assert!(held.item.end.is_none(), "an item ends once");
        held.item.end = Some(end);
        let held = *held;
        self.unindex_at(&held, at);
    }

    /// The item at `at` becomes `entries`, where it stood.
    ///
    /// # Safety
    /// Each entry's place must be a `field` place from the store.
    pub(super) unsafe fn split(
        &mut self,
        types: &Core,
        at: At,
        entries: impl IntoIterator<Item = ExitItem>,
    ) {
        let slot = std::mem::replace(&mut self.slots[at.slot], Slot::Split(Vec::new()));
        let mut held = match slot {
            Slot::One(held) => vec![held],
            Slot::Split(entries) => entries,
        };
        for (entry, h) in held.iter().enumerate() {
            self.unindex_at(h, At { slot: at.slot, entry });
        }
        let made: Vec<Held> = entries.into_iter().map(|item| Self::held(types, item)).collect();
        self.len = self.len + made.len() - 1;
        held.splice(at.entry..=at.entry, made);
        for (entry, h) in held.iter().enumerate() {
            self.index_at(h, At { slot: at.slot, entry });
        }
        self.slots[at.slot] = Slot::Split(held);
    }

    /// Keeps the items `keep` takes, in their order.
    ///
    /// # Safety
    /// As [`Self::from_items`].
    pub(super) unsafe fn retain(&mut self, types: &Core, keep: impl FnMut(&ExitItem) -> bool) {
        let items = std::mem::take(self).into_iter().filter(keep).collect();
        *self = Self::from_items(types, items);
    }

    /// # Safety
    /// As [`Self::push`].
    unsafe fn held(types: &Core, item: ExitItem) -> Held {
        let keys = if item.end.is_none() { item_keys(types, item.what) } else { Keys::default() };
        Held { item, keys }
    }

    /// The first live item in line order that holds under any of `keys`: the least of each key's
    /// first position.
    pub(super) fn find(&self, keys: &Keys) -> Option<At> {
        keys.iter()
            .filter_map(|key| {
                step();
                self.index.get(&key)?.first().copied()
            })
            .min()
    }

    fn index_at(&mut self, held: &Held, at: At) {
        if held.item.end.is_some() {
            return;
        }
        for key in held.keys.iter() {
            let ats = self.index.entry(key).or_default();
            let k = ats.partition_point(|&a| a < at);
            ats.insert(k, at);
        }
    }

    fn unindex_at(&mut self, held: &Held, at: At) {
        for key in held.keys.iter() {
            if let Entry::Occupied(mut ats) = self.index.entry(key) {
                if let Ok(k) = ats.get().binary_search(&at) {
                    ats.get_mut().remove(k);
                }
                if ats.get().is_empty() {
                    ats.remove();
                }
            }
        }
    }
}

impl IntoIterator for ExitList {
    type Item = ExitItem;
    type IntoIter = std::vec::IntoIter<ExitItem>;

    fn into_iter(self) -> Self::IntoIter {
        let mut items: Vec<ExitItem> = self.before.into_iter().rev().collect();
        for slot in self.slots {
            match slot {
                Slot::One(held) => items.push(held.item),
                Slot::Split(entries) => items.extend(entries.into_iter().map(|h| h.item)),
            }
        }
        items.into_iter()
    }
}
