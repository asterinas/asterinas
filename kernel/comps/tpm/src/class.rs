// SPDX-License-Identifier: MPL-2.0

//! Device classes for the exclusive raw TPM and the per-open resource manager.

use alloc::{boxed::Box, sync::Arc};
use core::sync::atomic::{AtomicBool, Ordering};

use aster_core::{
    device::{Device, DeviceType, registry::char},
    fs::{devtmpfs::DevtmpfsNodeMeta, file::PerOpenFileOps},
    prelude::*,
};
use aster_device::{
    class::{self, Class, ClassDevice, ClassHandle},
    common::{Attr, DevNum},
    uevent::UeventVars,
};
use device_id::{DeviceId, MajorId, MinorId};

use crate::{device::TpmDevice, file::TpmFile};

// aster-core reserves the misc major before process-stage components run.
const MISC_MAJOR: MajorId = MajorId::new(10);
const TPM_MINOR: MinorId = MinorId::new(224);
const TPMRM_MINOR: MinorId = MinorId::new(225);

pub(super) fn register_devices(chip: Arc<TpmDevice>) -> Result<()> {
    let raw_class = class::register(TpmClass)?;
    let rm_class = class::register(TpmRmClass)?;

    let raw = RawTpmDevice {
        id: DeviceId::new(MISC_MAJOR, TPM_MINOR),
        chip: chip.clone(),
        opened: Arc::new(AtomicBool::new(false)),
    };
    let rm = TpmRmDevice {
        id: DeviceId::new(MISC_MAJOR, TPMRM_MINOR),
        chip,
    };

    let raw = register_device(&raw_class, "tpm0", raw)?;
    if let Err(error) = register_device(&rm_class, "tpmrm0", rm) {
        let _ = char::unregister(raw.payload().id());
        let _ = aster_device::remove_device(&raw);
        return Err(error);
    }
    Ok(())
}

// The device model and the character device registry share the same payload.
fn register_device<C, D>(
    class: &Arc<ClassHandle<C>>,
    name: &'static str,
    device: D,
) -> Result<Arc<ClassDevice<C>>>
where
    C: Class<Device = Arc<D>>,
    D: Device,
{
    let id = device.id();
    let device = ClassDevice::builder(class, name, Arc::new(device))
        .devnum(DevNum::char(id))
        .build();
    aster_device::add_device(&device)?;
    if let Err(error) = char::register(device.payload().clone()) {
        let _ = aster_device::remove_device(&device);
        return Err(error);
    }
    Ok(device)
}

struct TpmClass;

struct RawTpmDevice {
    id: DeviceId,
    chip: Arc<TpmDevice>,
    // The last file reference releases the device after pending work drains.
    opened: Arc<AtomicBool>,
}

impl Class for TpmClass {
    const NAME: &'static str = "tpm";

    type Device = Arc<RawTpmDevice>;

    fn dev_attrs(&self) -> &'static [Attr<ClassDevice<Self>>] {
        &[]
    }

    fn append_uevent_vars(
        &self,
        _dev: &ClassDevice<Self>,
        _vars: &mut UeventVars,
    ) -> aster_device::common::Result<()> {
        Ok(())
    }
}

impl Device for RawTpmDevice {
    fn type_(&self) -> DeviceType {
        DeviceType::Char
    }

    fn id(&self) -> DeviceId {
        self.id
    }

    fn devtmpfs_meta(&self) -> Option<DevtmpfsNodeMeta> {
        // The device model creates the node when the device is added.
        None
    }

    fn open(&self) -> Result<Box<dyn PerOpenFileOps>> {
        if self.opened.swap(true, Ordering::AcqRel) {
            return Err(errno!(EBUSY, "the raw TPM device is already open"));
        }
        Ok(Box::new(TpmFile::new_raw(
            self.chip.clone(),
            self.opened.clone(),
        )))
    }
}

struct TpmRmClass;

struct TpmRmDevice {
    id: DeviceId,
    chip: Arc<TpmDevice>,
}

impl Class for TpmRmClass {
    const NAME: &'static str = "tpmrm";
    type Device = Arc<TpmRmDevice>;

    fn dev_attrs(&self) -> &'static [Attr<ClassDevice<Self>>] {
        &[]
    }

    fn append_uevent_vars(
        &self,
        _dev: &ClassDevice<Self>,
        _vars: &mut UeventVars,
    ) -> aster_device::common::Result<()> {
        Ok(())
    }
}

impl Device for TpmRmDevice {
    fn type_(&self) -> DeviceType {
        DeviceType::Char
    }

    fn id(&self) -> DeviceId {
        self.id
    }

    fn devtmpfs_meta(&self) -> Option<DevtmpfsNodeMeta> {
        // The device model creates the node when the device is added.
        None
    }

    fn open(&self) -> Result<Box<dyn PerOpenFileOps>> {
        Ok(Box::new(TpmFile::new_rm(self.chip.clone())))
    }
}
