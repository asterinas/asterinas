// SPDX-License-Identifier: MPL-2.0

//! Initialization of the ACPI information.

use core::num::NonZeroU8;

use acpi::{address::AddressSpace, fadt::Fadt, mcfg::Mcfg};

use super::{ACPI_INFO, AcpiInfo, PciEcamRegion, get_acpi_tables};
use crate::{
    boot::EARLY_BOOT_INFO_READY,
    bootstrap::{BootstrapStep, Condition},
    info,
    mm::kspace::KERNEL_PAGE_TABLE_ACTIVE,
};

/// The information provided by the ACPI tables is ready in [`ACPI_INFO`].
pub(in crate::arch) const ACPI_INFO_READY: Condition =
    Condition::global("arch::kernel::acpi::ACPI_INFO_READY");

/// A step that collects information from the ACPI tables into [`ACPI_INFO`].
pub(in crate::arch) struct InitAcpiInfo;

// SAFETY: `run_once` parses the ACPI tables, whose address is in the early boot information.
// The tables can be anywhere in the physical memory,
// so the complete linear mapping in the kernel page table is needed.
// It sets `ACPI_INFO`, which is never cleared.
unsafe impl BootstrapStep for InitAcpiInfo {
    type Output = ();

    const NAME: &'static str = "arch::kernel::acpi::InitAcpiInfo";
    const REQUIRED_CONDS: &'static [Condition] = &[EARLY_BOOT_INFO_READY, KERNEL_PAGE_TABLE_ACTIVE];
    const WILL_ADD_CONDS: &'static [Condition] = &[ACPI_INFO_READY];

    unsafe fn run_once(self) {
        let mut acpi_info = AcpiInfo {
            century_register: None,
            boot_flags: None,
            reset_port_and_val: None,
            pci_ecam_region: None,
        };

        let Some(acpi_tables) = get_acpi_tables() else {
            ACPI_INFO.call_once(|| acpi_info);
            return;
        };

        if let Ok(fadt) = acpi_tables.find_table::<Fadt>() {
            // A zero means that the century register does not exist.
            acpi_info.century_register = NonZeroU8::new(fadt.century);
            acpi_info.boot_flags = Some(fadt.iapc_boot_arch);
            if let Ok(reset_reg) = fadt.reset_register()
                && reset_reg.address_space == AddressSpace::SystemIo
                && let Ok(reset_port) = reset_reg.address.try_into()
            {
                acpi_info.reset_port_and_val = Some((reset_port, fadt.reset_value));
            }
        };

        if let Ok(mcfg) = acpi_tables.find_table::<Mcfg>()
            // TODO: Support multiple PCIe segment groups instead of assuming only one
            // PCIe segment group is in use.
            && let Some(mcfg_entry) = mcfg.entries().first()
        {
            acpi_info.pci_ecam_region = Some(PciEcamRegion {
                base_address: mcfg_entry.base_address,
                bus_start: mcfg_entry.bus_number_start,
                bus_end: mcfg_entry.bus_number_end,
            });
        }

        info!("Collected information {:?}", acpi_info);

        ACPI_INFO.call_once(|| acpi_info);
    }
}
