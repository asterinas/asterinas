// SPDX-License-Identifier: MPL-2.0

//! The MP configuration table (MPS 1.4, sections 4.2 and 4.3).

use crate::{Error, Result, is_checksum_valid, read_array, read_u8, read_u16, read_u32};

/// A validated MP configuration table (MPS 1.4, section 4.2), without the extended table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConfigTable<'a> {
    entry_bytes: &'a [u8],
}

impl<'a> ConfigTable<'a> {
    pub const SIGNATURE: [u8; 4] = *b"PCMP";
    pub const HEADER_SIZE: usize = 44;

    /// Parses the table at the start of `bytes` and validates all its entries.
    pub fn parse(bytes: &'a [u8]) -> Result<Self> {
        let base_table_length = Self::base_table_length(bytes)?;
        let base_table = bytes.get(..base_table_length).ok_or(Error::Truncated)?;
        if !is_checksum_valid(base_table) {
            return Err(Error::BadChecksum);
        }

        // The entry count field is ignored, as in Linux: libkrun leaves it zeroed.
        let entry_bytes = base_table
            .get(Self::HEADER_SIZE..)
            .ok_or(Error::Truncated)?;
        validate_entries(entry_bytes)?;

        Ok(Self { entry_bytes })
    }

    /// Returns the length of the base table, read from the header at the start of `bytes`.
    pub fn base_table_length(bytes: &[u8]) -> Result<usize> {
        let header = bytes.get(..Self::HEADER_SIZE).ok_or(Error::Truncated)?;
        if read_array::<4>(header, 0)? != Self::SIGNATURE {
            return Err(Error::BadSignature);
        }

        let base_table_length = usize::from(read_u16(header, 4)?);
        if base_table_length < Self::HEADER_SIZE {
            return Err(Error::BadLength);
        }
        Ok(base_table_length)
    }

    /// Returns an iterator over the entries of the base table, in table order.
    pub fn entries(&self) -> Entries<'a> {
        Entries {
            remaining: self.entry_bytes,
        }
    }
}

fn validate_entries(mut remaining: &[u8]) -> Result<()> {
    while !remaining.is_empty() {
        let (_, size) = decode_entry(remaining)?;
        remaining = remaining.get(size..).ok_or(Error::Truncated)?;
    }
    Ok(())
}

/// An iterator over the entries of a [`ConfigTable`].
#[derive(Clone, Debug)]
pub struct Entries<'a> {
    remaining: &'a [u8],
}

impl Iterator for Entries<'_> {
    type Item = Entry;

    fn next(&mut self) -> Option<Entry> {
        // `ConfigTable::parse` has validated the entries, so this error cannot happen.
        let Ok((entry, size)) = decode_entry(self.remaining) else {
            self.remaining = &[];
            return None;
        };
        self.remaining = self.remaining.get(size..).unwrap_or(&[]);
        Some(entry)
    }
}

/// An entry of the base MP configuration table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    /// A processor (entry type 0).
    Processor(Processor),
    /// A bus (entry type 1).
    Bus(Bus),
    /// An I/O APIC (entry type 2).
    IoApic(IoApic),
    /// The connection of an interrupt source to an I/O APIC pin (entry type 3).
    IoInterrupt(InterruptEntry),
    /// The connection of an interrupt source to a local APIC `LINTIN` pin (entry type 4).
    LocalInterrupt(InterruptEntry),
}

const ENTRY_TYPE_PROCESSOR: u8 = 0;
const ENTRY_TYPE_BUS: u8 = 1;
const ENTRY_TYPE_IO_APIC: u8 = 2;
const ENTRY_TYPE_IO_INTERRUPT: u8 = 3;
const ENTRY_TYPE_LOCAL_INTERRUPT: u8 = 4;

const PROCESSOR_ENTRY_SIZE: usize = 20;
const OTHER_ENTRY_SIZE: usize = 8;

