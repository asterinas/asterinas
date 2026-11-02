// SPDX-License-Identifier: MPL-2.0

use alloc::{boxed::Box, sync::Arc};

use aster_device::{
    bus::Driver,
    common::{Attr, Error, Result},
};
use aster_pci::{
    bus::{PciBus, PciDevice, PciMatch},
    cfg_space::PciGeneralDeviceCfgOffset,
};
use ostd::{info, warn};

use super::{device::VirtioPciModernTransport, legacy::VirtioPciLegacyTransport};
use crate::{VirtioDeviceType, bus, transport::VirtioTransport};

// PCI device discovery identifiers (Virtio 1.2, section 4.1.2).
// Reference: <https://docs.oasis-open.org/virtio/virtio/v1.2/virtio-v1.2.html>
const VIRTIO_PCI_VENDOR_ID: u16 = 0x1af4;
const TRANSITIONAL_DEVICE_ID_MIN: u16 = 0x1000;
const TRANSITIONAL_DEVICE_ID_MAX: u16 = 0x103f;
const MODERN_DEVICE_ID_MIN: u16 = 0x1040;
const MODERN_DEVICE_ID_MAX: u16 = 0x107f;

pub(crate) struct VirtioPciDriver;

impl Driver<PciBus> for VirtioPciDriver {
    fn name(&self) -> &str {
        "virtio-pci"
    }

    fn match_data(&self) -> &[PciMatch] {
        &[PciMatch::Device {
            vendor: VIRTIO_PCI_VENDOR_ID,
            first: TRANSITIONAL_DEVICE_ID_MIN,
            last: MODERN_DEVICE_ID_MAX,
        }]
    }

    fn on_probe(&self, device: &Arc<PciDevice>) -> Result<()> {
        let has_vendor_cap = device.iter_vndr_capability().next().is_some();
        let pci_id = device.device_id();
        let device_id = pci_id.device_id;
        let virtio_id = match device_id {
            TRANSITIONAL_DEVICE_ID_MIN..=TRANSITIONAL_DEVICE_ID_MAX if pci_id.revision_id == 0 => {
                // Transitional functions report the VirtIO device ID in the PCI subsystem ID.
                device
                    .location()
                    .read16(PciGeneralDeviceCfgOffset::SubsystemId as u16)
            }
            MODERN_DEVICE_ID_MIN..=MODERN_DEVICE_ID_MAX if has_vendor_cap => {
                device_id - MODERN_DEVICE_ID_MIN
            }
            _ => return Err(Error::NoDriver),
        };

        let device_type = match u8::try_from(virtio_id)
            .ok()
            .and_then(|id| VirtioDeviceType::try_from(id).ok())
        {
            Some(device_type) if device_type != VirtioDeviceType::Invalid => device_type,
            _ => {
                warn!(
                    "unrecognized VirtIO device ID {virtio_id:#06x} for PCI device {device_id:#06x}"
                );
                return Err(Error::ProbeFailed);
            }
        };
        info!("found device: {device_type:?}");

        let transport: Box<dyn VirtioTransport> = if has_vendor_cap {
            Box::new(VirtioPciModernTransport::new(device.clone(), device_type))
        } else {
            Box::new(VirtioPciLegacyTransport::new(device.clone(), device_type)?)
        };

        let child = bus::device_builder(transport)
            .parent(device.clone())
            .build();

        aster_device::add_device(&child)?;
        super::push_device(child);
        Ok(())
    }

    fn on_release(&self, _device: &Arc<PciDevice>) {
        // FIXME: Stop the virtio device and release its transport resources before removal.
        panic!("virtio-pci driver removal is not supported");
    }

    fn dev_attrs(&self) -> &'static [Attr<PciDevice>] {
        &[]
    }

    fn suppress_bind_attrs(&self) -> bool {
        true
    }
}
