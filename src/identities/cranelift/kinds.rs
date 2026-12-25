// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! What a call of Cranelift's takes and gives, as Logos writes it: a numbered thing of Cranelift's
//! is a record of its number, a name of Cranelift's its text, a list an `array`.
//! ›Backends are identities, and lowering is keyed by them‹ [[R309]]

use std::num::NonZeroU8;
use std::slice::from_raw_parts;

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::immediates::{Ieee32, Ieee64};
use cranelift_codegen::ir::instructions::BlockArg;
use cranelift_codegen::ir::{
    types, AbiParam, AliasRegion, ArgumentExtension, ArgumentPurpose, AtomicRmwOp, Block,
    BlockCall, DynamicStackSlot, DynamicType, ExceptionTable, ExceptionTableItem, FuncRef,
    GlobalValue, GlobalValueData, Inst, JumpTable, MemFlagsData, SigRef, Signature, StackSlot,
    StackSlotKind, TrapCode, Type, Value,
};
use cranelift_codegen::isa::CallConv;
use cranelift_frontend::{FunctionBuilder, Variable};
use cranelift_module::{DataId, FuncId};

use super::super::numtype::NumType;
use super::super::type_mint::{self, KeyPart};
use super::super::{array, by_copy, drop_model, hole, instance, meta, string, this};
use super::open::{cannot, guarded, says, state, State};
use crate::binding::Binding;
use crate::dyad::{self, DyadPtr};
use crate::run::{interpret_step, Context, RunError, Runtime};

/// The parameters and the result of a call, as its signature writes them.
#[derive(Default)]
pub(super) struct Written {
    pub(super) takes: String,
    pub(super) gives: String,
}

/// A call of Cranelift's, asked for its signature or run on the words a call hands it. One
/// description serves both, so the two never differ.
pub(super) enum At<'a, 'r> {
    Written(&'a mut Written),
    Run(&'a mut Runtime<'r>, &'a [i64]),
}

/// The names of a call's arguments, the types they are written with, and its result.
pub(super) struct Form<'a> {
    names: &'a [&'a str],
    takes: fn() -> Vec<String>,
    gives: fn() -> String,
    place: bool,
}

impl<'a> Form<'a> {
    pub(super) fn of<G: Given>(names: &'a [&'a str], takes: fn() -> Vec<String>) -> Form<'a> {
        Form { names, takes, gives: G::text, place: G::PLACE }
    }
}

/// What a call does with its arguments' words and the place of its result (0 where it has none):
/// [`Given::give`]'s word.
type Work<'w> = &'w dyn Fn(&mut Runtime, &[i64], i64) -> Result<i64, RunError>;

