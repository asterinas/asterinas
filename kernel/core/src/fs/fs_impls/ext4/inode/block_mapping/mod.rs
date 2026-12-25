// SPDX-License-Identifier: MPL-2.0

//! Per-inode logical-to-physical block mapping.
//!
//! [`BlockMapping`] coordinates mapping synchronization and page-count bounds,
//! and holds the filesystem reference for page-cache I/O.
//! Both formats store their external blocks in the shared metadata cache.
//! Callers use one interface for classic block pointers and EXT4 extents.
//!
//! Page-cache I/O releases the mapping lock before data BIO submission.
//! Direct-I/O range iteration keeps a read guard while its mapping plan is
//! consumed, giving both mapping formats the same stable-iteration behavior.
//! The inode lock remains responsible for coordinating mapping changes with
//! inode size and metadata updates.

#![short_vis_path::add(inode)]

mod block_ptr_tree;
pub(super) mod extent;

use core::sync::atomic::{AtomicUsize, Ordering};

use aster_block::bio::BioCompleteFn;
use device_id::{decode_device_numbers, encode_device_numbers};

use self::{
    block_ptr_tree::{BlockPtrTree, ResolvedBlockRange},
    extent::ExtentTree,
};
use super::{
    Iblock, RAW_BLOCK_PTRS_LEN,
    io_range::{Backing, IoRange, IoRangeIter},
};
use crate::{
    fs::ext4::{fs::Ext4, journal::MetadataUpdate, prelude::*},
    vm::page_cache::{ErrorRecord, PageRun},
};

/// A data-backed inode's logical-to-physical block mapping.
///
/// Provides stable range iteration and a page-cache backend for classic block
/// pointers and EXT4 extents. The owning inode coordinates mapping changes
/// with file size and page-cache bounds.
#[derive(Debug)]
pub(super) struct BlockMapping {
    manager: RwMutex<MappingTreeType>,
    npages: AtomicUsize,
    fs_error_record: Arc<ErrorRecord>,
    local_error_record: Arc<ErrorRecord>,
    fs: Weak<Ext4>,
}

/// Initialization policy for new mappings; block-pointer mappings are always zeroed.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum AllocationMode {
    /// Zero blocks before publishing them as readable mappings.
    Initialized,
    /// Keep new extent mappings unwritten until direct data I/O completes.
    Unwritten,
}

impl AllocationMode {
    /// Worst case for one run. Direct I/O must have room to convert the
    /// same run after submission. Indirect paths have at most three levels
    /// and fit within the extent insertion bound.
    pub(super) fn run_credits(self) -> usize {
        match self {
            Self::Initialized => extent::INSERT_CREDITS,
            Self::Unwritten => extent::INSERT_CREDITS + extent::CONVERSION_CREDITS,
        }
    }
}

/// Whether preparing the range allocated blocks or converted an unwritten
/// extent. Buffered writes need this distinction for ordered data writeback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MappingChange {
    Unchanged,
    Changed,
}

/// Whether a committed suffix removal reached the requested EOF.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TruncateProgress {
    Complete,
    More,
}

/// Bounds a right-to-left tree walk before publishing any changes.
/// A group bitmap and descriptor may both need to be journaled. Counting
/// them again for each range also bounds the memory used by deferred frees.
struct TruncateBudget {
    remaining: usize,
    type_: InodeType,
    progress: TruncateProgress,
}

impl TruncateBudget {
    const GROUP_CREDITS: usize = 2;
    const NODE_CREDITS: usize = 1 + Self::GROUP_CREDITS;

    fn new(update: &MetadataUpdate, type_: InodeType) -> Self {
        Self {
            remaining: update.mapping_credits(),
            type_,
            progress: TruncateProgress::Complete,
        }
    }

