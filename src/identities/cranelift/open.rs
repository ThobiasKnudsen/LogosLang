// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! What a program's calls of Cranelift build in: the functions under construction, innermost
//! last, and the one module their machine code lies in. A function's code waits here until
//! everything it names is defined, so one that names a function never defined holds up no other.
//! ›Backends are identities, and lowering is keyed by them‹ [[R309]]

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::mem::ManuallyDrop;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::sync::Once;

use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::ir::{
    types, AbiParam, ArgumentPurpose, BlockCall, ExceptionTableItem, FuncRef, Function,
    GlobalValue, GlobalValueData, InstBuilder, MemFlagsData, Signature, StackSlotData,
    StackSlotKind, Type, UserFuncName, Value,
};
use cranelift_codegen::isa::{CallConv, TargetFrontendConfig, TargetIsa};
use cranelift_codegen::{CodegenError, Context};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_jit::JITModule;
use cranelift_module::{
    DataDescription, DataId, FuncId, Module, ModuleError, ModuleReloc, ModuleRelocTarget,
};

use super::super::numtype::{is_void_type, NumType};
use super::super::read::{carry_of, Carry};
use super::super::{array, by_copy, callable, fn_mod, hole, meta};
use super::way_out;
use crate::compile::{emit_copy, emit_zero, host_builder, narrow_from_i64, widen_to_i64, Lowerer};
use crate::dyad::DyadPtr;
use crate::parse::{
    EFFECT_RUNS, EFFECT_UNSEEN, FN_BCODE, FN_EFFECT, FN_INPUT, FN_OUTPUT, FN_SLOTS,
};
use crate::run::{self, interpret_step, RunError, Runtime};
use crate::store::Store;
use crate::Core;

/// What Cranelift refuses without its setting: an `I128` in a signature, more results than the
/// registers carry, the `tail` convention, and the instructions on the pinned register and
/// between stacks.
const SETTINGS: [(&str, &str); 5] = [
    ("enable_llvm_abi_extensions", "true"),
    ("enable_multi_ret_implicit_sret", "true"),
    ("preserve_frame_pointers", "true"),
    ("enable_pinned_reg", "true"),
    ("stack_switch_model", "basic"),
];

const WORD: usize = size_of::<i64>();

/// What went wrong, as Cranelift says it.
pub(super) fn says(what: impl std::fmt::Display) -> RunError {
    RunError::Cranelift(Box::new(what.to_string()))
}

/// What the seed itself cannot do, in its own words.
pub(super) fn cannot(why: impl Into<String>) -> RunError {
    RunError::NotCallable(Box::new(why.into()))
}

thread_local! {
    /// Whether this thread is in a call of Cranelift's, whose panic is told as a run error.
    static TOLD: Cell<bool> = const { Cell::new(false) };
}

/// What `work` gives, or the panic Cranelift refused it with, told in its own words alone. No
/// panic leaves here, so none reaches machine code that called.
pub(crate) fn guarded<T>(work: impl FnOnce() -> T) -> Result<T, RunError> {
    static HOOK: Once = Once::new();
    HOOK.call_once(|| {
        let before = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if !TOLD.get() {
                before(info);
            }
        }));
    });
    let outer = TOLD.replace(true);
    let done = catch_unwind(AssertUnwindSafe(work));
    TOLD.set(outer);
    done.map_err(|panic| says(run::panic_text(panic.as_ref())))
}

/// A function that a program builds.
pub(super) struct Built {
    /// Borrows the two below, so it goes before them; `None` once the program has finished it.
    builder: Option<FunctionBuilder<'static>>,
    context: *mut Context,
    scratch: *mut FunctionBuilderContext,
}

#[derive(Default)]
pub(super) struct Lists {
    pub(super) calls: Vec<BlockCall>,
    pub(super) items: Vec<ExceptionTableItem>,
    pub(super) globals: Vec<GlobalValueData>,
}