impl At<'_, '_> {
    /// `work` on the innermost open function.
    pub(super) fn row<A: Args, G: Given>(
        self,
        names: &[&str],
        work: impl Fn(&mut FunctionBuilder<'static>, A) -> G,
    ) -> Result<i64, RunError> {
        self.state(names, |state, args| Ok(work(state.builder()?, args)))
    }

    /// `work` on everything the calls build in.
    pub(super) fn state<A: Args, G: Given>(
        self,
        names: &[&str],
        work: impl Fn(&mut State, A) -> Result<G, RunError>,
    ) -> Result<i64, RunError> {
        // SAFETY: the words and the place are a call's of the form they stand beside.
        self.guarded(&Form::of::<G>(names, A::texts), &|rt, words, place| unsafe {
            let args = A::read(rt, words)?;
            work(state(rt.store())?, args)?.give(rt, place)
        })
    }

    /// `work` in a call that runs Logos code, and so guards by itself only what it asks of
    /// Cranelift.
    pub(super) fn run<A: Args, G: Given>(
        self,
        names: &[&str],
        work: impl Fn(&mut Runtime, A) -> Result<G, RunError>,
    ) -> Result<i64, RunError> {
        // SAFETY: as in `state`.
        self.call(&Form::of::<G>(names, A::texts), &|rt, words, place| unsafe {
            let args = guarded(|| A::read(rt, words))??;
            work(rt, args)?.give(rt, place)
        })
    }

    /// The call `form`, whose `work` is Cranelift's.
    pub(super) fn guarded(self, form: &Form, work: Work) -> Result<i64, RunError> {
        self.call(form, &|rt, words, place| guarded(|| work(rt, words, place))?)
    }

    fn call(self, form: &Form, work: Work) -> Result<i64, RunError> {
        match self {
            At::Written(written) => {
                let texts = (form.takes)();
                debug_assert_eq!(form.names.len(), texts.len(), "each argument has its name");
                let takes: Vec<String> =
                    form.names.iter().zip(texts).map(|(n, t)| format!("{n} := {t}")).collect();
                *written = Written { takes: takes.join(", "), gives: (form.gives)() };
                Ok(0)
            }
            At::Run(rt, words) => {
                let (place, words) = words.split_at(usize::from(form.place));
                work(rt, words, place.first().copied().unwrap_or(0))
            }
        }
    }
}

/// `work` in a call from Logos, the one step every call under `cr` is.
///
/// # Safety
/// The three are what a call hands a compiled function.
pub(super) unsafe fn enter(
    ctx: *mut Context,
    argv: *const i64,
    argc: usize,
    work: &dyn Fn(At) -> Result<i64, RunError>,
) -> i64 {
    interpret_step(ctx, |rt| {
        // SAFETY: the caller hands the `argc` words at `argv`, which is null where there are none.
        let words = if argc == 0 { &[] } else { unsafe { from_raw_parts(argv, argc) } };
        work(At::Run(rt, words))
    })
}

/// The entry of the call that `$work`, a `&dyn Fn(At)`, describes.
macro_rules! entry {
    ($work:expr) => {{
        unsafe extern "C" fn entry(
            ctx: *mut crate::run::Context,
            argv: *const i64,
            argc: usize,
        ) -> i64 {
            // SAFETY: a call from Logos hands the three.
            unsafe { crate::identities::cranelift::kinds::enter(ctx, argv, argc, $work) }
        }
        entry
    }};
}
pub(super) use entry;

/// What a call takes as one argument.
pub(super) trait Kind: Sized {
    fn text() -> String;

    /// # Safety
    /// `word` must be what a call hands over for an argument of the type [`Kind::text`] writes.
    unsafe fn read(rt: &mut Runtime, word: i64) -> Result<Self, RunError>;
}

/// What lies in an `array` a call takes.
pub(super) trait Element: Sized {
    fn text() -> String;

    /// The bytes from one element to the next.
    fn width(_: &mut Runtime) -> Result<usize, RunError>;

    /// # Safety
    /// `at` must be the address of an element of the type [`Element::text`] writes.
    unsafe fn read(rt: &mut Runtime, at: *const u8) -> Result<Self, RunError>;
}

/// What a call gives.
pub(super) trait Given: Sized {
    /// Whether the call hands over the address of its result's place, as it does for a record.
    const PLACE: bool = false;

    fn text() -> String;

    /// # Safety
    /// `place` must be writable for the result where [`Given::PLACE`] holds.
    unsafe fn give(self, rt: &mut Runtime, place: i64) -> Result<i64, RunError>;
}

/// The arguments of a call, in order.
pub(super) trait Args: Sized {
    fn texts() -> Vec<String>;

    /// # Safety
    /// `words` must be the words of a call of these arguments.
    unsafe fn read(rt: &mut Runtime, words: &[i64]) -> Result<Self, RunError>;
}

macro_rules! args {
    ($($kind:ident $at:tt),*) => {
        impl<$($kind: Kind),*> Args for ($($kind,)*) {
            fn texts() -> Vec<String> {
                vec![$($kind::text()),*]
            }

            unsafe fn read(_rt: &mut Runtime, _words: &[i64]) -> Result<Self, RunError> {
                Ok(($($kind::read(_rt, _words[$at])?,)*))
            }
        }
    };
}
args!();
args!(A 0);
args!(A 0, B 1);
args!(A 0, B 1, C 2);
args!(A 0, B 1, C 2, D 3);
args!(A 0, B 1, C 2, D 3, E 4);
args!(A 0, B 1, C 2, D 3, E 4, F 5);
args!(A 0, B 1, C 2, D 3, E 4, F 5, G 6);

/// A thing Cranelift numbers, or one kept in a list here that Cranelift passes whole: in Logos a
/// record of that number.
pub(super) trait Handle: Sized {
    const NAME: &'static str;

    fn of(state: &mut State, n: u32) -> Self;

    fn number(self, state: &mut State) -> u32;
}

/// The record a handle is in Logos.
pub(super) const HANDLE: &str = "type ( n := pub u32 )";

impl<H: Handle> Given for H {
    const PLACE: bool = true;

