// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! `run`: execute a node. One primitive with no tables: a user function
//! applies (a jump to installed code, or a walk of its body); everything else
//! jumps to the callable leaf in its op slot. Scalars ride an `i64` bit-container.
//! DESIGN ›The callable ground is `@exec`‹.

use std::borrow::Borrow;
use std::collections::HashMap;

use crate::binding::{Denoted, Frame, Storage};
use crate::dyad;
use crate::dyad::{Dyad, DyadPtr};
use crate::identities::by_copy;
use crate::identities::cranelift::way_out::WayOut;
use crate::identities::meta::{self, WrittenFields};
use crate::identities::numtype::NumType;
use crate::identities::read::{denoted_kind, Dispatch, Path, Read};
use crate::parse::{fn_frame_size, FN_BCODE, FN_BODY, FN_INPUT, FN_OUTPUT};

#[cfg(test)]
thread_local! {
    /// How many times [`Runtime::stands`] was asked on this thread.
    pub(crate) static STANDS_ASKED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// What a `seed-native` callable's entry points at: takes the application
/// node, returns its scalar result.
pub type RunFn = fn(&mut Runtime<'_>, DyadPtr) -> Result<i64, RunError>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunError {
    /// A function with neither `bcode` nor a `body`.
    NotRunnable(DyadPtr),
    /// `f.compile()` on a value that is not a function.
    NotAFunction(DyadPtr),
    /// An operand record with nothing in its op slot (the tape's path markers).
    NoLeaf,
    /// A frame place read with no call in progress.
    NoActivation,
    /// A place declared and never filled.
    Uninitialized,
    /// A record instance or hole read as one value.
    NoWholeRead,
    /// A parse placed into a tape cell a value that is freed as the parse ends; the name that
    /// owns it, where one does.
    EndsWithParse(Option<Box<String>>),
    /// A parse placed a line over a value of its own that would keep what a word that can change
    /// later holds now: that value's name and the word, each where it has one.
    Freezes(Box<(Option<String>, Option<String>)>),
    /// `lex` handed something other than a string.
    NotText,
    /// `print` failed to write stdout; the I/O error's sentence.
    Output(Box<String>),
    /// `abort «…»` ran; its quote's text.
    Aborted(Box<String>),
    /// A `?` written in place of code was reached; where it is written.
    Unwritten(Box<String>),
    /// A raise ran where nothing takes its error: the category as it is declared, `error.X`,
    /// and the message.
    Raised(Box<(String, String)>),
    /// A tape affordance with no tape behind its receiver.
    NoTape,
    /// A tape index the tape does not hold.
    OffTape,
    /// A map read at a key it does not hold, where the value type cannot hold `?`.
    MissingKey,
    /// `m[k]` or `m[k] = v` where `m` holds `?`, no map.
    UnknownMap,
    /// A `dyad` key that owns memory, whose copy, which a map's entry keeps, is another key.
    KeyOwnsMemory,
    /// `t[k].:name` on a cell holding no named binding.
    NoName,
    /// A tape cell checked to hold a type holds something else by the time it is read.
    CellNotAType,
    /// A cell, line or field of the parse's node, read as a number type, `bool` or a pointer
    /// while the parse runs, holds no constant of it; the type as the message names it.
    NotAConstant(Box<String>),
    /// A cell or line checked against a type a Logos `parse` builds holds no value of it.
    CellNotANode,
    /// `insert` of a null fragment.
    NoFragment,
    /// `==` or `!=` between a type and a piece of tape of other than one node; how many it holds.
    NotOneNode(usize),
    /// `tape.construct` over a tape no running constructor was handed.
    ConstructOffPass,
    /// A part of `fn`'s parse that is Rust's, on a tape no running constructor was handed, or over
    /// parameters that were not the last it read.
    FnOffPass,
    /// `tape.construct` from a node at or left of the parse's own; the `from` given.
    ConstructFrom(i64),
    /// The receiver holds no node, or the node has no slots.
    NoThis,
    /// A parse read or wrote a field of `tape[0]` while the cell still held the type.
    FieldBeforeStamp,
    /// `tape[0].type = T` with a `T` whose new node is not said: no type, or a type other than
    /// `type` whose values are not nodes.
    StampNotANodeType,
    /// A parse read or wrote a field the type it stamped as it ran does not have.
    NoFieldNamed(Box<String>),
    /// A field of a node its constructor never wrote, by its index among the fields.
    UnfilledField(usize),
    /// A negative index.
    BadIndex(i64),
    /// An index at or past the end of what it reads.
    PastEnd { index: i64, size: usize },
    /// A number no text of the list of all texts has.
    NoSuchText(u32),
    /// A byte of a listed text a word was asked for at, inside a character.
    InsideCharacter(u32),
    /// A word that depends on the word that ends at `byte` of the listed text `text`, which was read
    /// in two ways.
    ReadTwoWays { text: u32, byte: u32 },
    /// A negative cell count in `alloc`.
    BadCount(i64),
    /// A pointer whose pointee is neither scalar nor pointer.
    NotDerefable,
    /// A construction of a type with no field layout.
    NoLayout(DyadPtr),
    /// A sequence node with no expression array.
    EmptyScope,
    /// A node handed to `here`'s reads that is not a scope.
    NotAScope(DyadPtr),
    /// The allocator refused an `alloc`.
    OutOfMemory,
    /// A teardown of a place whose type carries no destructor.
    NoDestructor(DyadPtr),
    /// NaN or an infinity converted into an integer type.
    NoWholeNumber,
    /// Arithmetic on `rational_number` values with no value: a division by zero, or past an
    /// `i64` fraction.
    RationalArithmetic,
    /// A call's argument count differs from the callee's parameter count.
    ArityMismatch,
    /// `f.compile()` under a runtime with no compiler: parse-time evaluation.
    CompilerUnavailable,
    /// `f.compile()` failed; the rendered compile error, boxed so every `run`
    /// frame's `Result` stays one word.
    CompileFailed(Box<String>),
    /// The interpreter panicked under compiled code; the panic's message,
    /// carried back across the machine-code boundary as a checked error.
    Faulted(Box<String>),
    /// Cranelift refused a call that the program made of it, in these words of its own.
    Cranelift(Box<String>),
    /// A call under `cr`, or of a function built there, that the seed cannot make, and why.
    NotCallable(Box<String>),
    /// The run nested deeper than its stack holds: calls, or nodes inside one call.
    TooDeep,
    /// Not an error: `return X` on its way out to the call it leaves, which
    /// takes the value.
    Return(i64),
    /// A read or write through a pointer holding nothing.
    NullPointer,
    /// A read of a union's member while the union holds another, named first, or none.
    UnionHolds(Box<(Option<String>, String)>),
    /// A line built over the node a `dyad` place held found one of another type there when it
    /// ran.
    HeldNodeReplaced,
    /// `lex «…»` under a runtime with no lexer attached; only the parser attaches one.
    NoLexer,
    /// `lex «…»` met text nothing spells; the resolve error's sentence.
    Lex(Box<String>),
    /// `caller.scope` outside a Logos constructor's run.
    NoCaller,
    /// `caller` read as a value; the seed reads `caller.scope` only.
    CallerSpot,
    /// `⊆` over two different types that are not both integer types.
    UnsettledInclusion,
    /// The parser refused what the code that runs asked of it; the error has no place of its own.
    Parse(Box<crate::parse::ParseError>),
    /// What a constructor asked for of its tape's line, a cell or a step of `fn`, failed to parse,
    /// and the parser of that line has placed the error.
    OnTape(Box<crate::parse::ParseError>),
    /// A `type (…)` held in a body, or a line that waits for the run, ran where no parser is
    /// running the pass.
    NoParser,
    /// A word built in Rust, or the end of a line or a scope, in no scope identities/scope.logos
    /// reads.
    NoLogosScope,
    /// A held `type (…)` failed to build at its call; the rendered parse error.
    MintFailed(Box<String>),
    /// An `inline` ran where no `macro` runs, as a function written inside one and called later.
    InlineOutsideMacro,
    /// A line that waits for the run failed to parse when it ran; the rendered parse error.
    WaitFailed(Box<String>),
    /// A line that waited for the run, where nothing lands its value, gave one, which would pass
    /// out of its block or is refused there; the rendered line and why; stand-in for #697.
    HeldValueThrown(Box<String>),
    /// A value the pass ran early, with an end of its own, read again after something took it.
    StoodTaken,
    /// A read of the value a line holds for a node, where no line holds one.
    NotKept,
    /// A type minted through `type_mint` before the start read the file that declares it; that
    /// file's path.
    TypeMintUnread(&'static str),
}

impl RunError {
    /// Text that `lex «…»` or a step of the lexer met and nothing spells.
    pub(crate) fn unlexed(e: &crate::parse::ResolveError) -> Self {
        RunError::Lex(Box::new(crate::report::resolve_message(e)))
    }
}

/// A call in flight, or a waiting line, on the stack of what runs it: what such a line, once
/// parsed, is asked against ([`crate::parse`]). Machine code lists a call only where a waiting line
/// may run under it.
#[derive(Clone, Copy)]
#[repr(C)]
pub(crate) struct Running {
    /// The one around it, or null.
    pub(crate) outer: *const Running,
    /// The function called; null for a waiting line.
    pub(crate) f: DyadPtr,
    /// The node of the call or the line; null for a call no node holds.
    pub(crate) node: DyadPtr,
}

impl Running {
    /// The one around it.
    ///
    /// # Safety
    /// Neither may have returned.
    pub(crate) unsafe fn around(self) -> Option<Running> {
        self.outer.as_ref().copied()
    }
}

/// What compiled code reaches the run through, its first argument. The fields
/// machine code reads sit first, at the offsets the compiler takes with `offset_of!`.
/// DESIGN ›The calling convention is not part of `@exec`‹.
#[repr(C)]
pub struct Context {
    /// The lowest address the run's stack may reach ([`crate::stack::limit`]): the
    /// interpreter and each compiled prologue fault rather than go under it.
    pub stack_limit: usize,
    /// The program frame's base, the store's arena: a top-level or `static` place is an
    /// offset from it.
    pub root: *mut u8,
    /// How many faults were parked in this run, never reset: compiled code leaves the moment
    /// it reads a count above the one it last saw, a fault its cleanup meets included.
    pub faults: usize,
    /// The innermost call or waiting line in flight, or null.
    pub(crate) running: *const Running,
    /// The checked error a step under compiled code raised; an `extern "C"`
    /// function cannot return it, so the runtime reads it back the moment the
    /// machine code returns.
    pending: Option<RunError>,
    /// The runtime this context belongs to, for a step compiled code hands
    /// back to the seed; set at every jump, since a runtime may move between them.
    runtime: *mut Runtime<'static>,
    /// Where a run error under code a program built leaves that code; written only by the entries
    /// of such code, and read only below one.
    pub(crate) way_out: *const WayOut,
}

impl Context {
    fn new() -> Self {
        Context {
            stack_limit: crate::stack::limit(),
            root: std::ptr::null_mut(),
            faults: 0,
            running: std::ptr::null(),
            pending: None,
            runtime: std::ptr::null_mut(),
            way_out: std::ptr::null(),
        }
    }
}

/// The runtime whose machine code is running, for a step it hands back to the seed.
///
/// # Safety
/// `ctx` must be the context a running artifact was called with.
pub(crate) unsafe fn runtime_of(ctx: *mut Context) -> *mut Runtime<'static> {
    (*ctx).runtime
}

/// Jump to compiled code of the one signature ([`MachineFn`]).
///
/// # Safety
/// `p` must point at live machine code of that signature; `ctx` must be the
/// context of the runtime making the jump.
unsafe fn call_machine(p: *const u8, ctx: *mut Context, args: &[i64]) -> i64 {
    let f = std::mem::transmute::<*const u8, MachineFn>(p);
    f(ctx, args.as_ptr(), args.len())
}

/// The one signature every compiled function has: the run's context, the argument
/// block the caller owns, its length in 8-byte words, and the result container; one
/// shape for every arity. DESIGN ›Operands travel on the stack‹.
pub type MachineFn = unsafe extern "C" fn(*mut Context, *const i64, usize) -> i64;

/// The jump a compiled caller makes into a callee that is not compiled: the
/// context's runtime applies the callee by value.
///
/// # Safety
/// Called only by compiled code the seed emitted, with the context it was
/// called with: `fn_node` a `fn` node from the store, `argv` its argument
/// block of `argc` words.
pub unsafe extern "C" fn interpret_call(
    ctx: *mut Context,
    fn_node: *mut Dyad,
    argc: usize,
    argv: *const i64,
) -> i64 {
    // SAFETY: `argv` holds `argc` words; `fn_node` is the fn the caller baked.
    interpret_step(ctx, |rt| unsafe {
        let args = if argc == 0 { &[][..] } else { std::slice::from_raw_parts(argv, argc) };
        rt.apply_values(fn_node, args)
    })
}

/// [`interpret_call`] of a call its caller listed in [`Context::running`].
///
/// # Safety
/// As [`interpret_call`].
pub(crate) unsafe extern "C" fn interpret_listed_call(
    ctx: *mut Context,
    fn_node: *mut Dyad,
    argc: usize,
    argv: *const i64,
) -> i64 {
    // SAFETY: as [`interpret_call`].
    interpret_step(ctx, |rt| unsafe {
        let args = if argc == 0 { &[][..] } else { std::slice::from_raw_parts(argv, argc) };
        rt.apply_listed(fn_node, args)
    })
}

/// A step compiled code hands the interpreter. An error or a panic is parked in the context
/// and 0 returned, since neither may cross into machine code.
///
/// # Safety
/// Called only from a function compiled code called, with the context it was called with.
pub(crate) unsafe fn interpret_step(
    ctx: *mut Context,
    step: impl FnOnce(&mut Runtime) -> Result<i64, RunError>,
) -> i64 {
    let rt = runtime_of(ctx);
    // SAFETY: `rt` is the runtime that made this very jump, live for its duration.
    let depth = unsafe { (*rt).depth() };
    // SAFETY: as above.
    let outcome =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| step(unsafe { &mut *rt })));
    // The machine code's way out calls back in to end what it holds before the park
    // surfaces, so the interpreter's mid-call state is unwound here.
    // SAFETY: as above.
    let restore = move || unsafe { (*rt).back_to(depth) };
    match outcome {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            restore();
            // SAFETY: `ctx` is the live runtime's context.
            unsafe { park(ctx, e) };
            0
        }
        Err(panic) => {
            restore();
            let msg = panic_text(panic.as_ref());
            // SAFETY: as above.
            unsafe { park(ctx, RunError::Faulted(Box::new(msg))) };
            0
        }
    }
}

