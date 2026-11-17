// SPDX-License-Identifier: MPL-2.0

//! Writeback and reclaim for EXT2/EXT4 inodes.
//!
//! Without a journal, data and external mapping blocks must reach disk
//! before the inode descriptor. With a journal, metadata is staged at
//! mutation time and `fsync` waits for the inode's last transaction.

#![short_vis_path::add(ext4)]

use super::{super::Ext4, Inode, InodeInner, RawInode};
use crate::fs::ext4::{
    journal::{MetadataUpdate, OrphanAction, UpdateKind},
    prelude::*,
    utils,
};

impl Inode {
    /// Extends [`Self::sync_data`] to cover external attributes.
    ///
    /// On a journaled mount the inode transaction already covers the
    /// attribute block, so no separate writeback is needed.
    pub(in ext4) fn sync_all(&self) -> Result<()> {
        let fs = self.fs()?;
        if fs.journal.get().is_none()
            && let Some(xattr) = &self.xattr
        {
            xattr.sync(&fs)?;
        }
        self.sync_data()
    }

    /// Writes dirty file data and waits for the writes to complete.
    ///
    /// Without a journal this also writes mapping nodes and stages the
    /// descriptor in the inode table. The caller still needs to flush that
    /// table slot or, on a journaled mount, wait for commit.
    pub(in ext4) fn sync_data(&self) -> Result<()> {
        let fs = self.fs()?;
        let mut inner = self.inner.write();
        inner.sync_data_pages(&fs)?;
        inner.write_back_inode_desc(&fs, self.ino)
    }

    /// Waits for the last transaction that updated this inode to commit.
    ///
    /// Other handles may need the inode lock to finish their edits, so
    /// only the lookup of the transaction ID holds the lock.
    pub(in ext4) fn wait_for_commit(
        &self,
        journal: &crate::fs::ext4::journal::MountedJournal,
    ) -> Result<()> {
        let id = self.inner.read().last_staged_transaction_id;
        if let Some(id) = id {
            journal.wait_for_commit(id)?;
        }
        Ok(())
    }

    /// Attempts final reclaim for a deleted inode.
    pub(in ext4) fn try_reclaim_deleted_inode(&self) -> Result<bool> {
        if self.link_count() != 0 {
            return Ok(false);
        }

        let fs = self.fs()?;
        let group = fs.block_group(self.block_group_idx);
        if !group.is_inode_allocated(self.ino)? {
            return Ok(false);
        }

        // The last reference and mount recovery both have exclusive access.
        // Keep the orphan and its xattr until all mapping batches have finished,
        // even if an earlier mount already set the on-disk size to zero.
        if fs.journal.get().is_some() && self.inner.read().block_manager().is_ok() {
            self.truncate_batches(&fs, 0)?;
        }
        let mut update = fs.begin_update(UpdateKind::Reclaim)?;
        if let Some(xattr) = self.xattr.as_ref() {
            xattr.delete_xattr_block(&mut update)?;
        }

        let mut inner = self.inner.write();
        if !update.is_journaled()
            && let Ok(mapping) = inner.block_manager().cloned()
        {
            let old_size = inner.file_size();
            inner.resize_page_cache(0, old_size)?;
            mapping.truncate_to_byte_len(&mut update, 0)?;
        }
        inner.set_dtime(utils::now());
        inner.set_file_size(0);
        inner.set_file_acl(0);
        inner.write_back_inode_desc(&fs, self.ino)?;

        inner.stage(&mut update, self.ino)?;
        update.free_inode(self.ino, self.type_)?;
        drop(inner);
        update.finish()?;
        Ok(true)
    }
}

impl InodeInner {
    /// Returns the inode's sector count rounded up to whole filesystem blocks,
    /// including data, mapping nodes, and the external attribute block.
    pub(super) fn nr_allocated_blocks(&self) -> usize {
        (self.raw_block_ptrs().sector_count as usize).div_ceil(BLOCK_SIZE / SECTOR_SIZE)
    }

    /// Stages the inode in the same transaction as its metadata changes.
    ///
    /// Publish the transaction ID under the inode lock so `fsync` cannot
    /// observe the new state without knowing which commit to wait for.
    /// Without a journal the inode stays dirty for later writeback.
    pub(super) fn stage(&mut self, update: &mut MetadataUpdate<'_>, ino: Ext4Ino) -> Result<()> {
        let orphan = if update.kind == UpdateKind::Reclaim {
            Some(OrphanAction::Remove)
        } else if self.link_count() == 0 || self.truncating {
            Some(OrphanAction::Keep)
        } else {
            None
        };
        self.stage_with_orphan(update, ino, orphan)
    }

