// SPDX-License-Identifier: MPL-2.0

//! Mapper manager, identity indexes, and minor-number ownership.

use alloc::{collections::BTreeMap, sync::Arc, vec::Vec};

use aster_block::{self, MajorIdOwner};
use device_id::{DeviceId, MinorId};
use id_alloc::IdAlloc;
use ostd::sync::Mutex;

use crate::{DmCreateError, DmDevice, DmInitError, device::DmDeviceIdOwner};

/// The Device Mapper identity manager for the current boot session.
///
/// Reserving the block major under the name `device-mapper` makes the driver
/// discoverable through `/proc/devices`, which libdevmapper relies on.
pub struct DmManager {
    // Lock order: `inner` must be acquired before `minors`.
    major: MajorIdOwner,
    minors: Arc<Mutex<IdAlloc>>,
    inner: Mutex<ManagerInner>,
}

impl DmManager {
    /// Creates a manager and reserves the `device-mapper` block major.
    pub fn new() -> Result<Self, DmInitError> {
        let major = aster_block::allocate_major("device-mapper")
            .map_err(|_| DmInitError::MajorExhausted)?;
        Ok(Self {
            major,
            minors: Arc::new(Mutex::new(IdAlloc::with_capacity(
                MinorId::MAX.get() as usize + 1,
            ))),
            inner: Mutex::new(ManagerInner {
                by_id: BTreeMap::new(),
                by_name: BTreeMap::new(),
                by_uuid: BTreeMap::new(),
            }),
        })
    }

    /// Creates a tableless device indexed by its name and optional UUID.
    ///
    /// Like Linux, the minor is allocated before name and UUID uniqueness are
    /// checked, so number-allocation errors take precedence over identity
    /// collisions. A collision releases the temporary minor without changing
    /// any index.
    ///
    /// `name` and `uuid` must fit the `dm_ioctl` identity fields: at most 127
    /// and 128 bytes respectively, without NUL terminators.
    pub fn create(
        &self,
        name: Vec<u8>,
        uuid: Option<Vec<u8>>,
        requested_minor: Option<u32>,
    ) -> Result<Arc<DmDevice>, DmCreateError> {
        let mut inner = self.inner.lock();
        let minor = self.allocate_minor(requested_minor)?;
        let id = DeviceId::new(self.major.get(), minor);
        let id_owner = DmDeviceIdOwner::new(id, self.minors.clone());

        if inner.by_name.contains_key(&name) {
            return Err(DmCreateError::NameExists);
        }
        if uuid
            .as_deref()
            .is_some_and(|uuid| inner.by_uuid.contains_key(uuid))
        {
            return Err(DmCreateError::UuidExists);
        }

        let device = Arc::new(DmDevice::new(id_owner, name.clone(), uuid.clone()));
        inner.by_id.insert(id, device.clone());
        inner.by_name.insert(name, device.clone());
        if let Some(uuid) = uuid {
            inner.by_uuid.insert(uuid, device.clone());
        }
        Ok(device)
    }

    /// Looks up a device by its opaque mapper name bytes.
    pub fn lookup_name(&self, name: &[u8]) -> Option<Arc<DmDevice>> {
        self.inner.lock().by_name.get(name).cloned()
    }

    /// Looks up a device by its opaque UUID bytes.
    pub fn lookup_uuid(&self, uuid: &[u8]) -> Option<Arc<DmDevice>> {
        self.inner.lock().by_uuid.get(uuid).cloned()
    }

    /// Looks up a device by its device number.
    pub fn lookup_id(&self, id: DeviceId) -> Option<Arc<DmDevice>> {
        self.inner.lock().by_id.get(&id).cloned()
    }

    /// Allocates a minor number, either the requested one or the lowest free one.
    ///
    /// The requested number is range-checked before reaching the bitmap allocator,
    /// whose `alloc_specific` indexes the bitmap directly and would panic otherwise.
    fn allocate_minor(&self, requested_minor: Option<u32>) -> Result<MinorId, DmCreateError> {
        let mut minors = self.minors.lock();
        let minor = match requested_minor {
            Some(minor) => {
                let minor = MinorId::try_from(minor).map_err(|_| DmCreateError::MinorOutOfRange)?;
                minors
                    .alloc_specific(minor.get() as usize)
                    .ok_or(DmCreateError::MinorBusy)?
            }
            None => minors.alloc().ok_or(DmCreateError::MinorExhausted)?,
        };
        Ok(MinorId::new(minor as u32))
    }
}

struct ManagerInner {
    /// All created devices, including tableless ones.
    by_id: BTreeMap<DeviceId, Arc<DmDevice>>,
    by_name: BTreeMap<Vec<u8>, Arc<DmDevice>>,
    by_uuid: BTreeMap<Vec<u8>, Arc<DmDevice>>,
}

#[cfg(ktest)]
mod tests {
    use ostd::prelude::ktest;

    use super::*;

    #[ktest]
    fn allocates_requested_minors_and_releases_failed_creations() {
        let manager = DmManager::new().unwrap();

        let device = manager
            .create(b"dm-test".to_vec(), Some(b"uuid-test".to_vec()), Some(7))
            .unwrap();
        assert_eq!(device.id().major().get(), manager.major.get().get());
        assert_eq!(device.id().minor().get(), 7);
        assert_eq!(device.mapper_name(), b"dm-test".as_slice());
        assert_eq!(device.uuid(), Some(b"uuid-test".as_slice()));

        // A busy requested minor takes precedence over identity collisions.
        assert_eq!(
            manager
                .create(b"dm-test".to_vec(), None, Some(7))
                .unwrap_err(),
            DmCreateError::MinorBusy
        );
        assert_eq!(
            manager
                .create(b"dm-test".to_vec(), Some(b"uuid-test".to_vec()), None)
                .unwrap_err(),
            DmCreateError::NameExists
        );
        assert_eq!(
            manager
                .create(b"dm-other".to_vec(), Some(b"uuid-test".to_vec()), Some(8))
                .unwrap_err(),
            DmCreateError::UuidExists
        );

        let retry = manager.create(b"dm-other".to_vec(), None, Some(8)).unwrap();
        assert_eq!(retry.id().minor().get(), 8);
    }

    #[ktest]
    fn allocates_dynamic_minors_and_checks_requested_range() {
        let manager = DmManager::new().unwrap();

        let first = manager
            .create(b"dm-dynamic-0".to_vec(), None, None)
            .unwrap();
        assert_eq!(first.id().minor().get(), 0);

        let max = manager
            .create(b"dm-max-minor".to_vec(), None, Some(MinorId::MAX.get()))
            .unwrap();
        assert_eq!(max.id().minor().get(), MinorId::MAX.get());

        assert_eq!(
            manager
                .create(b"dm-overflow".to_vec(), None, Some(MinorId::MAX.get() + 1))
                .unwrap_err(),
            DmCreateError::MinorOutOfRange
        );

        let second = manager
            .create(b"dm-dynamic-1".to_vec(), None, None)
            .unwrap();
        assert_eq!(second.id().minor().get(), 1);
    }
}