impl Built {
    fn new(id: FuncId, signature: Signature) -> Built {
        let name = UserFuncName::user(0, id.as_u32());
        let function = Function::with_name_signature(name, signature);
        let context = Box::into_raw(Box::new(Context::for_function(function)));
        let scratch = Box::into_raw(Box::new(FunctionBuilderContext::new()));
        // SAFETY: both boxes are this value's own, freed in `drop` after the builder.
        let builder = unsafe { FunctionBuilder::new(&mut (*context).func, &mut *scratch) };
        Built { builder: Some(builder), context, scratch }
    }

    /// The machine code of it, the function `id`.
    fn compiled(mut self, isa: &dyn TargetIsa, id: FuncId) -> Result<Piece, RunError> {
        if let Some(mut builder) = self.builder.take() {
            builder.seal_all_blocks();
            builder.finalize();
        }
        // SAFETY: the builder, which borrowed it, is gone.
        let context = unsafe { &mut *self.context };
        context.compile(isa, &mut ControlPlane::default()).map_err(|e| refusal(e.inner))?;
        let code = context.compiled_code().expect("the function was just compiled");
        let least = isa.function_alignment().minimum.into();
        let relocs = code.buffer.relocs().iter();
        Ok(Piece {
            id,
            alignment: u64::from(code.buffer.alignment).max(least).max(isa.symbol_alignment()),
            code: code.code_buffer().to_vec(),
            relocs: relocs.map(|r| ModuleReloc::from_mach_reloc(r, &context.func, id)).collect(),
        })
    }
}

impl Drop for Built {
    fn drop(&mut self) {
        self.builder = None;
        // SAFETY: both came from `Box::into_raw` in `new`, and the builder that borrowed them is
        // gone.
        unsafe {
            drop(Box::from_raw(self.context));
            drop(Box::from_raw(self.scratch));
        }
    }
}

/// Whose code the calls write.
#[derive(Clone, Copy)]
pub(super) enum Writes {
    /// A function that the program builds.
    Program(*mut Built),
    /// The function being compiled, for the type of one of its nodes.
    Compiler(*mut Lowerer<'static, 'static>),
}

/// A function that the calls write into, live for as long as it is open.
struct Open {
    writes: Writes,
    /// What its handles of things Cranelift passes whole stand for.
    lists: Lists,
}

impl Open {
    fn builder(&mut self) -> Option<&mut FunctionBuilder<'static>> {
        // SAFETY: both live while this is open, and nothing else uses either while a call of
        // Cranelift's runs.
        unsafe {
            match self.writes {
                Writes::Program(built) => (*built).builder.as_mut(),
                Writes::Compiler(lowerer) => Some((*lowerer).builder()),
            }
        }
    }
}

/// What `work` gives while the calls write what `writes` says.
///
/// # Safety
/// What `writes` points to must live through `work`, and nothing else use it meanwhile.
pub(super) unsafe fn within<T>(
    rt: &mut Runtime,
    writes: Writes,
    work: impl FnOnce(&mut Runtime) -> T,
) -> Result<T, RunError> {
    state(rt.store())?.open.push(Open { writes, lists: Lists::default() });
    let done = catch_unwind(AssertUnwindSafe(|| work(rt)));
    state(rt.store())?.open.pop().expect("what `work` opened is closed");
    done.map_or_else(|panic| resume_unwind(panic), Ok)
}

/// Each thing the verifier found, or the error's own text.
fn refusal(e: CodegenError) -> RunError {
    match e {
        CodegenError::Verifier(errors) => {
            says(errors.0.iter().map(|e| e.to_string()).collect::<Vec<_>>().join("\n"))
        }
        e => says(e),
    }
}

/// The module's namespace and number of a function or of data.
type Name = (u32, u32);

/// The machine code of one function, until the module takes it.
struct Piece {
    id: FuncId,
    alignment: u64,
    code: Vec<u8>,
    relocs: Vec<ModuleReloc>,
}

fn function_name(id: FuncId) -> Name {
    (0, id.as_u32())
}

impl Piece {
    /// What the code names that the module must define.
    fn names(&self) -> impl Iterator<Item = Name> + '_ {
        self.relocs.iter().filter_map(|r| match r.name {
            ModuleRelocTarget::User { namespace, index } => Some((namespace, index)),
            ModuleRelocTarget::FunctionOffset(id, _) => Some(function_name(id)),
            ModuleRelocTarget::LibCall(_) | ModuleRelocTarget::KnownSymbol(_) => None,
        })
    }
}

