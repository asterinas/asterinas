// SPDX-License-Identifier: MPL-2.0

//! Allocation from the host bridge's PCI memory window.

use alloc::vec::Vec;
use core::{alloc::Layout, ops::RangeInclusive};

use ostd::{Error, Result, sync::SpinLock};
use spin::Once;

static MMIO_ALLOCATOR: Once<SpinLock<MmioAllocator>> = Once::new();
static MEMORY_WINDOWS: Once<Vec<MemoryWindow>> = Once::new();

pub(super) struct MemoryWindow {
    pub(super) pci_base: u64,
    pub(super) cpu_base: u64,
    pub(super) size: u64,
    #[cfg(any(target_arch = "loongarch64", target_arch = "riscv64"))]
    pub(super) is_non_prefetchable_mem32: bool,
}

struct MmioAllocator {
    pci_base: u64,
    cpu_base: u64,
    size: u64,
    offset: u64,
    reserved: Vec<RangeInclusive<u64>>,
}

/// Translates the full extent of a firmware-programmed memory BAR.
pub(super) fn translate_firmware_bar(pci_base: u64, size: u64) -> Result<u64> {
    let windows = MEMORY_WINDOWS.get().ok_or(Error::NotEnoughResources)?;
    windows
        .iter()
        .find_map(|window| {
            let offset = pci_base.checked_sub(window.pci_base)?;
            if offset.checked_add(size)? > window.size {
                return None;
            }
            window.cpu_base.checked_add(offset)
        })
        .ok_or(Error::InvalidArgs)
}

pub(super) struct BarAllocation<'a> {
    allocator: Option<&'a MmioAllocator>,
    offset: u64,
}

/// Plans allocations for one PCI function and commits them after successful setup.
pub(super) fn allocate_bars<T, E>(
    setup: impl FnOnce(&mut BarAllocation<'_>) -> Result<T, E>,
) -> Result<T, E> {
    if let Some(allocator) = MMIO_ALLOCATOR.get() {
        allocator.lock().allocate_bars(setup)
    } else {
        setup(&mut BarAllocation {
            allocator: None,
            offset: 0,
        })
    }
}

impl BarAllocation<'_> {
    /// Allocates a BAR address if the host bridge supplied a memory window.
    pub(super) fn allocate(&mut self, size: u64) -> Result<Option<(u64, u64)>> {
        let Some(allocator) = self.allocator else {
            // Firmware-programmed BARs require translation on device-tree hosts.
            if cfg!(any(target_arch = "loongarch64", target_arch = "riscv64")) {
                return Err(Error::NotEnoughResources);
            }
            return Ok(None);
        };
        let size = usize::try_from(size).map_err(|_| Error::InvalidArgs)?;
        let layout = Layout::from_size_align(size, size).map_err(|_| Error::InvalidArgs)?;
        allocator
            .allocate(&mut self.offset, layout)
            .map(Some)
            .ok_or(Error::NotEnoughResources)
    }
}