    /// A visited external node may be rewritten or revoked and freed.
    fn take_node(&mut self) -> bool {
        if self.remaining < Self::NODE_CREDITS {
            self.progress = TruncateProgress::More;
            return false;
        }
        self.remaining -= Self::NODE_CREDITS;
        true
    }

    /// Returns the first physical block of the suffix we can free. A directory
    /// also needs a revoke for each data block containing directory entries.
    fn take_data(&mut self, fs: &Ext4, range: Range<Ext4Bid>) -> Ext4Bid {
        let sb = fs.super_block();
        let mut end = range.end;
        while end > range.start {
            let group = (end - 1 - sb.first_data_block()) / sb.nr_blocks_per_group();
            let start = range.start.max(sb.group_first_block_no(group as usize));
            if self.remaining < Self::GROUP_CREDITS {
                break;
            }
            self.remaining -= Self::GROUP_CREDITS;
            if self.type_ == InodeType::Dir {
                let count = ((end - start) as usize).min(self.remaining);
                self.remaining -= count;
                end -= count as u32;
                if end > start {
                    break;
                }
            } else {
                end = start;
            }
        }
        if end > range.start {
            self.progress = TruncateProgress::More;
        }
        end
    }
}

/// The classic block-pointer or EXT4 extent representation of a mapping.
#[derive(Debug)]
pub(super) enum MappingTreeType {
    /// An EXT4 extent tree with its root stored in the inode.
    ExtentTree(ExtentTree),
    /// A classic EXT direct/indirect block-pointer tree.
    BlockPtrTree(BlockPtrTree),
}

/// On-disk mapping state mirrored from an inode.
#[derive(Clone, Copy, Debug)]
pub(in inode) struct RawBlockPtrs {
    pub(in inode) sector_count: u32,
    pub(in inode) block_ptrs: [u32; RAW_BLOCK_PTRS_LEN],
}

impl RawBlockPtrs {
    pub(in inode) fn new(sector_count: u32, block_ptrs: [u32; RAW_BLOCK_PTRS_LEN]) -> Self {
        Self {
            sector_count,
            block_ptrs,
        }
    }

    pub(in inode) fn read_device_id(&self) -> u64 {
        let (major, minor) = if self.block_ptrs[0] != 0 {
            let encoded = self.block_ptrs[0];
            (((encoded >> 8) & 0xff), (encoded & 0xff))
        } else {
            let encoded = self.block_ptrs[1];
            (
                ((encoded & 0xfff00) >> 8),
                ((encoded & 0xff) | ((encoded >> 12) & 0xfff00)),
            )
        };
        encode_device_numbers(major, minor)
    }

    pub(in inode) fn from_device_id(device_id: u64) -> Self {
        let (major, minor) = decode_device_numbers(device_id);
        let mut block_ptrs = [0; RAW_BLOCK_PTRS_LEN];
        if major < 256 && minor < 256 {
            block_ptrs[0] = (major << 8) | minor;
        } else {
            block_ptrs[1] = (minor & 0xff) | (major << 8) | ((minor & !0xff) << 12);
        }
        Self::new(0, block_ptrs)
    }
}

/// Per-iterator format state, retained by the same guard as the tree.
pub(super) enum MappingRangeCursor {
    Indirect,
    Extent(extent::ExtentRangeCursor),
}

/// A candidate built while the owning inode is write-locked.
/// The caller must retain that lock until commit or discard, excluding mapping
/// changes while the mapping lock is released for page-cache preparation.
#[must_use]
pub(super) struct PreparedTruncate<'a, 'fs> {
    mapping: &'a BlockMapping,
    action: TruncateAction<'a, 'fs>,
    budget: TruncateBudget,
}

/// The extent candidate borrows the update during preparation. Block-pointer
/// mappings defer all changes until commit, so they keep the borrow here.
enum TruncateAction<'a, 'fs> {
    BlockPtr {
        update: &'a mut MetadataUpdate<'fs>,
        new_size: usize,
    },
    Extent(Option<extent::PendingExtentUpdate<'a, 'fs>>),
}

