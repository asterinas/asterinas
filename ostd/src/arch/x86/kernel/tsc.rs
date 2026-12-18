// SPDX-License-Identifier: MPL-2.0

use core::sync::atomic::{AtomicU64, Ordering};

use crate::info;

/// The frequency in Hz of the Time Stamp Counter (TSC).
pub(in crate::arch) static TSC_FREQ: AtomicU64 = AtomicU64::new(0);

pub(in crate::arch) fn init_tsc_freq() {
    use super::kvm_clock;
    use crate::arch::{cpu::cpuid, timer::pit};

    let tsc_freq = kvm_clock::determine_tsc_freq()
        .or_else(cpuid::query_tsc_freq)
        .unwrap_or_else(pit::determine_tsc_freq);
    TSC_FREQ.store(tsc_freq, Ordering::Relaxed);
    info!("TSC frequency: {:?} Hz", tsc_freq);
}
