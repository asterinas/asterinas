// SPDX-License-Identifier: MPL-2.0

//! Selects hardware counters for x86 thread events.
//!
//! OSTD discovers the register layout. The kernel maps each event to a fixed
//! counter or a set of programmable counters and tries the fixed one first.

mod amd;
mod intel;

use core::iter;

use ostd::{
    arch::pmu::{Counter, CounterConfig, PmuRegisters, Privilege},
    irq::DisabledLocalIrqGuard,
};

use crate::{
    events::perf::config::{CountingScope, Event, EventConfig},
    prelude::*,
};

/// The counters and event encodings of one logical CPU.
pub(crate) struct Pmu {
    registers: PmuRegisters,
    info: PmuInfo,
}

impl Pmu {
    /// Discovers the current CPU's PMU and selects its event encodings once.
    pub(crate) fn probe(irq_guard: &DisabledLocalIrqGuard) -> Option<Self> {
        let registers = PmuRegisters::probe(irq_guard)?;
        let info = match registers.intel_event_mask() {
            Some(events) => intel::info(events),
            None => amd::info(),
        };
        Some(Self { registers, info })
    }

    /// Returns the number of hardware counters, including those in use.
    pub(crate) fn num_counters(&self) -> usize {
        self.registers.num_counters()
    }

    /// Reports whether any counter implements the event, regardless of current use.
    pub(crate) fn supports(&self, event: Event) -> bool {
        self.candidates(event).next().is_some()
    }

    /// Reserves a stopped counter on this CPU and returns its width in bits.
    ///
    /// Returns `EOPNOTSUPP` if the event is unavailable or `EBUSY` if every candidate is busy.
    pub(crate) fn configure(
        &self,
        config: EventConfig,
        irq_guard: &DisabledLocalIrqGuard,
    ) -> Result<(Counter, u8)> {
        let privilege = match config.scope() {
            CountingScope::User => Privilege::User,
            CountingScope::Kernel => Privilege::Os,
            CountingScope::UserAndKernel => Privilege::Both,
        };
        let mut candidates = self.candidates(config.event()).peekable();
        if candidates.peek().is_none() {
            return Err(errno!(EOPNOTSUPP));
        }
        for candidate in candidates {
            if let Some(counter) = self.registers.configure(candidate, privilege, irq_guard)? {
                let width = match candidate {
                    CounterConfig::Fixed(_) => self.registers.fixed_width(),
                    CounterConfig::Programmable { .. } => self.registers.programmable_width(),
                };
                return Ok((counter, width));
            }
        }
        Err(errno!(EBUSY))
    }

    fn candidates(&self, event: Event) -> impl Iterator<Item = CounterConfig> {
        let encoding = match event {
            Event::CpuCycles => self.info.cpu_cycles,
            Event::Instructions => self.info.instructions,
        };
        encoding.candidates(
            self.registers.fixed_mask(),
            self.registers.programmable_mask(),
        )
    }
}

/// Vendor-specific encodings for the events supported by the kernel.
struct PmuInfo {
    cpu_cycles: EventEncoding,
    instructions: EventEncoding,
}

/// A fixed counter and a programmable selector can implement the same event independently.
#[derive(Clone, Copy)]
struct EventEncoding {
    fixed_index: Option<u32>,
    programmable_code: Option<u8>,
}

impl EventEncoding {
    /// Prefers a fixed counter so programmable counters remain available for other events.
    fn candidates(
        self,
        fixed_mask: u32,
        mut programmable_mask: u32,
    ) -> impl Iterator<Item = CounterConfig> {
        let fixed = self
            .fixed_index
            .filter(|index| fixed_mask & (1 << index) != 0)
            .map(CounterConfig::Fixed);

        // PMU v6 can report a sparse set of programmable counters.
        let programmable = iter::from_fn(move || {
            let code = self.programmable_code?;
            if programmable_mask == 0 {
                return None;
            }
            let index = programmable_mask.trailing_zeros();
            programmable_mask &= programmable_mask - 1;
            Some(CounterConfig::Programmable { index, code })
        });
        fixed.into_iter().chain(programmable)
    }
}
