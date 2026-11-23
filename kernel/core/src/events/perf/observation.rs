// SPDX-License-Identifier: MPL-2.0

//! Validation and accumulation of modular hardware counter observations.

// A platform assumption, not an architectural limit: supported systems must
// retire fewer than 1024 instructions/cycles per nanosecond. In particular,
// instructions can retire several times faster than the clock frequency.
const MAX_INCREMENTS_PER_NS: u128 = 1024;

/// Checks that the counter cannot advance by a full wrap between observations.
pub(super) fn interval_is_safe(width_bits: u8, last_ns: u64, now_ns: u64) -> bool {
    if !(32..=64).contains(&width_bits) {
        return false;
    }
    let max_gap_ns = (1u128 << width_bits) / MAX_INCREMENTS_PER_NS;
    now_ns
        .checked_sub(last_ns)
        .is_some_and(|gap| u128::from(gap) < max_gap_ns)
}

/// Adds the modular difference of two validated observations to `total`.
///
/// The observation interval and counter width must satisfy [`interval_is_safe`].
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
    fn full_wrap_deadline_and_clock_regression_fail_closed() {
        let deadline = (1u64 << 32) / 1024;
        assert!(interval_is_safe(32, 10, 10 + deadline - 1));
        assert!(!interval_is_safe(32, 10, 10 + deadline));
        assert!(!interval_is_safe(32, 10, 9));
    }

    #[ktest]
    fn sixty_four_bit_width_and_invalid_metadata() {
        assert!(interval_is_safe(64, 0, 1_000_000_000));
        for width in [0, 31, 65, 255] {
            assert!(!interval_is_safe(width, 0, 0));
        }
    }
}
