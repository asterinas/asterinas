// SPDX-License-Identifier: MPL-2.0

//! The i8042 ports used by the keyboard and mouse drivers.

use alloc::sync::Arc;

use aster_platform::PlatformBusDevice;

use crate::controller::{I8042Controller, I8042ControllerError};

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

pub(super) struct SerioPort {
    config: PortConfig,
    parent: Arc<PlatformBusDevice>,
}

impl SerioPort {
    pub(super) fn new(config: PortConfig, parent: Arc<PlatformBusDevice>) -> Self {
        Self { config, parent }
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

    pub(super) fn controller(&self) -> &I8042Controller {
        self.parent.downcast_ref().unwrap()
    }
}
