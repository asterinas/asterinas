// SPDX-License-Identifier: MPL-2.0

use alloc::{boxed::Box, vec::Vec};
use core::{
    fmt,
    ops::{Deref, DerefMut},
};

use ::mp_table::{Entry, InterruptKind};
use acpi::madt::{Madt, MadtEntry};
use ioapic::IoApic;
use spin::Once;

use crate::{
    Error, Result,
    arch::kernel::{acpi::get_acpi_tables, mp_table},
    info,
    io::IoMemAllocatorBuilder,
    irq::IrqLine,
    sync::SpinLock,
};

mod ioapic;
mod pic;

/// An IRQ chip.
///
/// This abstracts the hardware IRQ chips (or IRQ controllers), allowing the bus or device drivers
/// to enable [`IrqLine`]s (via, e.g., [`map_gsi_pin_to`]) regardless of the specifics of the IRQ chip.
///
/// In the x86 architecture, the underlying hardware is typically either 8259 Programmable
/// Interrupt Controller (PIC) or I/O Advanced Programmable Interrupt Controller (I/O APIC).
///
/// [`map_gsi_pin_to`]: Self::map_gsi_pin_to
pub struct IrqChip {
    io_apics: SpinLock<Box<[IoApic]>>,
    overrides: Box<[IsaOverride]>,
}

struct IsaOverride {
    /// ISA IRQ source.
    source: u8,
    /// GSI target.
    target: u32,
}

impl IrqChip {
    /// Maps an IRQ pin specified by a GSI number to an IRQ line.
    ///
    /// ACPI represents all interrupts as "flat" values known as global system interrupts (GSIs).
    /// So GSI numbers are well defined on all systems where the ACPI support is present.
    //
    // TODO: Confirm whether the interrupt numbers in the device tree on non-ACPI systems are the
    // same as the GSI numbers.
    pub fn map_gsi_pin_to(
        &'static self,
        irq_line: IrqLine,
        gsi_index: u32,
    ) -> Result<MappedIrqLine> {
        let mut io_apics = self.io_apics.lock();

        let io_apic = io_apics
            .iter_mut()
            .rev()
            .find(|io_apic| io_apic.interrupt_base() <= gsi_index)
            .unwrap();
        let index_in_io_apic = (gsi_index - io_apic.interrupt_base())
            .try_into()
            .map_err(|_| Error::InvalidArgs)?;
        io_apic.enable(index_in_io_apic, &irq_line)?;

        Ok(MappedIrqLine {
            irq_line,
            gsi_index,
            irq_chip: self,
        })
    }

    fn disable_gsi(&self, gsi_index: u32) {
        let mut io_apics = self.io_apics.lock();

        let io_apic = io_apics
            .iter_mut()
            .rev()
            .find(|io_apic| io_apic.interrupt_base() <= gsi_index)
            .unwrap();
        let index_in_io_apic = (gsi_index - io_apic.interrupt_base()) as u8;
        io_apic.disable(index_in_io_apic).unwrap();
    }

    /// Maps an IRQ pin specified by an ISA interrupt number to an IRQ line.
    ///
    /// Industry Standard Architecture (ISA) is the 16-bit internal bus of IBM PC/AT. For
    /// compatibility reasons, legacy devices such as keyboards connected via the i8042 PS/2
    /// controller still use it.
    ///
    /// This method is x86-specific.
    pub fn map_isa_pin_to(
        &'static self,
        irq_line: IrqLine,
        isa_index: u8,
    ) -> Result<MappedIrqLine> {
        let gsi_index = self
            .overrides
            .iter()
            .find(|isa_override| isa_override.source == isa_index)
            .map(|isa_override| isa_override.target)
            .unwrap_or(isa_index as u32);

        self.map_gsi_pin_to(irq_line, gsi_index)
    }

    /// Counts the number of I/O APICs.
    ///
    /// If I/O APICs are in use, this method counts how many I/O APICs are in use, otherwise, this
    /// method return zero.
    ///
    /// This method exists due to a workaround used in virtio-mmio bus probing. It should be
    /// removed once the workaround is retired. Therefore, only use this method if absolutely
    /// necessary.
    ///
    /// This method is x86-specific.
    pub fn count_io_apics(&self) -> usize {
        self.io_apics.lock().len()
    }
}