/// What a caught panic says.
pub(crate) fn panic_text(panic: &(dyn std::any::Any + Send)) -> String {
    let text = panic.downcast_ref::<String>().map(String::as_str);
    text.or_else(|| panic.downcast_ref::<&str>().copied()).unwrap_or("unknown panic").to_string()
}

/// The fault a compiled read or write through a null pointer raises: parked
/// in the context as [`interpret_call`] parks one; the code leaves before the zero is read.
///
/// # Safety
/// Called only by compiled code, on the null arm of a pointer guard, with the
/// context it was called with.
pub unsafe extern "C" fn park_null_pointer(ctx: *mut Context) -> i64 {
    park(ctx, RunError::NullPointer);
    0
}

/// A float converted into an integer type in compiled code, by the interpreter's own
/// [`apply_cast`](crate::identities::numtype::apply_cast); NaN or an infinity is parked as the
/// fault the interpreter raises.
///
/// # Safety
/// Called only by compiled code, with the context it was called with; `from` and `to` are
/// number type tags.
pub unsafe extern "C" fn convert_float_to_int(
    ctx: *mut Context,
    v: i64,
    from: i64,
    to: i64,
) -> i64 {
    use crate::identities::numtype::{apply_cast, NumType};
    match apply_cast(NumType::from_tag(from as u8), NumType::from_tag(to as u8), v) {
        Some(bits) => bits,
        None => {
            park(ctx, RunError::NoWholeNumber);
            0
        }
    }
}

/// Every fault is counted, so the machine code that reads the count leaves; the first one
/// parked stays the one shown, a later one being met by that code's cleanup.
///
/// # Safety
/// `ctx` must be the context of the runtime whose machine code is running.
unsafe fn park(ctx: *mut Context, e: RunError) {
    (*ctx).faults += 1;
    (*ctx).pending.get_or_insert(e);
}

/// The fault a compiled prologue raises under the stack limit, parked as
/// [`park_null_pointer`]'s is.
///
/// # Safety
/// As [`park_null_pointer`], on the over-limit arm of a prologue.
pub unsafe extern "C" fn park_too_deep(ctx: *mut Context) -> i64 {
    park(ctx, RunError::TooDeep);
    0
}

/// A frame larger than this gets a dedicated chunk of its own size.
const STACK_CHUNK: usize = 64 * 1024;

/// The interpreter's activation stack: a LIFO bump allocation of in-flight
/// frames. Chunked so a live frame's address never moves (a frame lies wholly
/// in one chunk, a chunk never reallocates), which keeps `&local` valid for its call.
struct FrameStack {
    chunks: Vec<Box<[u8]>>,
    /// Index of the chunk the cursor is in. Meaningless while `chunks` is empty.
    chunk: usize,
    /// Byte offset of the next free byte in the current chunk.
    cursor: usize,
    /// The rooms of the values with an end of their own the pass ran early, each as the node
    /// standing in its place (`identities::ran`), oldest first; their tops only rise.
    rooms: Vec<Room>,
    /// Which of them is the last one of a node's.
    room_of: HashMap<DyadPtr, usize>,
}

/// The room of a value that waits for its line's end.
struct Room {
    node: DyadPtr,
    stood: Stood,
    /// Where the stack ended when the value began to wait.
    top: StackMark,
    /// The lowest mark asked for while it waited: nothing but waiting values lies between.
    back: StackMark,
}

#[derive(Clone, Copy, PartialEq)]
enum Stood {
    Waits,
    /// Something took it, which may hold it to its line's end.
    Taken,
    /// Its line has ended.
    Over,
}

/// The (chunk, cursor) to restore when a call or a line is done; held on the Rust stack
/// across the body walk.
pub(crate) type StackMark = (usize, usize);

impl FrameStack {
    fn new() -> Self {
        FrameStack {
            chunks: Vec::new(),
            chunk: 0,
            cursor: 0,
            rooms: Vec::new(),
            room_of: HashMap::new(),
        }
    }

    fn mark(&self) -> StackMark {
        (self.chunk, self.cursor)
    }

    /// Claim `size` zeroed bytes wholly inside one chunk, valid until the
    /// matching release. A zero-size frame returns a dangling, never-read base.
    fn alloc(&mut self, size: usize) -> *mut u8 {
        if size == 0 {
            return std::ptr::NonNull::dangling().as_ptr();
        }
        if self.chunks.is_empty() {
            self.chunks.push(vec![0u8; STACK_CHUNK.max(size)].into_boxed_slice());
            self.chunk = 0;
            self.cursor = 0;
        } else if self.cursor + size > self.chunks[self.chunk].len() {
            // Move to the next chunk, reusing a retained one when it is big enough.
            if self.chunk + 1 >= self.chunks.len() || self.chunks[self.chunk + 1].len() < size {
                self.chunks.truncate(self.chunk + 1);
                self.chunks.push(vec![0u8; STACK_CHUNK.max(size)].into_boxed_slice());
            }
            self.chunk += 1;
            self.cursor = 0;
        }
        // Re-zeroed on reuse: an uninitialized declaration must read the same
        // zero the compiled tier's zeroed slot gives.
        let claim = &mut self.chunks[self.chunk][self.cursor..self.cursor + size];
        claim.fill(0);
        let base = claim.as_mut_ptr();
        self.cursor += size;
        base
    }

    /// Gives back the room above `mark`, but for what a value that still waits lies in, whose
    /// room goes once its line has ended (›A scope lays out its declarations; a use reaches the
    /// offset through its binding‹ [[R294]]).
    #[inline]
    fn release(&mut self, mark: StackMark) {
        let to = if self.rooms.is_empty() { mark } else { self.above_waiting(mark) };
        (self.chunk, self.cursor) = to;
    }

    /// Where a release to `mark` goes back to, the rooms it gives back forgotten.
    fn above_waiting(&mut self, mut mark: StackMark) -> StackMark {
        while let Some(room) = self.rooms.last_mut() {
            if mark > room.top {
                break;
            }
            match room.stood {
                Stood::Waits => {
                    room.back = room.back.min(mark);
                    return room.top;
                }
                Stood::Taken if mark == room.top => break,
                Stood::Taken => {}
                Stood::Over => mark = mark.min(room.back),
            }
            let node = room.node;
            self.rooms.pop();
            if self.room_of.get(&node) == Some(&self.rooms.len()) {
                self.room_of.remove(&node);
            }
        }
        mark
    }

    /// The value `node` stands for waits for its line's end, in room below where the stack ends.
    fn stand(&mut self, node: DyadPtr) {
        let top = self.mark();
        self.room_of.insert(node, self.rooms.len());
        self.rooms.push(Room { node, stood: Stood::Waits, top, back: top });
    }

    fn stood(&mut self, node: DyadPtr) -> Option<&mut Stood> {
        let &at = self.room_of.get(&node)?;
        Some(&mut self.rooms[at].stood)
    }
}

/// One frame in flight: the program's, then each interpreted call's, innermost last.
/// DESIGN ›The pass runs only as far as it must, in order, and never twice‹: the frame keeps
/// the cursor of each scope it has started running.
struct Activation {
    /// The frame's base: a place reads `base + offset`.
    base: *mut u8,
    /// The [`frame_record`] of the `fn` this frame is a call of; null for the program's.
    record: DyadPtr,
    cursors: Vec<(DyadPtr, Cursor)>,
}

/// How far the pass ran a scope's lines in a frame: its run starts at line `at`, or, where line
/// `at` gave the scope its value, ends there with that value.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Cursor {
    pub at: usize,
    pub given: Option<i64>,
}

impl Activation {
    fn new(base: *mut u8, record: DyadPtr) -> Self {
        Activation { base, record, cursors: Vec::new() }
    }
}

/// The fresh node a type's own `parse` is running over.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Fresh {
    pub node: DyadPtr,
    /// Whether `tape[0].type = T` has placed it yet.
    pub stamped: bool,
    /// The bracket `tape[0].type = type` stood over; null where it stood over none.
    pub over: DyadPtr,
    pub written: WrittenFields,
}

impl Fresh {
    fn unstamped(node: DyadPtr) -> Self {
        Fresh {
            node,
            stamped: false,
            over: std::ptr::null_mut(),
            written: WrittenFields::default(),
        }
    }

