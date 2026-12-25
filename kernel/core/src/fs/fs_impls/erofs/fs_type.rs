// SPDX-License-Identifier: MPL-2.0

//! EROFS filesystem-type registration and mount handling.
//!
//! The first mount validates its flags and opens the image with the requested options.
//! Subsequent mounts of the same device reuse the live instance with its current
//! configuration, subject to the VFS read-only compatibility check.

use aster_systree::SysNode;
use device_id::DeviceId;

use super::fs::Erofs;
use crate::{
    fs::vfs::{
        file_system::{FileSystem, FsFlags},
        registry::{FsCache, FsCreationCtx, FsProperties, FsType},
    },
    prelude::*,
};

/// The EROFS filesystem type with a shared instance cache.
pub(super) struct ErofsType {
    /// Live filesystem instances indexed by their backing device.
    cache: FsCache<DeviceId>,
}

pub(super) static EROFS_TYPE: ErofsType = ErofsType {
    cache: FsCache::new(),
};

impl FsType for ErofsType {
    type Key = DeviceId;

    fn name(&self) -> &'static str {
        "erofs"
    }

    fn properties(&self) -> FsProperties {
        FsProperties::NEED_DISK
    }

    fn create(&self, fs_creation_ctx: &mut FsCreationCtx) -> Result<Arc<dyn FileSystem>> {
        validate_mount_flags(fs_creation_ctx.flags())?;
        let disk = fs_creation_ctx.resolve_block_device()?.clone();
        Ok(Erofs::open(disk, fs_creation_ctx.args())?)
    }

    fn obtain_key_and_cache(
        &self,
        fs_creation_ctx: &mut FsCreationCtx,
    ) -> Option<(DeviceId, &FsCache<DeviceId>)> {
        let disk = fs_creation_ctx.resolve_block_device().ok()?;
        Some((disk.id(), &self.cache))
    }

    fn sysnode(&self) -> Option<Arc<dyn SysNode>> {
        None
    }
}

/// Validates flags when creating or reconfiguring an EROFS instance.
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