impl PreparedTruncate<'_, '_> {
    /// Publishes the candidate while the inode stays write-locked. Mapping
    /// changes can survive an error, so callers must keep the size consistent
    /// with the resized cache and abort any active journal on failure.
    pub(super) fn commit(mut self) -> Result<TruncateProgress> {
        match (&mut *self.mapping.manager.write(), self.action) {
            (MappingTreeType::ExtentTree(tree), TruncateAction::Extent(pending)) => {
                tree.commit_truncate(pending, self.budget.type_)?;
            }
            (
                MappingTreeType::BlockPtrTree(tree),
                TruncateAction::BlockPtr { update, new_size },
            ) => {
                if update.is_journaled() {
                    tree.truncate_batch(update, new_size, &mut self.budget)?;
                } else {
                    tree.truncate_to_byte_len(update, new_size);
                }
            }
            _ => unreachable!("mapping format changed during truncation"),
        }
        Ok(self.budget.progress)
    }
}

impl MappingTreeType {
    fn lookup_readable_block(&self, fs: &Ext4, iblock: Iblock) -> Result<Option<Ext4Bid>> {
        match self {
            Self::ExtentTree(tree) => tree.lookup_readable_block(fs, iblock),
            Self::BlockPtrTree(tree) => tree.lookup_block(iblock),
        }
    }

    fn allocate_range(
        &mut self,
        update: &mut MetadataUpdate<'_>,
        start: usize,
        end: usize,
        mode: AllocationMode,
    ) -> Result<MappingChange> {
        match self {
            Self::ExtentTree(tree) => tree.allocate_range(update, start, end, mode),
            Self::BlockPtrTree(tree) => tree.allocate_range(update, start, end),
        }
    }

    pub(super) fn next_io_range(
        &self,
        range: &mut Range<Iblock>,
        cursor: &mut MappingRangeCursor,
    ) -> Result<Option<IoRange>> {
        if range.start >= range.end {
            return Ok(None);
        }
        let start = range.start;
        let max_blocks = range.len() as u32;
        match self {
            Self::BlockPtrTree(tree) => {
                let mapped = tree.lookup_block_range(start, max_blocks)?;
                if mapped.is_empty() {
                    let hole_len = tree.approx_hole_blocks(start, max_blocks)?;
                    debug_assert!(hole_len > 0);
                    range.start += hole_len;
                    Ok(Some(IoRange {
                        logical: start..range.start,
                        backing: Backing::Hole,
                    }))
                } else {
                    range.start += mapped.len() as u32;
                    Ok(Some(IoRange {
                        logical: start..range.start,
                        backing: Backing::Written {
                            physical_start: mapped.start,
                        },
                    }))
                }
            }
            Self::ExtentTree(tree) => {
                let MappingRangeCursor::Extent(cursor) = cursor else {
                    unreachable!()
                };
                tree.next_io_range(range, cursor).map(Some)
            }
        }
    }
}

impl BlockMapping {
    /// Creates an indirect mapping from the inode's pointer array.
    pub(super) fn new_indirect(fs: &Ext4, raw_block_ptrs: RawBlockPtrs, npages: usize) -> Self {
        let tree = BlockPtrTree::new(fs, raw_block_ptrs);
        Self::new(fs, MappingTreeType::BlockPtrTree(tree), npages)
    }

    /// Creates an extent mapping from a validated root stored in the inode.
    pub(super) fn new_extent(
        fs: &Ext4,
        raw_block_ptrs: RawBlockPtrs,
        npages: usize,
    ) -> Result<Self> {
        let tree = ExtentTree::new(raw_block_ptrs)?;
        Ok(Self::new(fs, MappingTreeType::ExtentTree(tree), npages))
    }

