// SPDX-License-Identifier: MPL-2.0

//! Transitions between the kernel and user mode.
//!
//! This module configures the `syscall` instruction
//! and implements [`run_user_mode`],
//! which runs user code until it traps into the kernel.
//!
//! # Overview
//!
//! To its caller, [`run_user_mode`] behaves like an ordinary function:
//! It loads the user-mode registers from a [`TrapFrame`],
//! lets the CPU run in user mode,
//! and returns after the next _trap_ (a system call, an exception, or an interrupt),
//! with the user-mode registers saved back to the `TrapFrame`.
//!
//! Under the hood, it is a round trip through the routines in `syscall.S`:
//!
//! ```text
//!   run_user_mode                  syscall.S
//!  ---------------------          -----------
//!   rax = resume address
//!   jmp enter_user_mode  ------>  enter_user_mode:
//!                                     Save the kernel `rsp`, `rbx`, `rbp`,
//!                                     and the resume address.
//!                                     Load the user-mode registers.
//!                                     sysretq / iretq
//!
//!                                 ~~~~~~~~~~~~~ user mode ~~~~~~~~~~~~~
//!
//!                                 syscall_entry: / user_trap_entry:
//!                                     Save the user-mode registers.
//!                                 leave_user_mode:
//!                                     Load the kernel `rsp`, `rbx`, `rbp`,
//!                                     and the resume address.
//!   resume address:      <------      jmp rax
//! ```
//!
//! # Where the registers are saved
//!
//! The user-mode registers live in the `TrapFrame` of the `UserContext`.
//! While the CPU is in user mode, `TSS.sp0` points to the end of this `TrapFrame`,
//! so a trap pushes the user-mode registers directly into it.
//! For an interrupt or exception,
//! the CPU pushes `ss`, `rsp`, `rflags`, `cs`, and `rip`,
//! and `trap.S` pushes the error code (unless the CPU has) and the trap number.
//! For a system call, `syscall_entry` pushes the same fields by itself.
//! Either way, `user_trap_entry` then pushes the general-purpose registers,
//! and no register is ever copied from one place to another.
//!
//! The kernel-mode registers are saved in two ways.
//! `enter_user_mode` pushes `rbx`, `rbp`, and the resume address onto the kernel stack
//! and stores the resulting `rsp` in a per-CPU slot (`TSS.sp2`).
//! All other general-purpose registers are declared as clobbered
//! by the inline assembly in [`run_user_mode`],
//! so the compiler saves only those that hold live values.
//! (`rbx` and `rbp` cannot be declared as clobbered in inline assembly.)
//!
//! Since a task may migrate to another CPU while it is in the kernel,
//! `TSS.sp0` and `TSS.sp2` are set every time the CPU enters user mode.
//!
//! # Why jumps instead of a function call
//!
//! The CPU predicts the target of each `ret` with a small stack of return addresses,
//! the return stack buffer (RSB), which user code and the kernel share:
//! Each `call` pushes its return address,
//! and each `ret` is predicted to return to the address that it pops.
//! So the predictions for user code stay correct
//! only if the kernel's entry and exit paths have two properties:
//!  1. The kernel entry path does not execute a `ret` before a `call`,
//!     because that `ret` would pop a return address pushed by user code.
//!  2. The kernel exit path does not leave a `call` without its `ret` when it enters user mode,
//!     because the next `ret` in user mode would pop the return address of that `call`.
//!
//! This is why `run_user_mode` is always inlined
//! and transfers control to and from `syscall.S` with jumps.
//!
//! For the same reason, OSTD loops `run_user_mode` within `loop_with_until`.
//! A method that entered user mode and returned after the next trap
//! would be invoked with a `call` that stays pending in user mode.

use core::{
    arch::{asm, global_asm},
    mem::offset_of,
    ptr,
};

use x86_64::{
    VirtAddr,
    registers::{
        model_specific::{Efer, EferFlags, LStar, SFMask, Star},
        rflags::RFlags,
    },
    structures::tss::TaskStateSegment,
};

use super::{TrapFrame, gdt};
use crate::{irq::DisabledLocalIrqGuard, mm::PagingConstsTrait};

/// The trap number that `syscall_entry` records in [`TrapFrame::trap_num`].
///
/// It is outside the range of the interrupt and exception vectors.
pub(in crate::arch) const SYSCALL_TRAP_NUM: usize = 0x100;