    /// Nothing builds the node any more: a type stamped and not built is `?`, under every node over
    /// its record, the one `type_mint.named` gives included.
    ///
    /// # Safety
    /// The node must be a dyad from the store.
    pub(crate) unsafe fn give_up(&self, types: &crate::Core) {
        if self.stamped && dyad::ty(self.node) == types.type_ && !meta::built(self.node) {
            meta::keep_extent(self.node, meta::GIVEN_UP);
        }
    }
}

/// The frames in flight above `depth`, set aside by [`Runtime::set_aside_frames`].
pub(crate) struct SetAside {
    depth: usize,
    frames: Vec<Activation>,
}

/// The record a call of the `fn` node `f` is an instance of: its input record, which each
/// `fn` parses for itself and a copy of `f` shares. ›A scope lays out its declarations; a
/// use reaches the offset through its binding‹ [[R294]].
///
/// # Safety
/// `f` must be a `fn` node from the store.
pub(crate) unsafe fn frame_record(f: DyadPtr) -> DyadPtr {
    *(dyad::value(f) as *const DyadPtr).add(FN_INPUT)
}

/// How far the calls being run have gone, to unwind them to.
#[derive(Clone, Copy)]
pub(crate) struct Depth {
    activations: usize,
    stack: StackMark,
    constructing: u32,
    running: *const Running,
}

/// The nodes whose values a line being run holds to its end.
struct Plan {
    /// Those the line was read as making.
    made: *const [DyadPtr],
    /// Those a part of it makes that is known only once it runs.
    parsed: Vec<DyadPtr>,
}

/// A running evaluation. Operand computation rides the Rust call stack; the
/// [`FrameStack`] holds each in-flight interpreted call's frame.
pub struct Runtime<'a> {
    /// The core handles the reading rule reads by.
    types: &'a crate::Core,
    /// `alloc` increments, `free` decrements; tests assert net zero. Not a
    /// correctness mechanism.
    live_allocs: usize,
    stack: FrameStack,
    /// The program frame first, then each in-flight interpreted call's, innermost last.
    activations: Vec<Activation>,
    /// Absent at parse-time evaluation, so a compile node fails instead of
    /// installing code behind the open pass's back.
    compiler: Option<&'a crate::compile::LowerTable>,
    /// The parser owns its runtime and reaches the store through it, so the one
    /// `&mut Store` is visible to the borrow checker.
    pub(crate) store: &'a mut crate::store::Store,
    /// Set only inside [`Runtime::hosting`]; absent elsewhere, so `lex` fails
    /// with [`RunError::NoLexer`].
    lexer: Option<Lexer>,
    /// The fragments `lex «…»` built, owned for the runtime's life; boxed because
    /// the handle `lex` yields must stay put as the vector grows.
    #[allow(clippy::vec_box)]
    fragments: Vec<Box<crate::parse::ParsingTape>>,
    /// How many Logos constructors the parser is running through this runtime;
    /// `caller.scope` answers only inside one.
    constructing: u32,
    /// The driver's tape the innermost running Logos constructor was handed: a read
    /// past its frontier lexes on demand (DESIGN ›The scope's constructor is the driver‹).
    ctor_tape: Option<*mut crate::parse::ParsingTape>,
    /// The fresh node a type's own `parse` is running over, whose placed calls take a copy
    /// of it made each time they run.
    fresh_this: Option<Fresh>,
    /// The value a type's own `parse` is running over where a `dyad` place holds it, and the reach
    /// to it, which stands for it in what that `parse` places.
    held_this: Option<(DyadPtr, DyadPtr)>,
    /// One plan per scope, `defer` line or pass line being run, innermost last.
    plans: Vec<Plan>,
    /// What each line being run made that nothing took, each node with the value it gave,
    /// innermost line's last; a line's end frees its own.
    line_values: Vec<(DyadPtr, i64)>,
    /// What the path to a receiver being found ran before the other arguments, each by its node,
    /// which takes it instead of running again. All are taken before a body on the path runs, so
    /// one that reaches the same line again finds none.
    ahead: Vec<(DyadPtr, Ran)>,
    /// The brackets whose lines a refusal waits on, until a reader takes them as data.
    unread_lines: Vec<DyadPtr>,
    /// The lines that are `?` alone of brackets a reader may yet take as data, each the bracket's
    /// block, the line's index there and the `?` it was written as: code not written yet until
    /// a reader takes the bracket's lines as data, which makes each the value `?` again.
    unwritten_lines: Vec<(DyadPtr, usize, DyadPtr)>,
    /// The lines of tape cells whose sides the running parse wrote.
    written_lines: Vec<DyadPtr>,
    /// Set while an `alloc` that got no memory makes its error, whose hop needs memory too: an
    /// `alloc` that gets none then stops the run.
    refusing_alloc: bool,
    /// The texts `inline` gave, in order, while the innermost `macro` the pass runs ran; `None`
    /// where no `macro` runs.
    inlined: Option<Vec<Vec<u8>>>,
    /// Handed to every jump into machine code.
    pub(crate) ctx: Context,
}

/// What a node of a path gave when it ran ahead of the path's place
/// ([`crate::identities::read::path_of`]).
#[derive(Clone)]
pub(crate) enum Ran {
    Value(i64),
    /// The argument block of a finder's call, its receiver not found yet.
    Arguments(Vec<i64>),
}

/// What `lex «…»` lexes against. Raw, because the parser owns both and the
/// runtime inside it; set only by [`Runtime::hosting`], which restores the one
/// before it when its call returns or unwinds, and every read is inside such a call.
#[derive(Clone, Copy)]
struct Lexer {
    scopes: std::ptr::NonNull<crate::parse::ScopeStack>,
    trie: std::ptr::NonNull<crate::regex_trie::RegexTrie>,
    host: Option<Host>,
}

/// The parser running the pass, erased so the runtime needs no lifetime of it, and
/// its two ways back in.
#[derive(Clone, Copy)]
pub(crate) struct Host {
    pub(crate) parser: *mut (),
    /// Lexes a tape on until it holds the cell `k` right of its center, or a boundary comes first.
    pub(crate) lex_on: unsafe fn(
        *mut (),
        *mut crate::parse::ParsingTape,
        isize,
    ) -> Result<(), crate::parse::ParseError>,
    /// Whether a cell the tape holds unbuilt is one whose building is its lexing, a name with no
    /// parse of its own, as the parser decides an operand by the record.
    pub(crate) reads_built: unsafe fn(*mut (), crate::parse::Cell) -> bool,
    /// Builds a held `type (…)` when its node runs, yielding the new type's address.
    /// DESIGN ›A type is a comptime value, resolved in the pass‹.
    pub(crate) mint: unsafe fn(*mut (), DyadPtr) -> Result<i64, RunError>,
    /// Constructs the two cells `T v`, the type unbuilt and the value built, as the driver
    /// constructs a segment, yielding the one node they come to.
    pub(crate) construct: unsafe fn(*mut (), DyadPtr, DyadPtr) -> Result<i64, RunError>,
    /// Parses a line that waits for the run (`identities::waiting`) over the nodes its `dyad`
    /// names hold now, yielding the node to run, or to place where the flag is set, and in the
    /// list what it ran early.
    pub(crate) parse_waiting:
        unsafe fn(*mut (), DyadPtr, bool, &mut Vec<DyadPtr>) -> Result<i64, RunError>,
    /// Reads the cell `k` right of a tape's center, for itself, its type or what it gives, as the
    /// parse reads what an operation takes, yielding the node it stands for.
    pub(crate) read_tape: unsafe fn(
        *mut (),
        *mut crate::parse::ParsingTape,
        isize,
        crate::parse::TapeRead,
    ) -> Result<i64, RunError>,
    /// Reads a node the running constructor places where a type is checked, as `=` reads the value
    /// it lands.
    pub(crate) read_to_land: unsafe fn(*mut (), DyadPtr) -> Result<DyadPtr, RunError>,
    /// Builds the nodes `from` up to, not including, `to` right of a tape's center as one line,
    /// the one node they give standing at `from`.
    pub(crate) construct_tape:
        unsafe fn(*mut (), *mut crate::parse::ParsingTape, isize, isize) -> Result<(), RunError>,
    /// The place in `type_mint` a type body a Logos parse is handed reaches by its contents from a
    /// place the parse gives, written where the tape's cell is, when that is known;
    /// stand-in for #668.
    pub(crate) contents_key:
        unsafe fn(*mut (), u64, DyadPtr, Option<crate::parse::Cell>) -> Result<u64, RunError>,
    /// The new type, with nothing in it, a Logos parse's stamp `tape[0].type = type` makes over the
    /// bracket it is handed.
    pub(crate) empty_type: unsafe fn(*mut (), DyadPtr) -> Result<DyadPtr, RunError>,
    /// The node a Logos parse's stamp `tape[k].type = type` makes for the line in a tape's cell
    /// before the body right of it is read, where a name holds that line; null where none does.
    pub(crate) own_type: unsafe fn(*mut (), crate::parse::Cell) -> DyadPtr,
    /// The node of a word lexed on its own in a listed text, `None` for a comment its scope takes.
    pub(crate) word:
        unsafe fn(*mut (), u32, crate::parse::Cell) -> Result<Option<DyadPtr>, RunError>,
    /// [`crate::identities::type_mint::NAMED`]; stand-in for #902.
    pub(crate) named: unsafe fn(*mut (), DyadPtr, crate::parse::Cell) -> Result<DyadPtr, RunError>,
    /// Does what `fn`'s own parse leaves to the parser.
    pub(crate) fn_step: unsafe fn(*mut (), crate::parse::FnStep) -> Result<i64, RunError>,
    /// Whether a line written where the running constructor's tape is may read a place, as the
    /// parse decides a name there.
    pub(crate) reaches: unsafe fn(*mut (), DyadPtr) -> bool,
    /// Does what identities/scope.logos asks of Rust.
    pub(crate) logos_step: unsafe fn(*mut (), crate::parse::LogosStep) -> Result<i64, RunError>,
}

/// Puts back the lexer a [`Runtime::hosting`] call found, by return or by unwinding.
struct Detach<'r, 'a>(&'r mut Runtime<'a>, Option<Lexer>);

impl Drop for Detach<'_, '_> {
    fn drop(&mut self) {
        self.0.lexer = self.1;
    }
}

impl<'a> Runtime<'a> {
    /// No compiler attached; see [`Runtime::with_compiler`].
    pub fn new(types: &'a crate::Core, store: &'a mut crate::store::Store) -> Self {
        Runtime {
            types,
            live_allocs: 0,
            stack: FrameStack::new(),
            activations: vec![Activation::new(store.arena_base(), std::ptr::null_mut())],
            compiler: None,
            store,
            lexer: None,
            fragments: Vec::new(),
            constructing: 0,
            ctor_tape: None,
            fresh_this: None,
            held_this: None,
            plans: Vec::new(),
            line_values: Vec::new(),
            ahead: Vec::new(),
            unread_lines: Vec::new(),
            unwritten_lines: Vec::new(),
            written_lines: Vec::new(),
            refusing_alloc: false,
            inlined: None,
            ctx: Context::new(),
        }
    }

    /// A runtime for one call into Logos, as the seed makes many of: its frames start in the
    /// chunk the store keeps between them, which [`Runtime::leave_stack`] gives back.
    pub(crate) fn for_a_call(types: &'a crate::Core, store: &'a mut crate::store::Store) -> Self {
        let mut rt = Self::new(types, store);
        rt.stack.chunks.extend(rt.store.take_frame_chunk());
        rt
    }