    /// Returns the mapping root and sector count to store in the raw inode.
    pub(super) fn raw_block_ptrs(&self) -> RawBlockPtrs {
        let manager = self.manager.read();
        match &*manager {
            MappingTreeType::ExtentTree(state) => state.raw_block_ptrs(),
            MappingTreeType::BlockPtrTree(tree) => *tree.raw_block_ptrs(),
        }
    }

    /// Returns whether inode-resident or external mapping metadata needs writeback.
    ///
    /// External metadata includes extent nodes or indirect blocks, depending
    /// on the mapping format.
    pub(super) fn has_dirty_metadata(&self) -> bool {
        let manager = self.manager.read();
        match &*manager {
            MappingTreeType::ExtentTree(tree) => tree.has_dirty_metadata(),
            MappingTreeType::BlockPtrTree(tree) => tree.has_dirty_metadata(),
        }
    }

    /// Clears only the dirty flag for the inode-resident mapping metadata.
    ///
    /// External extent nodes and indirect blocks are unaffected; they are
    /// written back separately by `sync_metadata`.
    pub(super) fn clear_inode_dirty(&self) {
        let mut manager = self.manager.write();
        match &mut *manager {
            MappingTreeType::ExtentTree(state) => state.clear_inode_dirty(),
            MappingTreeType::BlockPtrTree(tree) => tree.clear_inode_dirty(),
        }
    }

    /// Returns the physical block readable at `iblock`. Both holes and
    /// unwritten extents return `None` and must read as zeros.
    pub(super) fn lookup_readable_block(&self, iblock: Iblock) -> Result<Option<Ext4Bid>> {
        let fs = self.fs()?;
        let manager = self.manager.read();
        manager.lookup_readable_block(&fs, iblock)
    }