pub(crate) struct State {
    open: Vec<Open>,
    pub(super) signatures: Vec<Signature>,
    /// The function of the module's that a Logos function is called as from built code.
    functions: HashMap<DyadPtr, FuncId>,
    /// The leaf that a call from Logos enters through, by the function whose code goes there.
    entries: HashMap<FuncId, DyadPtr>,
    /// The pieces that wait, each under one name that its code leads to and that has no definition
    /// or waits itself.
    waiting: HashMap<Name, Vec<Piece>>,
    /// The name that each piece of `waiting` is under.
    waits_for: HashMap<Name, Name>,
    finished: HashSet<Name>,
    module: ManuallyDrop<JITModule>,
}

impl Drop for State {
    fn drop(&mut self) {
        // SAFETY: the module is taken once, here, where the store goes and no machine code runs.
        unsafe { ManuallyDrop::take(&mut self.module).free_memory() };
    }
}

/// The address of `name` in C's mathematics, which Cranelift calls where the processor has no
/// instruction, as for `floor` and `fma`. On Linux that is a library of its own, opened here the
/// first time a name is looked up, so a program without `cr` does not load it.
#[cfg(target_os = "linux")]
fn in_c_mathematics(name: &str) -> Option<*const u8> {
    use std::ffi::{c_char, c_int, c_void, CString};
    use std::sync::OnceLock;

    unsafe extern "C" {
        fn dlopen(name: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(library: *mut c_void, name: *const c_char) -> *mut c_void;
    }
    const RTLD_NOW: c_int = 2;
    static LIBRARY: OnceLock<usize> = OnceLock::new();

    let name = CString::new(name).ok()?;
    // SAFETY: both take texts that end in a zero byte, and the library is never closed, so an
    // address in it stays one.
    let at = unsafe {
        let library = *LIBRARY.get_or_init(|| dlopen(c"libm.so.6".as_ptr(), RTLD_NOW) as usize);
        if library == 0 {
            return None;
        }
        dlsym(library as *mut c_void, name.as_ptr())
    };
    (!at.is_null()).then_some(at as *const u8)
}

/// The state of `store`, made the first time a program calls Cranelift.
pub(super) fn state(store: &mut Store) -> Result<&mut State, RunError> {
    if store.cranelift.is_none() {
        let builder = host_builder(&SETTINGS).map_err(says)?;
        #[cfg(target_os = "linux")]
        let builder = {
            let mut builder = builder;
            builder.symbol_lookup_fn(Box::new(in_c_mathematics));
            builder
        };
        let module = ManuallyDrop::new(JITModule::new(builder));
        store.cranelift = Some(Box::new(State {
            open: Vec::new(),
            signatures: Vec::new(),
            functions: HashMap::new(),
            entries: HashMap::new(),
            waiting: HashMap::new(),
            waits_for: HashMap::new(),
            finished: HashSet::new(),
            module,
        }));
    }
    Ok(store.cranelift.as_mut().expect("made above"))
}

impl State {
    /// The innermost open function's builder.
    pub(super) fn builder(&mut self) -> Result<&mut FunctionBuilder<'static>, RunError> {
        let open = self.open.last_mut().and_then(Open::builder);
        open.ok_or_else(|| cannot("no function is open: `cr.function` opens one for its `build`"))
    }

    /// What the handles made in the innermost open function stand for.
    pub(super) fn lists(&mut self) -> &mut Lists {
        &mut self.open.last_mut().expect("no function is open").lists
    }

    /// The compiler whose function is the innermost open one.
    pub(super) fn compiler(&self) -> Option<*mut Lowerer<'static, 'static>> {
        match self.open.last()?.writes {
            Writes::Compiler(lowerer) => Some(lowerer),
            Writes::Program(_) => None,
        }
    }

    /// The innermost open function, one that the program builds.
    fn built(&mut self) -> Result<&mut Built, RunError> {
        self.builder()?;
        match self.open.last().expect("read above").writes {
            // SAFETY: it lives while it is open, and `self` is borrowed for as long as this is.
            Writes::Program(built) => Ok(unsafe { &mut *built }),
            Writes::Compiler(_) => Err(cannot(
                "a translation writes into the function being compiled, which it cannot end and \
                 whose module holds no function or data of `cr`'s",
            )),
        }
    }

    /// End the building of the innermost open function, as `FunctionBuilder::finalize` does.
    pub(super) fn finalize(&mut self) -> Result<(), RunError> {
        let builder = self.built()?.builder.take();
        builder.expect("read above").finalize();
        Ok(())
    }

    pub(super) fn config(&self) -> TargetFrontendConfig {
        self.module.target_config()
    }

    pub(super) fn declare(&mut self, signature: &Signature) -> Result<FuncId, RunError> {
        self.module.declare_anonymous_function(signature).map_err(says)
    }

    /// The function `id` for calls from the innermost open one. Its code may lie anywhere, so it
    /// is called by its whole address.
    pub(super) fn refer(&mut self, id: FuncId) -> Result<FuncRef, RunError> {
        let builder: *mut _ = self.built()?.builder.as_mut().expect("read above");
        // SAFETY: the builder is no part of `self`.
        Ok(function_in(&mut self.module, unsafe { &mut *(*builder).func }, id))
    }

    pub(super) fn declare_data(&mut self, writable: bool) -> Result<DataId, RunError> {
        self.module.declare_anonymous_data(writable, false).map_err(says)
    }

    pub(super) fn define_data(
        &mut self,
        id: DataId,
        contents: Vec<u8>,
        align: u64,
    ) -> Result<(), RunError> {
        let mut data = DataDescription::new();
        data.define(contents.into_boxed_slice());
        data.set_align(align);
        self.module.define_data(id, &data).map_err(says)?;
        self.module.finalize_definitions().map_err(says)?;
        let name = (1, id.as_u32());
        self.finished.insert(name);
        self.settle(name, None)
    }

    /// The data `id` in the innermost open function, reached as [`State::refer`] reaches a
    /// function.
    pub(super) fn refer_data(&mut self, id: DataId) -> Result<GlobalValue, RunError> {
        let builder: *mut _ = self.built()?.builder.as_mut().expect("read above");
        // SAFETY: the builder is no part of `self`.
        let func = unsafe { &mut *(*builder).func };
        let value = self.module.declare_data_in_func(id, func);
        if let GlobalValueData::Symbol { colocated, .. } = &mut func.global_values[value] {
            *colocated = false;
        }
        Ok(value)
    }

    /// Compile `built`, the function `id`, and give the module every piece whose names are all
    /// defined now.
    fn define(&mut self, id: FuncId, built: Built) -> Result<(), RunError> {
        let name = function_name(id);
        if self.finished.contains(&name) || self.waits_for.contains_key(&name) {
            return Err(says(ModuleError::DuplicateDefinition(id.to_string())));
        }
        let piece = guarded(|| built.compiled(self.module.isa(), id))??;
        self.settle(name, Some(piece))
    }

    /// Define `id` by what `build` writes into it.
    fn write(
        &mut self,
        id: FuncId,
        build: impl FnOnce(&mut FunctionBuilder, &mut JITModule, &[Value]),
    ) -> Result<(), RunError> {
        let signature = self.module.declarations().get_function_decl(id).signature.clone();
        let mut built = Built::new(id, signature);
        if let Some(builder) = &mut built.builder {
            let block = builder.create_block();
            builder.append_block_params_for_function_params(block);
            builder.switch_to_block(block);
            let params = builder.block_params(block).to_vec();
            build(builder, &mut self.module, &params);
        }
        self.define(id, built)
    }

    /// The name without a definition that `name` waits for, or `name` where it does not wait.
    fn undefined(&self, mut name: Name) -> Name {
        while let Some(&next) = self.waits_for.get(&name) {
            name = next;
        }
        name
    }

    fn wait(&mut self, missing: Name, piece: Piece) {
        self.waits_for.insert(function_name(piece.id), missing);
        self.waiting.entry(missing).or_default().push(piece);
    }

    /// `name` has a definition now, `piece` or data: give the module each piece that waited for
    /// it and leads to nothing undefined any more, and let the others wait for what they lack.
    fn settle(&mut self, name: Name, piece: Option<Piece>) -> Result<(), RunError> {
        let mut pieces = Vec::new();
        if let Some(piece) = piece {
            let mut names = piece.names().filter(|n| !self.finished.contains(n));
            let lacks = names.find_map(|n| Some(self.undefined(n)).filter(|n| *n != name));
            drop(names);
            if let Some(missing) = lacks {
                self.wait(missing, piece);
                return Ok(());
            }
            pieces.push(piece);
        }
        let mut reached = vec![name];
        while let Some(name) = reached.pop() {
            self.waits_for.remove(&name);
            let waited = self.waiting.remove(&name).unwrap_or_default();
            reached.extend(waited.iter().map(|p| function_name(p.id)));
            pieces.extend(waited);
        }
        let places: HashMap<Name, usize> =
            pieces.iter().enumerate().map(|(i, p)| (function_name(p.id), i)).collect();
        let mut named_by = vec![Vec::new(); pieces.len()];
        let mut lacking = Vec::new();
        for (i, piece) in pieces.iter().enumerate() {
            for name in piece.names().filter(|n| !self.finished.contains(n)) {
                match places.get(&name) {
                    Some(&named) => named_by[named].push(i),
                    None => lacking.push((i, self.undefined(name))),
                }
            }
        }
        let mut lacks = vec![None; pieces.len()];
        while let Some((i, missing)) = lacking.pop() {
            if lacks[i].is_none() {
                lacks[i] = Some(missing);
                lacking.extend(named_by[i].iter().map(|&by| (by, missing)));
            }
        }
        let mut now = Vec::new();
        for (piece, missing) in pieces.into_iter().zip(lacks) {
            match missing {
                Some(missing) => self.wait(missing, piece),
                None => now.push(piece),
            }
        }
        if now.is_empty() {
            return Ok(());
        }
        guarded(|| {
            for piece in &now {
                let Piece { id, alignment, code, relocs } = piece;
                let defined = self.module.define_function_bytes(*id, *alignment, code, relocs);
                defined.map_err(says)?;
            }
            self.module.finalize_definitions().map_err(says)
        })??;
        for piece in now {
            self.finished.insert(function_name(piece.id));
            if let Some(leaf) = self.entries.remove(&piece.id) {
                let entry = self.module.get_finalized_function(piece.id) as usize;
                // SAFETY: the leaf is the one `declare_logos` minted, and the code lives as long
                // as the store.
                unsafe { callable::install_entry(leaf, entry) };
            }
        }
        Ok(())
    }
}

