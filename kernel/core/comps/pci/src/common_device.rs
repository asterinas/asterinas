// SPDX-License-Identifier: MPL-2.0

//! PCI device common definitions or functions.

use alloc::sync::Arc;
#[cfg(target_arch = "riscv64")]
use core::sync::atomic::{AtomicBool, Ordering};

use ostd::irq::IrqLine;

use crate::{
    capability::{RawCapabilities, msix::RawCapabilityMsix, vendor::CapabilityVndrData},
    cfg_space::{
        Bar, Command, PciBridgeCfgOffset, PciCommonCfgOffset, PciGeneralDeviceCfgOffset, Status,
    },
    device_info::{PciDeviceId, PciDeviceLocation},
    mmio,
};

/// PCI common device.
///
/// This type contains a range of information and functions common to PCI devices.
#[derive(Debug)]
pub struct PciCommonDevice {
    device_id: PciDeviceId,
    location: PciDeviceLocation,
    header_type: PciHeaderType,
    bar_manager: BarManager,
    capabilities: RawCapabilities,
    #[cfg(target_arch = "riscv64")]
    intx_acquired: AtomicBool,
}

impl PciCommonDevice {
    #[cfg(target_arch = "riscv64")]
    pub(super) fn reserve_firmware_bars(
        location: PciDeviceLocation,
        reservations: &mut alloc::vec::Vec<core::ops::RangeInclusive<u64>>,
    ) {
        let Some(header) =
            PciHeaderType::try_from_raw(location.read8(PciCommonCfgOffset::HeaderType as u16))
        else {
            return;
        };
        let offset = PciCommonCfgOffset::Command as u16;
        let command = location.read16(offset);
        // Write zero to the Status half of the dword to leave its W1C bits alone.
        location.write32(offset, u32::from(command & !Command::MEMORY_SPACE.bits()));
        reservations.extend(
            BarManager::slots(header.device_type(), location)
                .filter_map(Result::ok)
                .filter_map(|(index, raw)| Bar::firmware_memory_range(&location, index, raw)),
        );
        // Enumeration restores decoding after it has validated and assigned all BARs.
    }

    /// Returns the PCI device ID.
    pub fn device_id(&self) -> &PciDeviceId {
        &self.device_id
    }

    /// Returns the PCI device location.
    pub fn location(&self) -> &PciDeviceLocation {
        &self.location
    }

    /// Returns a reference to the PCI Base Address Register (BAR) manager.
    pub fn bar_manager(&self) -> &BarManager {
        &self.bar_manager
    }

    /// Returns the PCI device type.
    pub fn device_type(&self) -> PciDeviceType {
        self.header_type.device_type()
    }

    /// Checks whether the device is a multi-function device.
    pub fn has_multi_funcs(&self) -> bool {
        self.header_type.has_multi_funcs()
    }

    /// Reads the PCI command.
    pub fn read_command(&self) -> Command {
        Command::from_bits_truncate(self.location.read16(PciCommonCfgOffset::Command as u16))
    }

    /// Writes the PCI command.
    pub fn write_command(&self, command: Command) {
        // Status shares this dword and has write-one-to-clear bits.
        self.location.write32(
            PciCommonCfgOffset::Command as u16,
            u32::from(command.bits()),
        );
    }

    /// Enables legacy PCI INTx interrupts.
    fn enable_intx_interrupt(&self) {
        self.write_command(self.read_command() & !Command::INTERRUPT_DISABLE)
    }

    /// Disables legacy PCI INTx interrupts.
    fn disable_intx_interrupt(&self) {
        self.write_command(self.read_command() | Command::INTERRUPT_DISABLE)
    }

    /// Acquires the device's INTx interrupt with delivery masked.
    ///
    /// Returns `Ok(None)` if the device has no routable INTx pin.
    pub(crate) fn acquire_intx(
        device: &Arc<crate::bus::PciDevice>,
    ) -> ostd::Result<Option<PciIntx>> {
        #[cfg(target_arch = "riscv64")]
        {
            let Some(line) = crate::arch::intx_irq(&device.location)? else {
                return Ok(None);
            };
            if device.intx_acquired.swap(true, Ordering::Acquire) {
                return Err(ostd::Error::AccessDenied);
            }
            device.disable_intx_interrupt();
            if let Some(msix) = device.raw_msix_capability()
                && let Err(error) = msix.disable_for_intx(device)
            {
                device.intx_acquired.store(false, Ordering::Release);
                return Err(error);
            }
            device.capabilities.disable_msi(device);
            Ok(Some(PciIntx {
                device: Arc::clone(device),
                line: Some(line),
            }))
        }

        #[cfg(not(target_arch = "riscv64"))]
        {
            let _ = device;
            Ok(None)
        }
    }

