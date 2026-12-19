// SPDX-License-Identifier: MPL-2.0

//! EROFS filesystem-type registration and mount handling.
//!
//! Each mount request validates its mount flags and options, resolves the backing
//! block device, and returns the EROFS instance for that device. The first mount
//! opens the image; subsequent mounts for the same device
//! reuse the existing instance with its current configuration.

use aster_systree::SysNode;
use device_id::DeviceId;

use super::fs::{Erofs, ErofsMountOptions};
use crate::{
    fs::vfs::{
        file_system::{FileSystem, FsFlags},
        registry::{DynFsType, FsAndRoot, FsCache, FsCreationCtx, FsProperties, FsType},
    },
    prelude::*,
};

pub(super) static EROFS_TYPE: ErofsType = ErofsType::new();

/// The EROFS filesystem type with mount-request validation.
pub(super) struct ErofsType {
    instances: ErofsInstanceProvider,
}

impl ErofsType {
    const fn new() -> Self {
        Self {
            instances: ErofsInstanceProvider {
                cache: FsCache::new(),
            },
        }
    }
}

impl DynFsType for ErofsType {
    fn name(&self) -> &'static str {
        <ErofsInstanceProvider as FsType>::name(&self.instances)
    }

    fn properties(&self) -> FsProperties {
        <ErofsInstanceProvider as FsType>::properties(&self.instances)
    }

    fn get_or_create(&self, fs_creation_ctx: &mut FsCreationCtx) -> Result<FsAndRoot> {
        // Cache hits skip instance creation, so validate every mount request here.
        ErofsMountOptions::parse(fs_creation_ctx.args())?;
        validate_mount_flags(fs_creation_ctx.flags())?;

        fs_creation_ctx.resolve_block_device()?;

        DynFsType::get_or_create(&self.instances, fs_creation_ctx)
    }

    fn sysnode(&self) -> Option<Arc<dyn SysNode>> {
        <ErofsInstanceProvider as FsType>::sysnode(&self.instances)
    }
}

/// A provider that reuses or creates one EROFS instance per device.
struct ErofsInstanceProvider {
    cache: FsCache<DeviceId>,
}

impl FsType for ErofsInstanceProvider {
    type Key = DeviceId;

    fn name(&self) -> &'static str {
        "erofs"
    }

    fn properties(&self) -> FsProperties {
        FsProperties::NEED_DISK
    }

    fn create(&self, fs_creation_ctx: &mut FsCreationCtx) -> Result<Arc<dyn FileSystem>> {
        let disk = fs_creation_ctx.resolve_block_device()?.clone();
        Ok(Erofs::open(disk, fs_creation_ctx.args())?)
    }

    fn obtain_key_and_cache(
        &self,
        fs_creation_ctx: &mut FsCreationCtx,
    ) -> Option<(DeviceId, &FsCache<DeviceId>)> {
        // `ErofsType::get_or_create` has already resolved the device.
        let disk = fs_creation_ctx.resolve_block_device().ok()?;
        Some((disk.id(), &self.cache))
    }

    fn sysnode(&self) -> Option<Arc<dyn SysNode>> {
        None
    }
}

/// Validates mount or remount flags accepted by EROFS.
pub(super) fn validate_mount_flags(flags: FsFlags) -> Result<()> {
    let allowed_flags = FsFlags::RDONLY | FsFlags::SILENT;
    if !allowed_flags.contains(flags) {
        return Err(errno!(EOPNOTSUPP, "unsupported erofs mount flags"));
    }
    if !flags.contains(FsFlags::RDONLY) {
        return Err(errno!(EROFS));
    }

    Ok(())
}