/// An [`IrqLine`] mapped to an IRQ pin managed by an [`IrqChip`].
///
/// When the object is dropped, the IRQ line will be unmapped by the IRQ chip.
pub struct MappedIrqLine {
    irq_line: IrqLine,
    gsi_index: u32,
    irq_chip: &'static IrqChip,
}

impl fmt::Debug for MappedIrqLine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MappedIrqLine")
            .field("irq_line", &self.irq_line)
            .field("gsi_index", &self.gsi_index)
            .finish_non_exhaustive()
    }
}

impl Deref for MappedIrqLine {
    type Target = IrqLine;

    fn deref(&self) -> &Self::Target {
        &self.irq_line
    }
}

impl DerefMut for MappedIrqLine {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.irq_line
    }
}

impl Drop for MappedIrqLine {
    fn drop(&mut self) {
        self.irq_chip.disable_gsi(self.gsi_index)
    }
}

/// The [`IrqChip`] singleton.
pub static IRQ_CHIP: Once<IrqChip> = Once::new();

/// The IRQ chip configuration that the firmware describes.
struct IrqChipInfo {
    io_apics: Vec<IoApicInfo>,
    isa_overrides: Vec<IsaOverrideInfo>,
    /// Whether the firmware states that the platform has a PC-AT-compatible dual-8259 PIC.
    has_pcat_compat: bool,
}

struct IoApicInfo {
    address: usize,
    /// The first GSI of the I/O APIC, or `None` to follow the previous I/O APIC, as Linux does.
    interrupt_base: Option<u32>,
}

struct IsaOverrideInfo {
    /// ISA IRQ source.
    source: u8,
    target: GsiTarget,
}

enum GsiTarget {
    Gsi(u32),
    /// A pin of the I/O APIC at `address`, whose GSI is known once its GSI base is.
    IoApicPin {
        address: usize,
        pin: u8,
    },
}

