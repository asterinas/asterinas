// SPDX-License-Identifier: MPL-2.0

//! Selects hardware counters for x86 thread events.
//!
//! OSTD discovers the register layout. The kernel maps each event to a fixed
//! counter or a set of programmable counters and tries the fixed one first.

mod amd;
mod intel;

use ostd::{
    arch::pmu::{Counter, CounterConfig, Pmu, Privilege},
    irq::DisabledLocalIrqGuard,
};

use crate::{events::perf::config::Event, prelude::*};

/// Reports whether the PMU can count the event, irrespective of current use.
pub(crate) fn supports(pmu: &Pmu, event: Event) -> bool {
    let (fixed, programmable, _) = candidates(pmu, event);
    fixed.is_some() || programmable != 0
}

/// Reserves a stopped counter and returns it with its width in bits.
///
/// Returns `EOPNOTSUPP` for an unavailable event or `EBUSY` if all candidates are occupied.
pub(crate) fn configure(
    pmu: &Pmu,
    event: Event,
    privilege: Privilege,
    irq_guard: &DisabledLocalIrqGuard,
) -> Result<(Counter, u8)> {
    let (fixed, mut programmable, code) = candidates(pmu, event);
    if fixed.is_none() && programmable == 0 {
        return Err(errno!(EOPNOTSUPP));
    }

    if let Some(index) = fixed
        && let Some(counter) = pmu.configure(CounterConfig::Fixed(index), privilege, irq_guard)?
    {
        return Ok((counter, pmu.fixed_width()));
    }

    // Intel PMU v6 can enumerate a sparse set of programmable counters.
    while programmable != 0 {
        let index = programmable.trailing_zeros();
        let config = CounterConfig::Programmable { index, code };
        if let Some(counter) = pmu.configure(config, privilege, irq_guard)? {
            return Ok((counter, pmu.programmable_width()));
        }
        programmable &= programmable - 1;
    }
    Err(errno!(EBUSY))
}

/// Returns the fixed index, programmable counter bitmap and event-select code.
fn candidates(pmu: &Pmu, event: Event) -> (Option<u32>, u32, u8) {
    match pmu.intel_event_mask() {
        Some(events) => intel::candidates(pmu, events, event),
        None => (None, pmu.programmable_mask(), amd::event_encoding(event)),
    }
}
