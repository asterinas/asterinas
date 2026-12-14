// SPDX-License-Identifier: MPL-2.0

//! VFS [`FileSystem`] implementation for an existing EROFS instance.
//!
//! It exposes the root inode, superblock, read-only flags, and active mount options.
//! The options are shown in `/proc/mounts` and `/proc/self/mountinfo`.
//!
//! Remounting updates the options of the existing filesystem instance.
//! Initial mount validation and per-device instance management are handled by
//! `fs_type`.

use alloc::format;

use super::super::{
    fs::{self as erofs_fs, Erofs, ErofsMountOptions},
    fs_type,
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
            blocks: sb.block_count() as usize,
            // EROFS reports the maximum inode capacity and the remaining inode count.
            files: usize::MAX,
            ffree: usize::MAX - sb.inode_count() as usize,
            flags: u64::from(self.flags().bits()),
            ..SuperBlock::new(
                u64::from(super_block::EROFS_SUPER_MAGIC_V1),
                sb.block_size(),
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
        let options = self.mount_options();
        Some(format!(
            "{}={},{}",
            erofs_fs::CACHE_STRATEGY_OPTION,
            options.cache_strategy().as_str(),
            if options.user_xattr_enabled() {
                "user_xattr"
            } else {
                "nouser_xattr"
            }
        ))
    }

    fn set_fs_flags(&self, flags: FsFlags, data: Option<&str>, _ctx: &Context) -> Result<()> {
        let options = ErofsMountOptions::parse(data)?;
        fs_type::validate_mount_flags(flags)?;

        self.set_mount_options(options);
        Ok(())
    }

    fn fs_event_subscriber_stats(&self) -> &FsEventSubscriberStats {
        self.fs_event_subscriber_stats()
    }
}