/// # Safety
///
/// The caller must ensure that:
/// 1. No preemption can occur during the method.
/// 2. `gdt::init_on_cpu` has been called before.
pub(super) unsafe fn init_on_cpu() {
    // We now assume that all x86-64 CPUs should support the `syscall` and `sysret` instructions.
    // Otherwise, we should check `has_extensions(IsaExtensions::SYSCALL)` here.

    // No races because the caller guarantees that no preemption can occur.
    configure_msrs_racy();

    // SAFETY: Enabling the `syscall` and `sysret` instructions is safe because:
    //  - `configure_msrs_racy` has configured the related MSRs.
    //  - `gdt::init_on_cpu` has configured the kernel's GDT.
    unsafe {
        Efer::update(|efer| {
            efer.insert(EferFlags::SYSTEM_CALL_EXTENSIONS);
        });
    }
}

/// Configures the kernel's syscall selectors, entry point, and flags mask.
pub(in crate::arch) fn configure_msrs(_irq_guard: &DisabledLocalIrqGuard) {
    // No races due to `_irq_guard`.
    configure_msrs_racy();
}

fn configure_msrs_racy() {
    // Flags to clear on syscall entry.
    //
    // Reference: <https://elixir.bootlin.com/linux/v7.1/source/arch/x86/kernel/cpu/common.c#L2291>.
    const RFLAGS_MASK: u64 = RFlags::CARRY_FLAG.bits()
        | RFlags::PARITY_FLAG.bits()
        | RFlags::AUXILIARY_CARRY_FLAG.bits()
        | RFlags::ZERO_FLAG.bits()
        | RFlags::SIGN_FLAG.bits()
        | RFlags::TRAP_FLAG.bits()
        | RFlags::INTERRUPT_FLAG.bits()
        | RFlags::DIRECTION_FLAG.bits()
        | RFlags::OVERFLOW_FLAG.bits()
        | RFlags::IOPL_LOW.bits()
        | RFlags::IOPL_HIGH.bits()
        | RFlags::NESTED_TASK.bits()
        | RFlags::RESUME_FLAG.bits()
        | RFlags::ALIGNMENT_CHECK.bits()
        | RFlags::ID.bits();

    // SAFETY: The syscall selectors, entry point, and flags mask are set
    // correctly according to the kernel implementation.
    unsafe {
        Star::write_raw(gdt::SYSRET_SEL.0, gdt::SYSCALL_SEL.0);
        LStar::write(VirtAddr::new(syscall_entry as *const () as usize as u64));
        SFMask::write(RFlags::from_bits(RFLAGS_MASK).unwrap());
    }
}

/// Runs user code with the user-mode registers in `frame` until the next trap.
///
/// The IRQ guard proves that local IRQs are disabled.
/// They stay disabled whenever this function executes in kernel mode,
/// but user code still runs with IRQs enabled, even while the guard is alive,
/// because `sysretq` and `iretq` load the user `rflags`, in which IF is always set.
///
/// When this function returns, `frame` holds the user-mode registers
/// as they were when the trap occurred,
/// and its `trap_num` and `error_code` describe the trap.
/// For a system call, `trap_num` is [`SYSCALL_TRAP_NUM`].
///
/// If `frame.rip` is not a canonical address, user code does not run at all.
/// Instead, this function returns as if a general protection fault occurred in user space.
///
/// # Safety
///
/// `frame.cs` and `frame.ss` must be the user code and stack segment selectors,
/// and `frame.rflags` must have IF set and IOPL cleared.
/// Otherwise, `sysretq` or `iretq` could fault in kernel mode,
/// or user code could run with IRQs disabled, with I/O privileges, or in kernel mode.
//
// This function must be inlined,
// so that the kernel neither leaves a `call` pending in user mode
// nor executes a `ret` before a `call` after the next trap.
// See the module-level documentation for the reason.
#[inline(always)]
pub(in crate::arch) unsafe fn run_user_mode(frame: &mut TrapFrame, _guard: &DisabledLocalIrqGuard) {
    if !is_canonical_addr(frame.rip) {
        // Both `sysretq` and `iretq` raise a general protection fault
        // if the new `rip` is not canonical.
        // The fault would be raised in kernel mode but with the user `gs` base,
        // which the kernel-mode trap handler cannot deal with.
        // So report the fault as if it occurred in user mode.
        frame.trap_num = GENERAL_PROTECTION_FAULT_VECTOR;
        frame.error_code = 0;
        return;
    }

    // SAFETY:
    //  - Local IRQs are disabled, as witnessed by `_guard`.
    //  - `rip` is a canonical address.
    //  - `frame` is exclusively borrowed until `leave_user_mode` jumps back to `2:`,
    //    which is the only period during which the `TrapFrame` is written
    //    by the CPU and the assembly code.
    //  - The caller guarantees that `cs`, `ss`, and `rflags` are safe to return with.
    //  - Control leaves the block for `enter_user_mode` and comes back to `2:`,
    //    so the block exits once per entry, as the Rust Reference requires
    //    (`asm.rules.only-on-exit`).
    //    Since `lea` computes the address of the local label `2:` at run time,
    //    every copy of the block that the compiler emits resumes at its own `2:`
    //    (`asm.rules.not-exactly-once`).
    //  - When `leave_user_mode` jumps back to `2:`,
    //    it has restored `rsp`, `rbx`, and `rbp`.
    //    All other registers are declared as clobbered:
    //    the caller-saved ones by `clobber_abi` and the callee-saved ones explicitly.
    //    The direction flag is cleared on every entry to the kernel.
    unsafe {
        asm!(
            "lea rax, [rip + 2f]",
            "jmp {enter_user_mode}",
            "2:",
            enter_user_mode = sym enter_user_mode,
            inout("rdi") ptr::from_mut(frame) => _,
            out("r12") _,
            out("r13") _,
            out("r14") _,
            out("r15") _,
            clobber_abi("sysv64"),
        );
    }
}

