// SPDX-License-Identifier: MPL-2.0

use core::sync::atomic::{AtomicU64, Ordering};

use crate::info;

/// The frequency in Hz of the Time Stamp Counter (TSC).
pub(in crate::arch) static TSC_FREQ: AtomicU64 = AtomicU64::new(0);

pub(in crate::arch) fn init_tsc_freq() {
    use super::kvm_clock::determine_tsc_freq as determine_tsc_freq_via_kvmclock;
    use crate::arch::{
        cpu::cpuid::query_tsc_freq as determine_tsc_freq_via_cpuid,
        timer::pit::determine_tsc_freq as determine_tsc_freq_via_pit,
    };

    let tsc_freq = determine_tsc_freq_via_kvmclock()
        .or_else(determine_tsc_freq_via_cpuid)
        .unwrap_or_else(determine_tsc_freq_via_pit);
    TSC_FREQ.store(tsc_freq, Ordering::Relaxed);
    info!("TSC frequency: {:?} Hz", tsc_freq);
}
