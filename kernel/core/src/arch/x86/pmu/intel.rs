// SPDX-License-Identifier: MPL-2.0

//! Maps thread events to Intel architectural counters.

use ostd::arch::pmu::Pmu;

use super::Event;

/// Selects the fixed index and programmable counters that can count this event.
///
/// A fixed counter can exist even when the architectural event bitmap excludes
/// the corresponding programmable event. See Intel SDM volume 3B, section 22.2.
///
/// Reference: <https://cdrdv2-public.intel.com/874250/253669-090-sdm-vol-3b.pdf>
pub(super) fn candidates(pmu: &Pmu, events: u32, event: Event) -> (Option<u32>, u32, u8) {
    let (index, event_bit, code) = match event {
        Event::CpuCycles => (1, 0, 0x3c),
        Event::Instructions => (0, 1, 0xc0),
    };
    let fixed = (pmu.fixed_mask() & (1 << index) != 0).then_some(index);
    let programmable = if events & (1 << event_bit) != 0 {
        pmu.programmable_mask()
    } else {
        0
    };
    (fixed, programmable, code)
}
