// SPDX-License-Identifier: MPL-2.0

use alloc::{boxed::Box, format, sync::Arc};

use aster_core::{
    device::{Device, DeviceType, registry::char},
    fs::{
        devtmpfs::DevtmpfsNodeMeta,
        file::{MappedObject, PerOpenFileOps},
    },
    prelude::*,
};
use aster_device::common::{AnyDevice, DevNum};
use device_id::{DeviceId, MajorId, MinorId};

use crate::{
    class::{self, DrmClassDevice},
    device::{DrmDevice, DrmMaster, RegisteredDrmDevice},
    file::DrmFile,
    gem::object::DrmGemObject,
};

const DRM_MAJOR_ID: u16 = 226;
const PRIMARY_MINOR_BASE: u32 = 0;
const RENDER_MINOR_BASE: u32 = 128;

/// Represents a DRM minor node exposed to userspace.
///
/// A `DrmMinor` corresponds to a single character device registered under
/// `/dev/dri/` (such as `/dev/dri/cardX` or `/dev/dri/renderDX`). It does not
/// own hardware state by itself; instead, it provides a userspace-facing
/// access point with a specific permission and usage model.
///
/// Multiple `DrmMinor` instances may reference the same underlying
/// `DrmDevice`, sharing the same driver instance and global device state.
/// The semantic differences between minors (e.g. authentication requirements,
/// ioctl visibility, access restrictions) are expressed via `type_` and
/// enforced by the minor and ioctl layers.
#[derive(Debug)]
pub(super) struct DrmMinor {
    type_: DrmMinorType,
    registered_device: Arc<RegisteredDrmDevice>,
}

impl DrmMinor {
    pub(super) fn register(
        parent: Arc<dyn AnyDevice>,
        registered_device: Arc<RegisteredDrmDevice>,
        type_: DrmMinorType,
    ) -> Result<Arc<DrmClassDevice>> {
        let index = registered_device.index();
        let (name, minor_id) = match type_ {
            DrmMinorType::Primary => (format!("card{index}"), PRIMARY_MINOR_BASE + index),
            DrmMinorType::Render => {
                let minor_id = RENDER_MINOR_BASE + index;
                (format!("renderD{minor_id}"), minor_id)
            }
        };
        let id = DeviceId::new(MajorId::new(DRM_MAJOR_ID), MinorId::new(minor_id));

        let minor = Self {
            type_,
            registered_device,
        };
        let device = DrmClassDevice::builder(class::DRM_CLASS.get().unwrap(), name, minor)
            .parent(parent)
            .devnum(DevNum::char(id))
            .build();

        char::register(Arc::new(DrmCharDevice(device.clone())))?;

        if let Err(err) = aster_device::add_device(&device) {
            char::unregister(id).unwrap();
            return Err(err.into());
        }

        Ok(device)
    }

    pub(super) fn unregister(device: &Arc<DrmClassDevice>) {
        aster_device::remove_device(device).unwrap();
        char::unregister(device.devnum().unwrap().id()).unwrap();
    }

    pub(super) fn type_(&self) -> DrmMinorType {
        self.type_
    }

    pub(super) fn device(&self) -> &Arc<dyn DrmDevice> {
        self.registered_device.device()
    }

    /// Opens a client through this minor and returns its master context, if applicable.
    pub(super) fn open_client(&self, client_id: u64) -> Option<Arc<DrmMaster>> {
        match self.type_ {
            DrmMinorType::Primary => Some(self.registered_device.open_primary_client(client_id)),
            _ => None,
        }
    }

    pub(super) fn is_client_master(&self, client_id: u64) -> bool {
        match self.type_ {
            DrmMinorType::Primary => self.registered_device.is_client_master(client_id),
            _ => false,
        }
    }

    pub(super) fn authenticate_magic(&self, client_id: u64, magic: u32) -> Result<()> {
        self.check_primary()?;
        self.registered_device.authenticate_magic(client_id, magic)
    }

    pub(super) fn set_master(
        &self,
        client_id: u64,
        retained_master: Option<&Arc<DrmMaster>>,
    ) -> Result<Arc<DrmMaster>> {
        self.check_primary()?;
        self.registered_device
            .set_master(client_id, retained_master)
    }

    pub(super) fn drop_master(&self, client_id: u64) -> Result<()> {
        self.check_primary()?;
        self.registered_device.drop_master(client_id)
    }

    fn check_primary(&self) -> Result<()> {
        if !matches!(self.type_, DrmMinorType::Primary) {
            return Err(errno!(EACCES, "the DRM operation requires a primary node"));
        }

        Ok(())
    }

    pub(super) fn gem_mmap_offset(&self, object: &Arc<DrmGemObject>) -> Result<u64> {
        self.registered_device.gem_mmap_offset(object)
    }

    pub(super) fn create_gem_mapped_object(
        &self,
        client_id: u64,
        offset: usize,
        size: usize,
    ) -> Result<Box<dyn MappedObject>> {
        self.registered_device
            .create_gem_mapped_object(client_id, offset, size)
    }
}

#[derive(Debug)]
struct DrmCharDevice(Arc<DrmClassDevice>);

impl Device for DrmCharDevice {
    fn id(&self) -> DeviceId {
        self.0.devnum().unwrap().id()
    }

    fn type_(&self) -> DeviceType {
        DeviceType::Char
    }

    fn devtmpfs_meta(&self) -> Option<DevtmpfsNodeMeta> {
        None
    }

    fn open(&self) -> Result<Box<dyn PerOpenFileOps>> {
        Ok(Box::new(DrmFile::new(self.0.clone())))
    }
}

/// The userspace-facing role of a DRM device node.
///
/// Primary nodes provide display-management and authenticated legacy
/// operations, while render nodes provide unprivileged rendering access.
#[derive(Clone, Copy, Debug)]
pub(super) enum DrmMinorType {
    Primary,
    Render,
}
