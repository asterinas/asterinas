// SPDX-License-Identifier: MPL-2.0

//! The i8042 platform device and its driver.

use alloc::{boxed::Box, sync::Arc};

use aster_device::{
    bus::Driver,
    common::{self, Attr},
};
use aster_platform::{AnyPlatformDevice, PlatformBus, PlatformBusDevice};
use spin::Once;

use crate::{
    controller::I8042Controller,
    serio::{PortConfig, SerioPort},
};

pub(super) fn register() -> common::Result<()> {
    aster_platform::register_driver(Box::new(I8042Driver))?;

    if !I8042Controller::is_present() {
        return Ok(());
    }

    let controller = match I8042Controller::new() {
        Ok(controller) => controller,
        Err(err) => {
            ostd::warn!("cannot acquire i8042 I/O ports: {err:?}");
            return Ok(());
        }
    };
    aster_platform::register_device(None, Box::new(controller))
}

const I8042_NAME: &str = "i8042";

static CONTROLLER_DEVICE: Once<Arc<PlatformBusDevice>> = Once::new();

pub(super) fn controller() -> Option<&'static I8042Controller> {
    CONTROLLER_DEVICE.get()?.downcast_ref()
}

impl AnyPlatformDevice for I8042Controller {
    fn name(&self) -> &str {
        I8042_NAME
    }

    fn instance_id(&self) -> Option<u32> {
        None
    }
}

struct I8042Driver;

impl Driver<PlatformBus> for I8042Driver {
    fn name(&self) -> &str {
        I8042_NAME
    }

    fn match_data(&self) -> &str {
        self.name()
    }

    fn on_probe(&self, device: &Arc<PlatformBusDevice>) -> common::Result<()> {
        let controller = device
            .downcast_ref::<I8042Controller>()
            .ok_or(common::Error::NoDriver)?;

        // A failed probe may already have installed the keyboard or mouse IRQ.
        if CONTROLLER_DEVICE.get().is_some() {
            return Err(common::Error::ProbeFailed);
        }

        let (translation_mode, has_second_port) = match controller.init() {
            Ok(config) => config,
            Err(err) => {
                ostd::warn!("cannot initialize i8042 controller: {err:?}");
                return Err(common::Error::ProbeFailed);
            }
        };

        let keyboard = SerioPort::new(PortConfig::Keyboard(translation_mode), device.clone());
        let mouse = has_second_port.then(|| SerioPort::new(PortConfig::Aux, device.clone()));

        // Publish the controller before either driver installs its IRQ handler.
        CONTROLLER_DEVICE.call_once(|| device.clone());

        if let Err(err) = controller.enable_ports(&keyboard, mouse.as_ref()) {
            ostd::warn!("cannot enable i8042 ports: {err:?}");
            return Err(common::Error::ProbeFailed);
        }

        Ok(())
    }

    fn on_release(&self, _device: &Arc<PlatformBusDevice>) {
        // FIXME: Support removal of the controller and its PS/2 devices.
        panic!("i8042 driver removal is not supported");
    }

    fn dev_attrs(&self) -> &'static [Attr<PlatformBusDevice>] {
        &[]
    }

    fn suppress_bind_attrs(&self) -> bool {
        true
    }
}
