// SPDX-License-Identifier: MPL-2.0

//! Unaccepted-memory management for Intel TDX guests.
//!
//! # Background
//!
//! Under Intel Trust Domain Extensions (TDX), physical memory assigned to the guest is initially
//! marked as *unaccepted*. To make physical memory usable, the kernel must explicitly accept it.
//!
//! # Memory Acceptance Modes
//!
//! This module supports two memory acceptance modes:
//!
//! 1. **Eager Mode**: Memory is partitioned evenly across all available CPUs during early boot,
//!    allowing APs to accept the entire physical address space in parallel before userspace starts.
//! 2. **Lazy Mode (Default)**: Accepting gigabytes of memory eagerly incurs severe boot latency.
//!    Usable memory is published to the frame allocator immediately. Each allocation is accepted
//!    on demand before being returned to the caller or its frames are initialized or accessed.

use core::{
    ops::Range,
    sync::atomic::{AtomicUsize, Ordering},
};

use linux_boot_params::{BootParams, EfiInfo};
use spin::Once;
use tdx_guest::unaccepted_memory::EfiUnacceptedMemory;

pub(crate) use self::init::{AcceptMemory, MEMORY_ACCEPTED};
use crate::{
    boot::AcceptMemoryMode,
    cpu::CpuId,
    mm::Paddr,
    util::{
        id_set::Id,
        ops::{range_difference, range_intersection},
    },
};

/// Initializes the unaccepted-memory table from the EFI stub boot parameters.
///
/// # Safety
///
/// The caller must ensure that
/// 1. this function is called before the memory regions are collected into the early boot
///    information, which reserves the region in [`table_memory_range`]; and
/// 2. if the boot parameters contain the address of an unaccepted-memory table, the table is
///    valid, is accessible via the linear mapping, and will only be modified by this module.
pub(crate) unsafe fn init(boot_params: &BootParams) {
    let efi_info = boot_params.efi_info;
    assert_eq!(
        efi_info.efi_loader_signature,
        EfiInfo::TDX_LOADER_SIGNATURE,
        "TDX guests must be booted with `TDX_LOADER_SIGNATURE`"
    );
    assert_eq!(
        efi_info.efi_systab_hi, 0,
        "TDX unaccepted-memory table must be below 4 GiB"
    );

    let table_addr = efi_info.efi_systab;
    if table_addr == 0 {
        return;
    }
    let table_ptr =
        crate::mm::kspace::paddr_to_vaddr(table_addr as usize) as *const EfiUnacceptedMemory;

    crate::info!("Found unaccepted memory table at {:p}", table_ptr);
    // SAFETY:
    // - The caller ensures that the table is safe to read.
    // - The region in `table_memory_range` is reserved (guaranteed by the caller), so it will live
    //   as an immutable reference for `'static`.
    // - Set bits represent up-to-date pending units. Only `ensure_accepted` will accept them.
    let table: &'static EfiUnacceptedMemory = unsafe { &*table_ptr };

    UNACCEPTED_TABLE.call_once(|| table);
}

/// Returns the physical range occupied by the table storage.
pub(crate) fn table_memory_range() -> Option<Range<Paddr>> {
    let table = *UNACCEPTED_TABLE.get()?;
    let base = core::ptr::from_ref(table).addr() - crate::mm::kspace::LINEAR_MAPPING_BASE_VADDR;
    let size = size_of::<EfiUnacceptedMemory>() + table.bitmap_size_bytes() as usize;
    Some(base..base + size)
}

fn accept_memory_on_bsp() {
    if crate::boot::early_cmdline().accept_memory_mode != AcceptMemoryMode::Eager {
        return;
    }

    let Some(&table) = UNACCEPTED_TABLE.get() else {
        return;
    };

    let num_cpus = crate::cpu::num_cpus();
    let range = range_to_accept_on_cpu(table, CpuId::bsp().as_usize(), num_cpus);
    if !range.is_empty() {
        ensure_accepted(range);
    }
    FINISHED_CPU_COUNT.fetch_add(1, Ordering::Release);

    while FINISHED_CPU_COUNT.load(Ordering::Acquire) != num_cpus {
        core::hint::spin_loop();
    }
    publish_accepted_memory(table);
}

