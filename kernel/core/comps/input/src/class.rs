// SPDX-License-Identifier: MPL-2.0

//! The input class exposes input sources as `inputN` under their parent devices.
//! Drivers register a source through [`crate::register_device`].

use alloc::boxed::Box;

use aster_device::{
    class::{Class, ClassDevice},
    common::{Attr, Result},
    uevent::UeventVars,
};

use crate::input_dev::InputDevice;

/// The `input` class.
pub struct InputClass;

/// A device in the input class.
pub type InputClassDevice = ClassDevice<InputClass>;

/// The payload of an input class device.
pub enum InputClassMember {
    /// An `inputN` device that produces input events.
    Source(Box<dyn InputDevice>),
}

impl InputClassMember {
    /// Returns the driver-provided backend of an input source.
    pub fn backend(&self) -> &dyn InputDevice {
        let Self::Source(device) = self;
        device.as_ref()
    }
}

impl Class for InputClass {
    const NAME: &'static str = "input";

    type Device = InputClassMember;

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