    /// Leaves this runtime's first frame chunk with the store; no frame may be in flight.
    pub(crate) fn leave_stack(&mut self) {
        if let Some(chunk) = self.stack.chunks.drain(..).next() {
            self.store.keep_frame_chunk(chunk);
        }
    }

    /// The lines of `bracket` are refused as a scope's unless a reader takes them as data
    /// before the line holding it ends (›A scope's value is what it evaluates to, and `return`
    /// is an optional early exit from the enclosing function‹ [[R207]]).
    pub(crate) fn hold_back_lines(&mut self, bracket: DyadPtr) {
        self.unread_lines.push(bracket);
    }

    /// A reader took the lines of `bracket` as data, so a line of it that is `?` alone is the
    /// value `?` (›`undefined`, `?`, `@void` and `native`‹ [[R135]]).
    pub(crate) fn note_lines_read(&mut self, bracket: DyadPtr) {
        self.unread_lines.retain(|&b| b != bracket);
        self.unwritten_lines.retain(|&(scope, at, written)| {
            if scope != bracket {
                return true;
            }
            // SAFETY: `scope` is the bracket's block, which holds a line at `at`.
            unsafe {
                crate::identities::scope::set_item(scope, at, written);
                crate::identities::scope::forget_kept(scope);
            }
            false
        });
    }

    /// Line `at` of `scope`, a bracket's block, is `?` alone, `written`, and stands as code not
    /// written yet unless a reader takes the bracket's lines as data.
    pub(crate) fn hold_unwritten(&mut self, scope: DyadPtr, at: usize, written: DyadPtr) {
        self.unwritten_lines.push((scope, at, written));
    }

    /// Whether line `at` of `scope`, held by [`Self::hold_unwritten`], is still code: no reader
    /// took its bracket's lines as data. Nothing waits on it after.
    pub(crate) fn take_unwritten(&mut self, scope: DyadPtr, at: usize) -> bool {
        let before = self.unwritten_lines.len();
        self.unwritten_lines.retain(|&(s, a, _)| (s, a) != (scope, at));
        self.unwritten_lines.len() != before
    }

    /// The running parse wrote a side of `line`, a line of a tape cell or a node inside one.
    pub(crate) fn note_line_written(&mut self, line: DyadPtr) {
        self.written_lines.push(line);
    }

    /// The lines noted since the last swap, replaced by `outer`: a parse starts with none and,
    /// once it ends, gives back the notes of the parse it ran inside.
    pub(crate) fn swap_written_lines(&mut self, outer: Vec<DyadPtr>) -> Vec<DyadPtr> {
        std::mem::replace(&mut self.written_lines, outer)
    }

    /// Whether no reader took the lines of `bracket`, held back by [`Self::hold_back_lines`];
    /// nothing waits on them after.
    pub(crate) fn take_unread_lines(&mut self, bracket: DyadPtr) -> bool {
        let before = self.unread_lines.len();
        self.unread_lines.retain(|&b| b != bracket);
        self.unread_lines.len() != before
    }

    /// From here until [`Self::pop_plan`], a node of `plan` that runs gives a value the line
    /// being run holds to its end.
    pub(crate) fn push_plan(&mut self, plan: &[DyadPtr]) {
        self.plans.push(Plan { made: plan, parsed: Vec::new() });
    }

    /// The plan pushed last is `plan` from here.
    pub(crate) fn set_plan(&mut self, plan: &[DyadPtr]) {
        *self.plans.last_mut().expect("a plan is pushed before it is set") =
            Plan { made: plan, parsed: Vec::new() };
    }

    /// The line being run holds what the nodes of `made` give too.
    pub(crate) fn add_to_plan(&mut self, made: Vec<DyadPtr>) {
        if let Some(plan) = self.plans.last_mut() {
            plan.parsed.extend(made);
        }
    }

    pub(crate) fn pop_plan(&mut self) {
        self.plans.pop();
    }

    /// Where the values the line about to run makes begin.
    pub(crate) fn line_mark(&self) -> usize {
        self.line_values.len()
    }

    /// The values made since `mark`, in the order they were made, which their line now ends.
    pub(crate) fn take_line_values(&mut self, mark: usize) -> Vec<(DyadPtr, i64)> {
        self.line_values.split_off(mark)
    }

    /// Something else ends what the nodes of `path` gave since `mark`: their line lets it go.
    pub(crate) fn take_made(&mut self, mark: usize, path: &[DyadPtr]) {
        let made = self.take_line_values(mark);
        self.line_values.extend(made.into_iter().filter(|(node, _)| !path.contains(node)));
    }

    /// `node` stands for a value with an end of its own the pass ran early, which nothing has
    /// taken yet.
    pub(crate) fn stand(&mut self, node: DyadPtr) {
        self.stack.stand(node);
    }

    /// Whether nothing has taken the value `node` stands for yet.
    pub(crate) fn stands(&self, node: DyadPtr) -> bool {
        #[cfg(test)]
        STANDS_ASKED.with(|n| n.set(n.get() + 1));
        self.stack.room_of.get(&node).is_some_and(|&at| self.stack.rooms[at].stood == Stood::Waits)
    }

    /// Something takes the value `node` stands for: `false` where something took it already.
    pub(crate) fn take_stood(&mut self, node: DyadPtr) -> bool {
        match self.stack.stood(node) {
            Some(stood @ Stood::Waits) => {
                *stood = Stood::Taken;
                true
            }
            _ => false,
        }
    }

    /// The line `node` stood in has ended, and the value with it: its room goes with the next
    /// release that reaches it.
    pub(crate) fn stood_over(&mut self, node: DyadPtr) {
        if let Some(stood) = self.stack.stood(node) {
            *stood = Stood::Over;
        }
    }

    /// The line being run holds to its end each value `nodes` stand for that nothing took, as
    /// made at `mark`, before what it made since.
    ///
    /// # Safety
    /// `nodes` must be nodes from `ran::build`.
    pub(crate) unsafe fn hold_stood(&mut self, mark: usize, mut nodes: Vec<DyadPtr>) {
        #[cfg(test)]
        crate::parse::LONGEST_STOOD.with(|n| n.set(n.get().max(mark + nodes.len())));
        nodes.retain(|&node| self.take_stood(node));
        let left = nodes.into_iter().map(|node| (node, crate::identities::ran::word(node)));
        self.line_values.splice(mark..mark, left);
    }

    /// How many frames are in flight, the program's included.
    pub(crate) fn frame_depth(&self) -> usize {
        self.activations.len()
    }

    /// Sets aside the frames calls pushed above `depth`, so the frame in flight at `depth` is the
    /// innermost again until [`Runtime::restore_frames`] puts them back.
    pub(crate) fn set_aside_frames(&mut self, depth: usize) -> SetAside {
        SetAside { depth, frames: self.activations.split_off(depth) }
    }

    /// Puts back the frames [`Runtime::set_aside_frames`] set aside, above the frame in flight
    /// where they were set aside.
    pub(crate) fn restore_frames(&mut self, aside: &mut SetAside) {
        self.activations.truncate(aside.depth);
        self.activations.append(&mut aside.frames);
    }

    /// The innermost frame: the program's outside any call.
    fn frame(&mut self) -> &mut Activation {
        self.activations.last_mut().expect("the program frame is never popped")
    }

    /// The pass ran the scope's lines up to `cursor`; the scope's own run starts there.
    pub(crate) fn set_cursor(&mut self, scope: DyadPtr, cursor: Cursor) {
        let cursors = &mut self.frame().cursors;
        match cursors.iter_mut().find(|(s, _)| *s == scope) {
            Some(entry) => entry.1 = cursor,
            None => cursors.push((scope, cursor)),
        }
    }

    /// Where the scope's run starts in this frame: line 0 for a scope the pass never touched.
    /// Taken, since a scope the pass started runs once.
    pub(crate) fn take_cursor(&mut self, scope: DyadPtr) -> Cursor {
        let cursors = &mut self.frame().cursors;
        match cursors.iter().position(|(s, _)| *s == scope) {
            Some(i) => cursors.swap_remove(i).1,
            None => Cursor::default(),
        }
    }

    /// Run `f` with the parser's scopes and index attached for exactly this call.
    /// With `host`, the parser that lexes a constructor's tape on and builds a held `type (…)`.
    pub(crate) fn hosting<R>(
        &mut self,
        scopes: &crate::parse::ScopeStack,
        trie: &crate::regex_trie::RegexTrie,
        host: Option<Host>,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let before = self.lexer.replace(Lexer {
            scopes: std::ptr::NonNull::from(scopes),
            trie: std::ptr::NonNull::from(trie),
            host,
        });
        let guard = Detach(self, before);
        f(guard.0)
    }

    /// Lexes `tape` on to the cell `k` when it is the tape a running constructor was
    /// handed, and builds a bracket held there; any other tape, and a read the tape already
    /// holds built, is left as it stands.
    ///
    /// # Safety
    /// `tape` must be a live `ParsingTape`.
    pub(crate) unsafe fn reach(
        &mut self,
        tape: *mut crate::parse::ParsingTape,
        k: isize,
    ) -> Result<(), RunError> {
        let built = (*tape).at(k).is_some_and(|c| c.held.is_none());
        if k <= 0 || self.ctor_tape != Some(tape) || built {
            return Ok(());
        }
        let Some(host) = self.lexer.and_then(|l| l.host) else { return Ok(()) };
        // SAFETY: the host is the parser that owns this runtime and is running it, set by
        // `hosting` for exactly this call; `ctor_tape` is the tape it handed the running
        // constructor, alive until that constructor's run returns.
        (host.lex_on)(host.parser, tape, k).map_err(|e| RunError::OnTape(Box::new(e)))
    }

    /// `tape.is_constructed[k]` for the cell `k` of `tape`: built, or, on the tape the running
    /// constructor was handed, a cell the Rust readers take as built (`Parser::reads_built`).
    ///
    /// # Safety
    /// `tape` must be a live `ParsingTape`.
    pub(crate) unsafe fn reads_built(
        &mut self,
        tape: *mut crate::parse::ParsingTape,
        cell: crate::parse::Cell,
    ) -> bool {
        if cell.constructed || self.ctor_tape != Some(tape) {
            return cell.constructed;
        }
        let Some(host) = self.lexer.and_then(|l| l.host) else { return false };
        // SAFETY: as `reach`.
        (host.reads_built)(host.parser, cell)
    }

    /// [`Runtime::reach`] past every cell: `tape` lexed on to its boundary, so a read of it whole
    /// sees no frontier.
    ///
    /// # Safety
    /// `tape` must be a live `ParsingTape`.
    pub(crate) unsafe fn reach_boundary(
        &mut self,
        tape: *mut crate::parse::ParsingTape,
    ) -> Result<(), RunError> {
        self.reach(tape, isize::MAX)
    }

    /// What the cell `k` of `tape` stands for, read by the parser running the pass as `read`
    /// says, when `tape` is the one the running constructor was handed; `None` for any other.
    ///
    /// # Safety
    /// `tape` must be a live `ParsingTape`.
    pub(crate) unsafe fn read_on_tape(
        &mut self,
        tape: *mut crate::parse::ParsingTape,
        k: isize,
        read: crate::parse::TapeRead,
    ) -> Result<Option<DyadPtr>, RunError> {
        if self.ctor_tape != Some(tape) {
            return Ok(None);
        }
        let Some(host) = self.lexer.and_then(|l| l.host) else { return Ok(None) };
        // SAFETY: as `reach`.
        (host.read_tape)(host.parser, tape, k, read).map(|p| Some(p as usize as DyadPtr))
    }

