// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! How a run error in a Logos function that built code called ends that built code: control goes
//! back to the entry Logos came in by, and nothing between the two runs on.
//! ›A checked error is a fault: the task that hit it is cancelled‹ [[R141]]

use std::mem::offset_of;

use cranelift_codegen::ir::{
    types, BlockArg, ExceptionTableData, ExceptionTableItem, FuncRef, InstBuilder, MemFlagsData,
    StackSlotData, StackSlotKind, Value,
};
use cranelift_frontend::FunctionBuilder;

use crate::dyad::Dyad;
use crate::run::{interpret_call, Context};

/// Where a run error leaves to: the handler of an entry, with the stack and the frame pointer the
/// entry runs with. It lies in the entry's own frame.
#[repr(C)]
pub(crate) struct WayOut {
    stack: usize,
    frame: usize,
    handler: usize,
}

/// The entry of a built function, of the one compiled convention ([`crate::run::MachineFn`]): a
/// call of `unpacked`, and the handler a run error below it leaves to, from where it returns as
/// after any call, the run error being read by its count.
///
/// No register holds at the handler what it held at the call, which `unpacked`'s convention must
/// say of a `try_call`, as `tail` does.
pub(super) fn enter(b: &mut FunctionBuilder, unpacked: FuncRef, params: &[Value]) {
    let &[context, argv, _] = params else { unreachable!("the compiled convention") };
    let flags = MemFlagsData::new();
    let innermost = offset_of!(Context, way_out) as i32;
    // The handler's address names the block of its call, which may not be the first.
    let calls = b.create_block();
    let left = b.create_block();
    let returned = b.create_block();
    let given = b.append_block_param(returned, types::I64);

    let size = size_of::<WayOut>() as u32;
    let align = align_of::<WayOut>().trailing_zeros() as u8;
    let slot = StackSlotData::new(StackSlotKind::ExplicitSlot, size, align);
    let slot = b.create_sized_stack_slot(slot);
    let stack = b.ins().get_stack_pointer(types::I64);
    b.ins().stack_store(stack, slot, offset_of!(WayOut, stack) as i32);
    let frame = b.ins().get_frame_pointer(types::I64);
    b.ins().stack_store(frame, slot, offset_of!(WayOut, frame) as i32);
    let handler = b.ins().get_exception_handler_address(types::I64, calls, 0);
    b.ins().stack_store(handler, slot, offset_of!(WayOut, handler) as i32);
    let outer = b.ins().load(types::I64, flags, context, innermost);
    let here = b.ins().stack_addr(types::I64, slot, 0);
    b.ins().store(flags, here, context, innermost);
    // Rust keeps a value of its own in the pinned register, and the built code may write it.
    let kept = b.ins().get_pinned_reg(types::I64);
    b.ins().jump(calls, &[]);

    b.switch_to_block(calls);
    let signature = b.func.dfg.ext_funcs[unpacked].signature;
    let normal = b.func.dfg.block_call(returned, &[BlockArg::TryCallRet(0)]);
    let handled = ExceptionTableItem::Default(b.func.dfg.block_call(left, &[]));
    let table = ExceptionTableData::new(signature, normal, [handled]);
    let table = b.func.dfg.exception_tables.push(table);
    b.ins().try_call(unpacked, &[context, argv], table);

    b.switch_to_block(left);
    let nothing = b.ins().iconst(types::I64, 0);
    b.ins().jump(returned, &[nothing.into()]);

    b.switch_to_block(returned);
    b.ins().set_pinned_reg(kept);
    b.ins().store(flags, outer, context, innermost);
    b.ins().return_(&[given]);
}

/// The call that built code makes of the Logos function `f`: [`interpret_call`], which a run error
/// leaves by the innermost way out.
///
/// # Safety
/// As [`interpret_call`], from code that [`enter`] entered.
pub(super) unsafe extern "C" fn call_logos(
    ctx: *mut Context,
    f: *mut Dyad,
    argc: usize,
    argv: *const i64,
) -> i64 {
    let faults = (*ctx).faults;
    let given = interpret_call(ctx, f, argc, argv);
    if (*ctx).faults == faults {
        return given;
    }
    leave(&*(*ctx).way_out)
}

/// Go on at `way_out`'s handler; every frame between is dropped where it stands.
///
/// # Safety
/// `way_out` must be an entry's whose call has not returned, and no frame of Rust's that has
/// something to drop may stand between.
#[cfg(target_arch = "x86_64")]
unsafe fn leave(way_out: &WayOut) -> ! {
    std::arch::asm!(
        "mov rsp, {stack}",
        "mov rbp, {frame}",
        "jmp {handler}",
        stack = in(reg) way_out.stack,
        frame = in(reg) way_out.frame,
        handler = in(reg) way_out.handler,
        options(noreturn),
    )
}

/// As the one above.
///
/// # Safety
/// As the one above.
#[cfg(target_arch = "aarch64")]
unsafe fn leave(way_out: &WayOut) -> ! {
    std::arch::asm!(
        "mov sp, {stack}",
        "mov x29, {frame}",
        "br {handler}",
        stack = in(reg) way_out.stack,
        frame = in(reg) way_out.frame,
        handler = in(reg) way_out.handler,
        options(noreturn),
    )
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
compile_error!("`leave` is written for x86-64 and aarch64 alone: give it this processor's jump");
