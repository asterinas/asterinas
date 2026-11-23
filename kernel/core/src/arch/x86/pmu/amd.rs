// SPDX-License-Identifier: MPL-2.0

//! Maps thread events to AMD core counters.

use super::Event;

/// Returns the event-select code shared by the supported Zen families.
///
/// Reference: <https://www.amd.com/content/dam/amd/en/documents/processor-tech-docs/programmer-references/56255_OSRR.pdf>
pub(super) fn event_encoding(event: Event) -> u8 {
    match event {
        Event::CpuCycles => 0x76,
        Event::Instructions => 0xc0,
    }
}