    /// `node` as the parser running the pass reads a value it lands (`Parser::read_to_land`);
    /// `node` itself where no parser runs this.
    ///
    /// # Safety
    /// `node` must be a reduced dyad from the store.
    pub(crate) unsafe fn read_to_land(&mut self, node: DyadPtr) -> Result<DyadPtr, RunError> {
        let Some(host) = self.lexer.and_then(|l| l.host) else { return Ok(node) };
        // SAFETY: as `mint_held`.
        (host.read_to_land)(host.parser, node)
    }

    /// Build the nodes `from` up to `to` of `tape` through the parser running the pass, which
    /// only the tape the running constructor was handed has.
    ///
    /// # Safety
    /// `tape` must be a live `ParsingTape`.
    pub(crate) unsafe fn construct_on_tape(
        &mut self,
        tape: *mut crate::parse::ParsingTape,
        from: isize,
        to: isize,
    ) -> Result<(), RunError> {
        if self.ctor_tape != Some(tape) {
            return Err(RunError::ConstructOffPass);
        }
        if from < 1 {
            return Err(RunError::ConstructFrom(from as i64));
        }
        let Some(host) = self.lexer.and_then(|l| l.host) else {
            return Err(RunError::NoParser);
        };
        // SAFETY: as `reach`.
        (host.construct_tape)(host.parser, tape, from, to)
    }

    /// Construct `ty` applied to `value` through the parser running the pass.
    ///
    /// # Safety
    /// `ty` must be a type node and `value` a dyad, both from the store.
    pub(crate) unsafe fn construct_on_pass(
        &mut self,
        ty: DyadPtr,
        value: DyadPtr,
    ) -> Result<i64, RunError> {
        let Some(host) = self.lexer.and_then(|l| l.host) else {
            return Err(RunError::NoParser);
        };
        // SAFETY: as `mint_held`.
        (host.construct)(host.parser, ty, value)
    }

    /// Build the held `type (…)` `node` through the parser running the pass.
    ///
    /// # Safety
    /// `node` must be a held type node from the store.
    pub(crate) unsafe fn mint_held(&mut self, node: DyadPtr) -> Result<i64, RunError> {
        let Some(host) = self.lexer.and_then(|l| l.host) else {
            return Err(RunError::NoParser);
        };
        // SAFETY: the host is the parser that owns this runtime and is running it,
        // set by `hosting` for exactly this call; nothing reads the runtime through
        // `self` until the parser hands it back.
        (host.mint)(host.parser, node)
    }

    /// The place in `type_mint` the type body `body`, written in `cell` where that is known,
    /// reaches from the place `at`, read by the parser running the pass.
    ///
    /// # Safety
    /// `at` must be a place `type_mint` gave, and `body` a dyad from the store.
    pub(crate) unsafe fn contents_key(
        &mut self,
        at: u64,
        body: DyadPtr,
        cell: Option<crate::parse::Cell>,
    ) -> Result<u64, RunError> {
        let Some(host) = self.lexer.and_then(|l| l.host) else {
            return Err(RunError::NoParser);
        };
        // SAFETY: as `mint_held`.
        (host.contents_key)(host.parser, at, body, cell)
    }

    /// The new type the stamp `tape[0].type = type` makes over the bracket `body`, with nothing in
    /// it, made by the parser running the pass.
    ///
    /// # Safety
    /// `body` must be a scope from the store.
    pub(crate) unsafe fn empty_type(&mut self, body: DyadPtr) -> Result<DyadPtr, RunError> {
        let Some(host) = self.lexer.and_then(|l| l.host) else {
            return Err(RunError::NoParser);
        };
        // SAFETY: as `mint_held`.
        (host.empty_type)(host.parser, body)
    }

    /// Whether a line placed on the running constructor's tape may read the place `node` when it
    /// runs: not one in the frame of a function other than the one the tape's line stands in. With
    /// no parser running the pass there is no such line, and nothing is refused.
    ///
    /// # Safety
    /// `node` must be a dyad from the store.
    pub(crate) unsafe fn pass_reaches(&mut self, node: DyadPtr) -> bool {
        let Some(host) = self.lexer.and_then(|l| l.host) else {
            return true;
        };
        // SAFETY: as `mint_held`.
        (host.reaches)(host.parser, node)
    }

    /// The node the stamp `tape[k].type = type` makes for the line in the tape's cell `cell`
    /// before the body right of it is read, made by the parser running the pass where a name
    /// holds that line; null where none does, or no parser runs the pass.
    ///
    /// # Safety
    /// `cell` must be a cell of the running constructor's tape.
    pub(crate) unsafe fn own_type(&mut self, cell: crate::parse::Cell) -> DyadPtr {
        let Some(host) = self.lexer.and_then(|l| l.host) else {
            return std::ptr::null_mut();
        };
        // SAFETY: as `mint_held`.
        (host.own_type)(host.parser, cell)
    }

    /// [`crate::identities::type_mint::NAMED`] for the line in the tape's cell `cell`, read by the
    /// parser running the pass.
    ///
    /// # Safety
    /// `found` must be a type node carrying a record.
    pub(crate) unsafe fn named(
        &mut self,
        found: DyadPtr,
        cell: crate::parse::Cell,
    ) -> Result<DyadPtr, RunError> {
        let Some(host) = self.lexer.and_then(|l| l.host) else {
            return Err(RunError::NoParser);
        };
        // SAFETY: as `mint_held`.
        (host.named)(host.parser, found, cell)
    }

    /// What `fn`'s own parse leaves to the parser running the pass, on the tape that parse was
    /// handed alone.
    ///
    /// # Safety
    /// The nodes of `step` must be dyads from the store.
    pub(crate) unsafe fn fn_step(&mut self, step: crate::parse::FnStep) -> Result<i64, RunError> {
        use crate::parse::FnStep;
        let (FnStep::Head(tape) | FnStep::Signature(tape) | FnStep::Body { tape, .. }) = step;
        if self.ctor_tape != Some(tape) {
            return Err(RunError::FnOffPass);
        }
        let Some(host) = self.lexer.and_then(|l| l.host) else {
            return Err(RunError::NoParser);
        };
        // SAFETY: as `reach`.
        (host.fn_step)(host.parser, step)
    }

    /// What identities/scope.logos asks of the parser running the pass.
    ///
    /// # Safety
    /// The nodes of `step` must be dyads from the store, and its `beside` the address of a live one.
    pub(crate) unsafe fn logos_step(
        &mut self,
        step: crate::parse::LogosStep,
    ) -> Result<i64, RunError> {
        let host = self.lexer.and_then(|l| l.host).ok_or(RunError::NoParser)?;
        // SAFETY: as `reach`.
        (host.logos_step)(host.parser, step)
    }

    /// Parse `node`, a line that waits for the run, through the parser running the pass; `placed`:
    /// the write running now keeps what the parse makes of it. `stood` is given the values with an
    /// end of their own the parse ran early that still stand, one that failed included.
    ///
    /// # Safety
    /// `node` must be a node `identities::waiting` built.
    pub(crate) unsafe fn parse_waiting(
        &mut self,
        node: DyadPtr,
        placed: bool,
        stood: &mut Vec<DyadPtr>,
    ) -> Result<DyadPtr, RunError> {
        let Some(host) = self.lexer.and_then(|l| l.host) else {
            return Err(RunError::NoParser);
        };
        // SAFETY: as `mint_held`.
        (host.parse_waiting)(host.parser, node, placed, stood).map(|p| p as usize as DyadPtr)
    }

    /// Until the matching [`Runtime::leave_constructor`], `caller.scope` answers and a
    /// read of `tape` past its frontier lexes on. Hands back the tape it replaces.
    pub(crate) fn enter_constructor(
        &mut self,
        tape: *mut crate::parse::ParsingTape,
    ) -> Option<*mut crate::parse::ParsingTape> {
        self.constructing += 1;
        self.ctor_tape.replace(tape)
    }

    /// Starts the node unstamped and hands back the one it replaces, with its stamp.
    pub(crate) fn set_fresh_this(&mut self, this: Option<DyadPtr>) -> Option<Fresh> {
        std::mem::replace(&mut self.fresh_this, this.map(Fresh::unstamped))
    }

    /// Puts `outer` back and hands back the node it replaces, with what its parse wrote.
    pub(crate) fn restore_fresh_this(&mut self, outer: Option<Fresh>) -> Option<Fresh> {
        std::mem::replace(&mut self.fresh_this, outer)
    }

    /// Hands back the pair it replaces.
    pub(crate) fn swap_held_this(
        &mut self,
        this: Option<(DyadPtr, DyadPtr)>,
    ) -> Option<(DyadPtr, DyadPtr)> {
        std::mem::replace(&mut self.held_this, this)
    }

    /// `node` as what the running `parse` places reads it: the value it runs over through the
    /// `dyad` place that holds it, any other node as it is (›A `dyad ?` place is transparent: a
    /// placeholder for a new node of any type‹ [[R293]]).
    pub(crate) fn as_placed(&self, node: DyadPtr) -> DyadPtr {
        match self.held_this {
            Some((held, reach)) if held == node => reach,
            _ => node,
        }
    }

    pub(crate) fn fresh_this(&self) -> Option<DyadPtr> {
        self.fresh_this.map(|fresh| fresh.node)
    }

    /// What the running parse has written into the type it builds.
    pub(crate) fn written_fields(&mut self) -> Option<&mut WrittenFields> {
        self.fresh_this.as_mut().map(|fresh| &mut fresh.written)
    }

    /// Writes `node` into the field at `at` of `t`, the type the running parse builds, and gives
    /// whether the field takes it: `body` takes the bracket the parse stamped `t` over, and a
    /// field takes the node it holds already.
    ///
    /// # Safety
    /// As [`Self::type_word`], `t` the running parse's node.
    pub(crate) unsafe fn write_type_node(&mut self, t: DyadPtr, at: usize, node: DyadPtr) -> bool {
        let node = self.through(node);
        if node.is_null() {
            return false;
        }
        if let Some(fresh) = self.fresh_this.as_mut().filter(|fresh| fresh.over == node) {
            if let Some(word) = fresh.written.word(at) {
                *word = Some(node as u64);
                return true;
            }
        }
        self.type_word(t, at) == Some(node as u64)
    }

    /// The word the type `t` holds in its field at `at`: where the running parse builds `t`,
    /// what that parse has written there, and the record's once `t` is built. `None` while
    /// nothing has written it.
    ///
    /// # Safety
    /// `t` must carry a record; `at` must be an offset `identities::meta::type_field` gave.
    pub(crate) unsafe fn type_word(&mut self, t: DyadPtr, at: usize) -> Option<u64> {
        let building = self.fresh_this.as_mut().filter(|fresh| dyad::shares_record(fresh.node, t));
        let written = building.and_then(|fresh| *fresh.written.word(at)?);
        written.or_else(|| meta::settled(t, at).then(|| meta::type_field_word(t, at)))
    }

    /// The fresh node placed on the tape: from here its fields are the node's.
    pub(crate) fn stamp(&mut self, placed: DyadPtr) {
        if let Some(fresh) = &mut self.fresh_this {
            fresh.stamped |= fresh.node == placed;
        }
    }

    /// `d` is the fresh node, not yet placed: its cell still holds the type.
    pub(crate) fn unstamped(&self, d: DyadPtr) -> bool {
        self.fresh_this.is_some_and(|fresh| fresh.node == d && !fresh.stamped)
    }

