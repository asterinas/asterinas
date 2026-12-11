// SPDX-License-Identifier: MPL-2.0

//! Detects Intel architectural PMUs and selects counters for supported events.
//!
//! Supports counting cycles and retired instructions on architectural PMU versions 1 through 6.
//! See Sections 22.2, 22.10, and 22.11 of the
//! Intel 64 and IA-32 Architectures Software Developer's Manual, Volume 3B.
//!
//! Reference: <https://cdrdv2-public.intel.com/874250/253669-090-sdm-vol-3b.pdf>

use alloc::vec::Vec;
use core::arch::x86_64::CpuidResult;

use x86::msr::rdmsr;

use super::{
    super::{BackendKind, Event, EventConfig, PmuCaps, PmuError, Result},
    INTEL_FIXED_CTRL_MASK, INTEL_FIXED_CTRL_STRIDE, Kind, Token,
};
use crate::irq::DisabledLocalIrqGuard;

const FIXED_CONTROL: u32 = 0x38d;
const GLOBAL_CONTROL: u32 = 0x38f;
const OVERFLOW_CONTROL: u32 = 0x390;
const FIXED_BASE: u32 = 0x309;
const EVENT_SELECT_BASE: u32 = 0x186;
const PMC_BASE: u32 = 0xc1;
const V6_GP_BASE: u32 = 0x1900;
const V6_FIXED_BASE: u32 = 0x1980;
const V6_COUNTER_STRIDE: u32 = 4;
const ARCH_PERFMON_EXT: u32 = 1 << 8;
const MAX_FIXED_COUNTERS: u32 = u64::BITS / INTEL_FIXED_CTRL_STRIDE;

/// The Intel architectural PMU capabilities detected on one logical CPU.
///
/// The counter masks describe which fixed and general-purpose counters were enumerated.
/// The PMU version and extended capabilities determine the register layout used for allocation.
#[derive(Debug)]
pub(in crate::arch::pmu) struct Caps {
    version: u8,
    gp_mask: u32,
    gp_width: u8,
    fixed_mask: u32,
    fixed_width: u8,
    event_mask: u32,
    extended: ExtendedCaps,
}

/// Detects architectural PMU capabilities on the current logical CPU.
///
/// Per-CPU masks from CPUID leaf `0x23` take precedence over the common
/// capabilities from leaf `0x0a` when available.
///
/// Returns [`PmuError::Unsupported`] when the base leaf or PMU version is unsupported.
/// Invalid counter widths, out-of-range counters, or missing advertised leaves
/// return [`PmuError::HardwareFault`].
/// Failure to allocate the extended capability snapshot returns [`PmuError::NoCounter`].
pub(super) fn probe(irq_guard: &DisabledLocalIrqGuard) -> Result<Caps> {
    let leaf = super::cpuid(0xa, 0).ok_or(PmuError::Unsupported)?;
    let version = leaf.eax as u8;
    if !(1..=6).contains(&version) {
        return Err(PmuError::Unsupported);
    }
    let gp_width = (leaf.eax >> 16) as u8;
    let event_length = (leaf.eax >> 24).min(32);
    let mut event_mask = !leaf.ebx & low_mask(event_length);
    let (mut fixed_mask, fixed_width) = if version >= 2 {
        // Version 5 adds individually enumerated fixed counters.
        (
            low_mask(leaf.edx & 0x1f) | if version >= 5 { leaf.ecx } else { 0 },
            ((leaf.edx >> 5) & 0xff) as u8,
        )
    } else {
        (0, 0)
    };
    let extended = if version == 6 {
        ExtendedCaps::probe(irq_guard)?
    } else {
        ExtendedCaps { leaves: Vec::new() }
    };
    let gp_mask = if let Some(counters) = extended.subleaf(1) {
        fixed_mask = counters.ebx;
        counters.eax
    } else {
        let gp_count = (leaf.eax >> 8) & 0xff;
        if gp_count > u32::BITS {
            return Err(PmuError::HardwareFault);
        }
        low_mask(gp_count)
    };
    if let Some(events) = extended.subleaf(3) {
        // Unlike leaf 0AH EBX, a set bit here means the event is supported.
        event_mask = events.eax;
    }
    if fixed_mask & !low_mask(MAX_FIXED_COUNTERS) != 0
        || (gp_mask != 0 && !(1..=64).contains(&gp_width))
        || (fixed_mask != 0 && !(1..=64).contains(&fixed_width))
    {
        return Err(PmuError::HardwareFault);
    }
    Ok(Caps {
        version,
        gp_mask,
        gp_width,
        fixed_mask,
        fixed_width,
        event_mask,
        extended,
    })
}

