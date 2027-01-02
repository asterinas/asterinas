// SPDX-License-Identifier: MPL-2.0

//! Shared metadata access for EXT2 and EXT4.
//!
//! A physical block number identifies the same cached metadata page
//! for all users of a mount.
//! Journal discovery uses a separate cache so that replay cannot leave
//! the mounted filesystem with stale metadata.

use aster_block::bio::BioCompleteFn;

use super::{block_group::BlockGroup, fs::Ext4, prelude::*, super_block::SuperBlock};
use crate::vm::page_cache::{CachePageExt, ErrorRecord, LockedCachePage, OwnerFlags, PageRun};

impl Ext4 {
    /// Locks the metadata page for an existing block.
    ///
    /// Keep `bid` allocated until the page is unlocked.
    pub(super) fn lock_metadata_page(&self, bid: Ext4Bid) -> Result<LockedCachePage> {
        self.metadata_cache.lock_page(bid as usize)
    }

    /// Locks a zero-filled page for a newly allocated metadata block.
    ///
    /// The caller must have exclusive use of `bid`.
    /// An initialized page left by a previous owner indicates corruption (`EUCLEAN`).
    pub(super) fn lock_new_metadata_page(&self, bid: Ext4Bid) -> Result<LockedCachePage> {
        self.metadata_cache
            .lock_new_page(bid as usize)
            .map_err(|err| {
                if err.error() == Errno::EEXIST {
                    errno!(EUCLEAN, "new metadata block already has a cached page")
                } else {
                    err
                }
            })
    }

    /// Writes a batch of managed metadata blocks on a mount without a journal.
    ///
    /// Exclude edits to all blocks in `bids` until this call returns.
    /// If any write fails, every page stays managed
    /// so that reclaim cannot discard changes before the owner retries the batch.
    pub(super) fn write_metadata_pages(
        &self,
        bids: impl ExactSizeIterator<Item = Ext4Bid>,
    ) -> Result<()> {
        let mut batch = IoBatch::with_capacity(bids.len());
        let mut pages = Vec::with_capacity(bids.len());
        super::utils::submit_and_wait(&mut batch, |batch| {
            for bid in bids {
                let page = self.lock_metadata_page(bid)?;
                debug_assert!(page.state().is_managed_dirty());
                pages.push((*page).clone());
                self.metadata_backend
                    .write_page_async(bid as usize, page, batch)?;
            }
            Ok(())
        })?;
        for page in pages {
            page.lock().clear_managed_dirty();
        }
        Ok(())
    }

    /// Waits for ordinary cache writeback of `bid`.
    ///
    /// The device may still buffer the write after this call returns.
    pub(super) fn flush_metadata_block(&self, bid: Ext4Bid) -> Result<()> {
        let start = bid as usize * BLOCK_SIZE;
        self.metadata_cache.flush_range(start..start + BLOCK_SIZE)
    }
}

/// A source of filesystem geometry and block groups for validating block addresses.
///
/// Journal discovery may need this information before the filesystem is mounted.
pub(super) trait MetadataReader {
    fn super_block(&self) -> &SuperBlock;

    fn read_group(&self, index: usize) -> Result<impl Deref<Target = BlockGroup>>;

    /// Returns the physical range if it lies entirely in filesystem data space.
    ///
    /// A range that crosses a system zone is invalid even if both endpoints are usable.
    /// This check does not establish that the blocks are allocated.
    fn validate_data_range(&self, start: Ext4Bid, count: u32) -> Result<Range<Ext4Bid>> {
        let sb = self.super_block();
        if !sb.is_data_block_valid(start, count) {
            return Err(errno!(EUCLEAN, "block range is outside filesystem"));
        }
        let end = start + count;
        let mut current = start;
        while current < end {
            let idx = (current - sb.first_data_block()) / sb.nr_blocks_per_group();
            let group = self.read_group(idx as usize)?;
            let group_end = end.min(group.last_block() + 1);
            if !group.is_data_area_range(current..group_end) {
                return Err(errno!(EUCLEAN, "block range overlaps system zone"));
            }
            current = group_end;
        }
        Ok(start..end)
    }
}

impl MetadataReader for Ext4 {
    fn super_block(&self) -> &SuperBlock {
        self.super_block()
    }