fn function_in(module: &mut JITModule, func: &mut Function, id: FuncId) -> FuncRef {
    let function = module.declare_func_in_func(id, func);
    func.dfg.ext_funcs[function].colocated = false;
    function
}

/// Define `id` by what the Logos function `build` calls while it is open.
///
/// # Safety
/// `build` must be a `fn () -> void` from the store.
pub(super) unsafe fn define(rt: &mut Runtime, id: FuncId, build: DyadPtr) -> Result<(), RunError> {
    let held = state(rt.store())?;
    let signature = guarded(|| held.module.declarations().get_function_decl(id).signature.clone())?;
    let mut built = Built::new(id, signature);
    within(rt, Writes::Program(&mut built), |rt| rt.apply_values(build, &[]))??;
    state(rt.store())?.define(id, built)
}

/// How a Logos function's arguments and result pass: each argument's word in a call's block with
/// what it carries, what the result carries, and the block's words.
struct Passing {
    params: Vec<(usize, Carry)>,
    output: Option<Carry>,
    words: usize,
}

impl Passing {
    /// # Safety
    /// `f` must be a `fn` node from the store.
    unsafe fn of(types: &Core, f: DyadPtr) -> Result<Passing, RunError> {
        let carried = |ty| carry_of(types, ty).ok_or(RunError::NoLayout(ty));
        let params = by_copy::slots(types, f)
            .map(|slot| Ok((slot.word, carried(hole::type_in(slot.param))?)))
            .collect::<Result<_, RunError>>()?;
        let (_, output) = fn_mod::call_parts(types, f).expect("a function has its parts");
        let output = if is_void_type(output) { None } else { Some(carried(output)?) };
        Ok(Passing { params, output, words: by_copy::words(types, f) })
    }

