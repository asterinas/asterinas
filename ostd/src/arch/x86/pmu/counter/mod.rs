// SPDX-License-Identifier: MPL-2.0

//! Detects, configures, and operates x86 hardware counters.
//!
//! The vendor backend detects capabilities and selects a counter for each event.
//! A [`Token`] records how to operate the selected counter.

mod amd;
mod intel;

use x86::msr::{rdmsr, wrmsr};
use x86_64::registers::control::{Cr4, Cr4Flags};

use super::{EventConfig, PmuCaps, PmuError, Result};
use crate::{arch::cpu::cpuid::cpuid, irq::DisabledLocalIrqGuard};

const EVTSEL_ENABLE: u64 = 1 << 22;
const INTEL_FIXED_CTRL_STRIDE: u32 = 4;
const INTEL_FIXED_CTRL_MASK: u64 = 0xf;
const MSR_IA32_PERF_GLOBAL_OVF_CTRL: u32 = 0x390;

/// The physical counter type that determines how to program its controls.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Kind {
    /// An Intel counter with a fixed event and a shared control register.
    IntelFixed,
    /// An Intel counter with a programmable event.
    IntelGeneral,
    /// An AMD programmable core counter.
    AmdCore,
}

/// The vendor-specific PMU capabilities detected on one logical CPU.
///
/// The CPU-local PMU caches these capabilities to select counters and report a [`PmuCaps`] summary.
#[derive(Debug)]
pub(super) enum Caps {
    Intel(intel::Caps),
    Amd(amd::Caps),
}

impl Caps {
    /// Returns a PMU capability summary from the cached probe result.
    ///
    /// Uses the probe data without accessing hardware registers.
    pub(super) fn summary(&self) -> PmuCaps {
        match self {
            Self::Intel(caps) => caps.summary(),
            Self::Amd(caps) => caps.summary(),
        }
    }
}

