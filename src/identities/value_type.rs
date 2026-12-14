// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The parse of a type a program writes before a value, `bool true`, `string «a»`,
//! `rational_number 1`: the value lands in it only where the type holds it exactly (›A type's
//! `parse` decides what converts into it; unwritten, a value converts only into a type that holds
//! it exactly‹ [[R155]]), by `land` or by the type's own landing.

use crate::dyad::DyadPtr;
use crate::parse::{Constructed, ParseError, Parser, ParsingTape};
use crate::store::Store;
use crate::Core;

/// How a value lands in the type at the center: [`super::land`], or a type's own landing.
///
/// # Safety
/// As [`super::land`].
pub(super) type Lands =
    unsafe fn(&mut Store, &Core, DyadPtr, DyadPtr) -> Result<DyadPtr, ParseError>;

/// [`landed_by`] with [`super::land`], so a value lands only where `id` holds it exactly.
pub(super) fn exact(
    p: &mut Parser,
    id: DyadPtr,
    tape: &mut ParsingTape,
) -> Result<Constructed, ParseError> {
    landed_by(p, id, tape, super::land)
}

/// What the type `id` takes on its right (`Parser::type_operand`): `?` makes its valueless place,
/// a bracket gives the value it builds, and any other value lands in `id` by `lands`. With nothing
/// it takes there, the type stands as its own value.
pub(super) fn landed_by(
    p: &mut Parser,
    id: DyadPtr,
    tape: &mut ParsingTape,
    lands: Lands,
) -> Result<Constructed, ParseError> {
    if !p.finds_right_side(tape) {
        return Ok(Constructed::Decline);
    }
    // A right side it does not take, `bool not x`, is left to stand after it.
    let Some(operand) = p.type_operand(tape, 1)? else {
        return Ok(Constructed::Decline);
    };
    if p.takes_unknown(tape, &operand, id)? {
        return Ok(Constructed::Placed);
    }
    let value = p.as_operand(operand)?;
    let types = p.types();
    // SAFETY: `value` is a reduced dyad from the store and `id` the type node at the center.
    let node =
        unsafe { lands(p.store(), types, value, id) }.map_err(|e| p.fail_at(operand.start, e))?;
    tape.remove(1);
    tape.place(node);
    Ok(Constructed::Placed)
}
