// SPDX-License-Identifier: MPL-2.0 OR MIT
//
// The original source code is from [trapframe-rs](https://github.com/rcore-os/trapframe-rs),
// which is released under the following license:
//
// SPDX-License-Identifier: MIT
//
// Copyright (c) 2020 - 2024 Runji Wang
//
// We make the following new changes:
// * Revise some comments.
//
// These changes are released under the following license:
//
// SPDX-License-Identifier: MPL-2.0

//! Configure fast syscall.

use core::{arch::global_asm, mem, ptr};

use x86_64::{
    VirtAddr,
    registers::{
        model_specific::{Efer, EferFlags, LStar, SFMask, Star},
        rflags::RFlags,
    },
};

use super::{RawUserContext, gdt};
use crate::{
    arch::cpu::context::UserContext,
    irq::DisabledLocalIrqGuard,
    mm::PagingConstsTrait,
    user::{ReturnReason, UserContextApiInternal, UserModeHooks},
};

/// Synthetic trap number recorded in [`RawUserContext::trap_num`] on `syscall` entry.
const SYSCALL_TRAPNUM: usize = 0x100;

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

/// Runs the x86-64 user-mode execution loop until `on_return_fn` returns `true`.
pub(in crate::arch) fn run_user_loop<H, F>(
    user_ctx: &mut UserContext,
    hooks: &H,
    mut on_return_fn: F,
) where
    H: UserModeHooks,
    F: FnMut(&H, ReturnReason, &mut UserContext) -> bool,
{
    crate::task::scheduler::might_preempt();
    let irq_guard = crate::irq::disable_local();
    hooks.pre_user_run(&irq_guard);
    mem::forget(irq_guard);

    let mut state = (hooks, &mut on_return_fn);
    // SAFETY: Local IRQs are disabled and handed off to `sysretq`/`iretq`; `user_ctx` and `state`
    // remain live with exclusive access until `syscall_return` returns or unwinds.
    unsafe {
        syscall_return(
            ptr::from_mut(user_ctx).cast(),
            ptr::from_mut(&mut state).cast(),
            dispatch::<H, F>,
        );
    }
}

/// Dispatches one user-to-kernel transition from `_syscall_dispatch_trap` in `syscall.S`.
///
/// # Safety
///
/// Must only be called from `_syscall_dispatch_trap` in `syscall.S` with local IRQs disabled and
/// valid, exclusively borrowed pointers matching the concrete types `H` and `F`.
unsafe extern "C-unwind" fn dispatch<H, F>(user_ctx_ptr: *mut (), state_ptr: *mut ()) -> bool
where
    H: UserModeHooks,
    F: FnMut(&H, ReturnReason, &mut UserContext) -> bool,
{
    // SAFETY: Local IRQs are disabled (cleared by hardware on entry or kept disabled from
    // `_syscall_non_canonical_rip`), and the previous guard was forgotten before leaving ring 0.
    let irq_guard = unsafe { DisabledLocalIrqGuard::assume_disabled() };

    // SAFETY: `user_ctx_ptr` points to the live, exclusively borrowed inline `UserContext` for the
    // duration of `syscall_return`.
    let user_ctx = unsafe { &mut *user_ctx_ptr.cast::<UserContext>() };
    // SAFETY: `state_ptr` points to the live, exclusively borrowed `(&H, &mut F)` state tuple for
    // the duration of `syscall_return`.
    let (hooks, on_return_fn) = unsafe { &mut *state_ptr.cast::<(&H, &mut F)>() };

    let reason = if user_ctx.user_context.trap_num == SYSCALL_TRAPNUM {
        drop(irq_guard);
        Some(ReturnReason::UserSyscall)
    } else {
        user_ctx.handle_trap(*hooks, irq_guard)
    };

    if let Some(reason) = reason
        && on_return_fn(*hooks, reason, user_ctx)
    {
        return false;
    }

    crate::task::atomic_mode::might_sleep();
    crate::task::scheduler::might_preempt();
    let next_irq_guard = crate::irq::disable_local();
    hooks.pre_user_run(&next_irq_guard);
    mem::forget(next_irq_guard);
    true
}

unsafe extern "C-unwind" {
    /// Handles user-mode `syscall` entries (installed in `IA32_LSTAR`).
    ///
    /// # Safety
    ///
    /// Must never be called directly from Rust; only installed into `IA32_LSTAR`.
    unsafe fn syscall_entry();

    /// Enters user mode from `orig_ctx` and invokes `dispatch_fn` on each trap until it returns
    /// `false`, writing the final `UserContext` back into `orig_ctx` (or unwinding on panic).
    ///
    /// # Safety
    ///
    /// Local IRQs must be disabled; `orig_ctx` and `state` must remain live with exclusive access
    /// and match `dispatch_fn` until this call returns or unwinds.
    unsafe fn syscall_return(
        orig_ctx: *mut (),
        state: *mut (),
        dispatch_fn: unsafe extern "C-unwind" fn(*mut (), *mut ()) -> bool,
    );
}

crate::const_assert!(!mem::needs_drop::<UserContext>());
crate::const_assert!(size_of::<UserContext>().is_multiple_of(size_of::<u64>()));
crate::const_assert!(
    mem::offset_of!(UserContext, user_context) + size_of::<RawUserContext>()
        == size_of::<UserContext>()
);

global_asm!(
    include_str!("syscall.S"),
    USER_CS = const gdt::USER_CS.0,
    USER_SS = const gdt::USER_SS.0,
    ADDRESS_WIDTH = const crate::arch::mm::PagingConsts::ADDRESS_WIDTH,
    SYSCALL_TRAPNUM = const SYSCALL_TRAPNUM,
    USER_CTX_SIZE = const size_of::<UserContext>(),
    RAW_USER_CTX_SIZE = const size_of::<RawUserContext>(),
);