/// Detects the current logical CPU's PMU capabilities.
///
/// Returns [`PmuError::Unsupported`] for TDX guests, CPUs with user-mode `rdpmc`
/// enabled, or vendors other than Intel and AMD.
///
/// See Section 2.5 of the Intel 64 and IA-32 Architectures Software Developer's Manual,
/// Volume 3A, for the performance-monitoring counter enable (PCE) flag in CR4.
///
/// Reference: <https://cdrdv2-public.intel.com/929359/253668-093-sdm-vol-3a.pdf#page=78>
pub(super) fn probe(irq_guard: &DisabledLocalIrqGuard) -> Result<Caps> {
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

/// Selects and configures a stopped hardware counter on the current logical CPU.
///
/// The caller passes the current CPU's cached `caps` and its reserved counter mask in `used`.
/// The caller holds the allocation table lock across this call and the subsequent record update.
///
/// Returns a token for the selected counter, or propagates a backend allocation error.
pub(super) fn configure(
    config: EventConfig,
    caps: &Caps,
    used: u64,
    irq_guard: &DisabledLocalIrqGuard,
) -> Result<Token> {
    let mut token = match caps {
        Caps::Intel(caps) => caps.allocate(config, used, irq_guard)?,
        Caps::Amd(caps) => caps.allocate(config, used, irq_guard)?,
    };
    if let Some(msr) = token.global_msr {
        // SAFETY: Allocation selected the global control MSR for this CPU. Only
        // this token's gate is cleared, and access is serialized by the caller.
        unsafe {
            let control = rdmsr(msr);
            token.saved_gate = control & token.global_bit;
            wrmsr(msr, control & !token.global_bit);
        }
    }
    token.program_control(token.config_bits, irq_guard);
    Ok(token)
}

/// Identifies an allocated x86-64 hardware counter and its register configuration.
///
/// Hardware operations on the token run on the CPU that created it.
/// The caller holds the allocation table lock and keeps local interrupts disabled.
/// The caller invokes [`Self::release`] before discarding the token.
#[derive(Debug)]
pub(super) struct Token {
    kind: Kind,
    index: u32,
    width_bits: u8,
    control_msr: u32,
    counter_msr: u32,
    global_msr: Option<u32>,
    global_bit: u64,
    saved_gate: u64,
    config_bits: u64,
    overflow_msr: Option<u32>,
}

impl Token {
    /// Returns the single bit that identifies this physical counter on its CPU.
    ///
    /// Matches the global control bit on PMUs that have a global control register.
    pub(super) fn mask(&self) -> u64 {
        self.global_bit
    }

    /// Returns the hardware bit width of the allocated counter.
    pub(super) fn width_bits(&self) -> u8 {
        self.width_bits
    }

    /// Reads the raw value of the allocated counter on its owner CPU.
    ///
    /// The count occupies the low bits reported by [`Self::width_bits`].
    pub(super) fn read(&self, _irq_guard: &DisabledLocalIrqGuard) -> u64 {
        // SAFETY: The token identifies a counter enumerated on the owning CPU,
        // where the caller serializes access with local IRQs disabled.
        unsafe { rdmsr(self.counter_msr) }
    }

    /// Enables counting on an already configured, stopped counter.
    ///
    /// Returns the raw value read immediately before enabling it.
    pub(super) fn start(&self, irq_guard: &DisabledLocalIrqGuard) -> u64 {
        let initial_raw = self.read(irq_guard);
        // SAFETY: The token owns the selected counter. Only its local enable bit
        // and its global gate are set on the owning CPU.
        unsafe {
            if self.kind != Kind::IntelFixed {
                wrmsr(self.control_msr, self.config_bits | EVTSEL_ENABLE);
            }
            if let Some(global_msr) = self.global_msr {
                update_msr(global_msr, 0, self.global_bit, irq_guard);
            }
        }
        initial_raw
    }

    /// Disables counting and returns the raw value after stopping.
    ///
    /// Preserves the event configuration for a later [`Self::start`].
    pub(super) fn stop(&self, irq_guard: &DisabledLocalIrqGuard) -> u64 {
        self.stop_gates(irq_guard);
        self.read(irq_guard)
    }

    /// Returns the counter to an unconfigured state.
    ///
    /// Stops counting, clears the event configuration, and restores the counter's saved global
    /// enable bit if the PMU has one.
    pub(super) fn release(&self, irq_guard: &DisabledLocalIrqGuard) {
        self.stop_gates(irq_guard);
        self.program_control(0, irq_guard);
        if let Some(global_msr) = self.global_msr {
            // SAFETY: Clearing the event control leaves the counter disabled.
            // Restore only this token's saved global bit on the owning CPU.
            unsafe { update_msr(global_msr, self.global_bit, self.saved_gate, irq_guard) };
        }
    }

    /// Disables the counter while preserving its event configuration.
    fn stop_gates(&self, irq_guard: &DisabledLocalIrqGuard) {
        // SAFETY: Both writes disable only the gate of the counter owned by
        // this token and run on the owning CPU.
        unsafe {
            if self.kind != Kind::IntelFixed {
                wrmsr(self.control_msr, self.config_bits);
            }
            if let Some(global_msr) = self.global_msr {
                update_msr(global_msr, self.global_bit, 0, irq_guard);
            }
        }
    }

    /// Programs the event control and clears any exposed overflow status for this counter.
    fn program_control(&self, bits: u64, irq_guard: &DisabledLocalIrqGuard) {
        // SAFETY: The token holds the control registers enumerated for this CPU.
        // The callers pass either its validated event control bits or zero, and
        // overflow clearing targets only this counter's status bit.
        unsafe {
            if self.kind == Kind::IntelFixed {
                let shift = self.index * INTEL_FIXED_CTRL_STRIDE;
                update_msr(
                    self.control_msr,
                    INTEL_FIXED_CTRL_MASK << shift,
                    bits,
                    irq_guard,
                );
                wrmsr(MSR_IA32_PERF_GLOBAL_OVF_CTRL, self.global_bit);
            } else {
                wrmsr(self.control_msr, bits);
                if let Some(msr) = self.overflow_msr {
                    wrmsr(msr, self.global_bit);
                }
            }
        }
    }
}

/// Clears and then sets the selected bits in a PMU control register.
///
/// # Safety
///
/// `msr` must be a readable and writable PMU control register on the current CPU.
/// The masks must change only bits owned by the caller, who must serialize access.
unsafe fn update_msr(msr: u32, clear_mask: u64, set_mask: u64, _irq_guard: &DisabledLocalIrqGuard) {
    // SAFETY: The caller guarantees register access and valid masks.
    unsafe { wrmsr(msr, (rdmsr(msr) & !clear_mask) | set_mask) };
}
