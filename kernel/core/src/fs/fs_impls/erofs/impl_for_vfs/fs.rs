// SPDX-License-Identifier: MPL-2.0

//! VFS [`FileSystem`] implementation for an existing EROFS instance.
//!
//! It exposes the root inode, superblock, read-only flags, and active mount options.
//! The options are shown in `/proc/mounts` and `/proc/self/mountinfo`.
//!
//! Remount requests are handled here because they can update the instance.
//! Initial mount validation and per-device instance management are handled by
//! [`fs_type`](super::super::fs_type).

use alloc::format;

use super::super::{
    fs::{self as erofs_fs, Erofs, ErofsMountOptions},
    ondisk::super_block,
};
use crate::{
    fs::{
        utils,
        vfs::{
            file_system::{FileSystem, FsEventSubscriberStats, FsFlags, SuperBlock},
            inode::Inode,
        },
    },
    prelude::*,
};

impl FileSystem for Erofs {
    fn name(&self) -> &'static str {
        "erofs"
    }

    fn sync(&self) -> Result<()> {
        Ok(())
    }

    fn root_inode(&self) -> Arc<dyn Inode> {
        self.lookup_inode(u64::from(self.super_block().root_nid()))
            .unwrap()
    }

    fn sb(&self) -> SuperBlock {
        let sb = self.super_block();
        SuperBlock {
            blocks: sb.blocks_count() as usize,
            // EROFS reports the maximum inode capacity and the remaining inode count.
            files: usize::MAX,
            ffree: usize::MAX - sb.inodes_count() as usize,
            flags: u64::from(self.flags().bits()),
            ..SuperBlock::new(
                u64::from(super_block::EROFS_SUPER_MAGIC_V1),
                sb.block_size_bytes(),
                utils::NAME_MAX,
                self.device_id(),
            )
        }
    }

    fn max_name_len(&self) -> usize {
        utils::NAME_MAX
    }

    fn flags(&self) -> FsFlags {
        FsFlags::RDONLY
    }

    fn options(&self) -> Option<String> {
        Some(format!(
            "{}={},{}",
            erofs_fs::CACHE_STRATEGY_OPTION,
            self.pcluster_manager().cache_strategy().as_str(),
            if self.user_xattr_enabled() {
                "user_xattr"
            } else {
                "nouser_xattr"
            }
        ))
    }

    fn set_fs_flags(&self, flags: FsFlags, data: Option<&str>, _ctx: &Context) -> Result<()> {
        let options = ErofsMountOptions::parse(data)?;
        let allowed_flags = FsFlags::RDONLY | FsFlags::SILENT;
        if !(flags - allowed_flags).is_empty() {
            return Err(errno!(EOPNOTSUPP));
        }
        if !flags.contains(FsFlags::RDONLY) {
            return Err(errno!(EROFS));
        }

        self.pcluster_manager()
            .set_cache_strategy(options.cache_strategy());
        self.set_user_xattr_enabled(options.user_xattr_enabled());
        Ok(())
    }

    fn fs_event_subscriber_stats(&self) -> &FsEventSubscriberStats {
        self.fs_event_subscriber_stats()
    }
}