impl MmioAllocator {
    fn allocate_bars<T, E>(
        &mut self,
        setup: impl FnOnce(&mut BarAllocation<'_>) -> Result<T, E>,
    ) -> Result<T, E> {
        let mut allocation = BarAllocation {
            allocator: Some(self),
            offset: self.offset,
        };
        let bars = setup(&mut allocation)?;
        self.offset = allocation.offset;
        Ok(bars)
    }

    /// Allocates a BAR address and returns its PCI and CPU addresses.
    fn allocate(&self, cursor: &mut u64, layout: Layout) -> Option<(u64, u64)> {
        let mut current = self.pci_base.checked_add(*cursor)?;
        let align_mask = layout.align() as u64 - 1;
        let size = layout.size() as u64;
        // The reserved ranges are sorted by start address.
        for window in &self.reserved {
            let aligned = current.checked_add(align_mask)? & !align_mask;
            if aligned.checked_add(size)? <= *window.start() {
                break;
            }
            if aligned <= *window.end() {
                current = window.end().checked_add(1)?;
            }
        }
        let pci_address = current.checked_add(align_mask)? & !align_mask;
        let offset = pci_address.checked_sub(self.pci_base)?;
        let end = offset.checked_add(size)?;
        if end > self.size {
            return None;
        }
        let cpu_address = self.cpu_base.checked_add(offset)?;
        self.cpu_base.checked_add(end)?;

        // BARs are assigned during enumeration and keep their addresses for the life of the bus.
        *cursor = end;
        Some((pci_address, cpu_address))
    }
}

/// Initializes the allocator from the host bridge's non-prefetchable memory window.
#[cfg(any(target_arch = "loongarch64", target_arch = "riscv64"))]
pub(super) fn init_from_fdt(host: &crate::host_fdt::PciHost<'_, '_>) {
    let windows =
        MEMORY_WINDOWS.call_once(|| host.memory_windows().into_iter().flatten().collect());
    let Some(window) = windows
        .iter()
        .find(|window| window.is_non_prefetchable_mem32)
    else {
        ostd::warn!("PCI host bridge has no usable 32-bit memory window");
        return;
    };
    MMIO_ALLOCATOR.call_once(|| {
        SpinLock::new(MmioAllocator {
            pci_base: window.pci_base,
            cpu_base: window.cpu_base,
            size: window.size,
            offset: 0,
            #[cfg(target_arch = "riscv64")]
            reserved: root_reservations(),
            #[cfg(target_arch = "loongarch64")]
            reserved: Vec::new(),
        })
    });
}

#[cfg(target_arch = "riscv64")]
fn root_reservations() -> Vec<RangeInclusive<u64>> {
    use crate::{
        PciDeviceLocation, ROOT_BUS,
        cfg_space::{PciBridgeCfgOffset as Bridge, PciCommonCfgOffset},
        common_device::PciCommonDevice,
    };

    const ADDRESS_MASK: u16 = 0xfff0;
    const GRANULARITY: u64 = 1 << 20;
    const PREFETCHABLE_MEM64: u16 = 1;
    let mut windows = Vec::new();
    for location in PciDeviceLocation::bus_functions(ROOT_BUS) {
        // Reserve all firmware allocations before assigning any root BARs.
        PciCommonDevice::reserve_firmware_bars(location, &mut windows);
        if location.read8(PciCommonCfgOffset::HeaderType as u16) & 0x7f != 1 {
            continue;
        }
        let secondary = location.read8(Bridge::SecondaryBusNumber as u16);
        if secondary == ROOT_BUS || secondary > location.read8(Bridge::SubordinateBusNumber as u16)
        {
            continue;
        }

        let memory_base = location.read16(Bridge::MemoryBase as u16);
        let memory_limit = location.read16(Bridge::MemoryLimit as u16);
        let mut prefetch_base = u64::from(location.read16(Bridge::PrefetchableMemoryBase as u16));
        let mut prefetch_limit = u64::from(location.read16(Bridge::PrefetchableMemoryLimit as u16));
        let wide = prefetch_base as u16 & !ADDRESS_MASK == PREFETCHABLE_MEM64;
        prefetch_base = (prefetch_base & u64::from(ADDRESS_MASK)) << 16;
        prefetch_limit = (prefetch_limit & u64::from(ADDRESS_MASK)) << 16;
        if wide {
            prefetch_base |=
                u64::from(location.read32(Bridge::PrefetchableMemoryBaseUpper32 as u16)) << 32;
            prefetch_limit |=
                u64::from(location.read32(Bridge::PrefetchableMemoryLimitUpper32 as u16)) << 32;
        }
        for (base, limit) in [
            (
                u64::from(memory_base & ADDRESS_MASK) << 16,
                u64::from(memory_limit & ADDRESS_MASK) << 16,
            ),
            (prefetch_base, prefetch_limit),
        ] {
            if base <= limit {
                windows.push(base..=(limit | (GRANULARITY - 1)));
            }
        }
    }
    windows.sort_unstable_by_key(|window| *window.start());
    windows
}

#[cfg(ktest)]
mod tests {
    use alloc::vec;

    use ostd::prelude::ktest;

    use super::*;

    #[ktest]
    fn root_bar_skips_firmware_reservations() {
        let mut allocator = MmioAllocator {
            pci_base: 0x4000_0000,
            cpu_base: 0x8000_0000,
            size: 0x0040_0000,
            offset: 0,
            reserved: vec![0x4010_0000..=0x401f_ffff, 0x4020_0000..=0x402f_ffff],
        };

        let size = 0x0010_0000;
        let rejected: Result<()> = allocator.allocate_bars(|allocation| {
            assert_eq!(allocation.allocate(size)?, Some((0x4000_0000, 0x8000_0000)));
            allocation.allocate(2 * size)?;
            Ok(())
        });
        assert!(matches!(rejected, Err(Error::NotEnoughResources)));
        let bars = allocator
            .allocate_bars(|allocation| {
                Ok::<_, Error>((allocation.allocate(size)?, allocation.allocate(size)?))
            })
            .unwrap();
        assert_eq!(
            bars,
            (
                Some((0x4000_0000, 0x8000_0000)),
                Some((0x4030_0000, 0x8030_0000))
            )
        );
        assert!(matches!(
            allocator.allocate_bars(|allocation| allocation.allocate(size)),
            Err(Error::NotEnoughResources)
        ));
    }
}
