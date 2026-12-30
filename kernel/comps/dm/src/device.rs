// SPDX-License-Identifier: MPL-2.0

//! Tableless Device Mapper identity and minor-number ownership.

use alloc::{sync::Arc, vec::Vec};

use device_id::DeviceId;
use id_alloc::IdAlloc;
use ostd::sync::Mutex;

/// Owns a device's minor allocation and releases it when dropped.
///
/// `DmManager::create` builds this guard right after allocating a minor, so a
/// rejected creation drops the guard and returns the number to the pool.
#[derive(Debug)]
pub(crate) struct DmDeviceIdOwner {
    id: DeviceId,
    minors: Arc<Mutex<IdAlloc>>,
}

impl DmDeviceIdOwner {
    pub(crate) fn new(id: DeviceId, minors: Arc<Mutex<IdAlloc>>) -> Self {
        Self { id, minors }
    }

    fn id(&self) -> DeviceId {
        self.id
    }
}

impl Drop for DmDeviceIdOwner {
    fn drop(&mut self) {
        self.minors.lock().free(self.id.minor().get() as usize);
    }
}

/// The identity of one created mapped device.
#[derive(Debug)]
pub struct DmDevice {
    id_owner: DmDeviceIdOwner,
    mapper_name: Vec<u8>,
    uuid: Option<Vec<u8>>,
}

impl DmDevice {
    pub(crate) fn new(
        id_owner: DmDeviceIdOwner,
        mapper_name: Vec<u8>,
        uuid: Option<Vec<u8>>,
    ) -> Self {
        Self {
            id_owner,
            mapper_name,
            uuid,
        }
    }

    /// Returns the immutable block-device number.
    pub fn id(&self) -> DeviceId {
        self.id_owner.id()
    }

    /// Returns the opaque mapper name bytes used by the control plane.
    pub fn mapper_name(&self) -> &[u8] {
        &self.mapper_name
    }

    /// Returns the opaque UUID bytes, if one was supplied.
    pub fn uuid(&self) -> Option<&[u8]> {
        self.uuid.as_deref()
    }
}
