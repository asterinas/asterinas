// SPDX-License-Identifier: MPL-2.0

//! x86-64 performance monitoring unit (PMU) backends.
//!
//! These backends use Intel architectural counters and AMD Zen core counters.
//! They rely on the CPU or hypervisor exposing the model-specific registers
//! (MSRs) for the PMU capabilities it advertises on the current logical CPU.

use x86_64::registers::control::{Cr4, Cr4Flags};

pub(crate) use self::counter::{Caps, Token};
use crate::{
    arch::cpu::cpuid::cpuid,
    irq::DisabledLocalIrqGuard,
    pmu::{EventConfig, PmuCaps, PmuError, Result},
};

mod amd;
mod counter;
mod intel;

/// Probes the current x86-64 CPU for a supported hardware PMU interface.
pub(crate) fn probe(irq_guard: &DisabledLocalIrqGuard) -> Result<Caps> {
    crate::arch::if_tdx_enabled!({
        return Err(PmuError::Unsupported);
    });

    // Reject platforms where user-space `rdpmc` is globally enabled in CR4.
    if Cr4::read().contains(Cr4Flags::PERFORMANCE_MONITOR_COUNTER) {
        return Err(PmuError::Unsupported);
    }

    let base_leaf = cpuid(0, 0).ok_or(PmuError::Unsupported)?;
    let mut vendor = [0u8; 12];
    vendor[0..4].copy_from_slice(&base_leaf.ebx.to_le_bytes());
    vendor[4..8].copy_from_slice(&base_leaf.edx.to_le_bytes());
    vendor[8..12].copy_from_slice(&base_leaf.ecx.to_le_bytes());

    if &vendor == b"GenuineIntel" {
        return intel::probe(irq_guard).map(Caps::Intel);
    }
    if &vendor == b"AuthenticAMD" {
        return amd::probe(irq_guard).map(Caps::Amd);
    }

    Err(PmuError::Unsupported)
}

pub(crate) fn configure(
    config: EventConfig,
    caps: &Caps,
    used: &[Option<usize>],
    irq_guard: &DisabledLocalIrqGuard,
) -> Result<Token> {
    counter::configure(config, caps, used, irq_guard)
}

/// The operations provided by each vendor's probed PMU capabilities.
trait PmuBackend {
    /// Summarizes this logical CPU's detected resources and event support.
    fn summary(&self) -> PmuCaps;

    /// Selects an idle counter for the event on this logical CPU.
    fn allocate(
        &self,
        config: EventConfig,
        used: &[Option<usize>],
        irq_guard: &DisabledLocalIrqGuard,
    ) -> Result<Token>;
}