    /// The parse placed `node`, a new node of a type it chose as it ran, in place of its fresh
    /// node: from here its fields are this node's, and a type an earlier stamp made is given up.
    /// `over` is the bracket a new type was stamped over, null for none.
    ///
    /// # Safety
    /// `node` must be a dyad from the store.
    pub(crate) unsafe fn restamp(&mut self, node: DyadPtr, over: DyadPtr) {
        let Some(fresh) = &mut self.fresh_this else { return };
        let left =
            std::mem::replace(fresh, Fresh { stamped: true, over, ..Fresh::unstamped(node) });
        if left.node != node {
            left.give_up(self.types);
        }
    }

    /// The index the attached lexer resolves names against.
    pub(crate) fn index(&self) -> Option<&crate::regex_trie::RegexTrie> {
        // SAFETY: `lexer` is set only inside `hosting`, whose borrows outlive this call.
        self.lexer.map(|lexer| unsafe { lexer.trie.as_ref() })
    }

    /// Takes the tape [`Runtime::enter_constructor`] handed back.
    pub(crate) fn leave_constructor(&mut self, outer: Option<*mut crate::parse::ParsingTape>) {
        self.constructing -= 1;
        self.ctor_tape = outer;
    }

    /// The scope open at the pass's position, for `caller.scope` inside a
    /// constructor's run; [`RunError::NoCaller`] elsewhere. DESIGN ›Meta-navigation‹.
    pub(crate) fn pass_scope(&self) -> Result<DyadPtr, RunError> {
        let Some(lexer) = self.lexer else {
            return Err(RunError::NoCaller);
        };
        if self.constructing == 0 {
            return Err(RunError::NoCaller);
        }
        // SAFETY: `lexer` is set only inside `hosting`, whose borrows outlive this call.
        let scopes = unsafe { lexer.scopes.as_ref() };
        Ok(scopes.current().unwrap_or(std::ptr::null_mut()))
    }

    /// Lex `text` against the attached scopes and index into a fresh fragment
    /// owned by this runtime; the handle is the `parsing_tape` value `insert` splices.
    pub(crate) fn lex(&mut self, text: &str) -> Result<*mut crate::parse::ParsingTape, RunError> {
        let Some(lexer) = self.lexer else {
            return Err(RunError::NoLexer);
        };
        // SAFETY: `lexer` is set only inside `hosting`, whose borrows outlive this call.
        let (scopes, trie) = unsafe { (lexer.scopes.as_ref(), lexer.trie.as_ref()) };
        let tape = crate::parse::lex_fragment(scopes, trie, self.store, self.types, text)
            .map_err(|e| RunError::unlexed(&e))?;
        let mut tape = Box::new(tape);
        let handle: *mut crate::parse::ParsingTape = &mut *tape;
        self.fragments.push(tape);
        Ok(handle)
    }

    /// The node of the next word at or after `byte` of the listed text `number`, lexed against
    /// the attached scopes and index ([`crate::parse::lex_next`]), and the byte after the word,
    /// past any comment that the scope open in that text takes;
    /// `None` at the end of the text. For a word that cannot be read it is the dyad that holds the
    /// error ([`crate::parse::unread_word`]).
    pub(crate) fn lex_next(
        &mut self,
        number: u32,
        byte: u32,
    ) -> Result<Option<(DyadPtr, u32)>, RunError> {
        let Some(lexer) = self.lexer else {
            return Err(RunError::NoLexer);
        };
        // SAFETY: `lexer` is set only inside `hosting`, whose borrows outlive this call.
        let (scopes, trie) = unsafe { (lexer.scopes.as_ref(), lexer.trie.as_ref()) };
        let lexed = crate::parse::lex_next(scopes, trie, self.store, self.types, number, byte)?;
        let Some((cell, unread)) = lexed else { return Ok(None) };
        let scope = scopes.current().unwrap_or(std::ptr::null_mut());
        let Some(host) = lexer.host else {
            return Err(RunError::NoParser);
        };
        let after = cell.end() as u32;
        let unread = match unread {
            Some(unread) => unread,
            // SAFETY: the host is the parser that owns this runtime and is running it, set by
            // `hosting` for exactly this call.
            None => match unsafe { (host.word)(host.parser, number, cell) } {
                Ok(None) => return self.lex_next(number, after),
                Ok(Some(node)) => {
                    self.store.listed[number as usize].note_read(cell.standing_as(node));
                    return Ok(Some((node, after)));
                }
                Err(RunError::Parse(e)) => {
                    crate::parse::Unread { at: cell.start, why: crate::report::parse_message(&e) }
                }
                Err(e) => return Err(e),
            },
        };
        let node = crate::parse::unread_word(self, number, scope, cell.start, &unread)?;
        Ok(Some((node, after)))
    }

    pub(crate) fn store(&mut self) -> &mut crate::store::Store {
        self.store
    }

    pub(crate) fn note_alloc(&mut self) {
        self.live_allocs += 1;
    }

    /// Runs `make`, which makes the error of an `alloc` that got no memory, with every `alloc`
    /// inside it that gets none stopping the run (›There is no bare `error «…»`; `abort «…»`
    /// stops the program; `alloc` returns `@T!`‹ [[R145]]); `None` when this runtime is already
    /// making one.
    pub(crate) fn refusing_alloc(
        &mut self,
        make: impl FnOnce(&mut Self) -> Result<i64, RunError>,
    ) -> Option<Result<i64, RunError>> {
        if self.refusing_alloc {
            return None;
        }
        self.refusing_alloc = true;
        let made = make(self);
        self.refusing_alloc = false;
        Some(made)
    }

    /// A `macro` starts running: the texts `inline` gives from here are its own until
    /// [`Self::close_inline`] puts back `outer`, what the macro around it had gathered.
    pub(crate) fn open_inline(&mut self) -> Option<Vec<Vec<u8>>> {
        self.inlined.replace(Vec::new())
    }

    /// The `macro` [`Self::open_inline`] gave `outer` for has run: the texts `inline` gave in it.
    pub(crate) fn close_inline(&mut self, outer: Option<Vec<Vec<u8>>>) -> Vec<Vec<u8>> {
        std::mem::replace(&mut self.inlined, outer).unwrap_or_default()
    }

    /// `text` goes where the `macro` running now stands (›`macro x` runs `x` while the pass builds
    /// what holds it, and stands as its value; `inline «…»` reads its text as code in the place of
    /// the nearest `macro`‹ [[R400]]).
    pub(crate) fn inline(&mut self, text: Vec<u8>) -> Result<(), RunError> {
        self.inlined.as_mut().ok_or(RunError::InlineOutsideMacro)?.push(text);
        Ok(())
    }

    /// Called after freeing a non-null pointer; a place holding nothing never reaches here.
    pub(crate) fn note_free(&mut self) {
        self.live_allocs = self.live_allocs.saturating_sub(1);
    }

    /// Zero after a program that frees everything it allocates.
    pub fn live_allocs(&self) -> usize {
        self.live_allocs
    }

    /// Enable `f.compile()` under this runtime.
    pub fn with_compiler(mut self, lower: &'a crate::compile::LowerTable) -> Self {
        self.compiler = Some(lower);
        self
    }

    pub(crate) fn set_compiler(&mut self, lower: &'a crate::compile::LowerTable) {
        self.compiler = Some(lower);
    }

    /// `f.compile()`: lower `fn_node`'s body and install the entry into
    /// `code_leaf`, the leaf the parser pre-minted. Compiling again lifts a
    /// jump into the interpreter left by a callee that had no code the first time.
    ///
    /// # Safety
    /// `fn_node` must be a valid dyad and `code_leaf` a callable value, both
    /// from the store.
    pub(crate) unsafe fn compile_member(
        &mut self,
        fn_node: DyadPtr,
        code_leaf: DyadPtr,
    ) -> Result<(), RunError> {
        let Some(lower) = self.compiler else {
            return Err(RunError::CompilerUnavailable);
        };
        if !crate::identities::meta::is_function(fn_node) {
            return Err(RunError::NotAFunction(fn_node));
        }
        crate::compile::compile_into(self, lower, fn_node, code_leaf)
            .map_err(|e| RunError::CompileFailed(Box::new(crate::report::compile_message(&e))))
    }

    /// Deoptimize `fn_node`: null its `bcode`, zero its leaf's entry so a compiled
    /// caller takes the interpreter jump, and retire its artifact. The entry every
    /// structural write of a compiled body must go through.
    ///
    /// # Safety
    /// `fn_node` must be a valid `fn` node from the store.
    pub unsafe fn deopt(&mut self, fn_node: DyadPtr) {
        let bcode_slot = (dyad::value(fn_node) as *mut DyadPtr).add(FN_BCODE);
        let leaf = *bcode_slot;
        if !leaf.is_null() {
            crate::identities::callable::install_entry(leaf, 0);
            *bcode_slot = std::ptr::null_mut();
        }
        self.store.retire_artifact(fn_node);
    }

    pub(crate) fn depth(&self) -> Depth {
        Depth {
            activations: self.activations.len(),
            stack: self.stack.mark(),
            constructing: self.constructing,
            running: self.ctx.running,
        }
    }

    /// Unwind every call begun since `depth` was read, which an error or a panic left open.
    pub(crate) fn back_to(&mut self, depth: Depth) {
        self.activations.truncate(depth.activations);
        self.stack.release(depth.stack);
        self.constructing = depth.constructing;
        self.ctx.running = depth.running;
    }

