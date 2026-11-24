// SPDX-License-Identifier: MPL-2.0

//! The MP tables, which describe the processors and I/O APICs when ACPI is absent (e.g., libkrun).
//!
//! They are located before the frame allocator starts, so that it does not reuse their memory.
//!
//! Reference: Linux `arch/x86/kernel/mpparse.c`.

// Set this module's log prefix for `ostd::log`.
macro_rules! __log_prefix {
    () => {
        "mp-table: "
    };
}

use core::ops::Range;

use mp_table::{ConfigTable, Entry, FloatingPointer, find_floating_pointer};
use spin::Once;

use crate::{
    boot::memory_region::{MemoryRegion, MemoryRegionType},
    info,
    mm::{Paddr, paddr_to_vaddr},
    warn,
};

const KIB: usize = 1024;

/// The ranges that may hold the floating pointer (MPS 1.4, section 4), in Linux's scan order.
const BIOS_SCAN_RANGES: [Range<Paddr>; 3] = [
    // The first KiB of base memory.
    0..KIB,
    // The last KiB of the 640 KiB of base memory.
    639 * KIB..640 * KIB,
    // The BIOS ROM.
    0xf_0000..0x10_0000,
];

/// The address of the BIOS Data Area word that holds the real-mode segment of the EBDA.
const BDA_EBDA_SEGMENT_ADDRESS: Paddr = 0x40e;
/// The shift that converts a real-mode segment into a physical address.
const REAL_MODE_SEGMENT_SHIFT: u32 = 4;
/// The size of the start of the EBDA that may hold the MP floating pointer structure.
const EBDA_SCAN_SIZE: usize = KIB;

/// The location of the MP tables in physical memory.
#[derive(Debug)]
struct MpTableLocation {
    floating_pointer: Paddr,
    /// Whether the platform has an IMCR, i.e., boots in PIC mode (MPS 1.4, section 3.6.2.1).
    imcr_present: bool,
    config_table: Range<Paddr>,
}

/// The reasons why the MP tables cannot be used.
#[derive(Debug)]
enum LocateError {
    /// No valid floating pointer structure is in the BIOS scan ranges.
    NoFloatingPointer,
    /// The floating pointer points to no configuration table, e.g., for a default configuration.
    NoConfigTable { floating_pointer: Paddr },
    /// The configuration table is not entirely in the memory map provided by the bootloader.
    OutsideMemoryMap { config_table: Range<Paddr> },
    /// The configuration table is invalid.
    InvalidConfigTable {
        config_table: Paddr,
        error: mp_table::Error,
    },
}

static MP_TABLE_LOCATION: Once<Result<MpTableLocation, LocateError>> = Once::new();

/// Locates the MP tables, accepting a configuration table only within one `memory_map` region.
///
/// # Safety
///
/// The boot path must be BIOS-compatible, so that the BIOS areas are mapped and not written.
pub(in crate::arch) unsafe fn locate(memory_map: &[MemoryRegion]) {
    // SAFETY: The safety is upheld by the caller.
    let result = unsafe { locate_inner(memory_map) };
    MP_TABLE_LOCATION.call_once(|| result);
}

/// Returns the memory regions of the MP tables, if [`locate`] found them.
pub(in crate::arch) fn memory_regions() -> impl Iterator<Item = MemoryRegion> {
    let location = location();
    let floating_pointer = location.map(|location| {
        MemoryRegion::new(
            location.floating_pointer,
            FloatingPointer::SIZE,
            MemoryRegionType::Reclaimable,
        )
    });
    let config_table = location.map(|location| {
        MemoryRegion::new(
            location.config_table.start,
            location.config_table.len(),
            MemoryRegionType::Reclaimable,
        )
    });
    floating_pointer.into_iter().chain(config_table)
}

/// Returns the MP configuration table, if [`locate`] found it.
pub(in crate::arch) fn config_table() -> Option<ConfigTable<'static>> {
    let location = location()?;
    // SAFETY: The table is in the memory map, and the frame allocator does not reuse it.
    let bytes = unsafe { read_physical(location.config_table.clone()) };
    // `locate` has already parsed the table successfully.
    ConfigTable::parse(bytes).ok()
}

/// Counts the usable processors, if [`locate`] found the MP tables.
pub(in crate::arch) fn count_processors() -> Option<u32> {
    let count = config_table()?
        .entries()
        // TODO: The broadcast INIT-SIPI also wakes disabled processors, which this count omits.
        .filter(|entry| matches!(entry, Entry::Processor(processor) if processor.is_enabled))
        .count();
    // The base table length is 16-bit, so the count fits.
    Some(count as u32)
}

/// Returns whether the platform has an IMCR, if [`locate`] found the MP tables.
pub(in crate::arch) fn imcr_present() -> bool {
    location().is_some_and(|location| location.imcr_present)
}

fn location() -> Option<&'static MpTableLocation> {
    MP_TABLE_LOCATION
        .get()
        .and_then(|result| result.as_ref().ok())
}

