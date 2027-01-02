// SPDX-License-Identifier: MPL-2.0

//! Initialization of the CPUs.

use super::{id, local};
use crate::{
    boot::EARLY_BOOT_INFO_READY,
    bootstrap::{BootstrapStep, Condition},
    cpu::local::CPU_LOCAL_READY,
    irq::LOCAL_IRQ_ENABLED,
    mm::{frame::allocator::EARLY_FRAME_ALLOC_READY, page_table::boot_pt::BOOT_PAGE_TABLE_IN_USE},
    smp::APS_BOOTED,
};

/// The architecture-specific CPU features that OSTD relies on are enabled on the current CPU.
///
/// The features are detected as well,
/// so functions like `arch::cpu::extension::has_extensions` can be called.
///
/// On x86-64, the features include two that are easily overlooked:
/// - the no-execute bit in page table entries, without which
///   accessing a page that is mapped as non-executable causes a page fault; and
/// - the instructions that read the `gs` base, without which
///   getting the address of a [`cpu_local!`] variable causes an invalid opcode exception.
///
/// The latter is not enabled if the CPU does not support it.
/// OSTD cannot run on such a CPU and will fail with the exception.
///
/// [`cpu_local!`]: crate::cpu_local
pub(crate) const CPU_FEATURES_ENABLED: Condition = Condition::per_cpu("cpu::CPU_FEATURES_ENABLED");

/// The number of CPUs is ready, so [`num_cpus`] returns the correct result.
///
/// The CPU-local storage of each AP is also allocated.
/// So the CPU-local variables of any CPU can be accessed from the current CPU,
/// given that [`CPU_LOCAL_READY`] holds on the current CPU.
///
/// [`num_cpus`]: super::num_cpus
pub(crate) const CPU_COUNT_READY: Condition = Condition::global("cpu::CPU_COUNT_READY");

/// A step that detects and enables CPU features on the current CPU.
pub(crate) struct EnableCpuFeatures;

// SAFETY: `run_once` detects features by reading registers and the device tree.
// Once enabled, the features are never disabled.
unsafe impl BootstrapStep for EnableCpuFeatures {
    type Output = ();

    const NAME: &'static str = "cpu::EnableCpuFeatures";
    const REQUIRED_CONDS: &'static [Condition] = &[EARLY_BOOT_INFO_READY];
    const WILL_ADD_CONDS: &'static [Condition] = &[CPU_FEATURES_ENABLED];

    unsafe fn run_once(self) {
        crate::arch::enable_cpu_features();
    }
}

/// A step that initializes the CPU module (the BSP part).
pub(crate) struct InitCpuOnBsp;

// SAFETY:
// 1. `run_once` allocates early frames, which must be done with IRQs disabled,
//    and accesses them via the linear mapping in the boot page table.
//    It counts CPUs according to the ACPI tables or the device tree.
//    Like other steps before `ActivateKernelPageTable`, it can only read those
//    that the boot page table maps. Otherwise, there will be an unrecoverable fault.
//    It duplicates the CPU-local storage of the BSP,
//    which must not be used before that, and modifies the number of CPUs,
//    which must not be done after APs are booted.
// 2. The number of CPUs and the CPU-local storage remain valid after they are initialized.
unsafe impl BootstrapStep for InitCpuOnBsp {
    type Output = ();

    const NAME: &'static str = "cpu::InitCpuOnBsp";
    const REQUIRED_CONDS: &'static [Condition] = &[
        EARLY_BOOT_INFO_READY,
        EARLY_FRAME_ALLOC_READY,
        BOOT_PAGE_TABLE_IN_USE,
    ];
    const CONFLICTING_CONDS: &'static [Condition] =
        &[CPU_LOCAL_READY, APS_BOOTED, LOCAL_IRQ_ENABLED];
    const WILL_ADD_CONDS: &'static [Condition] = &[CPU_COUNT_READY, CPU_LOCAL_READY];

    unsafe fn run_once(self) {
        let num_cpus = crate::arch::boot::smp::count_processors().unwrap_or(1);

        // SAFETY:
        // 1. We're in the boot context of the BSP and APs have not yet booted
        //    because `CPU_COUNT_READY` can only be added on the BSP
        //    and `APS_BOOTED` is conflicting.
        // 2. The number of CPUs is correct.
        // 3. CPU-local storage has NOT been modified because `CPU_LOCAL_READY` is conflicting.
        unsafe { local::copy_bsp_for_ap(num_cpus as usize) };

        // For this point on, CPU-local storage on all CPUs are safe to use.

        // SAFETY:
        // 1. We're in the boot context of the BSP and APs have not yet booted (see above).
        // 2. The number of CPUs is correct.
        // 3. The CPU-local storage has just been initialized for all APs.
        unsafe { id::init_on_bsp(num_cpus) };
    }
}

/// A step that initializes the CPU module (the AP part).
pub(crate) struct InitCpuOnAp {
    cpu_id: u32,
}

impl InitCpuOnAp {
    /// Creates the step.
    ///
    /// # Safety
    ///
    /// The caller must ensure that the step will run on the AP whose CPU ID is `cpu_id`.
    pub(crate) unsafe fn new(cpu_id: u32) -> Self {
        Self { cpu_id }
    }
}

// SAFETY: `run_once` writes to the CPU-local storage of the AP,
// which is allocated by `InitCpuOnBsp` and set up by the boot code of the AP.
// It is never deallocated.
unsafe impl BootstrapStep for InitCpuOnAp {
    type Output = ();

    const NAME: &'static str = "cpu::InitCpuOnAp";

    // `APS_BOOTED` implies that we're on an AP
    // because `CPU_LOCAL_READY` already holds on the BSP when it is added.
    const REQUIRED_CONDS: &'static [Condition] = &[CPU_COUNT_READY, APS_BOOTED];
    const WILL_ADD_CONDS: &'static [Condition] = &[CPU_LOCAL_READY];

    unsafe fn run_once(self) {
        // SAFETY:
        // 1. We're in the boot context of an AP.
        // 2. The CPU ID of the AP is correct (guaranteed by the caller of `new`).
        unsafe { id::init_on_ap(self.cpu_id) };
    }
}