/// Accepts the calling AP's disjoint slice of unaccepted memory and marks completion.
///
/// # Safety
///
/// This function must be called only once per AP in its boot context.
pub(crate) unsafe fn accept_memory_on_ap() {
    if crate::boot::early_cmdline().accept_memory_mode != AcceptMemoryMode::Eager {
        return;
    }

    let Some(&table) = UNACCEPTED_TABLE.get() else {
        return;
    };

    let num_cpus = crate::cpu::num_cpus();
    let range = range_to_accept_on_cpu(table, CpuId::current_racy().as_usize(), num_cpus);
    if !range.is_empty() {
        ensure_accepted(range);
    }
    FINISHED_CPU_COUNT.fetch_add(1, Ordering::Release);
}

/// Records the early-allocated ranges and returns the unaccepted-memory coverage range.
/// It may include memory that has already been accepted.
pub(super) fn init_unaccepted_memory_state(
    early_allocated_ranges: &[Range<Paddr>; 2],
) -> Range<Paddr> {
    if crate::boot::early_cmdline().accept_memory_mode != AcceptMemoryMode::Eager {
        return 0..0;
    }

    let Some(&table) = UNACCEPTED_TABLE.get() else {
        return 0..0;
    };
    EARLY_ALLOCATED_RANGES.call_once(|| early_allocated_ranges.clone());

    let coverage_range = table.coverage_range();
    coverage_range.start as Paddr..coverage_range.end as Paddr
}

/// Ensures that all unaccepted-memory units overlapping `range` have been accepted.
///
/// # Panics
///
/// Panics if TDX memory acceptance fails.
pub(super) fn ensure_accepted(range: Range<Paddr>) {
    let Some(&table) = UNACCEPTED_TABLE.get() else {
        return;
    };
    let range = range.start as u64..range.end as u64;

    table
        .ensure_accepted(range, crate::irq::disable_local)
        .expect("failed to accept memory");
}

/// Returns the number of unaccepted memory bytes remaining.
pub(super) fn load_total_unaccepted_bytes() -> usize {
    UNACCEPTED_TABLE
        .get()
        .map_or(0, |table| table.unaccepted_bytes())
}

/// Publishes accepted memory regions to the global frame allocator.
fn publish_accepted_memory(table: &EfiUnacceptedMemory) {
    let coverage_range = table.coverage_range();
    let coverage_range = coverage_range.start as Paddr..coverage_range.end as Paddr;
    let early_allocated_ranges = EARLY_ALLOCATED_RANGES
        .get()
        .expect("early allocated ranges are unavailable");

    let regions = &crate::boot::EARLY_INFO.get().unwrap().memory_regions;
    let [early_range_1, early_range_2] = early_allocated_ranges;

    for region in regions
        .iter()
        .filter(|region| region.typ() == crate::boot::memory_region::MemoryRegionType::Usable)
    {
        let region_range = region.base()..region.end();
        for accepted_range in range_difference(&region_range, early_range_1)
            .flat_map(|range| range_difference(&range, early_range_2))
            .filter_map(|range| range_intersection(&range, &coverage_range))
        {
            crate::info!(
                "Adding accepted free frames to the allocator: {:x?}",
                accepted_range
            );
            super::allocator::get_global_frame_allocator()
                .add_free_memory(accepted_range.start, accepted_range.len());
        }
    }
}

/// Returns the physical address range assigned to one CPU within the table coverage.
fn range_to_accept_on_cpu(
    table: &EfiUnacceptedMemory,
    index: usize,
    num_cpus: usize,
) -> Range<Paddr> {
    let coverage_range = table.coverage_range();
    let unit_size = u64::from(table.unit_size_bytes());
    let num_units = (coverage_range.end - coverage_range.start) / unit_size;
    let units = partition_units(num_units, index, num_cpus);

    let start = (coverage_range.start + units.start * unit_size) as Paddr;
    let end = (coverage_range.start + units.end * unit_size) as Paddr;
    start..end
}