    /// Returns mapped physical runs and holes over a logical block range.
    pub(super) fn iter_io_ranges(&self, block_range: Range<Iblock>) -> Result<IoRangeIter<'_>> {
        let manager = self.manager.read();
        let cursor = match &*manager {
            MappingTreeType::BlockPtrTree(_) => MappingRangeCursor::Indirect,
            MappingTreeType::ExtentTree(_) => {
                MappingRangeCursor::Extent(extent::ExtentRangeCursor::new(self.fs()?))
            }
        };
        Ok(IoRangeIter::new(block_range, manager, cursor))
    }

    /// Prepares truncation without changing mappings or releasing blocks.
    /// The owning inode must remain write-locked until commit or discard.
    pub(super) fn prepare_truncate<'a, 'fs>(
        &'a self,
        update: &'a mut MetadataUpdate<'fs>,
        new_size: usize,
        type_: InodeType,
    ) -> Result<PreparedTruncate<'a, 'fs>> {
        let mut budget = TruncateBudget::new(update, type_);
        let action = match &*self.manager.read() {
            MappingTreeType::ExtentTree(tree) => {
                TruncateAction::Extent(tree.prepare_truncate(update, new_size, &mut budget)?)
            }
            MappingTreeType::BlockPtrTree(_) => TruncateAction::BlockPtr { update, new_size },
        };
        Ok(PreparedTruncate {
            mapping: self,
            action,
            budget,
        })
    }

    /// Removes mappings beyond the block containing `new_size`.
    ///
    /// On error, mappings may already have been removed while some blocks still
    /// remain allocated; failed releases are not queued for retry.
    /// The caller must not assume the original mappings remain
    /// intact or free the inode as though truncation had completed successfully.
    ///
    /// This method does not update the inode's file size or page cache.
    /// Use [`Self::prepare_truncate`] to prepare mapping changes before updating
    /// the page cache, then commit the changes and update the inode's file size.
    /// Block-pointer truncation logs internal errors without propagating them.
    pub(super) fn truncate_to_byte_len(
        &self,
        update: &mut MetadataUpdate<'_>,
        new_size: usize,
    ) -> Result<()> {
        let mut manager = self.manager.write();
        match &mut *manager {
            MappingTreeType::ExtentTree(tree) => tree.truncate_to_byte_len(update, new_size),
            MappingTreeType::BlockPtrTree(tree) => {
                tree.truncate_to_byte_len(update, new_size);
                Ok(())
            }
        }
    }

    /// Writes mapping metadata stored outside the inode to the block device.
    pub(super) fn sync_metadata(&self) -> Result<()> {
        let mut manager = self.manager.write();
        match &mut *manager {
            MappingTreeType::ExtentTree(tree) => tree.sync_metadata(self.fs()?.as_ref()),
            MappingTreeType::BlockPtrTree(tree) => tree.sync_indirect_blocks(),
        }
    }

    /// Makes unwritten extents in the logical block range `start..end` readable.
    /// The direct write to these blocks must have completed successfully.
    pub(super) fn mark_direct_written(
        &self,
        update: &mut MetadataUpdate<'_>,
        start: usize,
        end: usize,
    ) -> Result<()> {
        let mut manager = self.manager.write();
        if let MappingTreeType::ExtentTree(tree) = &mut *manager {
            tree.mark_written(update, start, end)?;
        }
        Ok(())
    }

    /// Prepares one run under a journal handle, returning the exclusive
    /// endpoint. Check credits before the allocator can edit any bitmap.
    pub(super) fn allocate_run(
        &self,
        update: &mut MetadataUpdate<'_>,
        range: Range<Iblock>,
        mode: AllocationMode,
    ) -> Result<(Iblock, MappingChange)> {
        debug_assert!(!range.is_empty());
        if update.mapping_credits() < mode.run_credits() {
            return Err(errno!(E2BIG, "insufficient credits for one mapping change"));
        }
        match &mut *self.manager.write() {
            MappingTreeType::ExtentTree(tree) => {
                tree.allocate_run(update, range.start, range.end, mode)
            }
            MappingTreeType::BlockPtrTree(tree) => {
                let (blocks, change) =
                    match tree.resolve_block_range(update, range.start, range.end - range.start)? {
                        ResolvedBlockRange::Existing(blocks) => (blocks, MappingChange::Unchanged),
                        ResolvedBlockRange::NewlyAllocated(blocks) => {
                            (blocks, MappingChange::Changed)
                        }
                    };
                Ok((range.start + blocks.len() as u32, change))
            }
        }
    }

    /// Allocates holes in the logical block range `start..end`.
    ///
    /// `Initialized` also zeroes and converts existing unwritten extents.
    /// Block-pointer mappings always initialize new blocks. The result tells
    /// the caller whether allocation or conversion changed the mapping.
    pub(super) fn allocate_range_blocks(
        &self,
        update: &mut MetadataUpdate<'_>,
        start: usize,
        end: usize,
        mode: AllocationMode,
    ) -> Result<MappingChange> {
        let mut manager = self.manager.write();
        manager.allocate_range(update, start, end, mode)
    }

    /// Updates the page-count bound enforced by page-cache I/O submission.
    pub(super) fn set_npages(&self, npages: usize) {
        self.npages.store(npages, Ordering::Release);
    }

    pub(super) fn fs(&self) -> Result<Arc<Ext4>> {
        self.fs
            .upgrade()
            .ok_or_else(|| errno!(EIO, "filesystem already dropped"))
    }

    fn new(fs: &Ext4, tree: MappingTreeType, npages: usize) -> Self {
        Self {
            manager: RwMutex::new(tree),
            npages: AtomicUsize::new(npages),
            fs_error_record: fs.fs_error_record().clone(),
            local_error_record: Arc::new(ErrorRecord::default()),
            fs: fs.self_weak().clone(),
        }
    }

    fn writeback_fs(&self) -> Result<Arc<Ext4>> {
        let fs = self.fs()?;
        if fs.super_block().has_journal() && fs.journal.get().is_none() {
            return Err(errno!(EROFS));
        }
        Ok(fs)
    }
}

