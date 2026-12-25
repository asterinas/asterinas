// SPDX-License-Identifier: MPL-2.0

//! Metadata updates for journaled and unjournaled EXT4 operations.
//!
//! A [`MetadataUpdate`] covers the part of an operation that must commit together.
//! On a journaled mount, multiple updates may share one JBD2 transaction.
//! Without a journal, the same interface leaves writeback to the metadata owners.

#![short_vis_path::add(ext4)]

use super::{super::prelude::*, Ext4, OrphanAction};
use crate::{
    fs::{
        ext4::{
            inode::RawInode, metadata::MetadataPageExt, super_block::SUPER_BLOCK_OFFSET, utils,
        },
        jbd2::{Handle, TransactionId},
        vfs::file_system::FsFlags,
    },
    vm::page_cache::{CachePageExt, LockedCachePage},
};

/// A batch of metadata edits and deferred block releases.
///
/// Begin the update before taking inode locks and release them before
/// calling [`Self::finish`].
/// Both calls can wait for a commit that depends on another inode user.
///
/// Dropping an unfinished update after a journaled edit or revoke aborts the journal.
/// The caller remains responsible for rolling back in-memory changes.
#[must_use]
pub(in ext4) struct MetadataUpdate<'a> {
    pub(in ext4) fs: &'a Ext4,
    pub(in ext4) kind: UpdateKind,
    handle: Option<Handle<'a>>,
    changes: PendingAllocationChanges,
    /// Whether the superblock's orphan head needs staging even if no group changed.
    orphan_head_changed: bool,
}

/// The kind of operation for which an update reserves journal credits.
///
/// For truncation, `nr_allocated_blocks` counts all filesystem blocks
/// charged to the inode, including mapping and external attribute blocks.
#[derive(Clone, Copy, PartialEq)]
pub(in ext4) enum UpdateKind {
    Attribute,
    Xattr,
    Unlink,
    Directory,
    BufferedWrite,
    DirectWrite,
    Preallocate,
    Truncate { nr_allocated_blocks: usize },
    Reclaim,
}

impl Ext4 {
    /// Begins a metadata update for `kind`.
    ///
    /// On a journaled volume this may wait for log space.
    /// A read-only journaled mount returns `EROFS`.
    pub(in ext4) fn begin_update(&self, kind: UpdateKind) -> Result<MetadataUpdate<'_>> {
        self.begin_update_with(|| kind)
    }

    /// Begins an update and calls `estimate_fn` only when a journal is active.
    ///
    /// The estimate may require inode or mapping locks.
    /// Release them before returning from `estimate_fn` so journal admission can wait.
    pub(in ext4) fn begin_update_with(
        &self,
        estimate_fn: impl FnOnce() -> UpdateKind,
    ) -> Result<MetadataUpdate<'_>> {
        // A read-only mount may have no journal worker.
        // Treating it as unjournaled would allow direct metadata writes.
        if self.super_block().has_journal() && self.fs_flags().contains(FsFlags::RDONLY) {
            return Err(errno!(EROFS, "journal is read-only"));
        }
        let Some(mount) = self.journal.get() else {
            return Ok(self.unjournaled_update());
        };
        let kind = estimate_fn();
        let handle = mount
            .journal
            .begin(kind.credits(mount.journal.credit_limit()))?;
        Ok(MetadataUpdate::new(self, kind, Some(handle)))
    }

    /// Creates an update for direct metadata writeback.
    ///
    /// Panics if this mount has a journal worker.
    pub(in ext4) fn unjournaled_update(&self) -> MetadataUpdate<'_> {
        assert!(self.journal.get().is_none());
        MetadataUpdate::new(self, UpdateKind::BufferedWrite, None)
    }
}

impl<'a> MetadataUpdate<'a> {
    /// Applies `edit_fn` to a locked metadata page as part of this update.
    ///
    /// Journaled pages must be indexed by physical home block number.
    /// Unjournaled directory pages use logical block numbers.
    ///
    /// Keep a newly allocated page locked from initialization through this call.
    /// For an existing block, make all changes inside `edit_fn`
    /// so an earlier transaction can still log the previous image.
    /// An error returned by `edit_fn` does not undo changes to the page.
    pub(in ext4) fn edit<R>(
        &mut self,
        page: &LockedCachePage,
        edit_fn: impl FnOnce(&LockedCachePage) -> R,
    ) -> Result<R> {
        page.invalidate_verification();
        let Some(handle) = &mut self.handle else {
            page.wait_until_finish_writing_back();
            let result = edit_fn(page);
            if !page.state().is_managed_dirty() {
                page.set_dirty();
            }
            return Ok(result);
        };
        let bid = Ext4Bid::try_from(page.metadata().index())
            .map_err(|_| errno!(EUCLEAN, "invalid ext4 metadata block"))?;
        let home_bid = Bid::new(bid.into());
        handle.edit(page, home_bid, edit_fn)
    }

