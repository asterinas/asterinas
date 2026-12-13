// SPDX-License-Identifier: MPL-2.0

//! PCI INTx interrupt acknowledgement and lifetime management.

use aster_pci::{cfg_space::BarAccess, common_device::PciIntx};
use ostd::{
    io::IoMem,
    mm::{HasSize, VmIoOnce},
};

use crate::transport::multiplex::{IsrStatus, MultiplexIrq};

pub(super) struct IsrRegister {
    memory: IoMem,
    offset: usize,
}

impl IsrRegister {
    pub(super) fn new(bar: BarAccess, offset: usize) -> Option<Self> {
        let BarAccess::Memory(memory) = bar else {
            return None;
        };
        (offset < memory.size()).then_some(Self { memory, offset })
    }

    fn read_and_acknowledge(&self) -> IsrStatus {
        // Reading the ISR clears this device's assertion of the shared PCI line.
        let status = self.memory.read_once::<u8>(self.offset).unwrap();
        // The ISR read flushes the device's DMA writes before the queue callbacks read them.
        #[cfg(target_arch = "riscv64")]
        ostd::arch::device::fence_after_io_read();
        IsrStatus::from_bits_truncate(u32::from(status))
    }
}

pub(super) struct VirtioIntxManager {
    irq: PciIntx,
    pending_isr: Option<IsrRegister>,
    multiplex: MultiplexIrq,
}

impl VirtioIntxManager {
    pub(super) fn new(irq: PciIntx, isr: IsrRegister) -> Self {
        Self {
            irq,
            pending_isr: Some(isr),
            multiplex: MultiplexIrq::new(),
        }
    }

    pub(super) fn install_callbacks(&mut self) {
        // Keep the function masked until all fallible initialization has succeeded.
        if let Some(isr) = self.pending_isr.take() {
            self.irq
                .on_active(self.multiplex.handler(move || isr.read_and_acknowledge()));
        }
    }

    pub(super) fn multiplex_mut(&mut self) -> &mut MultiplexIrq {
        &mut self.multiplex
    }
}
