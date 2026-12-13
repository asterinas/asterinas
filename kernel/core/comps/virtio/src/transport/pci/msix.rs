// SPDX-License-Identifier: MPL-2.0

use alloc::{boxed::Box, vec::Vec};

use aster_pci::capability::msix::CapabilityMsixData;
use ostd::{
    Result,
    irq::{IrqCallbackFunction, IrqLine},
};

pub(super) struct VirtioMsixManager {
    config_msix_vector: u16,
    /// Shared interrupt vector used by queue.
    shared_interrupt_vector: u16,
    next_queue_vector: u16,
    msix: CapabilityMsixData,
    pending_callbacks: Vec<(u16, Box<IrqCallbackFunction>)>,
}

impl VirtioMsixManager {
    pub(super) fn new(mut msix: CapabilityMsixData) -> Result<Self> {
        let shared_interrupt_vector = msix.table_size() - 1;
        let mut config_msix_vector = shared_interrupt_vector;
        msix.set_interrupt_vector(IrqLine::alloc()?, shared_interrupt_vector);
        if let Some(vector) = shared_interrupt_vector.checked_sub(1)
            && let Ok(irq) = IrqLine::alloc()
        {
            msix.set_interrupt_vector(irq, vector);
            config_msix_vector = vector;
        }
        Ok(Self {
            config_msix_vector,
            shared_interrupt_vector,
            next_queue_vector: config_msix_vector,
            msix,
            pending_callbacks: Vec::new(),
        })
    }

    pub(super) fn config_vector(&self) -> u16 {
        self.config_msix_vector
    }

    pub(super) fn queue_vector(&mut self, single_interrupt: bool) -> u16 {
        if single_interrupt {
            if let Some(next) = self.next_queue_vector.checked_sub(1)
                && let Ok(irq) = IrqLine::alloc()
            {
                self.msix.set_interrupt_vector(irq, next);
                self.next_queue_vector = next;
                return next;
            }
            ostd::warn!("No IRQ line available for a dedicated virtio queue interrupt");
        }
        self.shared_interrupt_vector
    }

    pub(super) fn stage_callback(&mut self, vector: u16, callback: Box<IrqCallbackFunction>) {
        self.pending_callbacks.push((vector, callback));
    }

    pub(super) fn install_callbacks(&mut self) {
        // A later vector assignment can fail. Keep callbacks off the IRQ lines
        // until setup succeeds so a failed probe cannot race an in-flight handler.
        for (vector, callback) in self.pending_callbacks.drain(..) {
            self.msix
                .irq_mut(usize::from(vector))
                .unwrap()
                .on_active(callback);
        }
    }

    /// Returns whether MSI-X is enabled.
    pub(super) fn is_enabled(&self) -> bool {
        self.msix.is_enabled()
    }
}