    /// The core handles, for a native's run to ask the reading rule as `run` does.
    pub(crate) fn types(&self) -> &'a crate::Core {
        self.types
    }

    /// Whether an interpreted call is in flight: what a `return` leaves.
    pub(crate) fn in_call(&self) -> bool {
        self.activations.len() > 1
    }

    /// A binding operand yields the dyad it names. DESIGN ›The dyad's read surface‹.
    ///
    /// # Safety
    /// `p` must be null or a valid dyad from the store.
    pub(crate) unsafe fn through(&self, p: DyadPtr) -> DyadPtr {
        self.types.through(p)
    }

    /// The machine address a place denotes: its offset from the program frame's base or
    /// from the innermost call's, for storage reached through a binding; a literal's own
    /// bytes otherwise. `None`: a call-frame place read where the innermost call is not of
    /// its function, as in parse-time evaluation or a node another call runs, which
    /// callers map to [`RunError::NoActivation`].
    ///
    /// # Safety
    /// `node` must be a valid place node.
    pub(crate) unsafe fn place_addr(&self, node: DyadPtr) -> Option<*mut u8> {
        self.address_of(self.types.denoted(node))
    }

    /// [`Runtime::place_addr`] of a place already read through its binding.
    ///
    /// # Safety
    /// As [`Runtime::place_addr`]; `at` must be what [`Core::denoted`] gives now.
    #[inline]
    pub(crate) unsafe fn address_of(&self, at: Denoted) -> Option<*mut u8> {
        match at.storage {
            Some(place) => self.bytes_of(place),
            // A literal's own bytes.
            None => Some(dyad::value(at.end)),
        }
    }

    /// Where the bytes of `place` lie now; the one place the interpreter decodes a frame.
    ///
    /// # Safety
    /// As [`Runtime::place_addr`]; `place` must be what a walk gives now.
    #[inline]
    pub(crate) unsafe fn bytes_of(&self, place: Storage) -> Option<*mut u8> {
        match place.frame {
            Frame::Root => Some(self.store.arena_at(place.offset)),
            Frame::Call(f) => {
                let top = self.activations.last().expect("the program frame is never popped");
                (top.record == frame_record(f)).then(|| top.base.add(place.offset))
            }
        }
    }

    /// `width` zeroed bytes for a result nobody named, live until the line that made it
    /// is released (DESIGN ›A scope lays out its declarations…‹).
    pub(crate) fn scratch(&mut self, width: usize) -> *mut u8 {
        self.stack.alloc(width)
    }

    /// The point a line's scratch is given back to.
    pub(crate) fn stack_mark(&self) -> StackMark {
        self.stack.mark()
    }

    pub(crate) fn stack_release(&mut self, mark: StackMark) {
        self.stack.release(mark);
    }

    /// Apply `f` to the call node `node`, `{type: _, value: [args…, null]}`:
    /// a node typed by a function, or by a type whose `code` is `f`, both
    /// arrive here. DESIGN ›Execution is function application‹.
    ///
    /// # Safety
    /// `f` must be a `fn` node from the store and `node` a node whose value
    /// is a null-terminated operand run (or null for a nullary call).
    pub unsafe fn apply(&mut self, f: DyadPtr, node: DyadPtr) -> Result<i64, RunError> {
        self.apply_into(f, node, None)
    }

    /// [`Runtime::apply`] with the slot a record result is copied into; a call of a
    /// function whose result is a record has one, and yields its address.
    ///
    /// # Safety
    /// As [`Runtime::apply`]; `dest` must be a place of the result's width.
    pub(crate) unsafe fn apply_into(
        &mut self,
        f: DyadPtr,
        node: DyadPtr,
        dest: Option<*mut u8>,
    ) -> Result<i64, RunError> {
        let (f, hidden) = self.function_in(f)?;
        let block = by_copy::block(self.types, f);
        let (mut values, mut filled) = (Vec::new(), 0);
        let result =
            self.eval_args(&block, hidden, node, dest, &mut values, &mut filled).and_then(|()| {
                self.while_running(f, node, |rt| rt.apply_block(f, |_| &block, &values))
            });
        // A fault in a later argument or in the callee ends what the call holds as its end would.
        let ended = crate::identities::drop_model::end_held_args(
            self,
            f,
            hidden,
            node,
            &mut values,
            filled,
        );
        let value = result?;
        ended.map(|()| value)
    }

    /// The function a call through `f` runs, `f` itself or the one the place `f` holds now
    /// (›`fn` is not a primitive: `fn (…) -> T` is a function's type, and its body the value‹
    /// [[R199]]), and how many of its parameters the call does not write: the value a function
    /// held in a place works on, which the call hands no value, as the signature has no field
    /// for it.
    ///
    /// # Safety
    /// `f` must be a `fn` node or a place of a signature, from the store.
    unsafe fn function_in(&mut self, f: DyadPtr) -> Result<(DyadPtr, usize), RunError> {
        if crate::identities::meta::is_function(f) {
            return Ok((f, 0));
        }
        match self.read_container(self.types.denoted(f))? as usize as DyadPtr {
            held if held.is_null() => Err(RunError::NullPointer),
            held => Ok((held, usize::from(crate::parse::takes_value(held)))),
        }
    }

    /// Apply `f` to the words of its argument block (`by_copy::block`).
    ///
    /// # Safety
    /// `f` must be a `fn` node from the store; `values` its argument block, whose first
    /// word is a live result slot's address when the result is a record.
    pub unsafe fn apply_values(&mut self, f: DyadPtr, values: &[i64]) -> Result<i64, RunError> {
        self.while_running(f, std::ptr::null_mut(), |rt| rt.apply_listed(f, values))
    }

    /// [`Self::apply_values`] for a call that stands in [`Context::running`] already.
    ///
    /// # Safety
    /// As [`Self::apply_values`].
    unsafe fn apply_listed(&mut self, f: DyadPtr, values: &[i64]) -> Result<i64, RunError> {
        self.apply_block(f, |types| by_copy::block(types, f), values)
    }

    /// `step`, which runs the call `node` of `f`, or the waiting line `node` where `f` is null.
    #[inline]
    pub(crate) fn while_running<T>(
        &mut self,
        f: DyadPtr,
        node: DyadPtr,
        step: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let running = Running { outer: self.ctx.running, f, node };
        self.ctx.running = &running;
        let given = step(self);
        self.ctx.running = running.outer;
        given
    }

    /// The innermost call or waiting line in flight.
    pub(crate) fn innermost_running(&self) -> Option<Running> {
        // SAFETY: each stands on the stack of a call that has not returned: what lists one takes it
        // off as it returns, and `back_to` as a panic unwinds it.
        unsafe { self.ctx.running.as_ref() }.copied()
    }

    /// Apply `f` to the words `values` of its argument block: jump to the installed entry, or
    /// claim the callee's zeroed frame, copy the arguments into its parameter slots, walk the
    /// body, and pop both again. Only a walk reads the block, so only a walk asks for `block`.
    ///
    /// # Safety
    /// As [`Runtime::apply_values`]; `block` must give `f`'s.
    unsafe fn apply_block<B: Borrow<by_copy::Block>>(
        &mut self,
        f: DyadPtr,
        block: impl FnOnce(&crate::Core) -> B,
        values: &[i64],
    ) -> Result<i64, RunError> {
        let fields = dyad::value(f) as *const DyadPtr;
        let bcode = *fields.add(FN_BCODE);
        if !bcode.is_null() {
            let entry = crate::identities::callable::entry_of(bcode);
            return self.call_compiled(entry as *const u8, values);
        }
        let body = *fields.add(FN_BODY);
        if body.is_null() {
            return Err(RunError::NotRunnable(f));
        }
        let block = block(self.types);
        let block = block.borrow();
        let mark = self.stack.mark();
        let base = self.stack.alloc(fn_frame_size(f));
        if let Err(e) = self.bind_values(block, base, values) {
            self.stack.release(mark);
            return Err(e);
        }
        self.activations.push(Activation::new(base, frame_record(f)));
        let mut result = match self.run_line(body) {
            Err(RunError::Return(v)) => Ok(v),
            other => other.map(|given| given.unwrap_or(0)),
        };
        // The body handed back its record's address in this frame, which is still live.
        if let (Some(width), Ok(src)) = (block.result, &result) {
            let dest = values[0];
            std::ptr::copy(*src as *const u8, dest as *mut u8, width);
            result = Ok(dest);
        }
        self.activations.pop();
        self.stack.release(mark);
        // A `-> void` body yields unit, matching the compiled tier's `return 0`.
        let out = crate::identities::read::type_under(self.types, *fields.add(FN_OUTPUT));
        if out.is_some_and(|t| crate::identities::numtype::is_void_type(t)) {
            result.map(|_| 0)
        } else {
            result
        }
    }

    /// Jump to machine code with this runtime's context, and read back the
    /// error this jump's code parked when it returns (0 is a value). A fault
    /// parked before the jump, by the compiled code whose cleanup or interpreted
    /// call made it, is set aside and put back: it stays the first.
    ///
    /// # Safety
    /// `entry` must be live machine code of the one compiled signature
    /// ([`MachineFn`]).
    pub(crate) unsafe fn call_compiled(
        &mut self,
        entry: *const u8,
        args: &[i64],
    ) -> Result<i64, RunError> {
        // The lifetime is erased at the machine-code boundary and restored
        // below before the borrow it came from ends.
        let this: *mut Runtime<'static> = (self as *mut Runtime<'a>).cast();
        (*this).ctx.runtime = this;
        (*this).ctx.root = (*this).store.arena_base();
        let outer = (*this).ctx.pending.take();
        (*this).store.enter_jump();
        let r = call_machine(entry, std::ptr::addr_of_mut!((*this).ctx), args);
        self.store.leave_jump();
        let own = std::mem::replace(&mut self.ctx.pending, outer);
        match own {
            Some(e) => Err(e),
            None => Ok(r),
        }
    }

    /// Run `node`: ask the reading rule what it is and do that one thing. An
    /// executable node is dispatched; everything else is data read the way its
    /// type says. The compiler asks the same question in the same order.
    ///
    /// # Safety
    /// `node` must be a valid dyad from the store. If its operation has
    /// installed code, the artifact owning that machine code must still be alive.
    pub unsafe fn run(&mut self, node: DyadPtr) -> Result<i64, RunError> {
        // Every recursion of the run passes here, a call's body and an `if`'s arm alike.
        if crate::stack::exhausted(self.ctx.stack_limit) {
            return Err(RunError::TooDeep);
        }
        let at = self.types.denoted(node);
        if let Some(value) = self.ran_value(at.node) {
            return Ok(value);
        }
        let held = self.held_as(node);
        let value = self.dispatch(at)?;
        if let Some(maker) = held {
            self.line_values.push((maker, value));
        }
        Ok(value)
    }

    /// Run `node` as a line of a scope: the value it gives the scope, `None` where it goes on
    /// without one ([`crate::identities::flow::run_line`]).
    ///
    /// # Safety
    /// As [`Runtime::run`].
    pub(crate) unsafe fn run_line(&mut self, node: DyadPtr) -> Result<Option<i64>, RunError> {
        crate::identities::flow::run_line(self, node)
    }

    /// [`Runtime::run`] for a block, `if` or loop run as a line by `run`.
    ///
    /// # Safety
    /// As [`Runtime::run`]; `run` must be the line run of `node`'s type.
    pub(crate) unsafe fn run_given(
        &mut self,
        node: DyadPtr,
        run: unsafe fn(&mut Runtime, DyadPtr) -> Result<Option<i64>, RunError>,
    ) -> Result<Option<i64>, RunError> {
        if crate::stack::exhausted(self.ctx.stack_limit) {
            return Err(RunError::TooDeep);
        }
        let held = self.held_as(node);
        let given = run(self, node)?;
        if let (Some(value), Some(maker)) = (given, held) {
            self.line_values.push((maker, value));
        }
        Ok(given)
    }

    /// Whether the line being run holds the value `node` gives to its end, which ends it.
    ///
    /// # Safety
    /// `node` must be a valid dyad from the store.
    pub(crate) unsafe fn planned(&self, node: DyadPtr) -> bool {
        self.held_as(node).is_some()
    }

    /// The node by which the line being run holds the value `node` gives to its end
    /// ([`crate::binding::maker`]); `None` where it does not.
    ///
    /// # Safety
    /// As [`Runtime::planned`].
    unsafe fn held_as(&self, node: DyadPtr) -> Option<DyadPtr> {
        let plan = self.plans.last()?;
        // SAFETY: `made` is a scope's `held` array in the store, or the pass's line's list,
        // live until its pop.
        let made = &*plan.made;
        if made.is_empty() && plan.parsed.is_empty() {
            return None;
        }
        let maker = crate::binding::maker(self.types, node);
        (made.contains(&maker) || plan.parsed.contains(&maker)).then_some(maker)
    }

    /// The value a line being run holds for `node`, which ran in it before: read again there
    /// without running twice. `None` where no line holds one.
    ///
    /// # Safety
    /// `node` must be a valid dyad from the store.
    pub(crate) unsafe fn kept_value(&self, node: DyadPtr) -> Option<i64> {
        let node = crate::binding::maker(self.types, node);
        self.line_values.iter().rev().find(|&&(made, _)| made == node).map(|&(_, value)| value)
    }

    /// [`Runtime::run`]'s one thing, for a node read through its binding.
    ///
    /// # Safety
    /// As [`Runtime::run`]; `at` must be what [`Core::denoted`] gives now.
    unsafe fn dispatch(&mut self, at: Denoted) -> Result<i64, RunError> {
        let node = at.node;
        match denoted_kind(self.types, at) {
            Read::Executable(Dispatch::Call(f)) => self.apply(f, node),
            Read::Executable(Dispatch::Leaf(leaf)) => {
                // SAFETY: a seed-native callable's entry is a `RunFn` shim
                // address, minted only by the registration loops.
                let entry = std::mem::transmute::<usize, RunFn>(
                    crate::identities::callable::entry_of(leaf),
                );
                entry(self, node)
            }
            Read::Executable(Dispatch::None) => {
                Err(crate::identities::run_body::unfilled_field(node)
                    .map_or(RunError::NoLeaf, RunError::UnfilledField))
            }
            Read::Unit => Ok(0),
            // An identity's value is its own address.
            Read::Identity | Read::Node => Ok(node as i64),
            // A view's value is the viewed node's address.
            Read::Address => Ok(dyad::head(node) as i64),
            // A rational value travels as the address of its sixteen bytes.
            Read::Rational => Ok(self.address_of(at).ok_or(RunError::NoActivation)? as i64),
            Read::Container(_) | Read::Behind(_) => self.read_container(at),
            Read::Scalar(nt) => self.read_scalar(at, nt),
            Read::Pointer(_) => self.read_scalar(at, NumType::U64),
            Read::Aggregate | Read::Opaque | Read::Undefined => Err(RunError::NoWholeRead),
        }
    }

    /// A place's full 8-byte slot as the raw container: how a binding of no
    /// declared scalar width is stored, in a frame or at top level alike.
    ///
    /// # Safety
    /// `at` must be what [`Core::denoted`] gives now; a place in a frame must carry
    /// an offset its function's frame size covers.
    unsafe fn read_container(&self, at: Denoted) -> Result<i64, RunError> {
        let slot = self.address_of(at).ok_or(RunError::NoActivation)?;
        Ok(std::ptr::read_unaligned(slot as *const i64))
    }

    /// # Safety
    /// As [`Runtime::read_container`]; the place or literal must hold an `nt`.
    unsafe fn read_scalar(&self, at: Denoted, nt: NumType) -> Result<i64, RunError> {
        let slot = self.address_of(at).ok_or(RunError::NoActivation)?;
        if slot.is_null() {
            return Err(RunError::Uninitialized);
        }
        Ok(crate::identities::numtype::read_scalar_nt(nt, slot))
    }

    /// Evaluate a call's arguments in the caller's frame into its argument block `values`, the
    /// first `hidden` parameters left the no-value word. A receiver that is a place is found last:
    /// what its path runs comes first, then the other arguments, which may move what it stands in
    /// (›A `static` function writes the value it is called on, and respects `mut`‹ [[R239]]).
    /// `filled` counts the arguments whose values the call holds from then on, so a failing one
    /// leaves the count of those before it; a place is never held.
    ///
    /// # Safety
    /// `block` must be a function's and `call_node` a valid application of that function, from
    /// the store; `dest` as for [`Runtime::apply_into`].
    unsafe fn eval_args(
        &mut self,
        block: &by_copy::Block,
        hidden: usize,
        call_node: DyadPtr,
        dest: Option<*mut u8>,
        values: &mut Vec<i64>,
        filled: &mut usize,
    ) -> Result<(), RunError> {
        let args = crate::parse::null_terminated(dyad::value(call_node) as *const DyadPtr);
        if hidden + args.len() != block.slots.len() {
            return Err(RunError::ArityMismatch);
        }
        let receiver = hidden == 0 && block.receiver;
        let mut ahead = None;
        let in_turn = if let Some(ran) = self.ran_arguments(call_node) {
            *values = ran;
            0..usize::from(receiver)
        } else {
            *values = vec![0i64; block.words];
            if block.result.is_some() {
                values[0] = dest.ok_or(RunError::NoWholeRead)? as i64;
            }
            if receiver && args.len() > 1 {
                ahead = self.run_ahead(args[0])?;
            }
            usize::from(ahead.is_some())..args.len()
        };
        for i in in_turn {
            self.eval_arg(&block.slots[hidden + i], args[i], values)?;
            *filled = i + 1;
        }
        if let Some(ahead) = ahead {
            self.with_ahead(ahead, |rt| rt.eval_arg(&block.slots[0], args[0], values))?;
        }
        Ok(())
    }

    /// Evaluate the argument `arg` into its `slot` of the block `values`: a record copied at its
    /// width, anything else in its container.
    ///
    /// # Safety
    /// `slot` must be one of `values`' block and `arg` an argument of its type, from the store.
    unsafe fn eval_arg(
        &mut self,
        slot: &by_copy::Slot,
        arg: DyadPtr,
        values: &mut [i64],
    ) -> Result<(), RunError> {
        match slot.width {
            Some(width) => {
                let src = by_copy::record_addr(self, arg)?;
                let dst = values.as_mut_ptr().add(slot.word).cast::<u8>();
                std::ptr::copy_nonoverlapping(src, dst, width);
            }
            None => values[slot.word] = self.run(arg)?,
        }
        Ok(())
    }

    /// Runs what the path `receiver` runs before its place is found, for [`Self::with_ahead`];
    /// `None`, and nothing run, where it is a value and no place.
    ///
    /// # Safety
    /// `receiver` must be a reduced dyad from the store.
    pub(crate) unsafe fn run_ahead(
        &mut self,
        receiver: DyadPtr,
    ) -> Result<Option<Vec<(DyadPtr, Ran)>>, RunError> {
        match self.path_of(receiver) {
            Some(path) => self.run_steps(path.ahead).map(Some),
            None => Ok(None),
        }
    }

    /// # Safety
    /// As [`Self::run_ahead`].
    unsafe fn path_of(&self, place: DyadPtr) -> Option<Path<crate::identities::read::Ahead>> {
        let ran = |node| {
            let node = self.types.through(node);
            self.ahead.iter().any(|(of, ran)| *of == node && matches!(ran, Ran::Value(_)))
        };
        let shows = |f| crate::parse::fn_effect(f) != 0;
        crate::identities::read::path_of(self.types, place, ran, shows)
    }

    /// # Safety
    /// `steps` must be what a path from the store runs before its place is found.
    unsafe fn run_steps(
        &mut self,
        steps: Vec<crate::identities::read::Ahead>,
    ) -> Result<Vec<(DyadPtr, Ran)>, RunError> {
        use crate::identities::read::Ahead;
        let mut ran = Vec::new();
        for step in steps {
            ran.push(match step {
                Ahead::Value(node) => (self.types.through(node), Ran::Value(self.run(node)?)),
                Ahead::Arguments { call, finder } => {
                    if let Some(values) = self.ran_arguments(call) {
                        ran.push((call, Ran::Arguments(values)));
                        continue;
                    }
                    let block = by_copy::block(self.types, finder);
                    let args = crate::parse::null_terminated(dyad::value(call) as *const DyadPtr);
                    let mut values = vec![0i64; block.words];
                    let given = block.slots.iter().zip(args);
                    for (slot, &arg) in given.skip(usize::from(block.receiver)) {
                        self.eval_arg(slot, arg, &mut values)?;
                    }
                    (call, Ran::Arguments(values))
                }
            });
        }
        Ok(ran)
    }

    /// Runs what the path `place` runs before the step that runs once, for [`Self::run_once`]: for a
    /// value that no place holds, that value.
    ///
    /// # Safety
    /// As [`Self::run_ahead`].
    pub(crate) unsafe fn run_path(
        &mut self,
        place: DyadPtr,
    ) -> Result<Path<(DyadPtr, Ran)>, RunError> {
        if let Some(path) = self.path_of(place) {
            return Ok(Path { ahead: self.run_steps(path.ahead)?, once: path.once });
        }
        let value = crate::identities::scope::value_node(self.types, place);
        let ran = (self.types.through(value), Ran::Value(self.run(value)?));
        Ok(Path { ahead: vec![ran], once: None })
    }

    /// Runs the step of `path` that runs once, so [`Self::with_ahead`] finds the place as often as a
    /// write asks.
    ///
    /// # Safety
    /// `path` must come from [`Self::run_path`].
    pub(crate) unsafe fn run_once(
        &mut self,
        path: Path<(DyadPtr, Ran)>,
    ) -> Result<Vec<(DyadPtr, Ran)>, RunError> {
        let Path { mut ahead, once } = path;
        if let Some((step, takes)) = once {
            let taken = ahead.drain(takes).collect();
            // SAFETY: the step is a node of the path, from the store.
            let gave = self.with_ahead(taken, |rt| unsafe { rt.run(step) })?;
            ahead.push((self.types.through(step), Ran::Value(gave)));
        }
        Ok(ahead)
    }

    /// Runs `find`, which finds the place whose path ran `ahead`: each node of it takes what it
    /// gave then.
    pub(crate) fn with_ahead<T>(
        &mut self,
        ahead: Vec<(DyadPtr, Ran)>,
        find: impl FnOnce(&mut Self) -> Result<T, RunError>,
    ) -> Result<T, RunError> {
        let open = self.ahead.len();
        self.ahead.extend(ahead);
        let found = find(self);
        debug_assert!(found.is_err() || self.ahead.len() == open, "a path's node ran twice");
        self.ahead.truncate(open);
        found
    }

    /// The value `node` gave ahead, taken.
    fn ran_value(&mut self, node: DyadPtr) -> Option<i64> {
        let ran = |(of, ran): &(DyadPtr, Ran)| *of == node && matches!(ran, Ran::Value(_));
        let at = self.ahead.iter().position(ran)?;
        match self.ahead.remove(at).1 {
            Ran::Value(value) => Some(value),
            Ran::Arguments(_) => None,
        }
    }

    /// The argument block the finder's call `call` ran ahead, taken.
    fn ran_arguments(&mut self, call: DyadPtr) -> Option<Vec<i64>> {
        let ran = |(of, ran): &(DyadPtr, Ran)| *of == call && matches!(ran, Ran::Arguments(_));
        let at = self.ahead.iter().position(ran)?;
        match self.ahead.remove(at).1 {
            Ran::Arguments(values) => Some(values),
            Ran::Value(_) => None,
        }
    }

    /// Copy the argument block into the parameter slots of the fresh frame at `base`: a
    /// record at its width, a scalar at its type's width, any other as the full container.
    ///
    /// # Safety
    /// `block` must be a function's; `base` a frame allocation of that function's frame size,
    /// which covers every parameter slot the parser assigned.
    unsafe fn bind_values(
        &self,
        block: &by_copy::Block,
        base: *mut u8,
        values: &[i64],
    ) -> Result<(), RunError> {
        if values.len() != block.words {
            return Err(RunError::ArityMismatch);
        }
        for slot in &block.slots {
            let dst = base.add(slot.offset);
            let ty = crate::identities::hole::type_in(slot.param);
            let at = values.as_ptr().add(slot.word);
            match slot.width {
                Some(width) => std::ptr::copy_nonoverlapping(at.cast(), dst, width),
                None if crate::identities::numtype::is_scalar_type(ty) => {
                    crate::identities::numtype::write_scalar(ty, dst, *at)
                }
                None => std::ptr::copy_nonoverlapping(
                    at.cast::<u8>(),
                    dst,
                    slot.own.min(size_of::<i64>()),
                ),
            }
        }
        Ok(())
    }
}