    /// Writes `bytes` at byte offset `offset` in metadata block `bid`.
    ///
    /// The entire slice must fit in one block.
    pub(in ext4) fn write_bytes(
        &mut self,
        bid: Ext4Bid,
        offset: usize,
        bytes: &[u8],
    ) -> Result<()> {
        let page = self.fs.lock_metadata_page(bid)?;
        self.edit(&page, |page| page.write_bytes(offset, bytes))??;
        Ok(())
    }

    /// Stages the inode and its orphan list changes in the same transaction.
    ///
    /// This requires a journal handle.
    /// Supply an [`OrphanAction`] on every update to an orphan,
    /// including edits unrelated to cleanup.
    /// Save the returned transaction ID under the inode lock
    /// so a concurrent `fsync` can wait for this update.
    pub(in ext4) fn stage_inode(
        &mut self,
        ino: Ext4Ino,
        mut raw: RawInode,
        orphan: Option<OrphanAction>,
    ) -> Result<TransactionId> {
        // Removing the next orphan can change this inode's link.
        // The link must stay current until the inode-table write is staged.
        let mut orphans =
            orphan.map(|action| (self.fs.journal.get().unwrap().orphans.lock(), action));
        if let Some((list, action)) = &mut orphans {
            list.update_inode(self, ino, &mut raw, *action)?;
        }
        self.fs
            .find_group(ino)
            .unwrap()
            .stage_inode(self, ino, &raw)?;
        Ok(self.handle.as_ref().unwrap().transaction_id())
    }

    /// Finishes the update and makes any deferred frees available for reuse.
    ///
    /// Release inode locks before calling this method.
    /// It waits for commit only if the update deferred a free or revoked a block.
    /// Otherwise, success alone does not guarantee durability.
    pub(in ext4) fn finish(mut self) -> Result<()> {
        let Some(handle) = self.handle.as_mut() else {
            return Ok(());
        };
        let mount = self.fs.journal.get().unwrap();
        let changes = core::mem::take(&mut self.changes);
        for &bid in &changes.pending_revokes {
            handle
                .revoke(Bid::new(bid.into()))
                .inspect_err(|_| mount.abort())?;
        }
        if !changes.dirty_groups.is_empty() || self.orphan_head_changed {
            self.stage_allocation_metadata(changes.dirty_groups)
                .inspect_err(|_| mount.abort())?;
        }
        let id = self.handle.unwrap().finish()?;
        if !changes.pending_frees.is_empty() || !changes.pending_revokes.is_empty() {
            // Until commit, recovery can still restore the old mappings and metadata.
            mount.wait_for_commit(id)?;
        }
        // Keep these blocks unavailable until the old pages and their I/O are gone.
        for bid in changes.pending_revokes {
            self.fs
                .metadata_cache
                .decommit_page(bid as usize)
                .inspect_err(|_| mount.abort())?;
        }
        for (group, bits) in changes.pending_frees {
            self.fs.release_pending_frees(group, bits);
        }
        Ok(())
    }

    /// Reports a failed single-block allocation after settling any temporary allocations.
    ///
    /// Use this only if allocation was the first edit and all inode locks are released.
    /// On `ENOSPC`, the allocator has either returned temporary blocks or aborted the journal.
    /// The compensating bitmap changes must commit before those blocks can be reused.
    /// A failure to finish the update takes precedence over `ENOSPC`.
    pub(in ext4) fn finish_failed_allocation(self, err: Error) -> Result<()> {
        if err.error() == Errno::ENOSPC {
            self.finish()?;
        }
        Err(err)
    }

    /// Returns whether this update participates in a journal transaction.
    pub(in ext4) fn is_journaled(&self) -> bool {
        self.handle.is_some()
    }

    /// Prevents commit if a failed update could not restore consistent metadata.
    pub(in ext4) fn abort_journal(&self) {
        if let Some(mount) = self.fs.journal.get() {
            mount.abort();
        }
    }

    /// Returns the credits available for mapping changes to a single inode.
    ///
    /// This excludes the credits still needed to stage the inode and finish the update.
    /// An unjournaled update has no credit limit.
    pub(in ext4) fn mapping_credits(&self) -> usize {
        let Some(handle) = &self.handle else {
            return usize::MAX;
        };
        // The inode, superblock and orphan predecessor may occupy different blocks.
        // Each pending revoke and group descriptor may cost another credit,
        // even though the bitmap edits have already been charged.
        const FINISH_CREDITS: usize = 3;
        handle.remaining_credits().saturating_sub(
            FINISH_CREDITS + self.changes.pending_revokes.len() + self.changes.dirty_groups.len(),
        )
    }