    fn text() -> String {
        format!("cr.{}", H::NAME)
    }

    unsafe fn give(self, rt: &mut Runtime, place: i64) -> Result<i64, RunError> {
        let n = self.number(state(rt.store())?);
        (place as usize as *mut u32).write_unaligned(n);
        Ok(place)
    }
}

/// None is Cranelift's own reserved number.
impl<H: Handle> Given for Option<H> {
    const PLACE: bool = true;

    fn text() -> String {
        <H as Given>::text()
    }

    unsafe fn give(self, rt: &mut Runtime, place: i64) -> Result<i64, RunError> {
        match self {
            Some(handle) => handle.give(rt, place),
            None => {
                (place as usize as *mut u32).write_unaligned(u32::MAX);
                Ok(place)
            }
        }
    }
}

impl<H: Handle> Given for Vec<H> {
    fn text() -> String {
        format!("array {}", <H as Given>::text())
    }

    unsafe fn give(self, rt: &mut Runtime, _: i64) -> Result<i64, RunError> {
        let ty = kept(rt, &<Self as Given>::text())?;
        let at = drop_model::heap_alloc(self.len() * size_of::<u32>());
        if at.is_null() {
            return Err(RunError::OutOfMemory);
        }
        let size = self.len() as u64;
        for (i, handle) in self.into_iter().enumerate() {
            let n = handle.number(state(rt.store())?);
            (at as *mut u32).add(i).write_unaligned(n);
        }
        let node = this::empty_node(rt.store(), ty);
        for (name, word) in [("ptr", at as u64), ("size", size)] {
            let (k, of) = field(node, name);
            let held = rt.store().alloc_blob(of, &word.to_ne_bytes());
            *(dyad::value(node) as *mut DyadPtr).add(k) = held;
        }
        Ok(node as i64)
    }
}

/// The type `cr` keeps under `text`: one of its members, or what one of its calls gives.
///
/// # Safety
/// A call whose signature names the type must have been read.
unsafe fn kept(rt: &mut Runtime, text: &str) -> Result<DyadPtr, RunError> {
    Ok(once_kept(rt, text)?.expect("the signature that names the type was read"))
}

/// [`kept`], or `None` where the program has not named the type.
unsafe fn once_kept(rt: &mut Runtime, text: &str) -> Result<Option<DyadPtr>, RunError> {
    let types = rt.types();
    let key = [KeyPart::Name(text.to_string())];
    type_mint::mint_of_parts(rt.store(), types, types.cranelift, &key, |_| Ok(None))
}

/// `cr.Value`, or `None` where the program has not named it.
pub(super) fn value_type(rt: &mut Runtime) -> Result<Option<DyadPtr>, RunError> {
    // SAFETY: `cr` keeps its types under their texts.
    unsafe { once_kept(rt, <Value as Handle>::NAME) }
}

/// The field `name` of the record `node` is a value of, and its type.
///
/// # Safety
/// `node` must be a node of a record type that has the field.
unsafe fn field(node: DyadPtr, name: &str) -> (usize, DyadPtr) {
    let ty = dyad::ty(node);
    let names = array::items(meta::record_field_bindings_of(ty));
    let k = names.iter().position(|&b| Binding::spelling(b) == name).expect("an array's field");
    (k, hole::type_in(array::items(meta::record_fields_of(ty))[k]))
}

macro_rules! handle {
    ($ty:ident, |$state:ident, $n:ident| $of:expr, |$into:ident, $handle:ident| $number:expr) => {
        impl Handle for $ty {
            const NAME: &'static str = stringify!($ty);

            fn of($state: &mut State, $n: u32) -> Self {
                $of
            }

            fn number(self, $into: &mut State) -> u32 {
                let $handle = self;
                $number
            }
        }

        impl Kind for $ty {
            fn text() -> String {
                <Self as Given>::text()
            }

            unsafe fn read(rt: &mut Runtime, word: i64) -> Result<Self, RunError> {
                Ok(Self::of(state(rt.store())?, word as u32))
            }
        }

        impl Element for $ty {
            fn text() -> String {
                <Self as Given>::text()
            }

            fn width(_: &mut Runtime) -> Result<usize, RunError> {
                Ok(size_of::<u32>())
            }

            unsafe fn read(rt: &mut Runtime, at: *const u8) -> Result<Self, RunError> {
                <Self as Kind>::read(rt, i64::from((at as *const u32).read_unaligned()))
            }
        }
    };
}

macro_rules! numbered {
    ($($ty:ident)*) => {
        $(handle!($ty, |_state, n| $ty::from_u32(n), |_state, handle| handle.as_u32());)*

        /// The types of the things Cranelift numbers itself.
        const NUMBERED: &[&str] = &[$(stringify!($ty)),*];
    };
}
numbered! {
    Value Block Variable Inst StackSlot DynamicStackSlot DynamicType FuncRef SigRef GlobalValue
    JumpTable ExceptionTable AliasRegion FuncId DataId
}

handle!(Type, |_state, n| type_numbered(n), |_state, ty| u32::from(ty.index() as u16));
handle!(Signature, |state, n| state.signatures[n as usize].clone(), |state, signature| push(
    &mut state.signatures,
    signature
));
handle!(BlockCall, |state, n| state.lists().calls[n as usize], |state, call| push(
    &mut state.lists().calls,
    call
));
handle!(
    ExceptionTableItem,
    |state, n| state.lists().items[n as usize].clone(),
    |state, item| push(&mut state.lists().items, item)
);
handle!(GlobalValueData, |state, n| state.lists().globals[n as usize].clone(), |state, data| push(
    &mut state.lists().globals,
    data
));

/// The types of the values Cranelift passes whole, a number each here.
const LISTED: &[&str] =
    &["Type", "Signature", "BlockCall", "ExceptionTableItem", "GlobalValueData"];

pub(super) fn is_handle(name: &str) -> bool {
    NUMBERED.contains(&name) || LISTED.contains(&name)
}

fn push<T>(list: &mut Vec<T>, item: T) -> u32 {
    list.push(item);
    list.len() as u32 - 1
}

/// Every type Cranelift has a name for, read from its own lanes: each alone, and in fixed and
/// dynamic vectors of as many as a type can hold.
pub(super) fn every_type() -> impl Iterator<Item = Type> {
    const LANES: [Type; 9] = [
        types::I8,
        types::I16,
        types::I32,
        types::I64,
        types::I128,
        types::F16,
        types::F32,
        types::F64,
        types::F128,
    ];
    let vectors = |lane: Type| (1..=8).filter_map(move |log2| lane.by(1 << log2));
    let dynamic = move |lane| vectors(lane).filter_map(|v| v.vector_to_dynamic());
    LANES
        .into_iter()
        .chain(LANES.into_iter().flat_map(vectors))
        .chain(LANES.into_iter().flat_map(dynamic))
}

/// The name of Cranelift's constant that is `ty`, as Cranelift prints it under `types`.
pub(super) fn constant(ty: Type) -> String {
    format!("{ty:?}").replace("types::", "")
}

/// The type Cranelift numbers `n`, its own `INVALID` for a number it gives none.
fn type_numbered(n: u32) -> Type {
    every_type().find(|ty| ty.index() == n as usize).unwrap_or(types::INVALID)
}

/// An argument of a jump, numbered as Cranelift keeps one in a block's call: a value by its own
/// number, and what a `try_call` gives to the block it goes to above every value's.
pub(super) struct Passed(pub(super) BlockArg);

const PASSED_SHIFT: u32 = 30;
const PASSED_INDEX: u32 = (1 << PASSED_SHIFT) - 1;

impl Passed {
    pub(super) fn number(self) -> u32 {
        match self.0 {
            BlockArg::Value(value) => value.as_u32(),
            BlockArg::TryCallRet(i) => 1 << PASSED_SHIFT | i,
            BlockArg::TryCallExn(i) => 2 << PASSED_SHIFT | i,
        }
    }
}

impl Element for Passed {
    fn text() -> String {
        <Value as Given>::text()
    }