    /// Keeps the target size and orphan membership in one transaction.
    /// A concurrent unlink takes precedence over finishing a linked truncate.
    pub(super) fn stage_with_cleanup(
        &mut self,
        update: &mut MetadataUpdate<'_>,
        ino: Ext4Ino,
        needs_cleanup: bool,
    ) -> Result<()> {
        let was_truncating = self.truncating;
        self.truncating = needs_cleanup;
        if self.truncating || !was_truncating || self.link_count() == 0 {
            return self.stage(update, ino);
        }
        self.set_dtime(Duration::ZERO);
        self.stage_with_orphan(update, ino, Some(OrphanAction::Remove))
    }

    fn stage_with_orphan(
        &mut self,
        update: &mut MetadataUpdate<'_>,
        ino: Ext4Ino,
        orphan: Option<OrphanAction>,
    ) -> Result<()> {
        if !update.is_journaled() {
            return Ok(());
        }
        let id = update
            .stage_inode(ino, self.snapshot_descriptor(), orphan)
            .inspect_err(|_| update.abort_journal())?;
        self.last_staged_transaction_id = Some(id);
        if update.may_change_mapping(self.inode_type()) {
            self.clear_dirty();
        } else {
            self.desc.clear_dirty();
        }
        Ok(())
    }

    /// Writes dirty mapping nodes before staging the inode descriptor in page cache.
    ///
    /// Also handles dirty external nodes when the inode-resident mapping is
    /// clean. A mapping writeback error leaves the descriptor unstaged and dirty
    /// state available for retry. Successful staging clears inode-local dirty
    /// flags; the block group remains responsible for flushing the inode table.
    pub(super) fn write_back_inode_desc(&mut self, fs: &Ext4, ino: Ext4Ino) -> Result<()> {
        if fs.journal.get().is_some() || !self.is_dirty() {
            return Ok(());
        }

        self.sync_mapping_metadata()?;
        fs.write_back_inode_desc(ino, &self.snapshot_descriptor())?;
        self.clear_dirty();
        Ok(())
    }

    fn snapshot_descriptor(&mut self) -> RawInode {
        let ptrs = self.raw_block_ptrs();
        self.desc.block_ptrs = ptrs.block_ptrs;
        self.desc.sector_count = ptrs.sector_count;
        RawInode::from(&*self.desc)
    }

    fn sync_data_pages(&self, fs: &Ext4) -> Result<()> {
        let file_size = self.file_size();
        if file_size == 0 {
            return Ok(());
        }

        // JBD2 checkpoints journaled directory blocks from the metadata cache.
        if self.inode_type() == InodeType::Dir && fs.super_block().has_journal() {
            return Ok(());
        }

        // Flush dirty data pages in [0, file_size) and wait for completion.
        match &self.payload {
            super::InodePayload::DataBacked { page_cache, .. } => {
                page_cache.flush_range(0..file_size)
            }
            _ => Ok(()),
        }
    }

    fn sync_mapping_metadata(&self) -> Result<()> {
        match &self.payload {
            super::InodePayload::DataBacked { block_manager, .. } => block_manager.sync_metadata(),
            _ => Ok(()),
        }
    }
}

#[cfg(ktest)]
mod tests {
    use alloc::format;

    use aster_block::BLOCK_SIZE;
    use ostd::prelude::ktest;

    use crate::{
        fs::{
            ext4::{
                Ext4,
                fs::MountFlavor,
                inode::{FilePerm, block_mapping::AllocationMode},
                test_utils::{ExtFixture, ExtFixtureBuilder, assert_errno, create_file},
            },
            file::{AccessMode, FileLike, InodeHandle, InodeType, StatusFlags, SyncMode},
            utils::NAME_MAX,
            vfs::{
                file_system::{FileSystem, FsFlags},
                inode::Inode,
                path::{Mount, Path},
            },
        },
        prelude::*,
    };

    fn ext4_fixture() -> ExtFixture {
        crate::time::clocks::init_for_ktest();
        ExtFixtureBuilder::new(1, 2048)
            .with_mount_flavor(MountFlavor::Ext4)
            .with_free_blocks(64, 64)
            .with_free_inodes(1000, 1000)
            .with_group0_used_dirs(1)
            .build()
            .unwrap()
    }

    #[ktest]
    fn directory_writeback_error_is_reported_once_per_open() {
        let f = ext4_fixture();
        let root = f.root();
        let path = Path::new_root(Mount::new_pseudo(f.fs.clone()).unwrap());
        let open_dir_fn = || {
            InodeHandle::new_unchecked_access(
                path.clone(),
                AccessMode::O_RDONLY,
                StatusFlags::empty(),
            )
            .unwrap()
        };
        let first = open_dir_fn();
        let second = open_dir_fn();
        let data_only = open_dir_fn();
        let child = root
            .create("child", InodeType::Dir, FilePerm::from_bits_truncate(0o755))
            .unwrap();
        let child_record = child.writeback_error_record().unwrap();
        let mut child_observer = child_record.sample();

        let mapping = root.inner.read().block_manager().unwrap().clone();
        let bid = mapping.lookup_readable_block(0).unwrap().unwrap() as usize;
        let writes = f.disk.block_writes(bid);
        f.disk.fail_write_block(Some(bid));
        assert_errno!(first.sync(SyncMode::Full), Errno::EIO);
        f.disk.fail_write_block(None);

        // The failed block is clean. Both fsync and fdatasync must still
        // report the error to other handles open at the time of failure.
        assert_errno!(second.sync(SyncMode::Full), Errno::EIO);
        assert_errno!(data_only.sync(SyncMode::Data), Errno::EIO);
        first.sync(SyncMode::Full).unwrap();
        second.sync(SyncMode::Full).unwrap();
        data_only.sync(SyncMode::Data).unwrap();
        open_dir_fn().sync(SyncMode::Full).unwrap();
        child_record.check_and_update(&mut child_observer).unwrap();
        assert_errno!(first.sync_fs(), Errno::EIO);
        first.sync_fs().unwrap();
        assert_eq!(f.disk.block_writes(bid), writes + 1);
    }

