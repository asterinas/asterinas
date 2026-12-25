// SPDX-License-Identifier: MPL-2.0

//! The platform bus for devices described by firmware or board code.
//!
//! To register a device on the platform bus, implement [`AnyPlatformDevice`]
//! for the device type and pass a boxed instance to [`register_device`].
//! To register a driver on the bus, implement [`Driver<PlatformBus>`](Driver)
//! for the driver type and pass a boxed instance to [`register_driver`].

#![no_std]
#![deny(unsafe_code)]

extern crate alloc;

use alloc::{boxed::Box, format, sync::Arc};
use core::any::Any;

use aster_device::{
    bus::{self, Bus, BusDevice, BusHandle, Driver, DriverHandle},
    common::{AnyDevice, Attr, BareDevice, Result},
    uevent::UeventVars,
};
use component::{ComponentInitError, init_component};
use spin::Once;

/// The bus for platform devices.
pub struct PlatformBus;

impl Bus for PlatformBus {
    const NAME: &'static str = "platform";

    type Device = Box<dyn AnyPlatformDevice>;
    type MatchData = str;

    fn matches(&self, dev: &Self::Device, data: &str) -> bool {
        dev.name() == data
    }

    fn dev_attrs(&self) -> &'static [Attr<PlatformBusDevice>] {
        &[]
    }

    fn append_uevent_vars(&self, _dev: &PlatformBusDevice, _vars: &mut UeventVars) -> Result<()> {
        Ok(())
    }
}

/// A platform device registered in the device model.
pub type PlatformBusDevice = BusDevice<PlatformBus>;

/// Device-specific data carried by a [`PlatformBusDevice`].
pub trait AnyPlatformDevice: Any + Send + Sync {
    /// Returns the base name used for driver matching.
    fn name(&self) -> &str;

    /// Returns the instance number appended to the base name in sysfs, if any.
    fn instance_id(&self) -> Option<u32>;
}

impl dyn AnyPlatformDevice {
    /// Returns the platform device payload as `&T` if its concrete type is `T`.
    pub fn downcast_ref<T: AnyPlatformDevice>(&self) -> Option<&T> {
        (self as &dyn Any).downcast_ref::<T>()
    }
}

/// Registers a device on the platform bus.
///
/// Devices without an explicit parent are registered under `/sys/devices/platform`.
pub fn register_device(
    parent: Option<Arc<dyn AnyDevice>>,
    payload: Box<dyn AnyPlatformDevice>,
) -> Result<()> {
    let name = match payload.instance_id() {
        Some(id) => format!("{}.{id}", payload.name()),
        None => payload.name().into(),
    };
    let device = PlatformBusDevice::builder(PLATFORM_BUS.get().unwrap(), name, payload)
        .parent(parent.unwrap_or_else(|| PLATFORM_ROOT.get().unwrap().clone()))
        .build();

    aster_device::add_device(&device)
}

/// Registers a driver on the platform bus.
pub fn register_driver(
    driver: Box<dyn Driver<PlatformBus>>,
) -> Result<Arc<DriverHandle<PlatformBus>>> {
    PLATFORM_BUS.get().unwrap().register_driver(driver)
}

static PLATFORM_BUS: Once<Arc<BusHandle<PlatformBus>>> = Once::new();
static PLATFORM_ROOT: Once<Arc<BareDevice>> = Once::new();

#[init_component]
fn init() -> core::result::Result<(), ComponentInitError> {
    PLATFORM_BUS.call_once(|| bus::register(PlatformBus).unwrap());
    PLATFORM_ROOT.call_once(|| {
        let root = BareDevice::new_root("platform");
        aster_device::add_device(&root).unwrap();
        root
    });
    Ok(())
}