/// Decodes the entry at the start of `bytes` and returns it with its size in bytes.
fn decode_entry(bytes: &[u8]) -> Result<(Entry, usize)> {
    let entry_type = read_u8(bytes, 0)?;
    let size = match entry_type {
        ENTRY_TYPE_PROCESSOR => PROCESSOR_ENTRY_SIZE,
        ENTRY_TYPE_BUS
        | ENTRY_TYPE_IO_APIC
        | ENTRY_TYPE_IO_INTERRUPT
        | ENTRY_TYPE_LOCAL_INTERRUPT => OTHER_ENTRY_SIZE,
        unknown => return Err(Error::UnknownEntryType(unknown)),
    };
    let bytes = bytes.get(..size).ok_or(Error::Truncated)?;

    let entry = match entry_type {
        ENTRY_TYPE_PROCESSOR => Entry::Processor(Processor::decode(bytes)?),
        ENTRY_TYPE_BUS => Entry::Bus(Bus::decode(bytes)?),
        ENTRY_TYPE_IO_APIC => Entry::IoApic(IoApic::decode(bytes)?),
        ENTRY_TYPE_IO_INTERRUPT => Entry::IoInterrupt(InterruptEntry::decode(bytes)?),
        ENTRY_TYPE_LOCAL_INTERRUPT => Entry::LocalInterrupt(InterruptEntry::decode(bytes)?),
        unknown => return Err(Error::UnknownEntryType(unknown)),
    };
    Ok((entry, size))
}

/// A processor entry (MPS 1.4, section 4.3.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Processor {
    /// Whether the processor is usable.
    pub is_enabled: bool,
}

impl Processor {
    const FLAG_ENABLED: u8 = 1 << 0;

    fn decode(bytes: &[u8]) -> Result<Self> {
        Ok(Self {
            is_enabled: read_u8(bytes, 3)? & Self::FLAG_ENABLED != 0,
        })
    }
}

/// A bus entry (MPS 1.4, section 4.3.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bus {
    /// The bus ID, which the interrupt entries refer to.
    pub id: u8,
    /// The bus type, as ASCII padded with spaces (e.g., `ISA   ` or `PCI   `).
    pub bus_type: [u8; 6],
}

impl Bus {
    pub const TYPE_ISA: [u8; 6] = *b"ISA   ";

    pub fn is_isa(&self) -> bool {
        self.bus_type == Self::TYPE_ISA
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        Ok(Self {
            id: read_u8(bytes, 1)?,
            bus_type: read_array(bytes, 2)?,
        })
    }
}

/// An I/O APIC entry (MPS 1.4, section 4.3.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IoApic {
    /// The ID of the I/O APIC, which the I/O interrupt entries refer to.
    pub id: u8,
    /// Whether the I/O APIC is usable.
    pub is_usable: bool,
    /// The physical base address of the I/O APIC registers.
    pub address: u32,
}

impl IoApic {
    const FLAG_USABLE: u8 = 1 << 0;

    fn decode(bytes: &[u8]) -> Result<Self> {
        Ok(Self {
            id: read_u8(bytes, 1)?,
            is_usable: read_u8(bytes, 3)? & Self::FLAG_USABLE != 0,
            address: read_u32(bytes, 4)?,
        })
    }
}

/// An I/O interrupt or local interrupt entry (MPS 1.4, sections 4.3.4 and 4.3.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InterruptEntry {
    pub kind: InterruptKind,
    pub polarity: Polarity,
    pub trigger_mode: TriggerMode,
    /// The ID of the source bus (see [`Bus::id`]).
    pub source_bus_id: u8,
    /// The interrupt on the source bus (for an ISA bus, the IRQ number).
    pub source_bus_irq: u8,
    /// The destination APIC ID: an I/O APIC, or a local APIC for local interrupts.
    pub destination_apic_id: u8,
    /// The destination pin: an I/O APIC pin (`INTINn`), or a local APIC pin (`LINTINn`).
    pub destination_pin: u8,
}