    #[ktest]
    fn directory_growth_survives_remount_and_reclaims_both_blocks() {
        // Long names force a second block without allocating more file inodes.
        let names = (0..=BLOCK_SIZE / NAME_MAX).map(|i| format!("{i:0NAME_MAX$}"));
        let (disk, free_before) = {
            let f = ext4_fixture();
            let root = f.root();
            let file = create_file(&root, "target");
            let free_before = f.fs.super_block().read_state().free_blocks_count();
            let dir = root
                .create("dir", InodeType::Dir, FilePerm::from_bits_truncate(0o755))
                .unwrap();
            for name in names.clone() {
                dir.link(&file, &name).unwrap();
            }
            f.fs.sync().unwrap();
            (f.device, free_before)
        };

        let fs = Ext4::open(disk, FsFlags::empty(), MountFlavor::Ext4, None).unwrap();
        let root = fs.root_inode().unwrap();
        let dir = root.lookup("dir").unwrap();
        let file = root.lookup("target").unwrap();
        assert_eq!(dir.file_size(), 2 * BLOCK_SIZE);
        for name in names {
            assert_eq!(dir.lookup(&name).unwrap().ino(), file.ino());
            dir.unlink(&name, &file).unwrap();
        }
        root.rmdir("dir", &dir).unwrap();
        drop(dir);
        fs.sync().unwrap();
        assert_eq!(
            fs.super_block().read_state().free_blocks_count(),
            free_before
        );
    }

    #[ktest]
    fn extent_inode_publication_waits_for_nodes_and_drop_reclaims_storage() {
        let f = ext4_fixture();
        let file = create_file(&f.root(), "publish");
        let ino = file.ino;
        let mapping = file.inner.read().block_manager().unwrap().clone();
        for i in 0..5 {
            mapping
                .allocate_range_blocks(
                    &mut f.fs.unjournaled_update(),
                    i * 3,
                    i * 3 + 1,
                    AllocationMode::Unwritten,
                )
                .unwrap();
        }
        let root = mapping.raw_block_ptrs().block_ptrs;
        let bid = root[4];
        f.disk.fail_write_block(Some(bid as usize));
        assert!(
            file.inner
                .write()
                .write_back_inode_desc(&f.fs, ino)
                .is_err()
        );
        assert!(mapping.has_dirty_metadata());
        let group = f.fs.block_group(0);
        group.sync_inode_table().unwrap();
        assert_ne!(
            group.read_inode_desc((ino - 1) as u16).unwrap().block_ptrs,
            root
        );
        f.disk.fail_write_block(None);
        file.inner
            .write()
            .write_back_inode_desc(&f.fs, ino)
            .unwrap();
        assert_eq!(
            group.read_inode_desc((ino - 1) as u16).unwrap().block_ptrs,
            root
        );
        assert!(!mapping.has_dirty_metadata());
        // Converting an external leaf changes neither the root nor sector count.
        // Both sync entry points must still flush it when the descriptor is clean.
        for logical in [0, 3] {
            mapping
                .mark_direct_written(&mut f.fs.unjournaled_update(), logical, logical + 1)
                .unwrap();
            assert!(!mapping.is_inode_dirty());
            assert!(!file.inner.read().desc.is_dirty());
            assert!(mapping.has_dirty_metadata());
            let writes = f.disk.block_writes(bid as usize);
            f.disk.fail_write_block(Some(bid as usize));
            let sync = || {
                if logical == 0 {
                    file.sync_data()
                } else {
                    file.sync_all()
                }
            };
            assert!(sync().is_err());
            assert!(mapping.has_dirty_metadata());
            f.disk.fail_write_block(None);
            sync().unwrap();
            assert_eq!(f.disk.block_writes(bid as usize), writes + 2);
            assert!(!mapping.has_dirty_metadata());
        }
        let free = f.fs.super_block().read_state().free_blocks_count();
        file.inner.write().desc.link_count = 0;
        drop(group.remove_inode(ino));
        drop(file);
        assert!(!group.is_inode_allocated(ino).unwrap());
        assert_eq!(
            f.fs.super_block().read_state().free_blocks_count(),
            free + 6
        );
    }
}
