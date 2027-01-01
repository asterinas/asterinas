// SPDX-License-Identifier: MPL-2.0

//! Initialization of the interrupt controllers.

use alloc::vec::Vec;
use core::pin::Pin;

use acpi::madt::{Madt, MadtEntry};

use super::{IRQ_CHIP, IrqChip, IsaOverride, ioapic::IoApic, pic};
use crate::{
    arch::kernel::{acpi::get_acpi_tables, apic::APIC_READY},
    boot::EARLY_BOOT_INFO_READY,
    bootstrap::{BootstrapStep, Condition},
    cpu::{CPU_FEATURES_ENABLED, local::CPU_LOCAL_READY},
    info,
    io::{IO_MEM_BUILDER_CREATED, IoMemAllocatorBuilder},
    irq::{IRQ_CHIP_READY, TRAP_HANDLING_READY},
    mm::{heap::HEAP_READY, kspace::KERNEL_PAGE_TABLE_ACTIVE},
    sync::SpinLock,
};

/// A step that initializes the I/O APICs and disables the legacy PIC.
pub(in crate::arch) struct InitIrqChip {
    pub(in crate::arch) io_mem_builder: IoMemAllocatorBuilder,
}

// SAFETY: `run_once` parses ACPI tables and maps I/O memory via the builder.
// It accesses the I/O ports and I/O memory,
// which causes virtualization exceptions in a TDX guest.
// It sets `IRQ_CHIP`, which is never cleared.
// Interrupts are acknowledged through the local APIC, so `APIC_READY` is also required.
unsafe impl BootstrapStep for InitIrqChip {
    type Output = IoMemAllocatorBuilder;

    const NAME: &'static str = "arch::irq::chip::InitIrqChip";
    const REQUIRED_CONDS: &'static [Condition] = &[
        EARLY_BOOT_INFO_READY,
        CPU_FEATURES_ENABLED,
        CPU_LOCAL_READY,
        HEAP_READY,
        KERNEL_PAGE_TABLE_ACTIVE,
        TRAP_HANDLING_READY,
        IO_MEM_BUILDER_CREATED,
        APIC_READY,
    ];
    const WILL_ADD_CONDS: &'static [Condition] = &[IRQ_CHIP_READY];

    unsafe fn run_once(self) -> Self::Output {
        let Self { io_mem_builder } = self;

        // If there are no ACPI tables, or the ACPI tables do not provide us with information about
        // the I/O APIC, we may need to find another way to determine the I/O APIC address
        // correctly and reliably (e.g., by parsing the MultiProcessor Specification, which has
        // been deprecated for a long time and may not even exist in modern hardware).
        let acpi_tables = get_acpi_tables().unwrap();
        let madt_table = acpi_tables.find_table::<Madt>().unwrap();

        init_and_disable_pic_if_present(madt_table.get());

        let mut io_apics: Vec<IoApic> = Vec::with_capacity(2);
        let mut isa_overrides = Vec::new();

        const BUS_ISA: u8 = 0; // "0 Constant, meaning ISA".

        for madt_entry in madt_table.get().entries() {
            match madt_entry {
                MadtEntry::IoApic(madt_io_apic) => {
                    let address = madt_io_apic.io_apic_address as usize;
                    let interrupt_base = madt_io_apic.global_system_interrupt_base;

                    // ACPI tables may contain buggy MADT entries. We perform checks similar to those in
                    // the Linux implementation to identify and skip these entries.
                    // Reference: <https://elixir.bootlin.com/linux/v7.2.2/source/arch/x86/kernel/apic/io_apic.c#L2672>

                    if address == 0 {
                        crate::warn!("IOAPIC address is invalid (zero), skipping");
                        continue;
                    }
                    if io_apics
                        .iter()
                        .any(|existing| existing.address() == address)
                    {
                        crate::warn!(
                            "IOAPIC address {:#x} duplicates an existing one, skipping",
                            address
                        );
                        continue;
                    }

                    // SAFETY: The base address is non-zero and is obtained from the MADTs. Therefore,
                    // it is a valid I/O APIC base address for `IoApic::new`, which performs further
                    // checks and rejects entries whose registers return all ones.
                    let Some(io_apic) = (unsafe {
                        IoApic::new(
                            madt_io_apic.io_apic_address as usize,
                            madt_io_apic.global_system_interrupt_base,
                            &io_mem_builder,
                        )
                    }) else {
                        continue;
                    };

                    let interrupt_end = io_apic.interrupt_end();
                    if io_apics.iter().any(|existing| {
                        interrupt_base <= existing.interrupt_end()
                            && interrupt_end >= existing.interrupt_base()
                    }) {
                        crate::warn!(
                            "IOAPIC {:#x} GSI range [{}-{}] conflicts with an existing IOAPIC, skipping",
                            address,
                            interrupt_base,
                            interrupt_end
                        );
                        continue;
                    }

                    io_apics.push(io_apic);
                }
                MadtEntry::InterruptSourceOverride(madt_isa_override)
                    if madt_isa_override.bus == BUS_ISA =>
                {
                    let isa_override = IsaOverride {
                        source: madt_isa_override.irq,
                        target: madt_isa_override.global_system_interrupt,
                    };
                    isa_overrides.push(isa_override);
                }
                _ => {}
            }
        }

        if isa_overrides.is_empty() {
            // TODO: QEMU MicroVM does not provide any interrupt source overrides. Therefore, the timer
            // interrupt used by the PIT will not work. Is this a bug in QEMU MicroVM? Why won't this
            // affect operating systems such as Linux?
            isa_overrides.push(IsaOverride {
                source: 0, // Timer ISA IRQ
                target: 2, // Timer GSI
            });
        }

        for isa_override in isa_overrides.iter() {
            info!(
                "IOAPIC override: ISA interrupt {} for GSI {}",
                isa_override.source, isa_override.target
            );
        }

        io_apics.sort_by_key(|io_apic| io_apic.interrupt_base());
        assert!(!io_apics.is_empty(), "No I/O APICs found");
        assert_eq!(
            io_apics[0].interrupt_base(),
            0,
            "No I/O APIC with zero interrupt base found"
        );

        let irq_chip = IrqChip {
            io_apics: SpinLock::new(io_apics.into_boxed_slice()),
            overrides: isa_overrides.into_boxed_slice(),
        };
        IRQ_CHIP.call_once(|| irq_chip);

        io_mem_builder
    }
}

fn init_and_disable_pic_if_present(madt_table: Pin<&Madt>) {
    // "A one indicates that the system also has a PC-AT-compatible dual-8259 setup. The 8259
    // vectors must be disabled (that is, masked) when enabling the ACPI APIC operation."
    const PCAT_COMPAT: u32 = 1;
    if madt_table.flags & PCAT_COMPAT != 0 || pic::probe_legacy_pic() {
        pic::init_and_disable();
    }
}
