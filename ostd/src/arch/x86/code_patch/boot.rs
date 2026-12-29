// SPDX-License-Identifier: MPL-2.0

//! BSP boot-phase execution path for [`crate::arch::code_patch::apply_boot_slot_patches`].

use core::{
    ptr,
    sync::atomic::{AtomicBool, Ordering},
};

use super::{PatchPhase, SlotPatch};

static BOOT_PATCH_APPLIED: AtomicBool = AtomicBool::new(false);

/// Applies validated boot-time `slot_patches` on the BSP before APs start.
///
/// # Safety
///
/// Must run once on the BSP after the writable kernel mapping and heap are active
/// and before APs start, with all modified slots unreachable from concurrent
/// interrupt, fault, NMI, or MCE paths during this call. Every entry in
/// `slot_patches` must target a valid, writable, compile-time-emitted `.text` slot
/// of length `patch.bytes.len()` whose replacement bytes are sound to execute at
/// that site.
pub(super) unsafe fn apply_boot_slot_patches(slot_patches: &[SlotPatch]) {
    assert!(
        BOOT_PATCH_APPLIED
            .compare_exchange(false, true, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok(),
        "code_patch::apply_boot_slot_patches may only be invoked once"
    );

    if slot_patches.is_empty() {
        return;
    }
    let sorted_patches = super::prepare_sorted_slot_patches(slot_patches, PatchPhase::Boot);

    let _irq_guard = crate::irq::disable_local();
    let mut nr_patched = 0usize;
    for patch in sorted_patches {
        // SAFETY: Exclusive single-CPU BSP execution and caller guarantees valid `.text` slot.
        if unsafe { super::is_slot_already_patched(patch) } {
            continue;
        }
        // SAFETY: Validated non-overlapping `.text` slot owned exclusively on the BSP.
        unsafe {
            ptr::copy_nonoverlapping(
                patch.bytes.as_ptr(),
                patch.addr as *mut u8,
                patch.bytes.len(),
            );
        }
        nr_patched += 1;
    }

    if nr_patched > 0 {
        super::serialize_local_pipeline();
        crate::debug!("patched {} boot slots", nr_patched);
    }
}
