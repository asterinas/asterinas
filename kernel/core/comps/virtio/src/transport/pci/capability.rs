// SPDX-License-Identifier: MPL-2.0

use aster_pci::{
    capability::vendor::CapabilityVndrData, cfg_space::BarAccess, common_device::BarManager,
};
use ostd::{
    io::IoMem,
    mm::{HasPaddr, HasSize},
};

pub(super) enum VirtioPciCapability {
    Common(IoMem),
    Notify { region: IoMem, multiplier: usize },
    Isr(IoMem),
    Device(IoMem),
}

impl VirtioPciCapability {
    /// Returns a usable MMIO representation of a virtio capability.
    pub(super) fn parse(bars: &BarManager, capability: CapabilityVndrData<'_>) -> Option<Self> {
        let capability_len = u16::from(capability.read8(2).ok()?);
        let kind = capability.read8(3).ok()?;
        let required_len = match kind {
            1 | 3 | 4 => 16,
            2 => 20,
            _ => return None,
        };
        if capability_len < required_len || capability_len > capability.len() {
            return None;
        }

        let BarAccess::Memory(bar) = bars.bar(capability.read8(4).ok()?)?.acquire().ok()? else {
            return None;
        };
        let offset = capability.read32(8).ok()? as usize;
        let length = capability.read32(12).ok()? as usize;
        let end = offset.checked_add(length)?;
        if length == 0 || end > bar.size() {
            return None;
        }
        let region = bar.slice(offset..end);
        match kind {
            1 => Some(Self::Common(region)),
            2 => {
                let multiplier = capability.read32(16).ok()? as usize;
                if length < size_of::<u16>()
                    || !offset.is_multiple_of(2)
                    || !region.paddr().is_multiple_of(2)
                    || (multiplier != 0 && (multiplier < 2 || !multiplier.is_power_of_two()))
                {
                    return None;
                }
                Some(Self::Notify { region, multiplier })
            }
            3 => Some(Self::Isr(region)),
            4 if offset.is_multiple_of(4) && region.paddr().is_multiple_of(4) => {
                Some(Self::Device(region))
            }
            _ => None,
        }
    }
}
