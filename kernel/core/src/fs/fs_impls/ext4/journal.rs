// SPDX-License-Identifier: MPL-2.0

//! Internal JBD2 journaling for EXT4 metadata.
//!
//! # Mount and Replay
//!
//! [`Ext4JournalStorage`] keeps the internal journal accessible even when
//! replay replaces the inode table used to locate it. When the superblock
//! indicates that recovery is needed, [`Ext4::open_with_journal`] locates
//! the journal using a temporary cache so stale metadata cannot survive replay.
//!
//! Once EXT4 has verified the journal layout, it adds the journal blocks
//! to the block groups' system zones before looking up ordinary inodes.
//! A writable mount sets the recovery flag on disk before starting the
//! journal worker. Unmount clears it only after the worker shuts down
//! successfully and the orphan list is empty.
//!
//! Reference: <https://docs.kernel.org/filesystems/ext4/super.html#super-incompat>
//!
//! # Metadata Updates
//!
//! Each batch owns one [`MetadataUpdate`] for changes that must commit together.
//! Directory entries count as metadata. File data bypasses the journal,
//! so writes to newly exposed data must complete before
//! [`MetadataUpdate::finish`] allows the transaction to commit its new mapping.

use super::{
    fs::{Ext4, Ext4MountOptions, MountFlavor},
    inode::Inode,
    prelude::*,
    super_block::{RawSuperBlock, SUPER_BLOCK_OFFSET, SuperBlock},
};
use crate::fs::{
    jbd2::{self, Journal, JournalOptions, ReplayedJournal, TransactionId},
    vfs::file_system::FsFlags,
};

mod orphan;
mod storage;
mod transaction;
pub(super) use orphan::OrphanAction;
use orphan::OrphanList;
use storage::Ext4JournalStorage;
pub(super) use transaction::{MetadataUpdate, UpdateKind};

/// A writable EXT4 mount's journal and orphan list.
pub(super) struct MountedJournal {
    journal: Journal,
    orphans: Mutex<OrphanList>,
}

/// The inode number reserved for the internal EXT4 journal.
///
/// Reference: <https://docs.kernel.org/filesystems/ext4/special_inodes.html>
pub(super) const JOURNAL_INO: Ext4Ino = 8;

