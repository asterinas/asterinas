// SPDX-License-Identifier: MPL-2.0

//! Validation and accumulation of modular hardware counter observations.

// A platform assumption, not an architectural limit: supported systems must
// retire fewer than 1024 instructions/cycles per nanosecond. In particular,
// instructions can retire several times faster than the clock frequency.
const MAX_INCREMENTS_PER_NS: u128 = 1024;

/// Reports whether the counter width is supported for interval accounting.
pub(super) fn supports_width(width_bits: u8) -> bool {
    (32..=64).contains(&width_bits)
}

/// Schedules a sample halfway to the earliest possible full wrap.
///
/// This leaves half a wrap for timer delays. Reads and resets move the deadline
/// forward because they also observe the counter. A delayed sample still has to
/// pass [`interval_is_safe`].
pub(super) fn next_sample_ns(width_bits: u8, last_ns: u64) -> u64 {
    last_ns.saturating_add(wrap_interval_ns(width_bits) / 2)
}

fn wrap_interval_ns(width_bits: u8) -> u64 {
    ((1u128 << width_bits) / MAX_INCREMENTS_PER_NS) as u64
}

/// Returns whether the counter can be sampled without missing a full cycle.
///
/// The comparison uses the counter's bit width and a conservative upper bound on its increment rate.
/// Returns false for a width outside 32 to 64 bits, a backward timestamp,
/// or an interval that could contain at least one full cycle.
pub(super) fn interval_is_safe(width_bits: u8, last_ns: u64, now_ns: u64) -> bool {
    if !supports_width(width_bits) {
        return false;
    }
    now_ns
        .checked_sub(last_ns)
        .is_some_and(|gap| gap < wrap_interval_ns(width_bits))
}

/// Adds the increment between two raw hardware observations to `total`.
///
/// The difference wraps at the hardware counter's bit width.
/// The width and interval must satisfy [`interval_is_safe`].
/// Returns `None` if the software total overflows.
pub(super) fn accumulate(total: u64, last_raw: u64, raw: u64, width_bits: u8) -> Option<u64> {
    let mask = u64::MAX >> (u64::BITS - u32::from(width_bits));
    // Mask the difference to the hardware width so one wrap is handled exactly.
    total.checked_add(raw.wrapping_sub(last_raw) & mask)
}

#[cfg(ktest)]
mod tests {
    use ostd::prelude::ktest;

    use super::*;

    #[ktest]
    fn accumulation_handles_counter_wrap_and_reports_software_overflow() {
        assert_eq!(accumulate(5, u64::from(u32::MAX) - 2, 2, 32), Some(10));
        assert_eq!(accumulate(5, u64::MAX - 2, 2, 64), Some(10));
        assert_eq!(accumulate(u64::MAX, 1, 2, 64), None);
    }

    #[ktest]
    fn rejects_invalid_widths_full_wrap_intervals_and_clock_regressions() {
        let deadline = (1u64 << 32) / 1024;
        assert_eq!(next_sample_ns(32, 10), 10 + deadline / 2);
        assert_eq!(next_sample_ns(48, 80), 80 + (1 << 37));
        assert_eq!(next_sample_ns(64, u64::MAX - 1), u64::MAX);
        assert!(!interval_is_safe(31, 10, 10));
        assert!(interval_is_safe(64, 10, 10));
        assert!(!interval_is_safe(65, 10, 10));
        assert!(interval_is_safe(32, 10, 10 + deadline - 1));
        assert!(!interval_is_safe(32, 10, 10 + deadline));
        assert!(!interval_is_safe(32, 10, 9));
    }
}
