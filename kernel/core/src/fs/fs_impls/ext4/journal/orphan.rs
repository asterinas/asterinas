// SPDX-License-Identifier: MPL-2.0

//! The EXT4 orphan list for resuming inode cleanup after a crash.
//!
//! An inode can lose its last link while a process still has the file open.
//! If the system crashes before final release, recovery must reclaim the inode.
//! A linked file can also need cleanup when a truncation or allocation
//! leaves blocks beyond its recorded size.
//! Recovery keeps the file and removes only the excess mappings.
//!
//! The superblock's `s_last_orphan` identifies the head of the list.
//! Each orphan's `i_dtime` holds the next inode number, or zero at the end.
//!
//! Reference: <https://docs.kernel.org/filesystems/ext4/orphan.html>

#![short_vis_path::add(ext4)]

use super::{Ext4, MetadataUpdate};
use crate::fs::ext4::{
    inode::{InodeDesc, RawInode},
    prelude::*,
};

/// The orphan list membership required when an inode update commits.
#[derive(Clone, Copy)]
pub(in ext4) enum OrphanAction {
    /// Membership required until truncation or final reclamation completes.
    Keep,
    /// Removal after a linked file's truncation or an unlinked inode's final reclamation.
    Remove,
}

/// The writable mount's view of the on-disk orphan list.
///
/// Mount recovery handles one orphan at a time.
/// Removing the current head must leave the rest of the chain reachable
/// in case another crash interrupts recovery.
#[derive(Default)]
pub(super) struct OrphanList {
    // Oldest first, so a new head never shifts the other entries.
    inodes: Vec<Ext4Ino>,
    /// The first orphan beyond the recovered head, or zero outside recovery.
    recovery_tail: Ext4Ino,
}

impl OrphanList {
    /// Checks that the entire orphan chain is acyclic and eligible for recovery.
    ///
    /// Call this before reclaiming any inode.
    /// A cycle could otherwise lead recovery back to an inode it has already freed.
    pub(super) fn validate(fs: &Ext4, mut head: Ext4Ino) -> Result<()> {
        // Advancing one cursor at half speed detects cycles in constant space.
        let mut slow = head;
        let mut advance_slow = false;
        while head != 0 {
            head = Self::read(fs, head)?.1;
            if advance_slow {
                slow = Self::read(fs, slow)?.1;
            }
            if head != 0 && head == slow {
                return Err(errno!(EUCLEAN, "cyclic ext4 orphan chain"));
            }
            advance_slow = !advance_slow;
        }
        Ok(())
    }

    /// Returns the orphan's descriptor and the next inode number in the chain.
    ///
    /// Zero marks the end of the chain.
    /// An orphan must still be allocated even if its link count is zero.
    /// Only regular files can be recovered with a nonzero link count.
    /// Indexed directories are unsupported even when unlinked.
    pub(super) fn read(fs: &Ext4, ino: Ext4Ino) -> Result<(InodeDesc, Ext4Ino)> {
        let sb = fs.super_block();
        if ino < sb.first_ino() || ino > sb.total_inodes() {
            return Err(errno!(EUCLEAN, "invalid ext4 orphan chain"));
        }
        let group = fs.find_group(ino).unwrap();
        if !group.is_inode_allocated(ino)? {
            return Err(errno!(EUCLEAN, "unallocated ext4 orphan"));
        }
        let raw = group.read_raw_inode(group.inode_idx_in_group(ino))?;
        let desc = InodeDesc::decode(&raw)?;
        if raw.link_count != 0 && desc.inode_type() != InodeType::File {
            return Err(errno!(EOPNOTSUPP, "unsupported linked ext4 orphan"));
        }
        if desc.is_indexed_directory() {
            return Err(errno!(EOPNOTSUPP, "indexed orphan directory"));
        }
        Ok((desc, raw.dtime))
    }

    /// Restores the current head of a validated chain for mount recovery.
    ///
    /// Finish removing the previous head before calling this method.
    /// When cleanup of `ino` finishes, `next` becomes the new head.
    /// A zero `next` ends recovery.
    pub(super) fn recover_head(&mut self, ino: Ext4Ino, next: Ext4Ino) {
        debug_assert!(self.inodes.is_empty());
        self.inodes.push(ino);
        self.recovery_tail = next;
    }

    /// Reconciles the inode image in `raw` with its required orphan list membership.
    ///
    /// [`OrphanAction::Keep`] adds a missing orphan or preserves its place in the chain.
    /// In either case, `raw.dtime` must carry the current successor.
    /// For [`OrphanAction::Remove`], supply zero in `raw.dtime` for a linked file
    /// or the deletion time for an inode being reclaimed.
    ///
    /// Hold the list lock until `raw` is staged in `update`.
    /// The inode and any change to the head or predecessor must commit together.
    pub(super) fn update_inode(
        &mut self,
        update: &mut MetadataUpdate<'_>,
        ino: Ext4Ino,
        raw: &mut RawInode,
        action: OrphanAction,
    ) -> Result<()> {
        let index = self.inodes.iter().rposition(|&entry| entry == ino);
        if matches!(action, OrphanAction::Remove) {
            if let Some(index) = index {
                self.remove(update, index)?;
            }
        } else {
            let index = index.unwrap_or_else(|| self.insert(update, ino));
            raw.dtime = self.next(index);
        }
        Ok(())
    }

    /// Adds `ino` as the new head and returns its index.
    ///
    /// The caller must ensure that `ino` is absent from the list.
    fn insert(&mut self, update: &mut MetadataUpdate<'_>, ino: Ext4Ino) -> usize {
        let index = self.inodes.len();
        self.inodes.push(ino);
        update.set_orphan_head(ino);
        index
    }

    /// Unlinks the orphan at `index` without losing its successor.
    fn remove(&mut self, update: &mut MetadataUpdate<'_>, index: usize) -> Result<()> {
        let next = self.next(index);
        if let Some(&prev) = self.inodes.get(index + 1) {
            // The predecessor may still be open.
            // Rewriting its entire inode could overwrite unrelated changes.
            let (bid, offset) = update.fs.find_group(prev).unwrap().inode_position(prev);
            update.write_bytes(
                bid,
                offset + core::mem::offset_of!(RawInode, dtime),
                &next.to_le_bytes(),
            )?;
        } else {
            update.set_orphan_head(next);
        }
        self.inodes.remove(index);
        Ok(())
    }

    /// Returns the successor of the orphan at `index`, or zero at the end of the chain.
    fn next(&self, index: usize) -> Ext4Ino {
        self.inodes[..index]
            .last()
            .copied()
            .unwrap_or(self.recovery_tail)
    }
}
