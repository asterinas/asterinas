// SPDX-License-Identifier: MPL-2.0

//! Platform-Level Interrupt Controller (PLIC) for RISC-V.

use alloc::{boxed::Box, collections::btree_map::BTreeMap, vec::Vec};

use bit_field::BitField;
use fdt::Fdt;

use crate::{
    Error, Result,
    io::{IoMem, IoMemAllocatorBuilder, Sensitive},
    irq::IrqLine,
};

/// The Platform-Level Interrupt Controller (PLIC) for RISC-V.
pub(super) struct Plic {
    phandle: u32,
    io_mem: IoMem<Sensitive>,
    hart_to_target_mapping: BTreeMap<u32, u32>,
    /// Per-Plic interrupt-source-to-IRQ-number mappings.
    interrupt_number_mappings: Box<[Option<u8>]>,
}

impl Plic {
    pub(super) fn phandle(&self) -> u32 {
        self.phandle
    }

    fn source_id_limit(&self) -> u32 {
        self.interrupt_number_mappings.len() as u32
    }

    /// Sets the priority of an interrupt source.
    pub(super) fn set_priority(&mut self, interrupt_source: u32, priority: u32) {
        assert!(interrupt_source > 0 && interrupt_source < self.source_id_limit());

        let offset = Self::PRIORITY_OFFSET + 4 * interrupt_source as usize;
        // SAFETY: The calculation of `offset` follows RISC-V PLIC's
        // specification and is guaranteed to be valid.
        // Reference: <https://github.com/riscv/riscv-plic-spec>.
        unsafe { self.io_mem.write_once(offset, &priority) };
    }

    /// Checks if an interrupt source is pending.
    pub(super) fn is_pending(&self, interrupt_source: u32) -> bool {
        assert!(interrupt_source > 0 && interrupt_source < self.source_id_limit());

        let word_index = interrupt_source as usize / 32;
        let bit_index = interrupt_source as usize % 32;
        let offset = Self::PENDING_OFFSET + 4 * word_index;
        // SAFETY: The calculation of `offset` follows RISC-V PLIC's
        // specification and is guaranteed to be valid.
        // Reference: <https://github.com/riscv/riscv-plic-spec>.
        let value = unsafe { self.io_mem.read_once::<u32>(offset) };
        (value >> bit_index) & 1 != 0
    }

    /// Sets whether an interrupt source is enabled for a specific target (hart).
    pub(super) fn set_interrupt_enabled(&self, hart: u32, interrupt_source: u32, enabled: bool) {
        assert!(interrupt_source > 0 && interrupt_source < self.source_id_limit());

        let target = *self.hart_to_target_mapping.get(&hart).unwrap();
        let word_index = interrupt_source as usize / 32;
        let bit_index = interrupt_source as usize % 32;
        let offset = Self::ENABLE_OFFSET + Self::ENABLE_STRIDE * target as usize + 4 * word_index;

        // SAFETY: The calculation of `offset` follows RISC-V PLIC's
        // specification and is guaranteed to be valid.
        // Reference: <https://github.com/riscv/riscv-plic-spec>.
        let mut value = unsafe { self.io_mem.read_once::<u32>(offset) };
        value.set_bit_to(bit_index, enabled);
        unsafe { self.io_mem.write_once(offset, &value) };
    }

    /// Sets the threshold for a specific target (hart).
    pub(super) fn set_threshold(&self, hart: u32, threshold: u32) {
        let target = *self.hart_to_target_mapping.get(&hart).unwrap();
        let offset = Self::THRESHOLD_OFFSET + Self::THRESHOLD_STRIDE * target as usize;

        // SAFETY: The calculation of `offset` follows RISC-V PLIC's
        // specification and is guaranteed to be valid.
        // Reference: <https://github.com/riscv/riscv-plic-spec>.
        unsafe { self.io_mem.write_once(offset, &threshold) };
    }