impl InterruptEntry {
    fn decode(bytes: &[u8]) -> Result<Self> {
        let flags = read_u16(bytes, 2)?;
        Ok(Self {
            kind: InterruptKind::from_raw(read_u8(bytes, 1)?)?,
            polarity: Polarity::from_flags(flags)?,
            trigger_mode: TriggerMode::from_flags(flags)?,
            source_bus_id: read_u8(bytes, 4)?,
            source_bus_irq: read_u8(bytes, 5)?,
            destination_apic_id: read_u8(bytes, 6)?,
            destination_pin: read_u8(bytes, 7)?,
        })
    }
}

/// The kind of an interrupt (MPS 1.4, table 4-8).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InterruptKind {
    /// A vectored interrupt; the vector comes from the APIC redirection table.
    Int,
    /// A non-maskable interrupt.
    Nmi,
    /// A system management interrupt.
    Smi,
    /// A vectored interrupt; the vector comes from an external 8259A-compatible controller.
    ExtInt,
}

impl InterruptKind {
    fn from_raw(raw: u8) -> Result<Self> {
        match raw {
            0 => Ok(Self::Int),
            1 => Ok(Self::Nmi),
            2 => Ok(Self::Smi),
            3 => Ok(Self::ExtInt),
            _ => Err(Error::ReservedValue),
        }
    }
}

/// The polarity of an interrupt signal (MPS 1.4, table 4-9, bits 0-1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Polarity {
    /// The polarity that the specification of the source bus defines.
    ConformsToBus,
    ActiveHigh,
    ActiveLow,
}

impl Polarity {
    const MASK: u16 = 0b11;

    fn from_flags(flags: u16) -> Result<Self> {
        match flags & Self::MASK {
            0b00 => Ok(Self::ConformsToBus),
            0b01 => Ok(Self::ActiveHigh),
            0b11 => Ok(Self::ActiveLow),
            _ => Err(Error::ReservedValue),
        }
    }
}

/// The trigger mode of an interrupt signal (MPS 1.4, table 4-9, bits 2-3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TriggerMode {
    /// The trigger mode that the specification of the source bus defines.
    ConformsToBus,
    Edge,
    Level,
}

impl TriggerMode {
    const SHIFT: u16 = 2;
    const MASK: u16 = 0b11;