impl Caps {
    /// Summarizes the detected counter inventory and supported events.
    pub(super) fn summary(&self) -> PmuCaps {
        PmuCaps {
            backend: BackendKind::IntelArchitectural,
            counters: (self.gp_mask.count_ones() + self.fixed_mask.count_ones()) as usize,
            width_bits: match (self.gp_mask != 0, self.fixed_mask != 0) {
                (true, true) => self.gp_width.min(self.fixed_width),
                (true, false) => self.gp_width,
                (false, true) => self.fixed_width,
                _ => 0,
            },
            supports_cycles: self.supports_event(Event::CpuCycles),
            supports_instructions: self.supports_event(Event::Instructions),
        }
    }

    /// Selects an idle Intel counter and builds its register configuration.
    ///
    /// Prefers the event's fixed counter and falls back to a general-purpose counter when possible.
    /// Use the current CPU's capabilities and exclude the counters in `used`.
    ///
    /// Returns [`PmuError::UnsupportedEvent`] if the PMU has no mapping for the event,
    /// or [`PmuError::NoCounter`] if all compatible counters are unavailable.
    pub(super) fn allocate(
        &self,
        config: EventConfig,
        used: u64,
        irq_guard: &DisabledLocalIrqGuard,
    ) -> Result<Token> {
        let (fixed, event_bit, event_code) = event_encoding(config.event());
        // Subleaf 1 enumerates the extended counters with 19xxH register aliases.
        let use_aliases = self.extended.subleaf(1).is_some();
        let fixed_counter_msr = if use_aliases {
            V6_FIXED_BASE + V6_COUNTER_STRIDE * fixed
        } else {
            FIXED_BASE + fixed
        };
        let has_fixed = self.fixed_mask & (1 << fixed) != 0;
        let fixed_bit = 1 << (32 + fixed);
        if has_fixed && used & fixed_bit == 0 {
            let shift = fixed * INTEL_FIXED_CTRL_STRIDE;
            // SAFETY: The current CPU enumerates this fixed counter.
            if unsafe { rdmsr(FIXED_CONTROL) } & (INTEL_FIXED_CTRL_MASK << shift) == 0
                && self
                    .extended
                    .is_counter_idle(fixed, Kind::IntelFixed, irq_guard)
            {
                return Ok(Token {
                    kind: Kind::IntelFixed,
                    index: fixed,
                    width_bits: self.fixed_width,
                    control_msr: FIXED_CONTROL,
                    counter_msr: fixed_counter_msr,
                    global_msr: Some(GLOBAL_CONTROL),
                    global_bit: fixed_bit,
                    saved_gate: 0,
                    config_bits: (u64::from(config.is_kernel_counted())
                        | (u64::from(config.is_user_counted()) << 1))
                        << shift,
                    overflow_msr: Some(OVERFLOW_CONTROL),
                });
            }
        }
        if self.event_mask & (1 << event_bit) == 0 || self.gp_mask == 0 {
            return Err(if has_fixed {
                PmuError::NoCounter
            } else {
                PmuError::UnsupportedEvent
            });
        }
        // Iterate the actual bitmap: V6 counters need not have contiguous indices.
        for index in 0..u32::BITS {
            if self.gp_mask & (1 << index) == 0 || used & (1 << index) != 0 {
                continue;
            }
            let (counter_msr, control_msr) = if use_aliases {
                let base = V6_GP_BASE + V6_COUNTER_STRIDE * index;
                (base, base + 1)
            } else {
                (PMC_BASE + index, EVENT_SELECT_BASE + index)
            };
            // SAFETY: The current CPU enumerates this general-purpose counter and its layout.
            if unsafe { rdmsr(control_msr) } != 0
                || !self
                    .extended
                    .is_counter_idle(index, Kind::IntelGeneral, irq_guard)
            {
                continue;
            }
            return Ok(Token {
                kind: Kind::IntelGeneral,
                index,
                width_bits: self.gp_width,
                control_msr,
                counter_msr,
                global_msr: (self.version >= 2).then_some(GLOBAL_CONTROL),
                global_bit: 1 << index,
                saved_gate: 0,
                config_bits: event_code
                    | (u64::from(config.is_user_counted()) << 16)
                    | (u64::from(config.is_kernel_counted()) << 17),
                overflow_msr: (self.version >= 2).then_some(OVERFLOW_CONTROL),
            });
        }
        Err(PmuError::NoCounter)
    }