    /// Reads the PCI status.
    pub fn read_status(&self) -> Status {
        Status::from_bits_truncate(self.location.read16(PciCommonCfgOffset::Status as u16))
    }

    /// Returns the raw MSI-X capability, if present.
    pub(crate) fn raw_msix_capability(&self) -> Option<&RawCapabilityMsix> {
        self.capabilities.msix()
    }

    /// Gets access to the vendor-specific capability data.
    pub fn iter_vndr_capability(&self) -> impl Iterator<Item = CapabilityVndrData<'_>> {
        self.capabilities.iter_vndr_data(self)
    }

    pub(super) fn new(location: PciDeviceLocation) -> Option<Self> {
        if location.read16(0) == 0xFFFF {
            // No device.
            return None;
        }

        let device_id = PciDeviceId::new(location);

        let mut header_type =
            PciHeaderType::try_from_raw(location.read8(PciCommonCfgOffset::HeaderType as u16))?;
        if let PciDeviceType::PciToPciBridge(primary_bus, secondary_bus, subordinate_bus) =
            &mut header_type.device_type
        {
            *primary_bus = location.read8(PciBridgeCfgOffset::PrimaryBusNumber as u16);
            *secondary_bus = location.read8(PciBridgeCfgOffset::SecondaryBusNumber as u16);
            *subordinate_bus = location.read8(PciBridgeCfgOffset::SubordinateBusNumber as u16);
        }

        let bar_manager = BarManager {
            bars: [const { None }; 6],
        };
        let capabilities = RawCapabilities::default();

        let mut device = Self {
            device_id,
            location,
            header_type,
            bar_manager,
            capabilities,
            #[cfg(target_arch = "riscv64")]
            intx_acquired: AtomicBool::new(false),
        };

        // While setting up the BARs, we need to ensure that
        // "Decode (I/O or memory) of the appropriate address space is disabled via the Command
        // Register before sizing a Base Address register."
        let command_val = device.read_command() | Command::BUS_MASTER;
        device.write_command(command_val - (Command::MEMORY_SPACE | Command::IO_SPACE));
        match BarManager::new(device.header_type.device_type(), location) {
            Ok(bar_manager) => device.bar_manager = bar_manager,
            Err((index, error)) => {
                device.write_command(
                    command_val - (Command::MEMORY_SPACE | Command::IO_SPACE | Command::BUS_MASTER),
                );
                ostd::warn!(
                    "PCI {:?}: cannot set up memory BAR {}: {:?}",
                    location,
                    index,
                    error
                );
                return None;
            }
        }
        device.write_command(command_val | (Command::MEMORY_SPACE | Command::IO_SPACE));

        device.capabilities = RawCapabilities::parse(&device);

        Some(device)
    }
}

/// Owns a PCI function's INTx activation and its registered IRQ callback.
pub struct PciIntx {
    device: Arc<crate::bus::PciDevice>,
    line: Option<IrqLine>,
}

impl PciIntx {
    /// Registers the handler before unmasking INTx at the device.
    pub fn on_active(
        &mut self,
        callback: impl Fn(&ostd::arch::trap::TrapFrame) + Send + Sync + 'static,
    ) {
        self.line.as_mut().unwrap().on_active(callback);
        self.device.enable_intx_interrupt();
    }
}

impl Drop for PciIntx {
    fn drop(&mut self) {
        self.device.disable_intx_interrupt();
        // Drop this handle's callbacks before another owner can acquire the function.
        #[cfg(target_arch = "riscv64")]
        {
            drop(self.line.take());
            self.device.intx_acquired.store(false, Ordering::Release);
        }
    }
}

/// The header type field of a PCI device struct in the PCI configuration space.
///
/// A header type is comprised of two pieces of information:
/// 1. The device type ([`PciDeviceType`]);
/// 2. Whether the device has multiple functions (`bool`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PciHeaderType {
    device_type: PciDeviceType,
    has_multi_funcs: bool,
}