/// The vector number of the general protection fault (#GP).
const GENERAL_PROTECTION_FAULT_VECTOR: usize = 13;

/// Returns whether `addr` is a canonical address,
/// i.e., whether its unimplemented high bits are copies of the highest implemented bit.
const fn is_canonical_addr(addr: usize) -> bool {
    const NR_UNIMPLEMENTED_BITS: u32 =
        usize::BITS - crate::arch::mm::PagingConsts::ADDRESS_WIDTH as u32;

    ((addr << NR_UNIMPLEMENTED_BITS) as isize >> NR_UNIMPLEMENTED_BITS) as usize == addr
}

unsafe extern "C" {
    /// Handles the `syscall` instruction (installed in `IA32_LSTAR`).
    ///
    /// # Safety
    ///
    /// This is not a function. It must never be called.
    unsafe fn syscall_entry();

    /// Enters user mode.
    ///
    /// # Safety
    ///
    /// This is not a function. It must never be called.
    /// It may only be jumped to by [`run_user_mode`],
    /// which satisfies the requirements documented in `syscall.S`.
    unsafe fn enter_user_mode();
}

/// Returns the offset of the stack pointer for privilege level `level` in the TSS.
const fn tss_sp_offset(level: usize) -> usize {
    offset_of!(TaskStateSegment, privilege_stack_table) + level * size_of::<VirtAddr>()
}

/// Returns the distance from the `trap_num` field of a `TrapFrame`
/// to the field at `field_offset`, which must come after `trap_num`.
const fn trap_num_to(field_offset: usize) -> usize {
    field_offset - offset_of!(TrapFrame, trap_num)
}

global_asm!(
    include_str!("syscall.S"),
    USER_CS = const gdt::USER_CS.0,
    USER_SS = const gdt::USER_SS.0,
    SYSCALL_TRAP_NUM = const SYSCALL_TRAP_NUM,
    RFLAGS_RF_TF = const RFlags::RESUME_FLAG.bits() | RFlags::TRAP_FLAG.bits(),
    TRAP_FRAME_SIZE = const size_of::<TrapFrame>(),
    // The offsets of the per-CPU slots relative to the kernel `gs` base.
    // The TSS is located at the very beginning of the CPU-local area.
    TSS_SP0 = const tss_sp_offset(0),
    TSS_SP1 = const tss_sp_offset(1),
    TSS_SP2 = const tss_sp_offset(2),
    // The distances from `trap_num` to other fields of the `TrapFrame`,
    // for the code that runs while `rsp` points to `trap_num`.
    TRAP_NUM_TO_RIP = const trap_num_to(offset_of!(TrapFrame, rip)),
    TRAP_NUM_TO_RFLAGS = const trap_num_to(offset_of!(TrapFrame, rflags)),
    TRAP_NUM_TO_RSP = const trap_num_to(offset_of!(TrapFrame, rsp)),
);