    fn gives_bytes(&self) -> bool {
        matches!(self.output, Some(Carry::Bytes(_)))
    }

    /// The signature a built function of it has: each argument as Cranelift's own type, a
    /// record's by the address of its bytes, and the run's context last. A result that is a
    /// record is written where the first parameter says.
    fn signature(&self, call_conv: CallConv) -> Signature {
        let mut signature = Signature::new(call_conv);
        if self.gives_bytes() {
            let place = AbiParam::special(types::I64, ArgumentPurpose::StructReturn);
            signature.params.push(place);
        }
        signature.params.extend(self.params.iter().map(|&(_, c)| AbiParam::new(passed_as(c))));
        signature.params.push(AbiParam::special(types::I64, ArgumentPurpose::VMContext));
        if let Some(Carry::Word(nt)) = self.output {
            signature.returns.push(AbiParam::new(nt.cranelift_type()));
        }
        signature
    }

    /// A call of `body`, a function of [`Passing::signature`], with the arguments that lie in the
    /// block at `argv`: what [`way_out::enter`] calls. A record's place is zero before the body
    /// writes it, so what the body leaves unwritten is no leftover of the memory.
    fn unpack(&self, b: &mut FunctionBuilder, body: FuncRef, params: &[Value]) {
        let &[context, argv] = params else { unreachable!("`unpacked` has two parameters") };
        let flags = MemFlagsData::new();
        let mut args = Vec::with_capacity(self.params.len() + 2);
        if let Some(Carry::Bytes(width)) = self.output {
            let place = b.ins().load(types::I64, flags, argv, 0);
            emit_zero(b, flags, place, 0, width);
            args.push(place);
        }
        for &(word, carry) in &self.params {
            args.push(match carry {
                Carry::Word(nt) => {
                    let word = b.ins().load(types::I64, flags, argv, (word * WORD) as i32);
                    narrow_from_i64(b, word, nt)
                }
                Carry::Bytes(_) => b.ins().iadd_imm(argv, (word * WORD) as i64),
            });
        }
        args.push(context);
        let call = b.ins().call(body, &args);
        let given = match self.output {
            None => b.ins().iconst(types::I64, 0),
            Some(Carry::Bytes(_)) => args[0],
            Some(Carry::Word(nt)) => {
                let given = b.inst_results(call)[0];
                widen_to_i64(b, given, nt)
            }
        };
        b.ins().return_(&[given]);
    }

