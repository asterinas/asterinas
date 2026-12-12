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

use core::arch::global_asm;

use x86_64::{
    VirtAddr,
    registers::{
        model_specific::{Efer, EferFlags, LStar, SFMask, Star},
        rflags::RFlags,
    },
};

use super::{RawUserContext, gdt};
use crate::{irq::DisabledLocalIrqGuard, mm::PagingConstsTrait};

global_asm!(
    include_str!("syscall.S"),
    USER_CS = const gdt::USER_CS.0,
    USER_SS = const gdt::USER_SS.0,
    SYSCALL_TRAP_NUM = const SYSCALL_TRAP_NUM,
);

/// The trap number that `syscall_entry` records in [`RawUserContext::trap_num`].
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

unsafe extern "C" {
    unsafe fn syscall_entry();
    unsafe fn syscall_return(regs: &mut RawUserContext);
}

impl RawUserContext {
    /// Goes to user space with the context, and comes back when a trap occurs.
    ///
    /// The IRQ guard ensures that local IRQs are disabled on entry.
    /// They remain disabled throughout the _kernel-side_ execution of this method.
    /// However, the _user-space_ execution part is still interruptible,
    /// even while the IRQ guard is alive.
    /// The underlying mechanism depends on the CPU architecture.
    /// On x86, `iret` or `sysret` restores the saved user RFLAGS,
    /// whose interrupt flag (IF) is always set.
    ///
    /// On return, the context will be reset to the status before the trap.
    /// Trap reason and error code will be placed at `trap_num` and `error_code`.
    ///
    /// If the trap was triggered by `syscall` instruction,
    /// the `trap_num` will be set to [`SYSCALL_TRAP_NUM`].
    ///
    /// If `trap_num` is [`SYSCALL_TRAP_NUM`], it will go user by `sysret`
    /// (`rcx` and `r11` are dropped), otherwise it will use `iret`.
    ///
    /// If `rip` is not a canonical address, user space is not entered at all.
    /// Instead, this method returns as if a general protection fault occurred in user space.
    pub(in crate::arch) fn run(&mut self, _guard: &DisabledLocalIrqGuard) {
        if !is_canonical_addr(self.general.rip) {
            // Both `sysretq` and `iretq` raise a general protection fault
            // if the new `rip` is not canonical.
            // The fault would be raised in kernel mode but with the user `gs` base,
            // which the kernel-mode trap handler cannot deal with.
            // So we raise the fault by ourselves and blame user space for it.
            self.trap_num = GENERAL_PROTECTION_FAULT_VECTOR;
            self.error_code = 0;
            return;
        }

        // Return to userspace with interrupts disabled. Otherwise, interrupts
        // after executing `swapgs` will mess up the CPU state.

        unsafe { syscall_return(self) };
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
