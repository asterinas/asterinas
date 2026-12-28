// SPDX-License-Identifier: MPL-2.0

//! The input class exposes input sources as `inputN` under their parent devices.
//! Drivers register a source through [`crate::register_device`].
//! Evdev registers an `eventM` child for each source to expose `/dev/input/eventM`.

use alloc::{boxed::Box, format};

use aster_device::{
    class::{Class, ClassDevice},
    common::{Attr, DevNode, Result},
    uevent::UeventVars,
};
use aster_systree::SysObj;

use crate::{input_dev::InputDevice, input_handler::InputHandler};

/// The `input` class.
pub struct InputClass;

/// A device in the input class.
pub type InputClassDevice = ClassDevice<InputClass>;

/// The payload of an input class device.
pub enum InputClassMember {
    /// An `inputN` device that produces input events.
    Source(Box<dyn InputDevice>),
    /// An `eventM` device that delivers events to user space.
    Event(Box<dyn InputHandler>),
}

impl InputClassMember {
    /// Returns the driver-provided backend of an input source.
    ///
    /// # Panics
    ///
    /// Panics if called on an event device.
    pub fn backend(&self) -> &dyn InputDevice {
        let Self::Source(device) = self else {
            unreachable!("only input sources have an input device backend");
        };
        device.as_ref()
    }
}

impl Class for InputClass {
    const NAME: &'static str = "input";

    type Device = InputClassMember;

    fn devnode(&self, dev: &InputClassDevice) -> Option<DevNode> {
        match dev.payload() {
            InputClassMember::Source(_) => None,
            InputClassMember::Event(_) => Some(DevNode {
                path: Some(format!("input/{}", dev.name()).into()),
                mode: None,
            }),
        }
    }

    fn dev_attrs(&self) -> &'static [Attr<InputClassDevice>] {
        &[]
    }

    fn append_uevent_vars(&self, _dev: &InputClassDevice, _vars: &mut UeventVars) -> Result<()> {
        Ok(())
    }
}

pub(super) const SOURCE_ATTRS: &[Attr<InputClassDevice>] = &[
    Attr::ro("name", |dev, w| {
        writeln!(w, "{}", dev.backend().name())?;
        Ok(())
    }),
    Attr::ro("phys", |dev, w| {
        writeln!(w, "{}", dev.backend().phys())?;
        Ok(())
    }),
    Attr::ro("uniq", |dev, w| {
        writeln!(w, "{}", dev.backend().uniq())?;
        Ok(())
    }),
];
