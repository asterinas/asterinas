// SPDX-License-Identifier: MPL-2.0

//! Detects AMD core PMUs and selects counters for supported events.
//!
//! See Section 13.2 of the AMD64 Architecture Programmer's Manual, Volume 2, for PMU discovery.
//!
//! Reference: <https://www.amd.com/content/dam/amd/en/documents/processor-tech-docs/programmer-references/24593.pdf>

use x86::msr::rdmsr;

use super::{
    super::{BackendKind, Event, EventConfig, PmuCaps, PmuError, Result},
    Kind, Token,
};
use crate::irq::DisabledLocalIrqGuard;

const EXTENDED_CORE: u32 = 1 << 23;
const GLOBAL_CONTROL: u32 = 0xc000_0301;
const OVERFLOW_CONTROL: u32 = 0xc000_0302;
const COUNTER_WIDTH: u8 = 48;

/// The AMD core PMU capabilities detected on one logical CPU.
///
/// These capabilities determine the event encodings and counter register layout.
#[derive(Debug)]
pub(in crate::arch::pmu) struct Caps {
    family: u32,
    model: u32,
    count: u8,
    has_extended_core: bool,
    has_global_control: bool,
}

/// Detects AMD core PMU capabilities on the current logical CPU.
///
/// Returns [`PmuError::Unsupported`] if the required processor identification leaves are absent.
pub(super) fn probe(_irq_guard: &DisabledLocalIrqGuard) -> Result<Caps> {
    let signature = super::cpuid(1, 0).ok_or(PmuError::Unsupported)?.eax;
    let base_family = (signature >> 8) & 0xf;
    let family = base_family
        + if base_family == 0xf {
            (signature >> 20) & 0xff
        } else {
            0
        };
    let model = ((signature >> 4) & 0xf)
        | if base_family == 0xf {
            (signature >> 12) & 0xf0
        } else {
            0
        };
    let ext = super::cpuid(0x8000_0001, 0).ok_or(PmuError::Unsupported)?;
    let has_extended_core = ext.ecx & EXTENDED_CORE != 0;
    let v2 = super::cpuid(0x8000_0022, 0).filter(|leaf| leaf.eax & 1 != 0);
    let has_global_control = v2.is_some();
    let count = v2.map_or(if has_extended_core { 6 } else { 4 }, |leaf| {
        (leaf.ebx & 0xf) as u8
    });
    let has_extended_core = has_extended_core || has_global_control;
    Ok(Caps {
        family,
        model,
        count,
        has_extended_core,
        has_global_control,
    })
}

impl Caps {
    /// Summarizes the detected AMD counters and the events this backend can configure.
    ///
    /// A CPU with an unrecognized family or model can report an inventory without supporting events.
    pub(super) fn summary(&self) -> PmuCaps {
        let supported = self.supports_events();
        PmuCaps {
            backend: BackendKind::AmdCore,
            counters: usize::from(self.count),
            width_bits: if self.count != 0 { COUNTER_WIDTH } else { 0 },
            supports_cycles: supported,
            supports_instructions: supported,
        }
    }

    /// Selects an idle AMD core counter and builds its register configuration.
    ///
    /// Use the current CPU's capabilities and exclude the counters in `used`.
    ///
    /// Returns [`PmuError::UnsupportedEvent`] if the CPU lacks core counters or a known event map.
    /// Returns [`PmuError::NoCounter`] if all eligible counters are busy.
    pub(super) fn allocate(
        &self,
        config: EventConfig,
        used: u64,
        _irq_guard: &DisabledLocalIrqGuard,
    ) -> Result<Token> {
        let (encoding, allowed) = self.event_encoding(config.event())?;
        for index in 0..u32::from(self.count) {
            if allowed & !used & (1 << index) == 0 {
                continue;
            }
            let (control_msr, counter_msr) = if self.has_extended_core {
                (0xc001_0200 + index * 2, 0xc001_0201 + index * 2)
            } else {
                (0xc001_0000 + index, 0xc001_0004 + index)
            };
            // SAFETY: The current CPU advertises this counter and its register layout.
            if unsafe { rdmsr(control_msr) } != 0 {
                continue;
            }
            return Ok(Token {
                kind: Kind::AmdCore,
                index,
                width_bits: COUNTER_WIDTH,
                control_msr,
                counter_msr,
                global_msr: self.has_global_control.then_some(GLOBAL_CONTROL),
                global_bit: 1 << index,
                saved_gate: 0,
                config_bits: encoding
                    | (u64::from(config.is_user_counted()) << 16)
                    | (u64::from(config.is_kernel_counted()) << 17),
                overflow_msr: self.has_global_control.then_some(OVERFLOW_CONTROL),
            });
        }
        Err(PmuError::NoCounter)
    }

    /// Reports whether this CPU can count cycles and retired instructions.
    fn supports_events(&self) -> bool {
        // AMD OSRR 56255 and the Zen core event maps in Linux
        // arch/x86/events/amd/core.c define 76h/C0h on Zen families.
        // Neither event has a core-PMC index restriction in these profiles.
        // Unknown profiles still expose their resource inventory, but do not
        // inherit event semantics from a different family/model.
        self.count != 0 && matches!((self.family, self.model), (0x17 | 0x19 | 0x1a, 0x00..=0xff))
    }

    /// Returns the event encoding and a mask of eligible core counter indices.
    ///
    /// Each set bit in the mask represents a counter index that can count the event.
    /// See Section 2.1.11.3 of the register reference for AMD Family 17h models 00h-2Fh.
    ///
    /// Reference: <https://www.amd.com/content/dam/amd/en/documents/processor-tech-docs/programmer-references/56255_OSRR.pdf>
    fn event_encoding(&self, event: Event) -> Result<(u64, u64)> {
        if !self.supports_events() {
            return Err(PmuError::UnsupportedEvent);
        }
        let code = match event {
            Event::CpuCycles => 0x76,
            Event::Instructions => 0xc0,
        };
        Ok((code, (1u64 << self.count) - 1))
    }
}
