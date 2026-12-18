// SPDX-License-Identifier: MPL-2.0

//! PCI bus access

use core::ops::RangeInclusive;

use ostd::{Error, arch::boot::DEVICE_TREE, io::IoMem, mm::VmIoOnce, warn};
use spin::Once;

use crate::{PciDeviceLocation, host_fdt::PciHost};

mod intx;

pub(crate) fn intx_irq(location: &PciDeviceLocation) -> ostd::Result<Option<ostd::irq::IrqLine>> {
    intx::intx_irq(location)
}

static PCI_ECAM_CFG_SPACE: Once<IoMem> = Once::new();

pub(crate) fn write32(location: &PciDeviceLocation, offset: u32, value: u32) -> Result<(), Error> {
    if offset > PCI_ECAM_MAX_OFFSET {
        return Err(Error::InvalidArgs);
    }
    PCI_ECAM_CFG_SPACE.get().ok_or(Error::IoError)?.write_once(
        (encode_as_address_offset(location) | offset) as usize,
        &value,
    )
}

pub(crate) fn read32(location: &PciDeviceLocation, offset: u32) -> Result<u32, Error> {
    if offset > PCI_ECAM_MAX_OFFSET {
        return Err(Error::InvalidArgs);
    }
    PCI_ECAM_CFG_SPACE
        .get()
        .ok_or(Error::IoError)?
        .read_once((encode_as_address_offset(location) | offset) as usize)
}

/// The maximum offset in the 12-bit configuration space when using [`encode_as_address_offset`].
const PCI_ECAM_MAX_OFFSET: u32 = 0xffc;

const PCI_ECAM_BUS_SHIFT: u32 = 20;
const PCI_ECAM_DEVICE_SHIFT: u32 = 15;
const PCI_ECAM_FUNCTION_SHIFT: u32 = 12;

/// Encodes the bus, device, and function into an address offset in the PCI MMIO region.
fn encode_as_address_offset(location: &PciDeviceLocation) -> u32 {
    // We only support ECAM here for RISC-V platforms. Offsets are from
    // <https://www.kernel.org/doc/Documentation/devicetree/bindings/pci/host-generic-pci.txt>.
    ((location.bus as u32) << PCI_ECAM_BUS_SHIFT)
        | ((location.device as u32) << PCI_ECAM_DEVICE_SHIFT)
        | ((location.function as u32) << PCI_ECAM_FUNCTION_SHIFT)
}

/// Initializes the platform-specific module for accessing the PCI configuration space.
///
/// Returns a range for the PCI bus number, or [`None`] if there is no PCI bus.
pub(crate) fn init() -> Option<RangeInclusive<u8>> {
    // We follow the Linux's PCI device tree to obtain the register information
    // about the PCI bus. See also the specification at
    // <https://www.kernel.org/doc/Documentation/devicetree/bindings/pci/host-generic-pci.txt>.
    //
    // TODO: Support multiple PCIe segment groups instead of assuming only one
    // PCIe segment group is in use.
    let Some((host, bus_range, io_mem)) = PciHost::find(DEVICE_TREE.get()?, PCI_ECAM_BUS_SHIFT)
    else {
        warn!("no usable generic PCI host controller found in the device tree");
        return None;
    };
    PCI_ECAM_CFG_SPACE.call_once(|| io_mem);

    intx::init(&host.node, &bus_range);
    crate::mmio::init_from_fdt(&host);

    Some(bus_range)
}

// MSI-X requires an interrupt controller that can receive and deliver MSIs.
pub(crate) const MSIX_DEFAULT_MSG_ADDR: Option<u32> = None;

pub(crate) fn construct_remappable_msix_address(_remapping_index: u32) -> u32 {
    unimplemented!()
}
