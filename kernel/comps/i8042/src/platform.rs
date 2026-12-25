// SPDX-License-Identifier: MPL-2.0

//! The i8042 platform device and its driver.

use alloc::{boxed::Box, sync::Arc};

use aster_device::{
    bus::{self, BusHandle, Driver},
    common::{self, Attr},
};
use aster_platform::{AnyPlatformDevice, PlatformBus, PlatformBusDevice};
use ostd::{
    arch::irq::{IRQ_CHIP, MappedIrqLine},
    irq::IrqLine,
};
use spin::Once;

use crate::{
    controller::{I8042Controller, I8042ControllerError, Status},
    keyboard::AtkbdDriver,
    mouse::PsmouseDriver,
    serio::{PortConfig, PortKind, SerioBus, SerioBusDevice, SerioPort},
};

pub(super) fn register() -> common::Result<()> {
    let serio_bus = bus::register(SerioBus)?;
    serio_bus.register_driver(Box::new(AtkbdDriver))?;
    serio_bus.register_driver(Box::new(PsmouseDriver))?;

    aster_platform::register_driver(Box::new(I8042Driver { serio_bus }))?;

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

struct I8042Driver {
    serio_bus: Arc<BusHandle<SerioBus>>,
}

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

        let (translation_mode, has_second_port) = match controller.init() {
            Ok(config) => config,
            Err(err) => {
                ostd::warn!("cannot initialize i8042 controller: {err:?}");
                return Err(common::Error::ProbeFailed);
            }
        };

        let keyboard = self.build_port(device, PortConfig::Keyboard(translation_mode));
        let mouse = has_second_port.then(|| self.build_port(device, PortConfig::Aux));

        // Both IRQs drain the same output buffer. Install the handler before enabling the ports.
        let handle_irq = irq_handler(device, &keyboard, mouse.as_ref());
        let keyboard_irq = match request_irq(KEYBOARD_IRQ, handle_irq.clone()) {
            Ok(irq) => irq,
            Err(err) => {
                ostd::warn!("cannot request i8042 keyboard IRQ: {err:?}");
                return Err(common::Error::ProbeFailed);
            }
        };

        let (mouse, mouse_irq) = mouse
            .and_then(|port| match request_irq(MOUSE_IRQ, handle_irq) {
                Ok(irq) => Some((port, irq)),
                Err(err) => {
                    ostd::warn!("cannot request i8042 mouse IRQ: {err:?}");
                    None
                }
            })
            .unzip();

        if let Err(err) = controller.enable_ports(keyboard_irq, mouse_irq) {
            ostd::warn!("cannot enable i8042 ports: {err:?}");
            return Err(common::Error::ProbeFailed);
        }

        CONTROLLER_DEVICE.call_once(|| device.clone());

        // Registering a port can immediately probe its driver and issue PS/2 commands.
        for port in [Some(keyboard), mouse].into_iter().flatten() {
            if let Err(err) = aster_device::add_device(&port) {
                ostd::warn!("cannot register i8042 {:?} port: {err:?}", port.kind());
            }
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

impl I8042Driver {
    fn build_port(
        &self,
        parent: &Arc<PlatformBusDevice>,
        config: PortConfig,
    ) -> Arc<SerioBusDevice> {
        let port = SerioPort::new(config, parent.clone());
        let name = match port.kind() {
            PortKind::Kbd => "serio0",
            PortKind::Aux => "serio1",
        };
        SerioBusDevice::builder(&self.serio_bus, name, port)
            .parent(parent.clone())
            .build()
    }
}

const KEYBOARD_IRQ: u8 = 1;
const MOUSE_IRQ: u8 = 12;

fn request_irq(
    irq: u8,
    handle_irq: impl Fn() + Send + Sync + 'static,
) -> Result<MappedIrqLine, I8042ControllerError> {
    let mut line = IrqLine::alloc().map_err(|_| I8042ControllerError::DeviceAllocIrqFailed)?;
    line.on_active(move |_| handle_irq());

    IRQ_CHIP
        .get()
        .unwrap()
        .map_isa_pin_to(line, irq)
        .map_err(|_| I8042ControllerError::DeviceAllocIrqFailed)
}

fn irq_handler(
    device: &Arc<PlatformBusDevice>,
    keyboard: &Arc<SerioBusDevice>,
    mouse: Option<&Arc<SerioBusDevice>>,
) -> impl Fn() + Clone + 'static {
    let device = Arc::downgrade(device);
    let keyboard = Arc::downgrade(keyboard);
    let mouse = mouse.map(Arc::downgrade);

    move || {
        let Some(device) = device.upgrade() else {
            return;
        };
        let controller = device.downcast_ref::<I8042Controller>().unwrap();
        let Some((status, data)) = controller.receive_data() else {
            return;
        };

        // Both IRQs share the output buffer. Use its status to route the byte.
        let port = if status.contains(Status::AUX_DATA) {
            mouse.as_ref().and_then(|port| port.upgrade())
        } else {
            keyboard.upgrade()
        };
        if let Some(port) = port {
            port.receive(data);
        }
    }
}