    /// Claims the highest priority pending interrupt for a specific target (hart).
    pub(super) fn claim_interrupt(&self, hart: u32) -> u32 {
        let target = *self.hart_to_target_mapping.get(&hart).unwrap();
        let offset = Self::CLAIM_COMPLETE_OFFSET + Self::CLAIM_COMPLETE_STRIDE * target as usize;

        // SAFETY: The calculation of `offset` follows RISC-V PLIC's
        // specification and is guaranteed to be valid.
        // Reference: <https://github.com/riscv/riscv-plic-spec>.
        unsafe { self.io_mem.read_once::<u32>(offset) }
    }

    /// Completes the interrupt for a specific target (hart) and interrupt source.
    pub(super) fn complete_interrupt(&self, hart: u32, interrupt_source: u32) {
        assert!(interrupt_source > 0 && interrupt_source < self.source_id_limit());

        let target = *self.hart_to_target_mapping.get(&hart).unwrap();
        let offset = Self::CLAIM_COMPLETE_OFFSET + Self::CLAIM_COMPLETE_STRIDE * target as usize;

        // SAFETY: The calculation of `offset` follows RISC-V PLIC's
        // specification and is guaranteed to be valid.
        // Reference: <https://github.com/riscv/riscv-plic-spec>.
        unsafe { self.io_mem.write_once(offset, &interrupt_source) };
    }

    /// Gets an iterator of harts managed by this PLIC.
    pub(super) fn managed_harts(&self) -> impl Iterator<Item = u32> + use<'_> {
        self.hart_to_target_mapping.keys().copied()
    }

    /// Initializes the PLIC.
    pub(super) fn init(&mut self) {
        // Initialize priorities of all interrupt sources to 0.
        for interrupt_source in 1..self.source_id_limit() {
            self.set_priority(interrupt_source, 0);
        }

        for hart in self.managed_harts() {
            // Disable all interrupt sources for all targets.
            for interrupt_source in 1..self.source_id_limit() {
                self.set_interrupt_enabled(hart, interrupt_source, false);
            }

            // Set all targets' thresholds to 0 to allow all priority levels.
            self.set_threshold(hart, 0);

            // Clear all pending claims.
            while let irq_num = self.claim_interrupt(hart)
                && irq_num != 0
            {
                self.complete_interrupt(hart, irq_num);
            }
        }
    }
}