    /// The other way round: a body of [`Passing::signature`] that has the interpreter apply `f`,
    /// which jumps where `f` is compiled.
    fn pack(
        &self,
        b: &mut FunctionBuilder,
        config: TargetFrontendConfig,
        f: DyadPtr,
        params: &[Value],
    ) {
        let flags = MemFlagsData::new();
        let size = (self.words.max(1) * WORD) as u32;
        let align = WORD.trailing_zeros() as u8;
        let block = StackSlotData::new(StackSlotKind::ExplicitSlot, size, align);
        let block = b.create_sized_stack_slot(block);
        let argv = b.ins().stack_addr(types::I64, block, 0);
        let (&context, mut params) = params.split_last().expect("the context is last");
        if self.gives_bytes() {
            b.ins().store(flags, params[0], argv, 0);
            params = &params[1..];
        }
        for (&(word, carry), &param) in self.params.iter().zip(params) {
            let at = word * WORD;
            match carry {
                Carry::Word(nt) => {
                    let word = widen_to_i64(b, param, nt);
                    b.ins().store(flags, word, argv, at as i32);
                }
                Carry::Bytes(width) => {
                    let to = b.ins().iadd_imm(argv, at as i64);
                    emit_copy(b, config, flags, to, param, width);
                }
            }
        }
        let mut signature = Signature::new(b.func.signature.call_conv);
        signature.params = vec![AbiParam::new(types::I64); 4];
        signature.returns = vec![AbiParam::new(types::I64)];
        let signature = b.import_signature(signature);
        let entry = way_out::call_logos as *const () as i64;
        let [entry, f, words] =
            [entry, f as i64, self.words as i64].map(|n| b.ins().iconst(types::I64, n));
        let call = b.ins().call_indirect(signature, entry, &[context, f, words, argv]);
        let given = b.inst_results(call)[0];
        match self.output {
            Some(Carry::Word(nt)) => {
                let given = narrow_from_i64(b, given, nt);
                b.ins().return_(&[given]);
            }
            _ => {
                b.ins().return_(&[]);
            }
        }
    }
}