    fn width(rt: &mut Runtime) -> Result<usize, RunError> {
        <Value as Element>::width(rt)
    }

    unsafe fn read(_: &mut Runtime, at: *const u8) -> Result<Self, RunError> {
        let n = (at as *const u32).read_unaligned();
        Ok(Passed(match n >> PASSED_SHIFT {
            1 => BlockArg::TryCallRet(n & PASSED_INDEX),
            2 => BlockArg::TryCallExn(n & PASSED_INDEX),
            _ => BlockArg::Value(Value::from_u32(n)),
        }))
    }
}

impl Given for Passed {
    const PLACE: bool = true;

    fn text() -> String {
        <Value as Given>::text()
    }

    unsafe fn give(self, _: &mut Runtime, place: i64) -> Result<i64, RunError> {
        (place as usize as *mut u32).write_unaligned(self.number());
        Ok(place)
    }
}

impl Element for u8 {
    fn text() -> String {
        "u8".to_string()
    }

    fn width(_: &mut Runtime) -> Result<usize, RunError> {
        Ok(1)
    }

    unsafe fn read(_: &mut Runtime, at: *const u8) -> Result<Self, RunError> {
        Ok(*at)
    }
}

/// The type of a parameter or a result in a signature of Cranelift's, in Logos a record of the
/// three things Cranelift's holds.
pub(super) const ABI_PARAM: &str = "AbiParam";
pub(super) const ABI_PARAM_TYPE: &str = "type ( value_type := pub cr.Type, \
     purpose := pub string, extension := pub string )";

impl Element for AbiParam {
    fn text() -> String {
        format!("cr.{ABI_PARAM}")
    }

