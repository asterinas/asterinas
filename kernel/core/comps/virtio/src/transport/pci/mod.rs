// SPDX-License-Identifier: MPL-2.0

mod capability;
mod common_cfg;
mod device;
mod driver;
mod intx;
pub(crate) mod legacy;
pub(super) mod msix;

use alloc::{boxed::Box, collections::VecDeque, sync::Arc};

use aster_device::common::Error;
use aster_pci::{
    PCI_BUS,
    bus::{PciDevice, PciDeviceExt},
};
use ostd::{irq::IrqCallbackFunction, sync::SpinLock};

use self::{
    driver::VirtioPciDriver,
    intx::{IsrRegister, VirtioIntxManager},
    msix::VirtioMsixManager,
};
use crate::transport::{VirtioTransport, VirtioTransportError};

enum VirtioPciInterrupt {
    Msix(VirtioMsixManager),
    Intx(VirtioIntxManager),
}

impl VirtioPciInterrupt {
    fn new(device: &Arc<PciDevice>, isr: Option<IsrRegister>) -> Result<Self, Error> {
        match device.acquire_msix_capability() {
            Ok(Some(msix)) => match VirtioMsixManager::new(msix) {
                Ok(manager) => return Ok(Self::Msix(manager)),
                Err(error) => ostd::warn!(
                    "PCI {:?}: MSI-X IRQ allocation failed: {:?}",
                    device.location(),
                    error
                ),
            },
            Err(error) => ostd::warn!(
                "PCI {:?}: MSI-X acquisition failed: {:?}",
                device.location(),
                error
            ),
            Ok(None) => {}
        }

        let isr = isr.ok_or(Error::ResourceUnavailable)?;
        let irq = device
            .acquire_intx()
            .map_err(|error| {
                ostd::warn!(
                    "PCI {:?}: INTx acquisition failed: {:?}",
                    device.location(),
                    error
                );
                Error::ResourceUnavailable
            })?
            .ok_or(Error::ResourceUnavailable)?;
        Ok(Self::Intx(VirtioIntxManager::new(irq, isr)))
    }

    fn install_callbacks(&mut self) {
        match self {
            Self::Msix(manager) => manager.install_callbacks(),
            Self::Intx(manager) => manager.install_callbacks(),
        }
    }

    fn register_queue_callback(
        &mut self,
        callback: Box<IrqCallbackFunction>,
        single_interrupt: bool,
        program_vector_fn: impl FnOnce(u16) -> Result<(), VirtioTransportError>,
    ) -> Result<(), VirtioTransportError> {
        match self {
            Self::Msix(manager) => {
                let vector = manager.queue_vector(single_interrupt);
                program_vector_fn(vector)?;
                manager.stage_callback(vector, callback);
            }
            Self::Intx(manager) => manager.multiplex_mut().register_queue_callback(callback),
        }
        Ok(())
    }

    fn register_cfg_callback(
        &mut self,
        callback: Box<IrqCallbackFunction>,
        program_vector_fn: impl FnOnce(u16) -> Result<(), VirtioTransportError>,
    ) -> Result<(), VirtioTransportError> {
        match self {
            Self::Msix(manager) => {
                let vector = manager.config_vector();
                program_vector_fn(vector)?;
                manager.stage_callback(vector, callback);
            }
            Self::Intx(manager) => manager.multiplex_mut().register_cfg_callback(callback),
        }
        Ok(())
    }
}

// Transports await functional initialization after PCI driver registration.
static TRANSPORTS: SpinLock<VecDeque<Box<dyn VirtioTransport>>> = SpinLock::new(VecDeque::new());

fn push_device_transport(transport: Box<dyn VirtioTransport>) {
    TRANSPORTS.lock().push_back(transport);
}

pub(crate) fn pop_device_transport() -> Option<Box<dyn VirtioTransport>> {
    TRANSPORTS.lock().pop_front()
}

pub(super) fn virtio_pci_init() {
    PCI_BUS
        .get()
        .unwrap()
        .register_driver(Box::new(VirtioPciDriver))
        .unwrap();
}