impl Plic {
    // Here we define the constants for PLIC MMIO access.
    //
    // The layout of PLIC MMIO region is as follows
    // +-------------------------------------------------------------------+
    // |                         PLIC MMIO Region                          |
    // | (Base Address: e.g., 0x0C00_0000)                                 |
    // +-------------------------------------------------------------------+
    // |                                                                   |
    // |  +-------------------------------------------------------------+  |
    // |  |             Interrupt Source Priority Registers             |  |
    // |  | (Offset: 0x0000_0000)                                       |  |
    // |  |                                                             |  |
    // |  | - 32-bit register per interrupt source (Source 1 to N)      |  |
    // |  | - Offset for Source I: 0x0 + (I * 4)                        |  |
    // |  | - Used to set priority (0 = disabled, higher value = higher)|  |
    // |  +-------------------------------------------------------------+  |
    // |                                                                   |
    // |  +-------------------------------------------------------------+  |
    // |  |                 Interrupt Pending Registers                 |  |
    // |  | (Offset: 0x0000_1000)                                       |  |
    // |  |                                                             |  |
    // |  | - 32-bit registers, bit-mapped for pending interrupts       |  |
    // |  | - Word Index: Source ID / 32                                |  |
    // |  | - Bit Index: Source ID % 32                                 |  |
    // |  | - Read-only to check if an interrupt is pending             |  |
    // |  +-------------------------------------------------------------+  |
    // |                                                                   |
    // |  +-------------------------------------------------------------+  |
    // |  |             Interrupt Enable Registers (per Target)         |  |
    // |  | (Offset: 0x0000_2000)                                       |  |
    // |  |                                                             |  |
    // |  | +---------------------------------------------------------+ |  |
    // |  | | Target 0 Enable Bits (Offset: 0x0000_2000)              | |  |
    // |  | | - 32-bit registers, bit-mapped for interrupt enables    | |  |
    // |  | | - Word Index: Source ID / 32                            | |  |
    // |  | | - Bit Index: Source ID % 32                             | |  |
    // |  | +---------------------------------------------------------+ |  |
    // |  | | Target 1 Enable Bits (Offset: 0x0000_2000 + 0x80)       | |  |
    // |  | | ...                                                     | |  |
    // |  | | Target M Enable Bits (Offset: 0x0000_2000 + M*0x80)     | |  |
    // |  | +---------------------------------------------------------+ |  |
    // |  | - Used to enable/disable specific interrupts for each hart  |  |
    // |  +-------------------------------------------------------------+  |
    // |                                                                   |
    // |  +-------------------------------------------------------------+  |
    // |  |             Priority Threshold Registers (per Target)       |  |
    // |  | (Offset: 0x0020_0000)                                       |  |
    // |  |                                                             |  |
    // |  | +---------------------------------------------------------+ |  |
    // |  | | Target 0 Threshold (Offset: 0x0020_0000)                | |  |
    // |  | | - 32-bit register                                       | |  |
    // |  | +---------------------------------------------------------+ |  |
    // |  | | Target 1 Threshold (Offset: 0x0020_0000 + 0x1000)       | |  |
    // |  | | ...                                                     | |  |
    // |  | | Target M Threshold (Offset: 0x0020_0000 + M*0x1000)     | |  |
    // |  | +---------------------------------------------------------+ |  |
    // |  | - Used to set the minimum priority for interrupts to be     |  |
    // |  |   delivered to a target.                                    |  |
    // |  +-------------------------------------------------------------+  |
    // |                                                                   |
    // |  +-------------------------------------------------------------+  |
    // |  |          Claim/Complete Registers (per Target)              |  |
    // |  | (Offset: 0x0020_0004)                                       |  |
    // |  |                                                             |  |
    // |  | +---------------------------------------------------------+ |  |
    // |  | | Target 0 Claim/Complete (Offset: 0x0020_0004)           | |  |
    // |  | | - 32-bit register                                       | |  |
    // |  | +---------------------------------------------------------+ |  |
    // |  | | Target 1 Claim/Complete (Offset: 0x0020_0004 + 0x1000)  | |  |
    // |  | | ...                                                     | |  |
    // |  | | Target M Claim/Complete (Offset: 0x0020_0004 + M*0x1000)| |  |
    // |  | +---------------------------------------------------------+ |  |
    // |  | - Read to claim the highest priority pending interrupt ID.  |  |
    // |  | - Write the ID back to complete the interrupt.              |  |
    // |  +-------------------------------------------------------------+  |
    // |                                                                   |
    // +-------------------------------------------------------------------+
    const MAX_SOURCE_ID: u32 = 1023;
    const MAX_CONTEXTS: usize = 15872;
    const PRIORITY_OFFSET: usize = 0x0;
    const PENDING_OFFSET: usize = 0x1000;
    const ENABLE_OFFSET: usize = 0x2000;
    const THRESHOLD_OFFSET: usize = 0x200000;
    const CLAIM_COMPLETE_OFFSET: usize = 0x200004;

    const ENABLE_STRIDE: usize = 0x80;
    const THRESHOLD_STRIDE: usize = 0x1000;
    const CLAIM_COMPLETE_STRIDE: usize = 0x1000;

    const POSSIBLE_DT_COMPATIBLES: [&str; 4] = [
        "andestech,nceplic100",
        "sifive,plic-1.0.0",
        "thead,c900-plic",
        "riscv,plic0",
    ];
}