impl BlockAsPageCacheBackend for BlockMapping {
    fn local_error_record(&self) -> Option<&Arc<ErrorRecord>> {
        Some(&self.local_error_record)
    }

    fn fs_error_record(&self) -> &Arc<ErrorRecord> {
        &self.fs_error_record
    }

    fn submit_read_bio(
        &self,
        idx: usize,
        bio_segment: BioSegment,
        complete_fn: BioCompleteFn,
        io_batch: &mut IoBatch,
    ) -> Result<()> {
        if idx >= self.npages.load(Ordering::Acquire) {
            return Err(errno!(EINVAL, "invalid read size"));
        }
        let iblock =
            Iblock::try_from(idx).map_err(|_| errno!(EINVAL, "logical block number overflow"))?;
        match self.lookup_readable_block(iblock)? {
            Some(bid) => {
                let fs = self.fs()?;
                fs.read_blocks_async(bid, bio_segment, Some(complete_fn), io_batch)
            }
            None => {
                complete_fn(BioStatus::Zeros);
                Ok(())
            }
        }
    }

    fn submit_read_page_run(&self, mut pages: PageRun<'_>, io_batch: &mut IoBatch) -> Result<()> {
        let start_idx = pages.start_idx();
        let end_idx = start_idx + pages.len();
        if end_idx > self.npages.load(Ordering::Acquire) {
            return Err(errno!(EINVAL, "invalid read size"));
        }

        let fs = self.fs()?;
        let mut io_ranges = self.iter_io_ranges(start_idx as Iblock..end_idx as Iblock)?;
        while let Some(io_range) = io_ranges.next()? {
            match io_range.backing {
                Backing::Written { physical_start } => {
                    let range_len = io_range.logical.len();
                    pages.submit_contiguous_read_pages(
                        fs.block_device(),
                        Bid::new(physical_start as u64),
                        range_len,
                        io_batch,
                    )?;
                }
                Backing::Hole | Backing::Unwritten { .. } => {
                    for locked_page in pages.by_ref().take(io_range.logical.len()) {
                        locked_page.init_zeroed();
                    }
                }
            }
        }
        Ok(())
    }

    fn submit_write_bio(
        &self,
        idx: usize,
        bio_segment: BioSegment,
        complete_fn: BioCompleteFn,
        io_batch: &mut IoBatch,
    ) -> Result<()> {
        if idx >= self.npages.load(Ordering::Acquire) {
            return Err(errno!(EINVAL, "invalid write size"));
        }
        let iblock =
            Iblock::try_from(idx).map_err(|_| errno!(EINVAL, "logical block number overflow"))?;
        let fs = self.writeback_fs()?;

        let bid = match self.lookup_readable_block(iblock)? {
            Some(bid) => bid,
            None if fs.journal.get().is_some() => {
                // Buffered writes and shared write faults must have prepared
                // an initialized block before dirtying the page.
                return Err(errno!(EIO, "missing mapping for dirty journaled data"));
            }
            None => {
                let mut manager = self.manager.write();
                // Allocation rechecks the mapping after acquiring the write lock.
                manager.allocate_range(
                    &mut fs.unjournaled_update(),
                    idx,
                    idx + bio_segment.nblocks(),
                    AllocationMode::Initialized,
                )?;
                manager
                    .lookup_readable_block(&fs, iblock)?
                    .ok_or_else(|| errno!(EIO, "block allocation produced a hole"))?
            }
        };
        fs.write_blocks_async(bid, bio_segment, Some(complete_fn), io_batch)
    }

