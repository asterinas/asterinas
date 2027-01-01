// SPDX-License-Identifier: MPL-2.0

//! Maps thread events to AMD core counters.

use super::{EventEncoding, PmuInfo};

/// Returns the programmable event encodings shared by the supported Zen families.
///
/// Reference: <https://www.amd.com/content/dam/amd/en/documents/processor-tech-docs/programmer-references/56255_OSRR.pdf>
pub(super) fn info() -> PmuInfo {
    PmuInfo {
        cpu_cycles: EventEncoding {
            fixed_index: None,
            programmable_code: Some(0x76),
        },
        instructions: EventEncoding {
            fixed_index: None,
            programmable_code: Some(0xc0),
        },
    }
}
