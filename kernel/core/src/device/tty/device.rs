// SPDX-License-Identifier: MPL-2.0

//! TTY devices.
//!
//! This module implements TTY devices such as `/dev/tty0`, `/dev/tty`, and `/dev/console`.
//!
//! Reference: <https://www.kernel.org/doc/html/latest/admin-guide/devices.html>

use device_id::{DeviceId, MinorId};
use spin::Once;

use super::{TTY_AUX_MAJOR_ID, TTY_MAJOR_ID};
use crate::{
    device::{
        CharDevice, Device, DeviceType,
        registry::char,
        tty::{hvc::hvc0_device, serial::serial0_device, vt::active_vt},
    },
    fs::{
        devtmpfs::DevtmpfsNodeMeta,
        file::{PerOpenFileOps, mkmod},
    },
    prelude::*,
};

// Reference: <https://elixir.bootlin.com/linux/v6.17/source/Documentation/admin-guide/devices.txt#L132>.
const TTY0_DEVICE_ID: DeviceId = DeviceId::new(TTY_MAJOR_ID, MinorId::new(0));

// Reference: <https://elixir.bootlin.com/linux/v6.17/source/Documentation/admin-guide/devices.txt#L154>.
const TTY_DEVICE_ID: DeviceId = DeviceId::new(TTY_AUX_MAJOR_ID, MinorId::new(0));

/// The device ID of `/dev/console`.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/Documentation/admin-guide/devices.txt#L155>.
pub(crate) const CONSOLE_DEVICE_ID: DeviceId = DeviceId::new(TTY_AUX_MAJOR_ID, MinorId::new(1));

struct TtyDeviceRegions {
    tty0: char::DeviceIdRegionOwner,
    tty: char::DeviceIdRegionOwner,
    console: char::DeviceIdRegionOwner,
}

static REGIONS: Once<TtyDeviceRegions> = Once::new();

/// Corresponds to `/dev/tty0` in the file system. This device represents the active virtual
/// terminal.
pub(crate) struct Tty0Device;

impl Device for Tty0Device {
    fn type_(&self) -> DeviceType {
        DeviceType::Char
    }

    fn id(&self) -> DeviceId {
        TTY0_DEVICE_ID
    }

    fn devtmpfs_meta(&self) -> Option<DevtmpfsNodeMeta> {
        Some(DevtmpfsNodeMeta::new("tty0").unwrap())
    }

    fn open(&self) -> Result<Box<dyn PerOpenFileOps>> {
        active_vt().open()
    }
}

impl CharDevice for Tty0Device {
    fn id_owner(&self) -> &char::DeviceIdRegionOwner {
        &REGIONS.get().unwrap().tty0
    }
}

/// Corresponds to `/dev/tty` in the file system. This device represents the controlling terminal
/// of the session of the current process.
pub(crate) struct TtyDevice;

impl Device for TtyDevice {
    fn type_(&self) -> DeviceType {
        DeviceType::Char
    }

    fn id(&self) -> DeviceId {
        TTY_DEVICE_ID
    }

    fn devtmpfs_meta(&self) -> Option<DevtmpfsNodeMeta> {
        // Reference: <https://elixir.bootlin.com/linux/v6.18/source/drivers/tty/tty_io.c#L3511>.
        Some(DevtmpfsNodeMeta::with_mode("tty", mkmod!(a+rw)).unwrap())
    }

    fn open(&self) -> Result<Box<dyn PerOpenFileOps>> {
        let Some(terminal) = current!().terminal() else {
            return Err(errno!(
                ENOTTY,
                "the process does not have a controlling terminal"
            ));
        };

        terminal.open()
    }
}

impl CharDevice for TtyDevice {
    fn id_owner(&self) -> &char::DeviceIdRegionOwner {
        &REGIONS.get().unwrap().tty
    }
}

/// Corresponds to `/dev/console` in the file system. This device represents a console to which
/// system messages will be sent.
pub(crate) struct SystemConsole {
    inner: Arc<dyn Device>,
}

impl SystemConsole {
    /// Returns the singleton instance of the console device.
    pub(crate) fn singleton() -> &'static Arc<SystemConsole> {
        static INSTANCE: Once<Arc<SystemConsole>> = Once::new();

        INSTANCE.call_once(|| {
            // TODO: Support specifying multiple TTY devices, e.g., "console=hvc0 console=tty0".
            let console_name = CONSOLES
                .get()
                .and_then(|consoles| consoles.first().map(|s| s.as_str()))
                .unwrap_or("tty0");

            let device = match console_name {
                "tty0" => Some(Arc::new(Tty0Device) as _),
                "ttyS0" => serial0_device().cloned().map(|device| device as _),
                "hvc0" => hvc0_device().cloned().map(|device| device as _),
                _ => None,
            };
            let inner = device.unwrap_or_else(|| {
                warn!(
                    "'{}' console not found, falling back to 'tty0'",
                    console_name
                );
                Arc::new(Tty0Device) as _
            });

            Arc::new(Self { inner })
        })
    }
}

impl Device for SystemConsole {
    fn type_(&self) -> DeviceType {
        DeviceType::Char
    }

    fn id(&self) -> DeviceId {
        CONSOLE_DEVICE_ID
    }

    fn devtmpfs_meta(&self) -> Option<DevtmpfsNodeMeta> {
        Some(DevtmpfsNodeMeta::new("console").unwrap())
    }

    fn open(&self) -> Result<Box<dyn PerOpenFileOps>> {
        self.inner.open()
    }
}

impl CharDevice for SystemConsole {
    fn id_owner(&self) -> &char::DeviceIdRegionOwner {
        &REGIONS.get().unwrap().console
    }
}

pub(super) fn init_in_first_process() -> Result<()> {
    REGIONS.try_call_once(|| -> Result<_> {
        Ok(TtyDeviceRegions {
            tty0: char::acquire_device_id(TTY0_DEVICE_ID, "/dev/vc/0")?,
            tty: char::acquire_device_id(TTY_DEVICE_ID, "/dev/tty")?,
            console: char::acquire_device_id(CONSOLE_DEVICE_ID, "/dev/console")?,
        })
    })?;

    char::register(Arc::new(Tty0Device))?;
    char::register(Arc::new(TtyDevice))?;
    char::register(SystemConsole::singleton().clone())?;

    Ok(())
}

static CONSOLES: Once<Vec<String>> = Once::new();
aster_cmdline::define_repeatable_kv_param!("console", CONSOLES);