    fn read_group(&self, index: usize) -> Result<impl Deref<Target = BlockGroup>> {
        Ok(self.block_group(index))
    }
}

/// A cache backend indexed by physical filesystem block number.
#[derive(Debug)]
pub(super) struct MetadataBackend {
    /// Block device handle for I/O.
    block_device: Arc<BlockDevice>,
    fs_error_record: Arc<ErrorRecord>,
    size_bytes: usize,
}

impl MetadataBackend {
    /// Creates a metadata backend spanning all `nr_blocks` blocks of the volume.
    ///
    /// `fs_error_record` collects writeback errors across caches of the same mount.
    pub(super) fn new(
        block_device: Arc<BlockDevice>,
        fs_error_record: Arc<ErrorRecord>,
        nr_blocks: u32,
    ) -> Self {
        Self {
            block_device,
            fs_error_record,
            size_bytes: nr_blocks as usize * BLOCK_SIZE,
        }
    }

    /// Returns the volume's addressable length in bytes, including uncached blocks.
    pub(super) const fn size_bytes(&self) -> usize {
        self.size_bytes
    }
}

impl BlockAsPageCacheBackend for MetadataBackend {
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
        if self.size_bytes <= idx * BLOCK_SIZE {
            return Err(errno!(EINVAL, "invalid read size"));
        }
        let bid = Bid::new(idx as u64);
        self.block_device
            .read_blocks_async(bid, vec![bio_segment], Some(complete_fn), io_batch)?;
        Ok(())
    }

    fn submit_read_page_run(&self, mut pages: PageRun<'_>, io_batch: &mut IoBatch) -> Result<()> {
        if self.size_bytes < (pages.start_idx() + pages.len()) * BLOCK_SIZE {
            return Err(errno!(EINVAL, "invalid read size"));
        }

        let start_idx = pages.start_idx();
        let bid = Bid::new(start_idx as u64);
        let len = pages.len();

        pages.submit_contiguous_read_pages(self.block_device.block_payload(), bid, len, io_batch)
    }

    fn submit_write_bio(
        &self,
        idx: usize,
        bio_segment: BioSegment,
        complete_fn: BioCompleteFn,
        io_batch: &mut IoBatch,
    ) -> Result<()> {
        if self.size_bytes <= idx * BLOCK_SIZE {
            return Err(errno!(EINVAL, "invalid write size"));
        }
        let bid = Bid::new(idx as u64);
        self.block_device.write_blocks_async(
            bid,
            vec![bio_segment],
            Some(complete_fn),
            io_batch,
        )?;
        Ok(())
    }

    fn submit_write_page_run(&self, mut pages: PageRun<'_>, io_batch: &mut IoBatch) -> Result<()> {
        if self.size_bytes < (pages.start_idx() + pages.len()) * BLOCK_SIZE {
            return Err(errno!(EINVAL, "invalid write size"));
        }

        let start_idx = pages.start_idx();
        let bid = Bid::new(start_idx as u64);
        let len = pages.len();

        pages.submit_contiguous_write_pages(
            self.block_device.block_payload(),
            bid,
            len,
            self,
            io_batch,
        )
    }
}

/// The cached validation state of a locked EXT4 metadata page.
pub(super) trait MetadataPageExt {
    /// Returns whether the current extent node and its addresses have been verified.
    ///
    /// The caller must still check the depth and logical bounds required by the parent.
    fn is_extent_verified(&self) -> bool;

    /// Records successful validation of the entire extent node.
    fn set_extent_verified(&self);

    /// Invalidates cached validation before changing the page contents.
    fn invalidate_verification(&self);
}

impl MetadataPageExt for LockedCachePage {
    fn is_extent_verified(&self) -> bool {
        self.owner_flags().contains(EXTENT_VERIFIED)
    }

    fn set_extent_verified(&self) {
        self.insert_owner_flags(EXTENT_VERIFIED);
    }

    fn invalidate_verification(&self) {
        if self.is_extent_verified() {
            self.remove_owner_flags(EXTENT_VERIFIED);
        }
    }
}

const EXTENT_VERIFIED: OwnerFlags = OwnerFlags::from_bits_retain(1 << 0);