pub(in crate::arch) fn init(io_mem_builder: &IoMemAllocatorBuilder) {
    // Without a MADT, fall back to the MP tables.
    let info = info_from_madt()
        .or_else(info_from_mp_table)
        .expect("Neither the MADT nor the MP tables found");

    if info.has_pcat_compat || pic::probe_legacy_pic() {
        pic::init_and_disable();
    }

    let mut io_apics: Vec<IoApic> = Vec::with_capacity(info.io_apics.len());

    for IoApicInfo {
        address,
        interrupt_base,
    } in info.io_apics
    {
        // Firmware tables may contain buggy entries. We perform checks similar to those in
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

        let Some(interrupt_base) = interrupt_base.or_else(|| match io_apics.last() {
            Some(previous) => previous.interrupt_end().checked_add(1),
            None => Some(0),
        }) else {
            crate::warn!("IOAPIC {:#x} GSI base overflows, skipping", address);
            continue;
        };

        // SAFETY: The base address is non-zero and is obtained from the firmware tables.
        // Therefore, it is a valid I/O APIC base address for `IoApic::new`, which performs
        // further checks and rejects entries whose registers return all ones.
        let Some(io_apic) = (unsafe { IoApic::new(address, interrupt_base, io_mem_builder) })
        else {
            continue;
        };

        let interrupt_end = io_apic.interrupt_end();
        if io_apics.iter().any(|existing| {
            interrupt_base <= existing.interrupt_end() && interrupt_end >= existing.interrupt_base()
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

    let mut isa_overrides: Vec<IsaOverride> = info
        .isa_overrides
        .into_iter()
        .filter_map(|IsaOverrideInfo { source, target }| {
            let target = match target {
                GsiTarget::Gsi(gsi) => gsi,
                GsiTarget::IoApicPin { address, pin } => {
                    let Some(io_apic) = io_apics
                        .iter()
                        .find(|io_apic| io_apic.address() == address)
                    else {
                        crate::warn!(
                            "ISA interrupt {} is routed to the skipped IOAPIC {:#x}, ignoring",
                            source, address
                        );
                        return None;
                    };
                    let gsi = io_apic.interrupt_base() + u32::from(pin);
                    if gsi > io_apic.interrupt_end() {
                        crate::warn!(
                            "ISA interrupt {} is routed to the missing pin {} of IOAPIC {:#x}, ignoring",
                            source, pin, address
                        );
                        return None;
                    }
                    gsi
                }
            };
            Some(IsaOverride { source, target })
        })
        .collect();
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
}

/// Reads the IRQ chip configuration from the ACPI MADT.
fn info_from_madt() -> Option<IrqChipInfo> {
    // "A one indicates that the system also has a PC-AT-compatible dual-8259 setup. The 8259
    // vectors must be disabled (that is, masked) when enabling the ACPI APIC operation."
    const PCAT_COMPAT: u32 = 1;
    const BUS_ISA: u8 = 0; // "0 Constant, meaning ISA".

    let acpi_tables = get_acpi_tables()?;
    let madt_table = acpi_tables.find_table::<Madt>().ok()?;

    let mut io_apics = Vec::with_capacity(2);
    let mut isa_overrides = Vec::new();

    for madt_entry in madt_table.get().entries() {
        match madt_entry {
            MadtEntry::IoApic(madt_io_apic) => io_apics.push(IoApicInfo {
                address: madt_io_apic.io_apic_address as usize,
                interrupt_base: Some(madt_io_apic.global_system_interrupt_base),
            }),
            MadtEntry::InterruptSourceOverride(madt_isa_override)
                if madt_isa_override.bus == BUS_ISA =>
            {
                isa_overrides.push(IsaOverrideInfo {
                    source: madt_isa_override.irq,
                    target: GsiTarget::Gsi(madt_isa_override.global_system_interrupt),
                });
            }
            _ => {}
        }
    }

    Some(IrqChipInfo {
        io_apics,
        isa_overrides,
        has_pcat_compat: madt_table.get().flags & PCAT_COMPAT != 0,
    })
}

/// Reads the IRQ chip configuration from the MP configuration table (MPS 1.4, section 4.3).
///
/// Reference: `MP_ioapic_info` and `mp_irq_info` in Linux `arch/x86/kernel/mpparse.c`.
fn info_from_mp_table() -> Option<IrqChipInfo> {
    let config_table = mp_table::config_table()?;

    if mp_table::imcr_present() {
        // TODO: Switch the IMCR to the APIC mode, as Linux does in `imcr_pic_to_apic`.
        crate::warn!("The platform boots in PIC mode (IMCR present), which is not supported");
    }

    let mut isa_bus_ids = Vec::new();
    // The IDs and the addresses of the usable I/O APICs.
    let mut io_apic_ids = Vec::new();
    let mut io_apics = Vec::new();

    for entry in config_table.entries() {
        match entry {
            Entry::Bus(bus) if bus.is_isa() => isa_bus_ids.push(bus.id),
            Entry::IoApic(io_apic) if io_apic.is_usable => {
                let address = io_apic.address as usize;
                io_apic_ids.push((io_apic.id, address));
                io_apics.push(IoApicInfo {
                    address,
                    interrupt_base: None,
                });
            }
            _ => {}
        }
    }

    // The interrupt entries tell which I/O APIC pin each ISA IRQ is connected to.
    let mut isa_overrides = Vec::new();

    for entry in config_table.entries() {
        let Entry::IoInterrupt(interrupt) = entry else {
            continue;
        };
        if interrupt.kind != InterruptKind::Int || !isa_bus_ids.contains(&interrupt.source_bus_id) {
            continue;
        }

        // The destination ID `0xff` (all I/O APICs) is not supported.
        let Some(&(_, address)) = io_apic_ids
            .iter()
            .find(|(id, _)| *id == interrupt.destination_apic_id)
        else {
            crate::warn!(
                "ISA interrupt {} is routed to the unknown IOAPIC ID {}, ignoring",
                interrupt.source_bus_irq,
                interrupt.destination_apic_id
            );
            continue;
        };

        isa_overrides.push(IsaOverrideInfo {
            source: interrupt.source_bus_irq,
            target: GsiTarget::IoApicPin {
                address,
                pin: interrupt.destination_pin,
            },
        });
    }

    Some(IrqChipInfo {
        io_apics,
        isa_overrides,
        // The MP tables do not state it, so we probe the PIC instead.
        has_pcat_compat: false,
    })
}