    fn width(rt: &mut Runtime) -> Result<usize, RunError> {
        // SAFETY: the list's type names this one.
        unsafe { Ok(by_copy::place_width(rt.types(), kept(rt, ABI_PARAM)?)) }
    }

    unsafe fn read(rt: &mut Runtime, at: *const u8) -> Result<Self, RunError> {
        let ty = kept(rt, ABI_PARAM)?;
        let mut offsets = instance::field_offsets(ty).map(|(_, offset)| at.add(offset));
        let mut next = || offsets.next().expect("the record has three fields");
        let (value_type, purpose, extension) = (next(), next(), next());
        let text = |at: *const u8| (at as *const i64).read_unaligned();
        Ok(AbiParam {
            value_type: <Type as Element>::read(rt, value_type)?,
            purpose: ArgumentPurpose::read(rt, text(purpose))?,
            extension: ArgumentExtension::read(rt, text(extension))?,
        })
    }
}

impl<E: Element> Kind for Vec<E> {
    fn text() -> String {
        format!("array {}", E::text())
    }

    unsafe fn read(rt: &mut Runtime, word: i64) -> Result<Self, RunError> {
        let node = word as usize as DyadPtr;
        let mut whole = |name| {
            let (k, of) = field(node, name);
            this::slot_value(rt, node, k, of)
        };
        let size = whole("size")? as usize;
        if size == 0 {
            return Ok(Vec::new());
        }
        let at = whole("ptr")? as usize as *const u8;
        let width = E::width(rt)?;
        (0..size).map(|i| E::read(rt, at.add(i * width))).collect()
    }
}

macro_rules! numbers {
    ($($ty:ident)*) => {
        $(
            impl Kind for $ty {
                fn text() -> String {
                    stringify!($ty).to_string()
                }

                unsafe fn read(_: &mut Runtime, word: i64) -> Result<Self, RunError> {
                    Ok(word as $ty)
                }
            }
        )*
    };
}
numbers!(i32 i64 u8 u32 u64);

impl Kind for bool {
    fn text() -> String {
        "bool".to_string()
    }

    unsafe fn read(_: &mut Runtime, word: i64) -> Result<Self, RunError> {
        Ok(word & 1 != 0)
    }
}

impl Kind for NonZeroU8 {
    fn text() -> String {
        <u8 as Kind>::text()
    }

    unsafe fn read(_: &mut Runtime, word: i64) -> Result<Self, RunError> {
        NonZeroU8::new(word as u8).ok_or_else(|| cannot("an alignment is never 0"))
    }
}

impl Kind for Ieee32 {
    fn text() -> String {
        NumType::F32.spelling().to_string()
    }

    unsafe fn read(_: &mut Runtime, word: i64) -> Result<Self, RunError> {
        Ok(Ieee32::with_bits(word as u32))
    }
}

impl Kind for Ieee64 {
    fn text() -> String {
        NumType::F64.spelling().to_string()
    }

    unsafe fn read(_: &mut Runtime, word: i64) -> Result<Self, RunError> {
        Ok(Ieee64::with_bits(word as u64))
    }
}

impl Kind for String {
    fn text() -> String {
        "string".to_string()
    }

