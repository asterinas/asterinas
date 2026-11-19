// SPDX-License-Identifier: MPL-2.0

//! Builders of MP table bytes for the unit tests.

use crate::{ConfigTable, FloatingPointer};

/// The physical address of the I/O APIC in libkrun's tables.
pub(crate) const LIBKRUN_IO_APIC_ADDRESS: u32 = 0xfec0_0000;

/// Sets the byte at `offset` so that the bytes of `bytes` sum to zero.
pub(crate) fn set_checksum(bytes: &mut [u8], offset: usize) {
    bytes[offset] = 0;
    let sum = bytes.iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte));
    bytes[offset] = sum.wrapping_neg();
}

/// Returns a floating pointer structure, laid out as libkrun writes it.
pub(crate) fn floating_pointer_bytes(
    config_table_address: u32,
    feature1: u8,
    feature2: u8,
) -> [u8; FloatingPointer::SIZE] {
    let mut bytes = [0u8; FloatingPointer::SIZE];
    bytes[0..4].copy_from_slice(&FloatingPointer::SIGNATURE);
    bytes[4..8].copy_from_slice(&config_table_address.to_le_bytes());
    bytes[8] = 1;
    bytes[9] = 4;
    bytes[11] = feature1;
    bytes[12] = feature2;
    set_checksum(&mut bytes, 10);
    bytes
}

/// Returns a configuration table like the one of libkrun's `src/arch/src/x86_64/mptable.rs`.
pub(crate) fn libkrun_table(num_cpus: u8, num_io_apic_pins: usize) -> Vec<u8> {
    const APIC_VERSION: u8 = 0x14;
    const CPU_STEPPING: u32 = 0x600;
    const CPU_FEATURE_APIC_AND_FPU: u32 = 0x201;

    let io_apic_id = num_cpus + 1;
    let mut builder = TableBuilder::new();
    for cpu_id in 0..num_cpus {
        let flags = if cpu_id == 0 { 0b11 } else { 0b01 };
        builder = builder.processor(
            cpu_id,
            APIC_VERSION,
            flags,
            CPU_STEPPING,
            CPU_FEATURE_APIC_AND_FPU,
        );
    }
    builder =
        builder
            .bus(0, *b"ISA   ")
            .io_apic(io_apic_id, APIC_VERSION, 1, LIBKRUN_IO_APIC_ADDRESS);
    for pin in 0..num_io_apic_pins {
        let pin = pin as u8;
        builder = builder.io_interrupt(0, 0, 0, pin, io_apic_id, pin);
    }
    builder
        .local_interrupt(3, 0, 0, 0, 0, 0)
        .local_interrupt(1, 0, 0, 0, 0xff, 1)
        .build()
}

/// A builder of configuration tables, with libkrun's header fields.
#[derive(Clone)]
pub(crate) struct TableBuilder {
    entries: Vec<u8>,
}

impl TableBuilder {
    pub(crate) fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub(crate) fn raw_entry(mut self, entry: &[u8]) -> Self {
        self.entries.extend_from_slice(entry);
        self
    }

    pub(crate) fn processor(
        self,
        local_apic_id: u8,
        local_apic_version: u8,
        flags: u8,
        cpu_signature: u32,
        feature_flags: u32,
    ) -> Self {
        let mut entry = [0u8; 20];
        entry[1] = local_apic_id;
        entry[2] = local_apic_version;
        entry[3] = flags;
        entry[4..8].copy_from_slice(&cpu_signature.to_le_bytes());
        entry[8..12].copy_from_slice(&feature_flags.to_le_bytes());
        self.raw_entry(&entry)
    }

    pub(crate) fn bus(self, id: u8, bus_type: [u8; 6]) -> Self {
        let mut entry = [1u8, id, 0, 0, 0, 0, 0, 0];
        entry[2..8].copy_from_slice(&bus_type);
        self.raw_entry(&entry)
    }

    pub(crate) fn io_apic(self, id: u8, version: u8, flags: u8, address: u32) -> Self {
        let mut entry = [2u8, id, version, flags, 0, 0, 0, 0];
        entry[4..8].copy_from_slice(&address.to_le_bytes());
        self.raw_entry(&entry)
    }

    pub(crate) fn io_interrupt(
        self,
        kind: u8,
        flags: u16,
        source_bus_id: u8,
        source_bus_irq: u8,
        destination_apic_id: u8,
        destination_pin: u8,
    ) -> Self {
        self.interrupt(
            3,
            kind,
            flags,
            [
                source_bus_id,
                source_bus_irq,
                destination_apic_id,
                destination_pin,
            ],
        )
    }

    pub(crate) fn local_interrupt(
        self,
        kind: u8,
        flags: u16,
        source_bus_id: u8,
        source_bus_irq: u8,
        destination_apic_id: u8,
        destination_pin: u8,
    ) -> Self {
        self.interrupt(
            4,
            kind,
            flags,
            [
                source_bus_id,
                source_bus_irq,
                destination_apic_id,
                destination_pin,
            ],
        )
    }

    fn interrupt(self, entry_type: u8, kind: u8, flags: u16, rest: [u8; 4]) -> Self {
        let flags = flags.to_le_bytes();
        let entry = [
            entry_type, kind, flags[0], flags[1], rest[0], rest[1], rest[2], rest[3],
        ];
        self.raw_entry(&entry)
    }

    /// Builds the table, with a valid length and checksum.
    pub(crate) fn build(self) -> Vec<u8> {
        let length = ConfigTable::HEADER_SIZE + self.entries.len();
        let mut bytes = vec![0u8; ConfigTable::HEADER_SIZE];
        bytes[0..4].copy_from_slice(&ConfigTable::SIGNATURE);
        bytes[4..6].copy_from_slice(&u16::try_from(length).unwrap().to_le_bytes());
        bytes[6] = 4;
        bytes[8..16].copy_from_slice(b"FC      ");
        bytes[16..28].copy_from_slice(b"000000000000");
        bytes[36..40].copy_from_slice(&0xfee0_0000u32.to_le_bytes());
        bytes.extend_from_slice(&self.entries);
        set_checksum(&mut bytes, 7);
        bytes
    }
}