impl Plic {
    pub(super) fn from_fdt(fdt: &Fdt<'_>, io_mem_builder: &IoMemAllocatorBuilder) -> Vec<Self> {
        // The parsing logic here assumes a Linux-compatible device tree.
        // Reference: <https://www.kernel.org/doc/Documentation/devicetree/bindings/interrupt-controller/sifive%2Cplic-1.0.0.yaml>.
        fdt.all_nodes()
            .filter(|node| {
                node.compatible().is_some_and(|compatibles| {
                    compatibles
                        .all()
                        .any(|compatible| Self::POSSIBLE_DT_COMPATIBLES.contains(&compatible))
                })
            })
            .filter_map(|plic_node| {
                let phandle = plic_node.property("phandle")?.as_usize()?.try_into().ok()?;
                let region = plic_node.reg()?.next()?;
                let base = region.starting_address as usize;
                let size = region.size?;
                let range = base..base.checked_add(size)?;

                let num_interrupt_sources: u32 = plic_node
                    .property("riscv,ndev")?
                    .as_usize()?
                    .try_into()
                    .ok()?;
                if !(1..=Self::MAX_SOURCE_ID).contains(&num_interrupt_sources)
                    || !base.is_multiple_of(size_of::<u32>())
                {
                    return None;
                }

                let hart_to_target_mapping = {
                    let cpu_nodes = fdt
                        .find_node("/cpus")
                        .expect("Failed to find '/cpus' node")
                        .children()
                        .filter(|node| node.name.split('@').next().unwrap() == "cpu")
                        .collect::<Vec<_>>();

                    let (contexts, trailing) = plic_node
                        .property("interrupts-extended")?
                        .value
                        .as_chunks::<8>();
                    if !trailing.is_empty() || contexts.len() > Self::MAX_CONTEXTS {
                        return None;
                    }
                    contexts
                        .iter()
                        .enumerate()
                        .filter_map(|(idx, chunk)| {
                            let target = [
                                u32::from_be_bytes(chunk[0..4].try_into().unwrap()),
                                u32::from_be_bytes(chunk[4..8].try_into().unwrap()),
                            ];

                            if target[1] != 0x09 {
                                return None;
                            }

                            let hart_id = cpu_nodes.iter().find_map(|node| {
                                node.children()
                                    .find(|child| {
                                        child
                                            .compatible()
                                            .is_some_and(|c| c.all().any(|s| s == "riscv,cpu-intc"))
                                            && child
                                                .property("phandle")
                                                .and_then(|ph| ph.as_usize())
                                                == Some(target[0] as usize)
                                    })
                                    .and_then(|_| node.property("reg").and_then(|p| p.as_usize()))
                            })?;

                            Some((hart_id as u32, idx as u32))
                        })
                        .collect::<BTreeMap<_, _>>()
                };
                let max_context = *hart_to_target_mapping.values().max()? as usize;
                let last_claim_register =
                    Self::CLAIM_COMPLETE_OFFSET + Self::CLAIM_COMPLETE_STRIDE * max_context;
                // The last claim register follows all source priority and enable registers.
                if size < last_claim_register + size_of::<u32>() {
                    return None;
                }

                Some(Self {
                    phandle,
                    io_mem: io_mem_builder.reserve(range, crate::mm::CachePolicy::Uncacheable),
                    hart_to_target_mapping,
                    // Source IDs run from 1 through riscv,ndev, with zero reserved.
                    interrupt_number_mappings: (0..=num_interrupt_sources)
                        .map(|_| None)
                        .collect::<Vec<Option<u8>>>()
                        .into_boxed_slice(),
                })
            })
            .collect()
    }

    pub(super) fn interrupt_number_mapping(&self, interrupt_source: u32) -> Option<u8> {
        self.interrupt_number_mappings
            .get(interrupt_source as usize)
            .copied()
            .flatten()
    }

    pub(super) fn map_interrupt_source_to(
        &mut self,
        interrupt_source: u32,
        irq_line: &IrqLine,
    ) -> Result<()> {
        if interrupt_source == 0 || interrupt_source >= self.source_id_limit() {
            return Err(Error::InvalidArgs);
        }
        let mapping = &mut self.interrupt_number_mappings[interrupt_source as usize];
        match mapping {
            None => {
                *mapping = Some(irq_line.num());
                Ok(())
            }
            Some(_) => Err(Error::AccessDenied),
        }
    }

    pub(super) fn unmap_interrupt_source(&mut self, interrupt_source: u32) {
        // An interrupt source number of 0 is reserved to mean “no interrupt”.
        // Reference: <https://github.com/riscv/riscv-plic-spec>.
        assert_ne!(interrupt_source, 0);

        self.interrupt_number_mappings[interrupt_source as usize] = None;
    }
}
