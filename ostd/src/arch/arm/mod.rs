// SPDX-License-Identifier: MPL-2.0

//! Platform-specific code for the ARM platform.

#![expect(dead_code)]

pub mod boot;
pub mod cpu;
pub mod device;
pub(crate) mod io;
pub(crate) mod iommu;
pub mod irq;
pub(crate) mod mm;
pub mod power;
pub mod serial;
pub(crate) mod task;
mod timer;
pub mod trap;

use self::{
    irq::chip::InitIrqChip,
    power::InitPower,
    timer::{InitTimerOnAp, InitTimerOnBsp},
};
use crate::{
    boot::smp::BootAllAps,
    bootstrap::{BootstrapCtx, Condition, History},
    io::{CreateIoMemAllocatorBuilder, InitIoAllocators},
    power::POWER_READY,
};

#[cfg(feature = "cvm_guest")]
pub(crate) fn init_cvm_guest() {
    // Unimplemented, no-op
}

/// The architecture-specific part of [`crate::boot::init::AP_INHERITED_CONDS`].
pub(crate) const AP_INHERITED_CONDS: &[Condition] = &[];

/// The architecture-specific part of `boot::init::ULTIMATE_GLOBAL_CONDS`.
pub(crate) const ULTIMATE_GLOBAL_CONDS: &[Condition] = &[POWER_READY];

/// The architecture-specific part of `boot::init::ULTIMATE_PER_CPU_CONDS`.
pub(crate) const ULTIMATE_PER_CPU_CONDS: &[Condition] = &[];

/// Initializes the architecture-specific part of OSTD on the bootstrapping processor.
pub(crate) fn late_init_on_bsp<H: History>(ctx: BootstrapCtx<H>) -> BootstrapCtx<impl History> {
    let (io_mem_builder, ctx) = ctx.run_once_with_output(CreateIoMemAllocatorBuilder);
    let (io_mem_builder, ctx) = ctx.run_once_with_output(InitIrqChip { io_mem_builder });
    ctx.run_once(InitTimerOnBsp)
        .run_once(BootAllAps)
        .run_once(InitIoAllocators { io_mem_builder })
        .run_once(InitPower)
}

/// Initializes the architecture-specific part of OSTD on an application processor.
pub(crate) fn init_on_ap<H: History>(ctx: BootstrapCtx<H>) -> BootstrapCtx<impl History> {
    ctx.run_once(InitTimerOnAp)
}

/// Returns the frequency of TSC. The unit is Hz.
pub fn tsc_freq() -> u64 {
    use core::arch::asm;

    let cntfrq;
    // SAFETY: It is safe to read a time-related counter.
    unsafe { asm!("mrs {}, cntfrq_el0", out(reg) cntfrq) };
    cntfrq
}

/// Reads the current value of the processor's time-stamp counter (TSC).
pub fn read_tsc() -> u64 {
    use core::arch::asm;

    let cntvct;
    // SAFETY: It is safe to read a time-related counter.
    unsafe { asm!("mrs {}, cntvct_el0", out(reg) cntvct) };
    cntvct
}

/// Reads a hardware generated 64-bit random value.
///
/// Returns `None` if no random value was generated.
pub fn read_random() -> Option<u64> {
    // FIXME: Implement a hardware random number generator on ARM platforms.
    None
}

pub(crate) fn enable_cpu_features() {
    use core::arch::asm;

    // SAFETY: It is safe to enable access to the FPU, as the FPU state does not
    // affect the kernel's memory safety.
    unsafe {
        // Architectural Feature Access Control Register (CPACR).
        // FPEN, bits [21:20] = 11: Instructions that use the registers associated
        // with Advanced SIMD and floating-point execution can be used at EL0/EL1.
        asm!(
            "mov {tmp}, #(3 << 20)",
            "msr cpacr_el1, {tmp}",
            "isb",
            tmp = out(reg) _,
        );
    }

    // SAFETY: It is safe to enable EL0 access to the frequency register and virtual
    // counter registers, as reading them does not affect the kernel's memory safety.
    unsafe {
        // Counter-timer Kernel Control Register (CNTKCTL).
        // EL0VCTEN, bit [1] = 1: This control does not cause EL0 accesses to the
        // frequency register and virtual counter registers to be trapped.
        asm!(
            "mov {tmp}, #(1 << 1)",
            "msr cntkctl_el1, {tmp}",
            "isb",
            tmp = out(reg) _,
        );
    }
}