fn passed_as(carry: Carry) -> Type {
    match carry {
        Carry::Word(nt) => NumType::cranelift_type(nt),
        Carry::Bytes(_) => types::I64,
    }
}

/// A new function of the Logos signature `shape`, whose body is still to be defined.
///
/// # Safety
/// `shape` must be a signature, a type node from the store.
pub(super) unsafe fn declare_logos(rt: &mut Runtime, shape: DyadPtr) -> Result<DyadPtr, RunError> {
    let types = rt.types();
    let store = rt.store();
    let effect = (EFFECT_RUNS | EFFECT_UNSEEN).to_ne_bytes();
    let mut words = [std::ptr::null_mut(); FN_SLOTS];
    words[FN_INPUT] = meta::signature_input_of(shape);
    words[FN_OUTPUT] =
        *array::items(meta::mint_key_of(shape)).last().expect("a signature ends in its output");
    words[FN_EFFECT] = store.alloc_blob(types.numtypes[NumType::U64 as usize], &effect);
    let leaf = callable::mint(
        store,
        types.callable_,
        undefined as *const () as usize,
        types.conv_container,
    );
    words[FN_BCODE] = leaf;
    let f = store.alloc_words(shape, &words);
    let passing = Passing::of(types, f)?;
    let state = state(store)?;
    let call_conv = state.module.isa().default_call_conv();
    let body = state.declare(&passing.signature(call_conv))?;
    state.functions.insert(f, body);
    let of_words = |call_conv, params| {
        let mut signature = Signature::new(call_conv);
        signature.params = vec![AbiParam::new(types::I64); params];
        signature.returns = vec![AbiParam::new(types::I64)];
        signature
    };
    let unpacked = state.declare(&of_words(CallConv::Tail, 2))?;
    let entry = state.declare(&of_words(call_conv, 3))?;
    state.entries.insert(entry, leaf);
    state.write(unpacked, |b, module, params| {
        let body = function_in(module, b.func, body);
        passing.unpack(b, body, params);
    })?;
    state.write(entry, |b, module, params| {
        let unpacked = function_in(module, b.func, unpacked);
        way_out::enter(b, unpacked, params);
    })?;
    Ok(f)
}

/// Where a call enters a function before its body is defined.
unsafe extern "C" fn undefined(ctx: *mut run::Context, _: *const i64, _: usize) -> i64 {
    interpret_step(ctx, |_| {
        Err(cannot("this function, or one that it names, is declared and not defined"))
    })
}

/// The module's function that the Logos function `f` is called as: the one it was declared with,
/// or, for a function written in Logos, one that calls it.
///
/// # Safety
/// `f` must be a `fn` node from the store.
pub(super) unsafe fn called_as(rt: &mut Runtime, f: DyadPtr) -> Result<FuncId, RunError> {
    let types = rt.types();
    let state = state(rt.store())?;
    if let Some(&id) = state.functions.get(&f) {
        return Ok(id);
    }
    let passing = Passing::of(types, f)?;
    let id = state.declare(&passing.signature(state.module.isa().default_call_conv()))?;
    state.write(id, |b, module, params| passing.pack(b, module.target_config(), f, params))?;
    state.functions.insert(f, id);
    Ok(id)
}
