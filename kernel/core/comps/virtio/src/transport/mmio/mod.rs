// SPDX-License-Identifier: MPL-2.0

use alloc::{boxed::Box, sync::Arc};

use self::{bus::MMIO_BUS, driver::VirtioMmioDriver};
use crate::bus as virtio_bus;

mod bus;
mod device;
mod driver;
mod layout;
mod multiplex;

pub(super) fn virtio_mmio_init() {
    bus::init();

    let driver = Arc::new(VirtioMmioDriver::new());
    MMIO_BUS.lock().register_driver(driver.clone());

    while let Some(transport) = driver.pop_device_transport() {
        // FIXME: Set the parent once MMIO devices are part of the device model.
        let device = virtio_bus::device_builder(Box::new(transport)).build();
        if let Err(err) = aster_device::add_device(&device) {
            ostd::error!(
                "failed to register MMIO device {:?}: {:?}",
                device.device_type(),
                err
            );
        }
    }
}
