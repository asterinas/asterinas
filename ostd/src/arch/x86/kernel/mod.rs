// SPDX-License-Identifier: MPL-2.0

//! Architecture kernel module.
//
// TODO: The purpose of this module is too ambiguous. We should split it up and move its submodules
// to more suitable locations.

pub(super) mod acpi;
pub(super) mod apic;
pub(super) mod kvm_clock;
pub(super) mod mp_table;
pub(super) mod tsc;

pub use acpi::{ACPI_INFO, AcpiInfo};
pub use kvm_clock::{PvclockTimeSnapshot, read_pvclock_time_snapshot, read_wall_clock_epoch};
