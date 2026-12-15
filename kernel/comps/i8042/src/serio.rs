// SPDX-License-Identifier: MPL-2.0

//! The serio bus matches each i8042 port with its PS/2 driver.

use alloc::sync::Arc;

use aster_device::{
    bus::{Bus, BusDevice},
    common::{self, Attr},
    uevent::UeventVars,
};
use aster_platform::PlatformBusDevice;
use ostd::sync::{LocalIrqDisabled, SpinLock};

use crate::controller::{I8042Controller, I8042ControllerError};

pub(super) struct SerioBus;

impl Bus for SerioBus {
    const NAME: &'static str = "serio";

    type Device = SerioPort;
    type MatchData = PortKind;

    fn matches(&self, port: &SerioPort, kind: &PortKind) -> bool {
        port.kind() == *kind
    }

    fn dev_attrs(&self) -> &'static [Attr<SerioBusDevice>] {
        &[]
    }

    fn append_uevent_vars(&self, _: &SerioBusDevice, _: &mut UeventVars) -> common::Result<()> {
        Ok(())
    }
}

pub(super) type SerioBusDevice = BusDevice<SerioBus>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PortKind {
    Kbd,
    Aux,
}

#[derive(Clone, Copy)]
pub(super) enum PortConfig {
    Keyboard(TranslationMode),
    Aux,
}

/// How keyboard scancodes are translated from Set 2 to Set 1.
#[derive(Clone, Copy)]
pub(super) enum TranslationMode {
    Hardware,
    Software,
}

/// Receives bytes from a serio port in interrupt context.
pub(super) trait SerioReceiver: Send + Sync {
    fn receive(&self, data: u8);
}

pub(super) struct SerioPort {
    config: PortConfig,
    parent: Arc<PlatformBusDevice>,
    receiver: SpinLock<Option<Arc<dyn SerioReceiver>>, LocalIrqDisabled>,
}

impl SerioPort {
    pub(super) fn new(config: PortConfig, parent: Arc<PlatformBusDevice>) -> Self {
        Self {
            config,
            parent,
            receiver: SpinLock::new(None),
        }
    }

    pub(super) fn kind(&self) -> PortKind {
        match self.config {
            PortConfig::Keyboard(_) => PortKind::Kbd,
            PortConfig::Aux => PortKind::Aux,
        }
    }

    pub(super) fn config(&self) -> PortConfig {
        self.config
    }

    pub(super) fn write(&self, data: u8) -> Result<(), I8042ControllerError> {
        self.controller().write(self.kind(), data)
    }

    pub(super) fn set_receiver(&self, receiver: Option<Arc<dyn SerioReceiver>>) {
        *self.receiver.lock() = receiver;
    }

    pub(super) fn receive(&self, data: u8) {
        let receiver = self.receiver.lock().clone();
        if let Some(receiver) = receiver {
            receiver.receive(data);
        }
    }

    pub(super) fn controller(&self) -> &I8042Controller {
        self.parent.downcast_ref().unwrap()
    }
}