    unsafe fn read(_: &mut Runtime, word: i64) -> Result<Self, RunError> {
        let bytes = string::text(word as usize as DyadPtr);
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }
}

/// What Cranelift reads from a text, read by Cranelift.
macro_rules! named {
    ($($ty:ident |$text:ident| $read:expr;)*) => {
        $(
            impl Kind for $ty {
                fn text() -> String {
                    <String as Kind>::text()
                }

                unsafe fn read(rt: &mut Runtime, word: i64) -> Result<Self, RunError> {
                    let text = <String as Kind>::read(rt, word)?;
                    let $text = text.as_str();
                    let read: Option<$ty> = $read;
                    read.ok_or_else(|| cannot(format!("`{text}` is no {}", stringify!($ty))))
                }
            }
        )*
    };
}
named! {
    IntCC |text| text.parse().ok();
    FloatCC |text| text.parse().ok();
    AtomicRmwOp |text| text.parse().ok();
    TrapCode |text| text.parse().ok();
    CallConv |text| text.parse().ok();
    StackSlotKind |text| text.parse().ok();
    ArgumentPurpose |text| text.parse().ok();
    ArgumentExtension |text| match text {
        "none" => Some(ArgumentExtension::None),
        "uext" => Some(ArgumentExtension::Uext),
        "sext" => Some(ArgumentExtension::Sext),
        _ => None,
    };
}

impl Kind for MemFlagsData {
    fn text() -> String {
        <String as Kind>::text()
    }

    /// The words Cranelift prints a memory access's flags as.
    unsafe fn read(rt: &mut Runtime, word: i64) -> Result<Self, RunError> {
        let text = <String as Kind>::read(rt, word)?;
        let mut flags = MemFlagsData::new();
        for word in text.split_whitespace() {
            if let Some(n) = word.strip_prefix("region").and_then(|n| n.parse().ok()) {
                flags.set_alias_region(Some(AliasRegion::from_u32(n)));
            } else if !flags.set_by_name(word).map_err(says)? {
                return Err(cannot(format!("`{word}` is no flag of a memory access")));
            }
        }
        Ok(flags)
    }
}

impl Given for MemFlagsData {
    fn text() -> String {
        <Self as Kind>::text()
    }

    unsafe fn give(self, rt: &mut Runtime, _: i64) -> Result<i64, RunError> {
        let ty = rt.types().string_;
        let words = self.to_string();
        Ok(string::build_text(rt.store(), ty, words.trim_start().as_bytes()) as i64)
    }
}

/// The name a signature reads the Logos signature its call is given as.
pub(super) const GIVEN: &str = "Signature";

/// What a call reads as the node of its argument, and how its signature writes the type of it.
macro_rules! nodes {
    ($($(#[$doc:meta])* $ty:ident $text:expr;)*) => {
        $(
            $(#[$doc])*
            #[derive(Clone, Copy)]
            pub(super) struct $ty(pub(super) DyadPtr);

            impl Kind for $ty {
                fn text() -> String {
                    $text.to_string()
                }

                unsafe fn read(_: &mut Runtime, word: i64) -> Result<Self, RunError> {
                    Ok($ty(word as usize as DyadPtr))
                }
            }
        )*
    };
}
nodes! {
    /// A function of the signature the call is given.
    Function GIVEN;
    /// That signature, the type itself.
    Shape "type";
    /// The function whose run builds another.
    Build "fn () -> void";
}

impl Given for Function {
    fn text() -> String {
        <Self as Kind>::text()
    }

    unsafe fn give(self, _: &mut Runtime, _: i64) -> Result<i64, RunError> {
        Ok(self.0 as i64)
    }
}

impl Given for () {
    fn text() -> String {
        "void".to_string()
    }

    unsafe fn give(self, _: &mut Runtime, _: i64) -> Result<i64, RunError> {
        Ok(0)
    }
}

impl Given for u32 {
    fn text() -> String {
        <u32 as Kind>::text()
    }

    unsafe fn give(self, _: &mut Runtime, _: i64) -> Result<i64, RunError> {
        Ok(i64::from(self))
    }
}

impl Given for bool {
    fn text() -> String {
        <bool as Kind>::text()
    }

    unsafe fn give(self, _: &mut Runtime, _: i64) -> Result<i64, RunError> {
        Ok(i64::from(self))
    }
}