    /// Returns whether this operation can dirty the mapping of an inode of `type_`.
    ///
    /// An attribute-only update must leave the mapping's dirty state intact.
    pub(in ext4) fn may_change_mapping(&self, type_: InodeType) -> bool {
        match self.kind {
            UpdateKind::Attribute | UpdateKind::Xattr | UpdateKind::Unlink => false,
            UpdateKind::Directory => matches!(type_, InodeType::Dir | InodeType::SymLink),
            _ => true,
        }
    }

    /// Retires the cached image of metadata block `bid`.
    ///
    /// Exclude further users of the block and free it separately.
    /// A journaled update retains the page until a committed revoke prevents
    /// replay of older images.
    /// Without a journal, the page is discarded immediately.
    pub(in ext4) fn retire_metadata_block(&mut self, bid: Ext4Bid) -> Result<()> {
        if self.is_journaled() {
            self.changes.pending_revokes.insert(bid);
            Ok(())
        } else {
            // Non-journaled frees make this block reusable immediately.
            self.fs.metadata_cache.decommit_page(bid as usize)
        }
    }

    /// Includes the group's allocation counts in the transaction that changed its bitmap.
    pub(in ext4) fn mark_group_dirty(&mut self, group_idx: usize) {
        if self.is_journaled() {
            self.changes.dirty_groups.insert(group_idx);
        }
    }

    /// Records a pending free for release after commit.
    ///
    /// `block_bits` identifies the exact half-open range already cleared and
    /// withheld from allocation in the block bitmap of group `group_idx`.
    pub(in ext4) fn defer_block_reuse(&mut self, group_idx: usize, block_bits: Range<u16>) {
        self.changes.pending_frees.push((group_idx, block_bits));
    }

    /// Includes the new orphan head in the superblock staged by [`Self::finish`].
    pub(super) fn set_orphan_head(&mut self, ino: Ext4Ino) {
        self.fs.super_block().write_state().set_last_orphan(ino);
        self.orphan_head_changed = true;
    }

    fn new(fs: &'a Ext4, kind: UpdateKind, handle: Option<Handle<'a>>) -> Self {
        Self {
            fs,
            kind,
            handle,
            changes: PendingAllocationChanges::default(),
            orphan_head_changed: false,
        }
    }

    /// Stages the allocation counts and orphan head for the current transaction.
    ///
    /// An orphan list change alone can require a superblock update
    /// even when no group counts have changed.
    fn stage_allocation_metadata(&mut self, dirty_groups: BTreeSet<usize>) -> Result<()> {
        // Concurrent handles share the running transaction.
        // Lock each group separately to avoid holding the superblock lock across group I/O.
        for idx in dirty_groups {
            self.fs.block_group(idx).stage_metadata(self)?;
        }
        let sb = self.fs.super_block();
        let mut state = sb.write_state();
        if !state.is_dirty() {
            return Ok(());
        }
        state.set_wtime(utils::now());
        let mut raw = sb.to_raw(&state);
        // A crash during replay of this superblock must still trigger recovery.
        raw.set_recovery_flag();
        self.write_bytes(0, SUPER_BLOCK_OFFSET, raw.as_bytes())?;
        state.clear_dirty();
        Ok(())
    }
}

impl UpdateKind {
    /// Estimates credits at one per distinct home block edited or revoked.
    fn credits(self, limit: usize) -> usize {
        match self {
            Self::Attribute => 1,
            // Inode, EA block and allocation metadata.
            Self::Xattr => 6,
            // Parent and victim inodes, directory entry and orphan head.
            Self::Unlink => 4,
            // A buffered run inserts an extent or converts an unwritten one.
            // Reserve for one worst-case insertion plus inode and allocation
            // metadata. Further runs share the handle while credits permit.
            Self::BufferedWrite => 36,
            // Direct I/O can require both insertion and conversion in one run.
            Self::DirectWrite | Self::Preallocate | Self::Directory => 64,
            // The tree walk stops at the budget. Even a small reservation
            // must fit a full path, a data block and the final inode edits.
            Self::Truncate {
                nr_allocated_blocks,
            } => (6 + 4 * nr_allocated_blocks.min(limit)).max(24).min(limit),
            // Inode and predecessor, inode bitmap and descriptor, superblock,
            // and an optional xattr revoke, block bitmap and descriptor.
            Self::Reclaim => 8,
        }
    }
}

/// Allocation changes that must be completed when a journaled update finishes.
#[derive(Default)]
struct PendingAllocationChanges {
    /// Zero-based indices of groups whose descriptors need to join the transaction.
    dirty_groups: BTreeSet<usize>,
    /// Group indices and ranges of clear bitmap bits withheld from the allocator.
    pending_frees: Vec<(usize, Range<u16>)>,
    /// Physical metadata blocks whose older images must be suppressed on replay.
    pending_revokes: BTreeSet<Ext4Bid>,
}
