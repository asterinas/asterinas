// SPDX-License-Identifier: MPL-2.0

//! Dispatches virtio queue and configuration-change notifications on a shared IRQ.

use alloc::{boxed::Box, sync::Arc, vec::Vec};

use bitflags::bitflags;
use ostd::{
    arch::trap::TrapFrame,
    irq::IrqCallbackFunction,
    sync::{RwLock, WriteIrqDisabled},
};

bitflags! {
    pub(super) struct IsrStatus: u32 {
        const USED_BUFFER = 1 << 0;
        const CONFIG_CHANGED = 1 << 1;
    }
}

pub(super) struct MultiplexIrq {
    callbacks: Arc<RwLock<Callbacks, WriteIrqDisabled>>,
}

#[derive(Default)]
struct Callbacks {
    queue: Vec<Box<IrqCallbackFunction>>,
    config: Vec<Box<IrqCallbackFunction>>,
}

impl MultiplexIrq {
    pub(super) fn new() -> Self {
        Self {
            callbacks: Arc::new(RwLock::new(Callbacks::default())),
        }
    }

    /// Creates a handler that acknowledges the device interrupt before dispatch.
    pub(super) fn handler<F>(
        &self,
        read_and_ack_fn: F,
    ) -> impl Fn(&TrapFrame) + Sync + Send + 'static + use<F>
    where
        F: Fn() -> IsrStatus + Sync + Send + 'static,
    {
        let irq_callbacks = Arc::clone(&self.callbacks);
        move |trap_frame: &TrapFrame| {
            let status = read_and_ack_fn();
            let callbacks = irq_callbacks.read();
            if status.contains(IsrStatus::USED_BUFFER) {
                for callback in &callbacks.queue {
                    callback(trap_frame);
                }
            }
            if status.contains(IsrStatus::CONFIG_CHANGED) {
                for callback in &callbacks.config {
                    callback(trap_frame);
                }
            }
        }
    }

    pub(super) fn register_queue_callback(&mut self, callback: Box<IrqCallbackFunction>) {
        self.callbacks.write().queue.push(callback);
    }

    pub(super) fn register_cfg_callback(&mut self, callback: Box<IrqCallbackFunction>) {
        self.callbacks.write().config.push(callback);
    }
}

impl core::fmt::Debug for MultiplexIrq {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("MultiplexIrq")
            .finish_non_exhaustive()
    }
}