impl Ext4 {
    /// Opens a filesystem with an internal journal, replaying it if needed.
    ///
    /// Read-only mounts can still write to the device during recovery.
    /// They require an empty orphan chain and never start a journal worker.
    /// Writable mounts reclaim recovered orphans before exposing the root.
    pub(super) fn open_with_journal(
        device: Arc<BlockDevice>,
        flags: FsFlags,
        raw: &RawSuperBlock,
        super_block: SuperBlock,
        mount_options: Ext4MountOptions,
    ) -> Result<Arc<Self>> {
        let writable = !flags.contains(FsFlags::RDONLY);
        let needs_recovery = super_block.needs_recovery();

        // Replay can change the orphan head even on a read-only mount.
        if !needs_recovery && raw.last_orphan != 0 {
            return Err(errno!(
                EOPNOTSUPP,
                "orphan cleanup requires writable recovery"
            ));
        }

        let load_fn = |sb| Self::load(device.clone(), flags, MountFlavor::Ext4, sb, mount_options);
        let options = JournalOptions {
            commit_interval: mount_options
                .commit_interval
                .unwrap_or(JournalOptions::DEFAULT_COMMIT_INTERVAL),
        };
        let replay_fn = |io: Arc<Ext4JournalStorage>| {
            ReplayedJournal::replay(io, raw.uuid, needs_recovery, options)
        };
        let (fs, replayed, mut image) = if needs_recovery {
            let io = Ext4JournalStorage::open_for_recovery(&super_block, device.clone(), raw)?;
            let replayed = replay_fn(io.clone())?;
            let mut image = device.read_val::<RawSuperBlock>(SUPER_BLOCK_OFFSET)?;
            if image.uuid != raw.uuid || image.blocks_count != raw.blocks_count {
                return Err(errno!(EUCLEAN, "volume identity changed during replay"));
            }
            image.clear_recovery_flag();
            let super_block = Self::validate_super_block(&image, MountFlavor::Ext4)?;
            if !super_block.has_journal() {
                return Err(errno!(EUCLEAN, "internal journal removed during replay"));
            }
            let mut fs = load_fn(super_block)?;
            io.verify_layout(&fs, &image)?;
            fs.reserve_journal_blocks(io.reserved_blocks())?;
            let fs = fs.init_root()?;
            (fs, replayed, image)
        } else {
            let mut fs = load_fn(super_block)?;
            let io = Ext4JournalStorage::open(&fs, device.clone(), raw)?;
            fs.reserve_journal_blocks(io.reserved_blocks())?;
            let fs = fs.init_root()?;
            if !writable {
                jbd2::validate_empty_journal(io.as_ref(), raw.uuid)?;
                return Ok(fs);
            }
            let replayed = replay_fn(io)?;
            (fs, replayed, *raw)
        };

        if !writable && image.last_orphan != 0 {
            return Err(errno!(
                EOPNOTSUPP,
                "orphan cleanup requires writable recovery"
            ));
        }
        OrphanList::validate(&fs, image.last_orphan)?;
        if writable {
            image.set_recovery_flag();
        }
        persist_superblock(device.block_payload(), &image)?;
        if writable {
            let journal = replayed.start(fs.fs_error_record().clone());
            let mount = fs.journal.call_once(|| MountedJournal {
                journal,
                orphans: Mutex::new(OrphanList::default()),
            });
            let mut ino = image.last_orphan;
            while ino != 0 {
                let (desc, next) = OrphanList::read(&fs, ino).inspect_err(|_| mount.abort())?;
                mount.orphans.lock().recover_head(ino, next);
                let group = fs.find_group(ino).unwrap();
                let inode = Inode::new(&fs, ino, desc, group.group_idx());
                if inode.link_count() == 0 {
                    inode
                        .try_reclaim_deleted_inode()
                        .inspect_err(|_| mount.abort())?;
                } else {
                    inode.resume_truncate(&fs).inspect_err(|_| mount.abort())?;
                }
                ino = next;
            }
            if image.last_orphan != 0 {
                mount.flush()?;
            }
        }
        Ok(fs)
    }
}

impl Drop for Ext4 {
    fn drop(&mut self) {
        let Some(mount) = self.journal.get() else {
            return;
        };
        // FIXME: A failed weak upgrade in `FsCache` can let a new mount set
        // RECOVER before we clear it. Make it wait for teardown on this device.
        //
        // No handle can outlive the filesystem. An aborted journal must
        // leave the recovery flag set for the next mount.
        let result = mount.journal.shutdown().and_then(|_| {
            let mut image = self
                .block_device()
                .read_val::<RawSuperBlock>(SUPER_BLOCK_OFFSET)?;
            if image.last_orphan != 0 {
                return Err(errno!(EUCLEAN, "ext4 orphans still need recovery"));
            }
            image.clear_recovery_flag();
            persist_superblock(self.block_device(), &image)
        });
        if let Err(err) = result {
            error!("failed to close ext4 journal: {:?}", err);
        }
    }
}

impl MountedJournal {
    pub(super) fn abort(&self) {
        self.journal.abort();
    }

    /// Waits until transaction `id` from this mount is durable in the log.
    ///
    /// Home writes may still be pending. Finish handles and release inode
    /// locks before waiting so other updates can leave the transaction.
    pub(super) fn wait_for_commit(&self, id: TransactionId) -> Result<()> {
        self.journal.wait_for_commit(id)
    }

    /// Waits for all transactions started before this call to reach checkpoint.
    ///
    /// Finish outstanding updates first, since they can delay the commit.
    pub(super) fn flush(&self) -> Result<()> {
        self.journal.flush()
    }
}

fn persist_superblock(device: &dyn AnyBlockDevice, image: &RawSuperBlock) -> Result<()> {
    device.write_val(SUPER_BLOCK_OFFSET, image)?;
    if device.sync()? != BioStatus::Complete {
        return Err(errno!(EIO, "failed to flush ext4 superblock"));
    }
    Ok(())
}

impl Debug for MountedJournal {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("MountedJournal").finish_non_exhaustive()
    }
}