    fn submit_write_page_run(&self, mut pages: PageRun<'_>, io_batch: &mut IoBatch) -> Result<()> {
        let start_idx = pages.start_idx();
        let end_idx = start_idx + pages.len();
        if end_idx > self.npages.load(Ordering::Acquire) {
            return Err(errno!(EINVAL, "invalid write size"));
        }

        let fs = self.writeback_fs()?;
        if fs.journal.get().is_none() {
            self.allocate_range_blocks(
                &mut fs.unjournaled_update(),
                start_idx,
                end_idx,
                AllocationMode::Initialized,
            )?;
        }
        let mut io_ranges = self.iter_io_ranges(start_idx as Iblock..end_idx as Iblock)?;
        while let Some(io_range) = io_ranges.next()? {
            match io_range.backing {
                Backing::Written { physical_start } => {
                    let range_len = io_range.logical.len();
                    pages.submit_contiguous_write_pages(
                        fs.block_device(),
                        Bid::new(physical_start as u64),
                        range_len,
                        self,
                        io_batch,
                    )?;
                }
                Backing::Hole | Backing::Unwritten { .. } => {
                    return Err(errno!(EIO, "unexpected hole after writeback allocation"));
                }
            }
        }
        Ok(())
    }
}

#[cfg(ktest)]
mod tests {
    use ostd::prelude::ktest;

    use super::*;
    use crate::fs::ext4::{fs::MountFlavor, test_utils::ExtFixtureBuilder};

    impl BlockMapping {
        pub(in inode) fn is_inode_dirty(&self) -> bool {
            match &*self.manager.read() {
                MappingTreeType::ExtentTree(tree) => tree.is_inode_dirty(),
                MappingTreeType::BlockPtrTree(tree) => tree.is_inode_dirty(),
            }
        }
    }

    #[ktest]
    fn single_bio_write_allocates_then_reuses_mapping_and_syncs_metadata() {
        crate::time::clocks::init_for_ktest();
        for flavor in [MountFlavor::Ext2, MountFlavor::Ext4] {
            let fixture = ExtFixtureBuilder::new(1, 256)
                .with_mount_flavor(flavor)
                .with_free_blocks(64, 64)
                .build()
                .unwrap();
            let mapping = if flavor == MountFlavor::Ext4 {
                BlockMapping::new_extent(
                    &fixture.fs,
                    RawBlockPtrs::new(0, extent::empty_extent_root()),
                    13,
                )
                .unwrap()
            } else {
                BlockMapping::new_indirect(
                    &fixture.fs,
                    RawBlockPtrs::new(0, [0; RAW_BLOCK_PTRS_LEN]),
                    13,
                )
            };
            let free_before = fixture.fs.super_block().read_state().free_blocks_count();
            assert!(!mapping.has_dirty_metadata());
            let mut first_bid = None;
            for value in [0x5a, 0xa5] {
                let segment = BioSegment::alloc(1, BioDirection::ToDevice);
                segment.write_bytes(0, &[value; BLOCK_SIZE]).unwrap();
                let mut batch = IoBatch::new();
                mapping
                    .submit_write_bio(
                        12,
                        segment,
                        Box::new(|status| assert_eq!(status, BioStatus::Complete)),
                        &mut batch,
                    )
                    .unwrap();
                batch.wait_all().unwrap();
                let bid = mapping.lookup_readable_block(12).unwrap().unwrap();
                assert_eq!(*first_bid.get_or_insert(bid), bid);
                let mut bytes = [0; BLOCK_SIZE];
                fixture
                    .disk
                    .segment()
                    .read_bytes(Bid::new(u64::from(bid)).to_offset(), &mut bytes)
                    .unwrap();
                assert_eq!(bytes, [value; BLOCK_SIZE]);
            }
            let allocated = if flavor == MountFlavor::Ext2 { 2 } else { 1 };
            assert_eq!(
                free_before - fixture.fs.super_block().read_state().free_blocks_count(),
                allocated
            );
            assert!(mapping.has_dirty_metadata());
            mapping.clear_inode_dirty();
            assert_eq!(mapping.has_dirty_metadata(), flavor == MountFlavor::Ext2);
            mapping.sync_metadata().unwrap();
            assert!(!mapping.has_dirty_metadata());
        }
    }
}
