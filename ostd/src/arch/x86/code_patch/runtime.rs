// SPDX-License-Identifier: MPL-2.0

//! Serialized runtime 5-byte patching via IPI stop-all-other-CPUs rendezvous and `CPUID`.

use alloc::vec::Vec;
use core::{
    ptr,
    sync::atomic::{self, AtomicBool, AtomicUsize, Ordering},
};

use super::{PatchPhase, SlotPatch};
use crate::{
    code_patch::PatchWriterGuard,
    cpu::{CpuSet, PinCurrentCpu},
    irq, smp, task,
};

static PARKED_CPUS: AtomicUsize = AtomicUsize::new(0);
static RELEASE_CPUS: AtomicBool = AtomicBool::new(true);

/// Applies runtime 5-byte control `slot_patches` across all online CPUs via IPI rendezvous.
///
/// Sorts and coalesces identical slot addresses in slice order (last write wins),
/// skips idempotent slots, parks all other CPUs via IPI, writes the updated 5-byte
/// instructions, and serializes every CPU's fetch/decode pipeline via `CPUID`.
/// Returns the number of slots whose live bytes actually changed.
///
/// # Safety
///
/// Every entry in `slot_patches` must target a valid, writable, compile-time-emitted
/// 5-byte control slot in `.text` outside trap entry, IPI dispatch, and this runtime
/// patcher, and its payload bytes must be sound to execute at that slot.
#[inline(never)]
pub(super) unsafe fn apply_runtime_slot_patches(
    slot_patches: &[SlotPatch],
    _writer: &PatchWriterGuard,
) -> usize {
    if slot_patches.is_empty() {
        return 0;
    }
    let sorted_patches = super::prepare_sorted_slot_patches(slot_patches, PatchPhase::Runtime);

    let mut active_patches = Vec::with_capacity(sorted_patches.len());
    for patch in sorted_patches {
        let bytes: [u8; super::CONTROL_SLOT_LEN] = patch
            .bytes
            .as_slice()
            .try_into()
            .expect("runtime control slot must be 5 bytes");
        // SAFETY: `_writer` serializes writers and caller guarantees valid 5-byte `.text` slot.
        if !unsafe { super::is_slot_already_patched(patch) } {
            active_patches.push((patch.addr, bytes));
        }
    }

    if active_patches.is_empty() {
        return 0;
    }

    #[cfg(ktest)]
    super::test::on_before_park_cpus();

    // SAFETY: Caller holds `_writer` (validating sleepable task context and writer
    // serialization) and upholds slot validity and exclusion from trap/IPI/patcher paths,
    // while `prepare_sorted_slot_patches` verified non-overlapping 5-byte ranges.
    unsafe { write_with_ipi_rendezvous(&active_patches) };
    active_patches.len()
}

/// Parks all other online CPUs via IPI, writes `active_patches`, and serializes every pipeline.
///
/// # Safety
///
/// Caller must hold `PatchWriterGuard` in a sleepable task context with local IRQs enabled,
/// and every entry in `active_patches` must target a non-overlapping 5-byte control slot
/// in `.text` outside trap entry, IPI dispatch, and this runtime patcher.
#[inline(never)]
unsafe fn write_with_ipi_rendezvous(active_patches: &[(usize, [u8; super::CONTROL_SLOT_LEN])]) {
    // Pin to the current CPU while keeping local IRQs enabled so incoming IPIs
    // from remote CPUs can still be serviced while waiting for them to park.
    let preempt_guard = task::disable_preempt();
    let this_cpu = preempt_guard.current_cpu();
    let mut other_cpus = CpuSet::new_full();
    other_cpus.remove(this_cpu);
    let expected_parked = other_cpus.count();

    let parked_state = if expected_parked > 0 {
        let release_guard = ReleaseCpusGuard::new();
        let pending = smp::inter_processor_call(&other_cpus, park_cpu_for_patch);
        while PARKED_CPUS.load(Ordering::Acquire) < expected_parked {
            core::hint::spin_loop();
        }
        Some((release_guard, pending))
    } else {
        None
    };

    // All other CPUs are now parked in `park_cpu_for_patch` with IRQs disabled
    // at instruction boundaries (cannot lie mid-slot for 5-byte instructions).
    {
        let _irq_guard = irq::disable_local();
        for &(addr, bytes) in active_patches {
            // SAFETY: All other CPUs are parked in `park_cpu_for_patch` and
            // local IRQs are disabled on this CPU.
            unsafe {
                ptr::copy_nonoverlapping(bytes.as_ptr(), addr as *mut u8, super::CONTROL_SLOT_LEN);
            }
        }
        super::serialize_local_pipeline();
    }

    if let Some((release_guard, pending)) = parked_state {
        drop(release_guard);
        // Wait for the remote queues to drain. Each park callback executes
        // `CPUID` before returning to the queue handler.
        pending.wait();
    }
}

/// Parks a remote CPU in an IPI callback until patching completes.
#[inline(never)]
fn park_cpu_for_patch() {
    PARKED_CPUS.fetch_add(1, Ordering::AcqRel);
    while !RELEASE_CPUS.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
    super::serialize_local_pipeline();
    #[cfg(ktest)]
    super::test::record_remote_park();
}

struct ReleaseCpusGuard;

impl ReleaseCpusGuard {
    fn new() -> Self {
        PARKED_CPUS.store(0, Ordering::Release);
        RELEASE_CPUS.store(false, Ordering::Release);
        atomic::fence(Ordering::SeqCst);
        Self
    }
}

impl Drop for ReleaseCpusGuard {
    fn drop(&mut self) {
        RELEASE_CPUS.store(true, Ordering::Release);
    }
}

#[cfg(ktest)]
pub(super) fn is_quiescent_for_test() -> bool {
    crate::cpu::num_cpus() <= 1 || RELEASE_CPUS.load(Ordering::Acquire)
}