impl PciHeaderType {
    /// Converts a byte into a header type.
    ///
    /// According to the PCI specification, the encoding of a header type is as follows:
    /// - Bit 0-6 encodes the raw value of `PciDeviceType`;
    /// - Bit 7 indicates whether the PCI device has multiple functions.
    fn try_from_raw(raw: u8) -> Option<Self> {
        let device_type = PciDeviceType::try_from_raw(raw & 0x7F)?;
        let has_multi_funcs = (raw & 0x80) != 0;

        Some(Self {
            device_type,
            has_multi_funcs,
        })
    }

    /// Returns the device type.
    fn device_type(self) -> PciDeviceType {
        self.device_type
    }

    /// Returns whether the device has multiple functions.
    fn has_multi_funcs(self) -> bool {
        self.has_multi_funcs
    }
}

/// Represents the type of PCI device, determined by the device's header type.
///
/// Used to distinguish between general devices, PCI-to-PCI bridges, and PCI-to-Cardbus bridges.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PciDeviceType {
    /// General PCI device (header type 0x00).
    GeneralDevice,
    /// PCI-to-PCI bridge (header type 0x01).
    /// Contains the primary, secondary, and subordinate bus numbers.
    PciToPciBridge(u8, u8, u8),
    /// PCI-to-Cardbus bridge (header type 0x02).
    PciToCardbusBridge,
}

impl PciDeviceType {
    /// Converts a raw header type value into a `PciDeviceType`.
    pub fn try_from_raw(raw: u8) -> Option<Self> {
        match raw {
            0x00 => Some(PciDeviceType::GeneralDevice),
            0x01 => Some(PciDeviceType::PciToPciBridge(0, 0, 0)),
            0x02 => Some(PciDeviceType::PciToCardbusBridge),
            _ => None,
        }
    }
}

/// Base Address Register (BAR) manager.
#[derive(Debug)]
pub struct BarManager {
    /// There are at most 6 BARs in PCI device.
    bars: [Option<Bar>; 6],
}

impl BarManager {
    /// Gains access to the BAR space and returns `None` if that BAR is absent.
    pub fn bar(&self, idx: u8) -> Option<&Bar> {
        self.bars.get(usize::from(idx))?.as_ref()
    }

    /// Parses the BAR space by PCI device location.
    fn new(
        device_type: PciDeviceType,
        location: PciDeviceLocation,
    ) -> Result<Self, (u8, ostd::Error)> {
        let manager =
            mmio::allocate_bars(|allocation| Self::plan(device_type, location, allocation))?;
        for (index, bar) in manager.bars.iter().enumerate() {
            if let Some(Bar::Memory(bar)) = bar {
                bar.program(&location, index as u8);
            }
        }
        Ok(manager)
    }

    fn plan(
        device_type: PciDeviceType,
        location: PciDeviceLocation,
        allocation: &mut mmio::BarAllocation<'_>,
    ) -> Result<Self, (u8, ostd::Error)> {
        let mut bars = [None, None, None, None, None, None];
        for slot in Self::slots(device_type, location) {
            let (index, raw) = match slot {
                Ok(slot) => slot,
                Err(index) if cfg!(target_arch = "riscv64") => {
                    return Err((index, ostd::Error::InvalidArgs));
                }
                Err(_) => continue,
            };
            match Bar::new(location, index, raw, allocation) {
                Ok(bar) => bars[index as usize] = bar,
                Err(error) if cfg!(target_arch = "riscv64") && Bar::is_memory(raw) => {
                    return Err((index, error));
                }
                Err(_) => {}
            }
        }
        Ok(Self { bars })
    }

    fn slots(
        device_type: PciDeviceType,
        location: PciDeviceLocation,
    ) -> impl Iterator<Item = Result<(u8, u32), u8>> {
        let max = match device_type {
            PciDeviceType::GeneralDevice => 6,
            PciDeviceType::PciToPciBridge(_, _, _) => 2,
            PciDeviceType::PciToCardbusBridge => 0,
        };
        let mut index = 0;
        core::iter::from_fn(move || {
            if index >= max {
                return None;
            }
            let offset = PciGeneralDeviceCfgOffset::Bar0 as u16 + u16::from(index) * 4;
            let raw = location.read32(offset);
            let slot = index;
            index += Bar::slot_width(raw);
            Some(if index <= max {
                Ok((slot, raw))
            } else {
                Err(slot)
            })
        })
    }
}
