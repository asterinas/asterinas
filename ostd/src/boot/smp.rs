// SPDX-License-Identifier: MPL-2.0

//! Symmetric multiprocessing (SMP) boot support.

use alloc::{boxed::Box, collections::btree_map::BTreeMap, vec::Vec};

use spin::Once;

use crate::{
    arch::irq::HwCpuId,
    boot::init::{self, AP_INHERITED_CONDS},
    bootstrap::{BootstrapStep, Condition},
    cpu::{CPU_FEATURES_ENABLED, local::CPU_LOCAL_READY},
    mm::{
        FrameAllocOptions, HasPaddrRange, PAGE_SIZE,
        frame::{Segment, meta::KernelMeta},
        kspace::KERNEL_PAGE_TABLE_ACTIVE,
        paddr_to_vaddr,
        page_table::boot_pt::BOOT_PAGE_TABLE_IN_USE,
    },
    smp::{ALL_APS_ONLINE, APS_BOOTED},
    sync::SpinLock,
    task::Task,
    util::id_set::Id,
};

static AP_BOOT_INFO: Once<ApBootInfo> = Once::new();

const AP_BOOT_STACK_SIZE: usize = PAGE_SIZE * 64;

struct ApBootInfo {
    /// Raw boot information for each AP.
    per_ap_raw_info: Box<[PerApRawInfo]>,
    /// Boot information for each AP.
    #[cfg_attr(target_arch = "x86_64", expect(dead_code))]
    per_ap_info: Box<[PerApInfo]>,
}

struct PerApInfo {
    // TODO: When the AP starts up and begins executing tasks, the boot stack will
    // no longer be used, and the `Segment` can be deallocated (this problem also
    // exists in the boot processor, but the memory it occupies should be returned
    // to the frame allocator).
    #[cfg_attr(target_arch = "x86_64", expect(dead_code))]
    boot_stack_pages: Segment<KernelMeta>,
}

/// Raw boot information for APs.
///
/// This is "raw" information that the assembly code (run by APs at startup,
/// before ever entering the Rust entry point) will directly access. So the
/// layout is important. **Update the assembly code if the layout is changed!**
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct PerApRawInfo {
    stack_top: *mut u8,
    cpu_local: *mut u8,
}

// SAFETY: This information (i.e., the pointer addresses) can be shared safely
// among multiple threads. However, it is the responsibility of the user to
// ensure that the contained pointers are used safely.
unsafe impl Send for PerApRawInfo {}
unsafe impl Sync for PerApRawInfo {}

static HW_CPU_ID_MAP: SpinLock<BTreeMap<u32, HwCpuId>> = SpinLock::new(BTreeMap::new());

/// A step that boots all application processors.
///
/// This step should be run late in the system startup
/// because it requires everything that APs rely on when they are booted.
pub(crate) struct BootAllAps;

// SAFETY:
// 1. The conditions that APs rely on are `AP_INHERITED_CONDS`.
//    In addition, `run_once` allocates stacks for APs,
//    passes the boot page table to them, and may access the MMIO of the interrupt controllers.
// 2. `run_once` waits until all APs are online. They are never shut down afterwards.
unsafe impl BootstrapStep for BootAllAps {
    type Output = ();

    const NAME: &'static str = "boot::smp::BootAllAps";
    const REQUIRED_CONDS: &'static [Condition] = &Condition::concat::<
        { BSP_ONLY_CONDS.len() + AP_INHERITED_CONDS.len() },
    >(BSP_ONLY_CONDS, AP_INHERITED_CONDS);
    const WILL_ADD_CONDS: &'static [Condition] = &[APS_BOOTED, ALL_APS_ONLINE];

    unsafe fn run_once(self) {
        // Mark the BSP as started.
        report_online_and_hw_cpu_id(crate::cpu::CpuId::bsp().as_usize().try_into().unwrap());

        let num_cpus = crate::cpu::num_cpus();

        if num_cpus == 1 {
            return;
        }
        crate::info!("Booting {} processors", num_cpus - 1);

        let mut per_ap_raw_info = Vec::with_capacity(num_cpus);
        let mut per_ap_info = Vec::with_capacity(num_cpus);

        for ap in 1..num_cpus {
            let boot_stack_pages = FrameAllocOptions::new()
                .zeroed(false)
                .alloc_segment_with(AP_BOOT_STACK_SIZE / PAGE_SIZE, |_| KernelMeta)
                .unwrap();

            per_ap_raw_info.push(PerApRawInfo {
                stack_top: paddr_to_vaddr(boot_stack_pages.end_paddr()) as *mut u8,
                cpu_local: paddr_to_vaddr(crate::cpu::local::get_ap(ap.try_into().unwrap()))
                    as *mut u8,
            });
            per_ap_info.push(PerApInfo { boot_stack_pages });
        }

        assert!(!AP_BOOT_INFO.is_completed());
        AP_BOOT_INFO.call_once(move || ApBootInfo {
            per_ap_raw_info: per_ap_raw_info.into_boxed_slice(),
            per_ap_info: per_ap_info.into_boxed_slice(),
        });

        crate::info!("Booting all application processors...");

        let info_ptr = AP_BOOT_INFO.get().unwrap().per_ap_raw_info.as_ptr();
        let pt_ptr = crate::mm::page_table::boot_pt::with_borrow(|pt| pt.root_address()).unwrap();
        // SAFETY:
        // 1. We're in the boot context of the BSP because this step runs there.
        // 2. No APs have been booted because this step, which runs only once, is the only one
        //    that boots them.
        // 3. `info_ptr` points to `num_cpus - 1` elements in `AP_BOOT_INFO`, which is never freed
        //    or modified. Each AP has its own stack and CPU-local storage.
        // 4. `pt_ptr` is the address of the boot page table, which is not freed until all APs
        //    dismiss it (see `BOOT_PAGE_TABLE_IN_USE`).
        unsafe { crate::arch::boot::smp::bringup_all_aps(info_ptr, pt_ptr, num_cpus as u32) };

        wait_for_all_aps_started(num_cpus);

        crate::info!("All application processors started. The BSP continues to run.");
    }
}

