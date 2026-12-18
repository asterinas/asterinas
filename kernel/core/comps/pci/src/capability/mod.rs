// SPDX-License-Identifier: MPL-2.0

//! PCI device capabilities.

use alloc::vec::Vec;

use align_ext::AlignExt;
use int_to_c_enum::TryFromInt;

use self::{
    msix::RawCapabilityMsix,
    vendor::{CapabilityVndrData, RawCapabilityVndr},
};
use crate::{
    cfg_space::{PciGeneralDeviceCfgOffset, Status},
    common_device::PciCommonDevice,
};

pub mod msix;
pub mod vendor;

/// Raw PCI Capabilities.
#[derive(Debug, Default)]
pub(super) struct RawCapabilities {
    #[cfg(target_arch = "riscv64")]
    msi_ptr: Option<u16>,
    msix: Option<RawCapabilityMsix>,
    vndr: Vec<RawCapabilityVndr>,
}

/// PCI capability types.
#[repr(u8)]
#[derive(Clone, Copy, Debug, TryFromInt)]
enum CapabilityType {
    /// Power Management
    Pm = 0x01,
    /// Accelerated Graphics Part
    Agp = 0x02,
    /// Vital Product Data
    Vpd = 0x03,
    /// Slot Identification
    SlotId = 0x04,
    /// Message Signalled Interrupts
    Msi = 0x05,
    /// CompactPCI HotSwap
    Chswp = 0x06,
    /// PCI-X
    PciX = 0x07,
    /// HyperTransport
    Hp = 0x08,
    /// Vendor-Specific
    Vndr = 0x09,
    /// Debug port
    Dbg = 0x0A,
    /// CompactPCI Central Resource Control
    Ccrc = 0x0B,
    /// PCI Standard Hot-Plug Controller
    Shpc = 0x0C,
    /// Bridge subsystem vendor/device ID
    Ssvid = 0x0D,
    /// AGP Target PCI-PCI bridge
    Agp3 = 0x0E,
    /// Secure Device
    Secdev = 0x0F,
    /// PCI Express
    Exp = 0x10,
    /// MSI-X
    Msix = 0x11,
    /// SATA Data/Index Conf
    Sata = 0x12,
    /// PCI Advanced Features
    Af = 0x13,
    /// Enhanced Allocation
    Ea = 0x14,
}

impl RawCapabilities {
    /// The top of the capability position.
    const CAPABILITY_END: u16 = 0x100;
    const CAPABILITY_START: u16 = 0x40;

    /// Parses the capabilities of the PCI device.
    pub(super) fn parse(dev: &PciCommonDevice) -> Self {
        if !dev.read_status().contains(Status::CAPABILITIES_LIST) {
            return Self::default();
        }

        // The offset of the first capability pointer is the same for PCI general devices and PCI
        // bridge devices.
        const CAP_OFFSET: u16 = PciGeneralDeviceCfgOffset::CapabilitiesPointer as u16;
        let mut cap_ptr =
            (dev.location().read8(CAP_OFFSET) as u16).align_down(align_of::<u32>() as _);
        let mut cap_ptr_vec = Vec::new();

        // Read all capability pointers so that it is easy for us to get the length of each
        // capability.
        while cap_ptr >= Self::CAPABILITY_START && !cap_ptr_vec.contains(&cap_ptr) {
            cap_ptr_vec.push(cap_ptr);
            cap_ptr = (dev.location().read8(cap_ptr + 1) as u16).align_down(align_of::<u32>() as _);
        }

        let mut caps = Self::default();
        for &cap_ptr in &cap_ptr_vec {
            // The linked list describes preference order, which can differ from
            // the layout used to bound accesses to each capability.
            let end = cap_ptr_vec
                .iter()
                .copied()
                .filter(|&next| next > cap_ptr)
                .min()
                .unwrap_or(Self::CAPABILITY_END);
            let length = end - cap_ptr;
            let raw_cap_type = dev.location().read8(cap_ptr);

            let Ok(cap_type) = CapabilityType::try_from(raw_cap_type) else {
                continue;
            };
            match cap_type {
                #[cfg(target_arch = "riscv64")]
                CapabilityType::Msi if length >= 4 && caps.msi_ptr.is_none() => {
                    caps.msi_ptr = Some(cap_ptr);
                }
                CapabilityType::Msix if length >= 12 => {
                    // "More than one MSI-X Capability structure per Function is prohibited."
                    if caps.msix.is_some() {
                        ostd::warn!(
                            "superfluous MSI-X Capability structures at {:?} are ignored",
                            dev.location()
                        );
                        continue;
                    }
                    caps.msix = Some(RawCapabilityMsix::parse(dev, cap_ptr));
                }
                CapabilityType::Vndr => {
                    caps.vndr.push(RawCapabilityVndr::new(cap_ptr, length));
                }
                _ => {}
            }
        }

        caps
    }

    #[cfg(target_arch = "riscv64")]
    pub(super) fn disable_msi(&self, device: &PciCommonDevice) {
        if let Some(ptr) = self.msi_ptr {
            const MESSAGE_CONTROL: u16 = 2;
            const MSI_ENABLE: u16 = 1;
            let offset = ptr + MESSAGE_CONTROL;
            let location = device.location();
            let control = location.read16(offset);
            if control & MSI_ENABLE != 0 {
                location.write16(offset, control & !MSI_ENABLE);
            }
        }
    }

    /// Returns the raw MSI-X capability, if present.
    pub(super) fn msix(&self) -> Option<&RawCapabilityMsix> {
        self.msix.as_ref()
    }

    /// Iterates over [`CapabilityVndrData`] instances.
    pub(super) fn iter_vndr_data<'a>(
        &'a self,
        device: &'a PciCommonDevice,
    ) -> impl Iterator<Item = CapabilityVndrData<'a>> {
        self.vndr
            .iter()
            .map(move |raw_vndr| CapabilityVndrData::new(device, raw_vndr))
    }
}
