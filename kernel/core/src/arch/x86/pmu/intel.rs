// SPDX-License-Identifier: MPL-2.0

//! Maps thread events to Intel architectural counters.

use super::{EventEncoding, PmuInfo};

/// Returns the architectural encodings available on this Intel PMU.
///
/// The event bitmap applies only to programmable counters. A fixed counter
/// can still count an event whose bit is clear. See Intel SDM volume 3B, section 22.2.
///
/// Reference: <https://cdrdv2-public.intel.com/874250/253669-090-sdm-vol-3b.pdf>
pub(super) fn info(events: u32) -> PmuInfo {
    PmuInfo {
        cpu_cycles: EventEncoding {
            fixed_index: Some(1),
            programmable_code: (events & 1 != 0).then_some(0x3c),
        },
        instructions: EventEncoding {
            fixed_index: Some(0),
            programmable_code: (events & (1 << 1) != 0).then_some(0xc0),
        },
    }
}
