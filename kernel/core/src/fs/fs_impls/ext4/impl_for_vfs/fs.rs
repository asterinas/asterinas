// SPDX-License-Identifier: MPL-2.0

//! [`FileSystem`] trait implementation for [`Ext4`].
//!
//! Translates VFS-level mount, sync, stat, and root-inode requests into
//! the corresponding ext2-internal operations.

use aster_block::{BLOCK_SIZE, bio::BioStatus};

use crate::{
    fs::{
        fs_impls::ext4::{Ext4, super_block::MAGIC_NUM},
        utils::NAME_MAX,
        vfs::{
            file_system::{FileSystem, FsEventSubscriberStats, FsFlags, SuperBlock},
            inode::Inode,
        },
    },
    prelude::*,
    vm::page_cache::ErrorRecord,
};

impl FileSystem for Ext4 {
    fn name(&self) -> &'static str {
        self.fs_name()
    }

    fn sync(&self) -> Result<()> {
        // Stage all local state before issuing the single filesystem-wide
        // completion flush. No journal supplies crash-atomic checkpointing.
        self.sync_all()?;
        if self.block_device().sync()? != BioStatus::Complete {
            return Err(errno!(EIO, "failed to flush block device"));
        }
        Ok(())
    }

    fn error_record(&self) -> Option<&ErrorRecord> {
        Some(self.fs_error_record())
    }

    fn root_inode(&self) -> Arc<dyn Inode> {
        self.root_inode().unwrap()
    }

    fn sb(&self) -> SuperBlock {
        let sb = self.super_block();
        let state = sb.read_state();
        let blocks = if self.uses_minix_df() {
            sb.total_blocks()
        } else {
            sb.total_blocks().saturating_sub(sb.total_metadata_blocks())
        };
        SuperBlock {
            magic: MAGIC_NUM as u64,
            bsize: BLOCK_SIZE,
            blocks: blocks as usize,
            bfree: state.free_blocks_count() as usize,
            bavail: state
                .free_blocks_count()
                .saturating_sub(sb.reserved_blocks_count()) as usize,
            files: sb.total_inodes() as usize,
            ffree: state.free_inodes_count() as usize,
            fsid: 0,
            namelen: NAME_MAX,
            frsize: sb.fragment_size(),
            flags: 0,
            container_dev_id: self.container_device_id(),
        }
    }

    fn max_name_len(&self) -> usize {
        NAME_MAX
    }

    fn flags(&self) -> FsFlags {
        self.fs_flags()
    }

    fn set_fs_flags(&self, flags: FsFlags, _data: Option<&str>, _ctx: &Context) -> Result<()> {
        self.set_fs_flags(flags);
        warn!("ext2-specific handling for filesystem flags is not implemented");
        Ok(())
    }

    fn fs_event_subscriber_stats(&self) -> &FsEventSubscriberStats {
        self.fs_event_subscriber_stats()
    }
}