/// Returns one CPU's unit range, with partition sizes differing by at most one unit.
fn partition_units(total_units: u64, index: usize, num_cpus: usize) -> Range<u64> {
    debug_assert!(index < num_cpus);

    let index = index as u64;
    let num_cpus = num_cpus as u64;

    let units_per_cpu = total_units / num_cpus;
    let remainder = total_units % num_cpus;

    let start = units_per_cpu * index + index.min(remainder);
    let len = units_per_cpu + u64::from(index < remainder);
    start..start + len
}

static UNACCEPTED_TABLE: Once<&'static EfiUnacceptedMemory> = Once::new();
static EARLY_ALLOCATED_RANGES: Once<[Range<Paddr>; 2]> = Once::new();
static FINISHED_CPU_COUNT: AtomicUsize = AtomicUsize::new(0);

mod init {
    use super::accept_memory_on_bsp;
    use crate::{
        boot::EARLY_BOOT_INFO_READY,
        bootstrap::{BootstrapStep, Condition},
        cpu::{CPU_COUNT_READY, CPU_FEATURES_ENABLED, local::CPU_LOCAL_READY},
        mm::frame::allocator::FRAME_ALLOC_READY,
        smp::APS_BOOTED,
    };

    /// All memory is accepted if [`AcceptMemoryMode::Eager`] is used in a TDX guest.
    ///
    /// [`AcceptMemoryMode::Eager`]: super::AcceptMemoryMode::Eager
    pub(crate) const MEMORY_ACCEPTED: Condition =
        Condition::global("mm::frame::unaccepted::MEMORY_ACCEPTED");

    /// A step that accepts all unaccepted memory together with APs
    /// and publishes the accepted memory to the global frame allocator.
    ///
    /// This step does nothing if the kernel does not run in a TDX guest.
    pub(crate) struct AcceptMemory;

    // SAFETY: `run_once` waits for APs, which accept memory with [`accept_memory_on_ap`],
    // and then calls the global frame allocator.
    unsafe impl BootstrapStep for AcceptMemory {
        type Output = ();

        const NAME: &'static str = "mm::frame::unaccepted::AcceptMemory";
        const REQUIRED_CONDS: &'static [Condition] = &[
            EARLY_BOOT_INFO_READY,
            CPU_FEATURES_ENABLED,
            CPU_LOCAL_READY,
            CPU_COUNT_READY,
            FRAME_ALLOC_READY,
            APS_BOOTED,
        ];
        const WILL_ADD_CONDS: &'static [Condition] = &[MEMORY_ACCEPTED];

        unsafe fn run_once(self) {
            crate::if_tdx_enabled!({
                accept_memory_on_bsp();
            });
        }
    }
}

#[cfg(ktest)]
mod test {
    use super::partition_units;
    use crate::prelude::ktest;

    #[ktest]
    fn partition_units_evenly() {
        assert_eq!(partition_units(32, 0, 4), 0..8);
        assert_eq!(partition_units(32, 1, 4), 8..16);
        assert_eq!(partition_units(32, 2, 4), 16..24);
        assert_eq!(partition_units(32, 3, 4), 24..32);
    }

    #[ktest]
    fn partition_units_with_remainder() {
        assert_eq!(partition_units(83, 0, 3), 0..28);
        assert_eq!(partition_units(83, 1, 3), 28..56);
        assert_eq!(partition_units(83, 2, 3), 56..83);

        assert_eq!(partition_units(19, 0, 4), 0..5);
        assert_eq!(partition_units(19, 1, 4), 5..10);
        assert_eq!(partition_units(19, 2, 4), 10..15);
        assert_eq!(partition_units(19, 3, 4), 15..19);
    }

    #[ktest]
    fn partition_units_more_cpus_than_units() {
        assert_eq!(partition_units(3, 0, 4), 0..1);
        assert_eq!(partition_units(3, 1, 4), 1..2);
        assert_eq!(partition_units(3, 2, 4), 2..3);
        assert_eq!(partition_units(3, 3, 4), 3..3);
    }
}