/// The conditions that [`BootAllAps`] requires on the BSP but APs do not inherit.
const BSP_ONLY_CONDS: &[Condition] = &[
    CPU_FEATURES_ENABLED,
    CPU_LOCAL_READY,
    KERNEL_PAGE_TABLE_ACTIVE,
    BOOT_PAGE_TABLE_IN_USE,
];

static AP_LATE_ENTRY: Once<fn()> = Once::new();

/// Registers the entry function for the application processor.
///
/// Once the entry function is registered, all the application processors
/// will jump to the entry function immediately.
pub fn register_ap_entry(entry: fn()) {
    AP_LATE_ENTRY.call_once(|| entry);
}

/// The AP's entry point of the Rust code portion of Asterinas.
///
/// # Safety
///
/// - This function must be called only once on each AP in the AP's boot assembly code, or via a
///   thin Rust wrapper that does not access uninitialized AP states.
/// - The AP must have been booted by [`BootAllAps`], `cpu_id` must be its CPU ID, and no other APs
///   can have the same ID.
/// - The boot page table must be active, local IRQs must be disabled, and the stack and the
///   CPU-local storage must be those in the AP's [`PerApRawInfo`].
/// - The caller must follow C calling conventions and put the right arguments in registers.
// SAFETY: The name does not collide with other symbols.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn ap_early_entry(cpu_id: u32) -> ! {
    // SAFETY: This function is called only once on each AP that is booted by `BootAllAps`.
    // It is called early enough and `cpu_id` is correct (guaranteed by the caller).
    // The boot code of the AP does not enable local IRQs.
    unsafe { init::init_on_ap(cpu_id) };

    crate::info!("Processor {} started. Spinning for tasks.", cpu_id);

    // Mark the AP as started. The BSP will resume execution once all the APs
    // have been marked as such.
    //
    // From here to the following `tlb_flush_all_excluding_global`, there is no
    // TLB coherence because the BSP may not be able to send IPIs to flush the
    // TLBs. Do not perform complex operations during this period.
    report_online_and_hw_cpu_id(cpu_id);

    #[cfg(target_arch = "x86_64")]
    crate::if_tdx_enabled!({
        // SAFETY: This is called only once on this AP in the boot context.
        unsafe { crate::mm::frame::unaccepted::accept_memory_on_ap() };
    });

    let ap_late_entry = AP_LATE_ENTRY.wait();
    crate::arch::mm::tlb_flush_all_excluding_global();

    ap_late_entry();

    Task::yield_now();
    unreachable!("`yield_now` in the boot context should not return");
}

fn report_online_and_hw_cpu_id(cpu_id: u32) {
    // There are no races because this method will only be called in the boot
    // context, where preemption won't occur.
    let hw_cpu_id = HwCpuId::read_current(&crate::task::disable_preempt());

    let old_val = HW_CPU_ID_MAP.lock().insert(cpu_id, hw_cpu_id);
    assert!(old_val.is_none());
}

fn wait_for_all_aps_started(num_cpus: usize) {
    fn is_all_aps_started(num_cpus: usize) -> bool {
        HW_CPU_ID_MAP.lock().len() == num_cpus
    }

    while !is_all_aps_started(num_cpus) {
        core::hint::spin_loop();
    }
}

/// Constructs a boxed slice that maps [`CpuId`] to [`HwCpuId`].
///
/// # Panics
///
/// This method will panic if it is called either before all APs have booted or more than once.
///
/// [`CpuId`]: crate::cpu::CpuId
pub(crate) fn construct_hw_cpu_id_mapping() -> Box<[HwCpuId]> {
    let mut hw_cpu_id_map = HW_CPU_ID_MAP.lock();
    assert_eq!(hw_cpu_id_map.len(), crate::cpu::num_cpus());

    let result = hw_cpu_id_map
        .values()
        .cloned()
        .collect::<Vec<_>>()
        .into_boxed_slice();
    hw_cpu_id_map.clear();

    result
}
