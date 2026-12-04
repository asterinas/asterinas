// SPDX-License-Identifier: MPL-2.0

//! EROFS filesystem-type registration and mount handling.
//!
//! A mount request resolves its block device and selects the EROFS instance for that
//! device.
//! The first mount opens the image and registers its sysfs node; later mounts
//! reuse the live instance.
//! This module handles initial mount flags and options, while
//! remount operations are handled by the mounted filesystem instance.

use aster_systree::SysNode;
use device_id::DeviceId;
use spin::Once;

use super::{
    fs::{Erofs, ErofsMountOptions},
    systree_node::SysErofsRootNode,
};
use crate::{
    fs::vfs::{
        file_system::{FileSystem, FsFlags},
        registry::{DynFsType, FsAndRoot, FsCache, FsCreationCtx, FsProperties, FsType},
    },
    prelude::*,
};

pub(super) static EROFS_TYPE: ErofsType = ErofsType::new();

/// The EROFS mount-request entry that enforces inherent read-only semantics.
pub(super) struct ErofsType {
    instances: ErofsInstanceProvider,
}

impl ErofsType {
    const fn new() -> Self {
        Self {
            instances: ErofsInstanceProvider::new(),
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

    fn get_or_create(&self, request: &mut FsCreationCtx) -> Result<FsAndRoot> {
        validate_mount_flags(request)?;
        ErofsMountOptions::parse(request.args())?;

        let device = request.resolve_block_device()?.clone();
        let instance_flags = request.flags() | FsFlags::RDONLY;
        // SILENT remains a request hint; the instance reports only RDONLY.
        let mut instance_ctx =
            FsCreationCtx::from_block_device(device, instance_flags, request.args());

        // The `FsType` blanket implementation reuses the per-device instance
        // or creates one when needed.
        DynFsType::get_or_create(&self.instances, &mut instance_ctx)
    }

    fn sysnode(&self) -> Option<Arc<dyn SysNode>> {
        <ErofsInstanceProvider as FsType>::sysnode(&self.instances)
    }
}

fn validate_mount_flags(request: &FsCreationCtx) -> Result<()> {
    let allowed_flags = FsFlags::RDONLY | FsFlags::SILENT;
    if !(request.flags() - allowed_flags).is_empty() {
        return Err(errno!(EOPNOTSUPP, "unsupported erofs mount flags"));
    }

    Ok(())
}

/// A provider that reuses or creates one EROFS instance per device.
struct ErofsInstanceProvider {
    cache: FsCache<DeviceId>,
    sysfs_root: Once<Arc<SysErofsRootNode>>,
}

impl ErofsInstanceProvider {
    const fn new() -> Self {
        Self {
            cache: FsCache::new(),
            sysfs_root: Once::new(),
        }
    }

    /// Returns the sysfs root for changing each instance's `sync_decompress` policy.
    fn sysfs_root(&self) -> &Arc<SysErofsRootNode> {
        self.sysfs_root.call_once(SysErofsRootNode::new)
    }
}

impl FsType for ErofsInstanceProvider {
    type Key = DeviceId;

    fn name(&self) -> &'static str {
        "erofs"
    }

    fn properties(&self) -> FsProperties {
        FsProperties::NEED_DISK
    }

    fn create(&self, ctx: &mut FsCreationCtx) -> Result<Arc<dyn FileSystem>> {
        let disk = ctx.resolve_block_device()?.clone();
        let fs = Erofs::open(disk, ctx.args())?;
        fs.bind_sysfs(self.sysfs_root())?;
        Ok(fs)
    }

    fn obtain_key_and_cache(
        &self,
        ctx: &mut FsCreationCtx,
    ) -> Option<(DeviceId, &FsCache<DeviceId>)> {
        // The outer request layer has already resolved the device.
        let Ok(disk) = ctx.resolve_block_device() else {
            return None;
        };
        Some((disk.id(), &self.cache))
    }

    fn sysnode(&self) -> Option<Arc<dyn SysNode>> {
        Some(self.sysfs_root().clone())
    }
}