    /// Reports whether an event maps to a detected fixed or general-purpose counter.
    fn supports_event(&self, event: Event) -> bool {
        let (fixed, event_bit, _) = event_encoding(event);
        self.fixed_mask & (1 << fixed) != 0
            || self.gp_mask != 0 && self.event_mask & (1 << event_bit) != 0
    }
}

/// Returns the fixed-counter index, availability bit index, and programmable event encoding.
fn event_encoding(event: Event) -> (u32, u32, u64) {
    match event {
        Event::CpuCycles => (1, 0, 0x3c),
        Event::Instructions => (0, 1, 0xc0),
    }
}

/// Cached CPUID leaf `0x23` subleaves for one logical CPU.
///
/// The allocator uses these capabilities to choose a register layout and check counter ownership.
#[derive(Debug)]
struct ExtendedCaps {
    leaves: Vec<(u32, CpuidResult)>,
}

impl ExtendedCaps {
    /// Reads the advertised CPUID leaf `0x23` subleaves on the current CPU.
    ///
    /// Returns an empty snapshot when the CPU lacks architectural PMU extensions.
    /// Returns [`PmuError::HardwareFault`] if an advertised leaf is missing
    /// or [`PmuError::NoCounter`] if the snapshot cannot be allocated.
    fn probe(_irq_guard: &DisabledLocalIrqGuard) -> Result<Self> {
        let mut caps = Self { leaves: Vec::new() };
        let has_extended = super::cpuid(7, 0).is_some_and(|leaf| leaf.eax >= 1)
            && super::cpuid(7, 1).is_some_and(|leaf| leaf.eax & ARCH_PERFMON_EXT != 0);
        if !has_extended {
            return Ok(caps);
        }
        let root = super::cpuid(0x23, 0).ok_or(PmuError::HardwareFault)?;
        let supported = root.eax;
        // The root is always saved, even if its own bit is absent.
        caps.leaves
            .try_reserve_exact(1 + (supported >> 1).count_ones() as usize)
            .map_err(|_| PmuError::NoCounter)?;
        caps.leaves.push((0, root));
        for index in 1..32 {
            if supported & (1 << index) != 0 {
                let leaf = super::cpuid(0x23, index).ok_or(PmuError::HardwareFault)?;
                caps.leaves.push((index, leaf));
            }
        }
        Ok(caps)
    }

    fn subleaf(&self, index: u32) -> Option<&CpuidResult> {
        self.leaves
            .iter()
            .find(|(id, _)| *id == index)
            .map(|(_, leaf)| leaf)
    }

    /// Checks whether the advertised optional controls are clear for this counter.
    ///
    /// Use this on the CPU whose capabilities were cached.
    /// Auto Counter Reload (ACR) and Processor Event-Based Sampling (PEBS)
    /// can occupy a counter independently of its base event controls.
    fn is_counter_idle(&self, index: u32, kind: Kind, _irq_guard: &DisabledLocalIrqGuard) -> bool {
        let is_fixed = kind == Kind::IntelFixed;
        let counter_msr =
            if is_fixed { V6_FIXED_BASE } else { V6_GP_BASE } + V6_COUNTER_STRIDE * index;
        let acr = self.subleaf(2).is_some_and(|leaf| {
            let mask = if is_fixed { leaf.ebx } else { leaf.eax };
            mask & (1 << index) != 0
        });
        let pebs = self.subleaf(5).is_some_and(|leaf| {
            let mask = if is_fixed { leaf.ecx } else { leaf.eax };
            mask & (1 << index) != 0
        });
        // SAFETY: These optional registers are accessed only when the current CPU
        // enumerates them for this counter. Nonzero values mean it is already in use.
        unsafe {
            (!acr || rdmsr(counter_msr + 2) == 0) && (!(acr || pebs) || rdmsr(counter_msr + 3) == 0)
        }
    }
}

/// Returns a mask with the requested number of low bits set, up to 32 bits.
fn low_mask(bits: u32) -> u32 {
    if bits >= 32 {
        u32::MAX
    } else {
        (1 << bits) - 1
    }
}