    fn from_flags(flags: u16) -> Result<Self> {
        match (flags >> Self::SHIFT) & Self::MASK {
            0b00 => Ok(Self::ConformsToBus),
            0b01 => Ok(Self::Edge),
            0b11 => Ok(Self::Level),
            _ => Err(Error::ReservedValue),
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::test_util::{LIBKRUN_IO_APIC_ADDRESS, TableBuilder, libkrun_table, set_checksum};

    const CHECKSUM_OFFSET: usize = 7;

    fn count_entries(table: &ConfigTable) -> (usize, usize, usize, usize, usize) {
        let mut counts = (0, 0, 0, 0, 0);
        for entry in table.entries() {
            match entry {
                Entry::Processor(_) => counts.0 += 1,
                Entry::Bus(_) => counts.1 += 1,
                Entry::IoApic(_) => counts.2 += 1,
                Entry::IoInterrupt(_) => counts.3 += 1,
                Entry::LocalInterrupt(_) => counts.4 += 1,
            }
        }
        counts
    }

    #[test]
    fn libkrun_table_with_one_cpu() {
        let bytes = libkrun_table(1, 24);
        let table = ConfigTable::parse(&bytes).unwrap();
        assert_eq!(count_entries(&table), (1, 1, 1, 24, 2));
    }

    #[test]
    fn libkrun_table_with_four_cpus() {
        let bytes = libkrun_table(4, 24);
        let table = ConfigTable::parse(&bytes).unwrap();

        let processors: Vec<Processor> = table
            .entries()
            .filter_map(|entry| match entry {
                Entry::Processor(processor) => Some(processor),
                _ => None,
            })
            .collect();
        assert_eq!(processors.len(), 4);
        assert!(processors.iter().all(|processor| processor.is_enabled));
    }

    #[test]
    fn libkrun_bus_and_io_apic() {
        let bytes = libkrun_table(2, 24);
        let table = ConfigTable::parse(&bytes).unwrap();

        let bus = table.entries().find_map(|entry| match entry {
            Entry::Bus(bus) => Some(bus),
            _ => None,
        });
        let bus = bus.unwrap();
        assert_eq!(bus.id, 0);
        assert!(bus.is_isa());

        let io_apic = table.entries().find_map(|entry| match entry {
            Entry::IoApic(io_apic) => Some(io_apic),
            _ => None,
        });
        assert_eq!(
            io_apic,
            Some(IoApic {
                id: 3,
                is_usable: true,
                address: LIBKRUN_IO_APIC_ADDRESS,
            })
        );
    }

    #[test]
    fn libkrun_interrupts() {
        let bytes = libkrun_table(2, 24);
        let table = ConfigTable::parse(&bytes).unwrap();

        let io_interrupts: Vec<InterruptEntry> = table
            .entries()
            .filter_map(|entry| match entry {
                Entry::IoInterrupt(interrupt) => Some(interrupt),
                _ => None,
            })
            .collect();
        assert_eq!(io_interrupts.len(), 24);
        for (pin, interrupt) in io_interrupts.iter().enumerate() {
            assert_eq!(interrupt.kind, InterruptKind::Int);
            assert_eq!(interrupt.polarity, Polarity::ConformsToBus);
            assert_eq!(interrupt.trigger_mode, TriggerMode::ConformsToBus);
            assert_eq!(interrupt.source_bus_id, 0);
            assert_eq!(usize::from(interrupt.source_bus_irq), pin);
            assert_eq!(interrupt.destination_apic_id, 3);
            assert_eq!(usize::from(interrupt.destination_pin), pin);
        }

        let local_interrupts: Vec<InterruptEntry> = table
            .entries()
            .filter_map(|entry| match entry {
                Entry::LocalInterrupt(interrupt) => Some(interrupt),
                _ => None,
            })
            .collect();
        assert_eq!(local_interrupts.len(), 2);
        assert_eq!(local_interrupts[0].kind, InterruptKind::ExtInt);
        assert_eq!(local_interrupts[0].destination_pin, 0);
        assert_eq!(local_interrupts[1].kind, InterruptKind::Nmi);
        assert_eq!(local_interrupts[1].destination_apic_id, 0xff);
        assert_eq!(local_interrupts[1].destination_pin, 1);
    }

    #[test]
    fn largest_libkrun_table() {
        let bytes = libkrun_table(254, 24);
        let table = ConfigTable::parse(&bytes).unwrap();
        assert_eq!(count_entries(&table), (254, 1, 1, 24, 2));
    }

    #[test]
    fn empty_table() {
        let bytes = TableBuilder::new().build();
        let table = ConfigTable::parse(&bytes).unwrap();
        assert_eq!(table.entries().count(), 0);
    }

    #[test]
    fn polarity_and_trigger_mode() {
        // Active low (0b11), level-triggered (0b11 << 2).
        let bytes = TableBuilder::new()
            .io_interrupt(0, 0b1111, 0, 9, 2, 9)
            .build();
        let table = ConfigTable::parse(&bytes).unwrap();

        let Some(Entry::IoInterrupt(interrupt)) = table.entries().next() else {
            panic!("the I/O interrupt entry is missing");
        };
        assert_eq!(interrupt.polarity, Polarity::ActiveLow);
        assert_eq!(interrupt.trigger_mode, TriggerMode::Level);
    }

    #[test]
    fn trailing_bytes_are_ignored() {
        let mut bytes = libkrun_table(1, 24);
        bytes.extend_from_slice(&[0xff; 64]);
        assert!(ConfigTable::parse(&bytes).is_ok());
    }

    #[test]
    fn truncated_header() {
        let bytes = TableBuilder::new().build();
        assert_eq!(
            ConfigTable::parse(&bytes[..ConfigTable::HEADER_SIZE - 1]),
            Err(Error::Truncated)
        );
    }

    #[test]
    fn truncated_base_table() {
        let bytes = libkrun_table(1, 24);
        assert_eq!(
            ConfigTable::parse(&bytes[..bytes.len() - 1]),
            Err(Error::Truncated)
        );
    }

    #[test]
    fn bad_signature() {
        let mut bytes = libkrun_table(1, 24);
        bytes[0..4].copy_from_slice(b"PCMQ");
        set_checksum(&mut bytes, CHECKSUM_OFFSET);
        assert_eq!(ConfigTable::parse(&bytes), Err(Error::BadSignature));
    }

    #[test]
    fn bad_checksum() {
        let mut bytes = libkrun_table(1, 24);
        bytes[CHECKSUM_OFFSET] = bytes[CHECKSUM_OFFSET].wrapping_add(1);
        assert_eq!(ConfigTable::parse(&bytes), Err(Error::BadChecksum));
    }

    #[test]
    fn length_shorter_than_header() {
        let mut bytes = TableBuilder::new().build();
        bytes[4..6].copy_from_slice(&43u16.to_le_bytes());
        set_checksum(&mut bytes[..43], CHECKSUM_OFFSET);
        assert_eq!(ConfigTable::parse(&bytes), Err(Error::BadLength));
    }

    #[test]
    fn base_table_length_from_header() {
        // Header (44), processor (20), bus, I/O APIC, 24 + 2 interrupts (8 each).
        let bytes = libkrun_table(1, 24);
        assert_eq!(bytes.len(), 288);
        assert_eq!(
            ConfigTable::base_table_length(&bytes[..ConfigTable::HEADER_SIZE]),
            Ok(288)
        );

        assert_eq!(
            ConfigTable::base_table_length(&bytes[..ConfigTable::HEADER_SIZE - 1]),
            Err(Error::Truncated)
        );

        let mut bad_signature = bytes.clone();
        bad_signature[0..4].copy_from_slice(b"PCMQ");
        assert_eq!(
            ConfigTable::base_table_length(&bad_signature),
            Err(Error::BadSignature)
        );

        let mut too_short = bytes;
        too_short[4..6].copy_from_slice(&43u16.to_le_bytes());
        assert_eq!(
            ConfigTable::base_table_length(&too_short),
            Err(Error::BadLength)
        );
    }

    #[test]
    fn length_cutting_an_entry() {
        let mut bytes = TableBuilder::new().bus(0, Bus::TYPE_ISA).build();
        let length = bytes.len() - 1;
        bytes[4..6].copy_from_slice(&(length as u16).to_le_bytes());
        set_checksum(&mut bytes[..length], CHECKSUM_OFFSET);
        assert_eq!(ConfigTable::parse(&bytes), Err(Error::Truncated));
    }

    #[test]
    fn unknown_entry_type() {
        let bytes = TableBuilder::new()
            .raw_entry(&[5, 0, 0, 0, 0, 0, 0, 0])
            .build();
        assert_eq!(ConfigTable::parse(&bytes), Err(Error::UnknownEntryType(5)));
    }

    #[test]
    fn reserved_interrupt_kind() {
        let bytes = TableBuilder::new()
            .raw_entry(&[ENTRY_TYPE_IO_INTERRUPT, 4, 0, 0, 0, 0, 0, 0])
            .build();
        assert_eq!(ConfigTable::parse(&bytes), Err(Error::ReservedValue));
    }

    #[test]
    fn reserved_polarity() {
        let bytes = TableBuilder::new()
            .io_interrupt(0, 0b0010, 0, 0, 1, 0)
            .build();
        assert_eq!(ConfigTable::parse(&bytes), Err(Error::ReservedValue));
    }

    #[test]
    fn reserved_trigger_mode() {
        let bytes = TableBuilder::new()
            .io_interrupt(0, 0b1000, 0, 0, 1, 0)
            .build();
        assert_eq!(ConfigTable::parse(&bytes), Err(Error::ReservedValue));
    }
}
