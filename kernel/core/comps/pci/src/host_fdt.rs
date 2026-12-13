// SPDX-License-Identifier: MPL-2.0

//! Device-tree address translation for an ECAM host bridge.

use alloc::vec::Vec;
use core::ops::RangeInclusive;

use fdt::{Fdt, node::FdtNode};
use ostd::io::IoMem;

use crate::mmio::MemoryWindow;

pub(super) struct PciHost<'fdt, 'tree> {
    pub(super) node: FdtNode<'fdt, 'tree>,
    ancestors: Vec<FdtNode<'fdt, 'tree>>,
}

impl<'fdt, 'tree> PciHost<'fdt, 'tree> {
    pub(super) fn find(
        tree: &'tree Fdt<'fdt>,
        bus_shift: u32,
    ) -> Option<(Self, RangeInclusive<u8>, IoMem)> {
        let mut pending = Vec::new();
        pending.push((tree.find_node("/")?, Vec::new()));
        while let Some((node, mut ancestors)) = pending.pop() {
            if node
                .property("status")
                .is_some_and(|status| !matches!(status.as_str(), Some("okay" | "ok")))
            {
                continue;
            }
            if node
                .compatible()
                .is_some_and(|names| names.all().any(|name| name == "pci-host-ecam-generic"))
            {
                let host = Self { node, ancestors };
                if let Some(bus_range) = host.bus_range()
                    && let Some(ecam) =
                        host.acquire_ecam((usize::from(*bus_range.end()) + 1) << bus_shift)
                {
                    return Some((host, bus_range, ecam));
                }
                ostd::warn!("PCI host {} has no usable ECAM region", host.node.name);
                continue;
            }
            ancestors.push(node);
            let children: Vec<_> = node.children().collect();
            pending.extend(
                children
                    .into_iter()
                    .rev()
                    .map(|child| (child, ancestors.clone())),
            );
        }
        None
    }

    fn bus_range(&self) -> Option<RangeInclusive<u8>> {
        let Some(property) = self.node.property("bus-range") else {
            return Some(0..=u8::MAX);
        };
        let mut cells = property.value;
        let first = read_cells(&mut cells, 1)?;
        let last = u8::try_from(read_cells(&mut cells, 1)?).ok()?;
        // The ECAM offset and PCI scan both currently start at bus zero.
        (first == 0 && cells.is_empty()).then_some(0..=last)
    }

    fn acquire_ecam(&self, min_size: usize) -> Option<IoMem> {
        let mut regions = self.node.reg()?;
        let region = regions.next()?;
        let size = region.size?;
        if size < min_size || regions.next().is_some() {
            return None;
        }
        let base = self.translate(region.starting_address.addr() as u64, size as u64)?;
        let start = usize::try_from(base).ok()?;
        IoMem::acquire(start..start.checked_add(size)?).ok()
    }

    pub(super) fn memory_windows(&self) -> Option<impl Iterator<Item = MemoryWindow>> {
        const SPACE_MASK: u32 = 0x0300_0000;
        const MEM32_SPACE: u32 = 0x0200_0000;
        const MEM64_SPACE: u32 = 0x0300_0000;
        const PREFETCHABLE: u32 = 0x4000_0000;
        const MEM32_LIMIT: u64 = 1 << 32;

        if cell_count(&self.node, "#address-cells", 2)? != 3 {
            return None;
        }
        let parent_cells = cell_count(self.ancestors.last()?, "#address-cells", 2)?;
        let size_cells = cell_count(&self.node, "#size-cells", 1)?;
        let ranges = self.node.property("ranges")?;
        let entries = range_entries(ranges.value, 3 + parent_cells + size_cells)?;
        Some(entries.filter_map(move |mut entry| {
            let flags = u32::try_from(read_cells(&mut entry, 1)?).ok()?;
            let space = flags & SPACE_MASK;
            if !matches!(space, MEM32_SPACE | MEM64_SPACE) {
                return None;
            }
            let pci_base = read_cells(&mut entry, 2)?;
            let parent_base = read_cells(&mut entry, parent_cells)?;
            let size = read_cells(&mut entry, size_cells)?;
            let pci_end = pci_base.checked_add(size)?;
            if size == 0 || (space == MEM32_SPACE && pci_end > MEM32_LIMIT) {
                return None;
            }
            Some(MemoryWindow {
                pci_base,
                cpu_base: self.translate(parent_base, size)?,
                size,
                is_non_prefetchable_mem32: space == MEM32_SPACE && flags & PREFETCHABLE == 0,
            })
        }))
    }

    fn translate(&self, mut address: u64, size: u64) -> Option<u64> {
        for pair in self.ancestors.windows(2).rev() {
            address = translate_bus_address(&pair[1], &pair[0], address, size)?;
        }
        address.checked_add(size)?;
        Some(address)
    }
}

fn translate_bus_address(
    bus: &FdtNode<'_, '_>,
    parent: &FdtNode<'_, '_>,
    address: u64,
    size: u64,
) -> Option<u64> {
    let ranges = bus.property("ranges")?;
    if ranges.value.is_empty() {
        return Some(address);
    }
    let child_cells = cell_count(bus, "#address-cells", 2)?;
    let parent_cells = cell_count(parent, "#address-cells", 2)?;
    let size_cells = cell_count(bus, "#size-cells", 1)?;
    let entries = range_entries(ranges.value, child_cells + parent_cells + size_cells)?;
    entries.into_iter().find_map(|mut entry| {
        let child_base = read_cells(&mut entry, child_cells)?;
        let parent_base = read_cells(&mut entry, parent_cells)?;
        let window_size = read_cells(&mut entry, size_cells)?;
        let offset = address.checked_sub(child_base)?;
        if offset.checked_add(size)? > window_size {
            return None;
        }
        parent_base.checked_add(offset)
    })
}

fn cell_count(node: &FdtNode<'_, '_>, property: &str, default: usize) -> Option<usize> {
    match node.property(property) {
        Some(value) => value.as_usize(),
        None => Some(default),
    }
    .filter(|count| (1..=3).contains(count))
}

fn range_entries(bytes: &[u8], cells: usize) -> Option<core::slice::ChunksExact<'_, u8>> {
    let entries = bytes.chunks_exact(cells * size_of::<u32>());
    entries.remainder().is_empty().then_some(entries)
}

fn read_cells(bytes: &mut &[u8], count: usize) -> Option<u64> {
    let (cells, rest) = bytes.split_at_checked(count * size_of::<u32>())?;
    *bytes = rest;
    match cells {
        [..] if count == 1 => Some(u32::from_be_bytes(cells.try_into().ok()?) as u64),
        [..] if count == 2 => Some(u64::from_be_bytes(cells.try_into().ok()?)),
        _ => None,
    }
}