/// Logs the location of the MP tables, if they were searched for.
pub(in crate::arch) fn init() {
    let Some(result) = MP_TABLE_LOCATION.get() else {
        return;
    };

    match result {
        Ok(location) => info!(
            "Found the floating pointer at {:#x} and the configuration table at {:#x}..{:#x}",
            location.floating_pointer, location.config_table.start, location.config_table.end
        ),
        Err(LocateError::NoFloatingPointer) => info!("No floating pointer found"),
        Err(LocateError::NoConfigTable { floating_pointer }) => warn!(
            "The floating pointer at {:#x} uses a default configuration, which is not supported",
            floating_pointer
        ),
        Err(LocateError::OutsideMemoryMap { config_table }) => warn!(
            "The configuration table at {:#x}..{:#x} is outside the memory map",
            config_table.start, config_table.end
        ),
        Err(LocateError::InvalidConfigTable {
            config_table,
            error,
        }) => warn!(
            "The configuration table at {:#x} is invalid: {:?}",
            config_table, error
        ),
    }
}

/// # Safety
///
/// See [`locate`].
unsafe fn locate_inner(memory_map: &[MemoryRegion]) -> Result<MpTableLocation, LocateError> {
    // SAFETY: The safety is upheld by the caller.
    let (floating_pointer_address, floating_pointer) =
        unsafe { find_floating_pointer_on_bios() }.ok_or(LocateError::NoFloatingPointer)?;

    let config_table_address = floating_pointer
        .config_table_address()
        .ok_or(LocateError::NoConfigTable {
            floating_pointer: floating_pointer_address,
        })?
        // This is lossless since `Paddr` is 64 bits wide on x86-64.
        .get() as Paddr;
    let invalid = |error| LocateError::InvalidConfigTable {
        config_table: config_table_address,
        error,
    };

    // Read the header first, to know the length of the whole table.
    let header_range = checked_range(config_table_address, ConfigTable::HEADER_SIZE);
    check_in_memory_map(memory_map, &header_range)?;
    // SAFETY: The range is in the memory map, so it is mapped, and nothing writes it at boot.
    let header = unsafe { read_physical(header_range) };
    let length = ConfigTable::base_table_length(header).map_err(invalid)?;

    let config_table = checked_range(config_table_address, length);
    check_in_memory_map(memory_map, &config_table)?;
    // SAFETY: Same as above.
    let bytes = unsafe { read_physical(config_table.clone()) };
    ConfigTable::parse(bytes).map_err(invalid)?;

    Ok(MpTableLocation {
        floating_pointer: floating_pointer_address,
        imcr_present: floating_pointer.imcr_present(),
        config_table,
    })
}

/// Finds the MP floating pointer structure in the BIOS scan ranges and the EBDA.
///
/// # Safety
///
/// See [`locate`].
unsafe fn find_floating_pointer_on_bios() -> Option<(Paddr, FloatingPointer)> {
    let find_in = |range: Range<Paddr>| {
        let start = range.start;
        // SAFETY: The safety is upheld by the caller.
        let bytes = unsafe { read_physical(range) };
        find_floating_pointer(bytes)
            .map(|(offset, floating_pointer)| (start + offset, floating_pointer))
    };

    if let Some(found) = BIOS_SCAN_RANGES.into_iter().find_map(find_in) {
        return Some(found);
    }

    let ebda_segment_range = BDA_EBDA_SEGMENT_ADDRESS..BDA_EBDA_SEGMENT_ADDRESS + size_of::<u16>();
    // SAFETY: The BIOS Data Area is upheld by the caller to be readable.
    let ebda_segment = unsafe { read_physical(ebda_segment_range) };
    let ebda_segment = u16::from_le_bytes([ebda_segment[0], ebda_segment[1]]);
    let ebda_address = Paddr::from(ebda_segment) << REAL_MODE_SEGMENT_SHIFT;
    if ebda_address == 0 {
        return None;
    }
    find_in(ebda_address..ebda_address + EBDA_SCAN_SIZE)
}

/// Returns `start..start + len`, or an empty range at `start` if it overflows.
fn checked_range(start: Paddr, len: usize) -> Range<Paddr> {
    start..start.checked_add(len).unwrap_or(start)
}

fn check_in_memory_map(
    memory_map: &[MemoryRegion],
    range: &Range<Paddr>,
) -> Result<(), LocateError> {
    let is_in_memory_map = !range.is_empty()
        && memory_map
            .iter()
            .any(|region| region.base() <= range.start && range.end <= region.end());

    if is_in_memory_map {
        Ok(())
    } else {
        Err(LocateError::OutsideMemoryMap {
            config_table: range.clone(),
        })
    }
}

/// Returns the bytes of the physical memory in `range`.
///
/// # Safety
///
/// The linear mapping must map `range`, and nothing may write it while the slice lives.
unsafe fn read_physical<'a>(range: Range<Paddr>) -> &'a [u8] {
    // SAFETY: The safety is upheld by the caller.
    unsafe { core::slice::from_raw_parts(paddr_to_vaddr(range.start) as *const u8, range.len()) }
}
