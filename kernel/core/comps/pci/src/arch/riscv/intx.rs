// SPDX-License-Identifier: MPL-2.0

//! Routes root-bus PCI INTx interrupts through the PLIC.

use alloc::{collections::BTreeMap, vec, vec::Vec};
use core::ops::RangeInclusive;

use fdt::node::FdtNode;
use ostd::{
    Error, Result,
    arch::{
        boot::DEVICE_TREE,
        irq::{IRQ_CHIP, InterruptSourceInFdt, MappedIrqLine},
    },
    irq::IrqLine,
    warn,
};
use spin::Once;

use crate::{
    MAX_BUSES_PER_SEGMENT, PciDeviceLocation, ROOT_BUS,
    cfg_space::{Command, PciBridgeCfgOffset, PciCommonCfgOffset},
};

static INTX_ROUTING: Once<IntxRouting> = Once::new();

struct IntxRouting {
    mask: [u32; 4],
    routes: Vec<IntxRoute>,
    lines: BTreeMap<PlicSource, Once<MappedIrqLine>>,
}

struct IntxRoute {
    child: [u32; 4],
    source: PlicSource,
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
struct PlicSource {
    parent: u32,
    number: u32,
}

impl IntxRouting {
    fn source(&self, location: &PciDeviceLocation) -> Option<PlicSource> {
        if location.bus != ROOT_BUS {
            return None;
        }
        let pin = location.read8(PciCommonCfgOffset::InterruptPin as u16);
        if !(1..=4).contains(&pin) {
            return None;
        }
        let address = (u32::from(location.device) << 11) | (u32::from(location.function) << 8);
        let key = masked([address, 0, 0, u32::from(pin)], self.mask);
        self.routes
            .iter()
            .find(|route| route.child == key)
            .map(|route| route.source)
    }
}

fn quiesce_intx(range: &RangeInclusive<u8>) {
    // Firmware can leave a device asserting a level-triggered IRQ through a bridge.
    // Mask every reachable function before any driver can enable a shared PLIC source.
    let mut pending = vec![ROOT_BUS];
    let mut visited = [false; MAX_BUSES_PER_SEGMENT];
    visited[usize::from(ROOT_BUS)] = true;
    while let Some(bus) = pending.pop() {
        quiesce_bus(bus, range, &mut visited, &mut pending);
    }
}

fn quiesce_bus(
    bus: u8,
    range: &RangeInclusive<u8>,
    visited: &mut [bool; MAX_BUSES_PER_SEGMENT],
    pending: &mut Vec<u8>,
) {
    const PCI_BRIDGE: u8 = 1;

    for location in PciDeviceLocation::bus_functions(bus) {
        let pin = location.read8(PciCommonCfgOffset::InterruptPin as u16);
        if (1..=4).contains(&pin) {
            let offset = PciCommonCfgOffset::Command as u16;
            let command = location.read16(offset) | Command::INTERRUPT_DISABLE.bits();
            // Writing zero to the Status half preserves write-one-to-clear bits.
            location.write32(offset, u32::from(command));
        }
        let header = location.read8(PciCommonCfgOffset::HeaderType as u16);
        if header & 0x7f == PCI_BRIDGE {
            let secondary = location.read8(PciBridgeCfgOffset::SecondaryBusNumber as u16);
            let subordinate = location.read8(PciBridgeCfgOffset::SubordinateBusNumber as u16);
            if secondary <= subordinate
                && range.contains(&secondary)
                && !visited[usize::from(secondary)]
            {
                visited[usize::from(secondary)] = true;
                pending.push(secondary);
            }
        }
    }
}

pub(super) fn intx_irq(location: &PciDeviceLocation) -> Result<Option<IrqLine>> {
    let Some(routing) = INTX_ROUTING.get() else {
        return Ok(None);
    };
    let Some(source) = routing.source(location) else {
        return Ok(None);
    };
    let line: &IrqLine = routing.lines[&source].try_call_once(|| {
        let chip = IRQ_CHIP.get().ok_or(Error::IoError)?;
        let specifier = InterruptSourceInFdt {
            interrupt_parent: source.parent,
            arguments: [source.number],
        };
        chip.map_fdt_pin_to(specifier, IrqLine::alloc()?)
    })?;
    Ok(Some(line.clone()))
}

pub(super) fn init(node: &FdtNode<'_, '_>, bus_range: &RangeInclusive<u8>) {
    let Some(map) = node.property("interrupt-map") else {
        return;
    };
    let Some(routing) = parse_routes(node, map.value) else {
        warn!("invalid PCI INTx interrupt map");
        return;
    };
    quiesce_intx(bus_range);
    INTX_ROUTING.call_once(|| routing);
}

fn parse_routes(node: &FdtNode<'_, '_>, map: &[u8]) -> Option<IntxRouting> {
    let mask = if let Some(property) = node.property("interrupt-map-mask") {
        read_cells::<4>(property.value)?
    } else {
        [u32::MAX; 4]
    };
    let tree = DEVICE_TREE.get()?;
    let mut routes = Vec::new();
    let mut lines = BTreeMap::new();
    let mut remaining = map;
    while !remaining.is_empty() {
        const CHILD_AND_PHANDLE_BYTES: usize = 5 * size_of::<u32>();
        let (prefix, parent_data) = remaining.split_at_checked(CHILD_AND_PHANDLE_BYTES)?;
        let [high, middle, low, pin, parent] = read_cells::<5>(prefix)?;
        let controller = tree.find_phandle(parent)?;
        let address_cells = controller.property("#address-cells")?.as_usize()?;
        let interrupt_cells = controller.property("#interrupt-cells")?.as_usize()?;
        let parent_bytes = address_cells
            .checked_add(interrupt_cells)?
            .checked_mul(size_of::<u32>())?;
        let (specifier, rest) = parent_data.split_at_checked(parent_bytes)?;
        remaining = rest;
        if address_cells != 0 || interrupt_cells != 1 || !IRQ_CHIP.get()?.has_fdt_controller(parent)
        {
            continue;
        }
        let [number] = read_cells::<1>(specifier)?;
        let source = PlicSource { parent, number };
        lines.entry(source).or_insert_with(Once::new);
        routes.push(IntxRoute {
            child: masked([high, middle, low, pin], mask),
            source,
        });
    }
    Some(IntxRouting {
        mask,
        routes,
        lines,
    })
}

fn masked(cells: [u32; 4], mask: [u32; 4]) -> [u32; 4] {
    core::array::from_fn(|index| cells[index] & mask[index])
}

fn read_cells<const N: usize>(bytes: &[u8]) -> Option<[u32; N]> {
    let (cells, remainder) = bytes.as_chunks::<{ size_of::<u32>() }>();
    if !remainder.is_empty() {
        return None;
    }
    let cells: &[[u8; 4]; N] = cells.try_into().ok()?;
    Some(cells.map(u32::from_be_bytes))
}
