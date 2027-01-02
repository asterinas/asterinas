// SPDX-License-Identifier: MPL-2.0

//! Platform-specific code for the LoongArch platform.

#![expect(dead_code)]

pub mod boot;
pub mod cpu;
pub mod device;
pub(crate) mod io;
pub(crate) mod iommu;
pub(crate) mod irq;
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
    ctx.run_once(InitIrqChip)
        .run_once(InitTimerOnBsp)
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
    loongArch64::time::get_timer_freq() as _
}

/// Reads the current value of the processor's time-stamp counter (TSC).
pub fn read_tsc() -> u64 {
    loongArch64::time::Time::read() as _
}

/// Reads a hardware generated 64-bit random value.
///
/// Returns `None` if no random value was generated.
pub fn read_random() -> Option<u64> {
    // FIXME: Implement a hardware random number generator on LoongArch platforms.
    None
}

pub(crate) fn enable_cpu_features() {}
