// SPDX-License-Identifier: MPL-2.0

//! Block-group allocation, inode caching, and inode-table I/O.

mod descriptor;
mod metadata;

use core::fmt;

use smallvec::SmallVec;

pub(super) use self::{
    descriptor::{BlockGroupDesc, RawBlockGroup},
    metadata::BlockGroupMetadata,
};
use super::{
    fs::{Ext4, MountFlavor},
    inode::{Inode, InodeDesc, RawInode},
    prelude::*,
    super_block::SuperBlock,
    utils::ranges_overlap,
};
use crate::fs::{
    ext4::journal::MetadataUpdate,
    utils::{BitmapState, IdBitmap},
};

/// Block and inode allocation within one EXT2/EXT4 block group.
///
/// Provides inode access and maintains the group's allocation bitmaps and counts.
pub(super) struct BlockGroup {
    /// Block group index (0-based).
    group_idx: usize,
    // Keep allocation bits and their descriptor counts consistent under one guard.
    metadata: RwMutex<BlockGroupMetadata>,
    // Sorted, disjoint physical ranges. The fixed metadata fits inline.
    system_zones: SmallVec<[Range<Ext4Bid>; 4]>,
    /// Cached geometry: first filesystem-wide block number of this group.
    first_block: u32,
    /// Cached geometry: last filesystem-wide block number of this group.
    last_block: u32,
    /// Cached geometry: inodes per group.
    nr_inodes_per_group: u32,
    /// Cached geometry: inode size in bytes.
    inode_size: usize,
    /// First physical block of this group's inode table.
    inode_table_bid: Ext4Bid,
    metadata_cache: Arc<PageCache>,
    /// Per-group inode cache keyed by group-local inode index.
    ///
    /// Ext4 keeps this cache locally because the VFS layer does not provide
    /// a shared inode cache for filesystem implementations.
    inode_cache: RwMutex<BTreeMap<u16, Arc<Inode>>>,
}

impl Debug for BlockGroup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BlockGroup")
            .field("group_idx", &self.group_idx)
            .finish()
    }
}

impl BlockGroup {
    /// Loads a block group and validates its allocation metadata.
    pub(super) fn load(
        group_idx: usize,
        sb: &SuperBlock,
        metadata_cache: Arc<PageCache>,
    ) -> Result<Self> {
        let offset = sb.group_descriptors_bid(0) as usize * BLOCK_SIZE
            + group_idx * size_of::<RawBlockGroup>();
        let raw_group = metadata_cache
            .read_val::<RawBlockGroup>(offset)
            .map_err(|_| errno!(EIO, "failed to read group descriptor"))?;
        let group_desc = BlockGroupDesc::from(raw_group);

        // Cache geometry from `SuperBlock` at load time.
        let first_block_no = sb.group_first_block_no(group_idx);
        let last_block_no = sb.group_last_block_no(group_idx);
        let nr_inode_table_blocks_per_group = sb.nr_inode_table_blocks_per_group();
        let nr_inodes_per_group = sb.nr_inodes_per_group();
        let nr_block_groups = sb.nr_block_groups() as usize;
        let nr_inodes_in_group = if group_idx == nr_block_groups - 1 {
            sb.total_inodes() - (group_idx as u32) * nr_inodes_per_group
        } else {
            nr_inodes_per_group
        };
        let inode_size = sb.inode_size();

        let group_size = last_block_no - first_block_no + 1;
        group_desc.validate_free_counts(group_size, nr_inodes_in_group)?;

        debug_assert!(group_size <= u32::from(IdBitmap::capacity()));
        debug_assert!(nr_inodes_in_group <= u32::from(IdBitmap::capacity()));

        // Check the allocation metadata at mount without retaining page copies.
        let block_bitmap = {
            let page = metadata_cache.lock_page(group_desc.block_bitmap_bid as usize)?;
            let state = BitmapState::from_page(&page, group_size as u16);
            group_desc.validate_metadata_blocks(
                &state.bitmap(&page),
                first_block_no,
                last_block_no,
                nr_inode_table_blocks_per_group,
            )?;
            state
        };
        let inode_bitmap = {
            let page = metadata_cache.lock_page(group_desc.inode_bitmap_bid as usize)?;
            BitmapState::from_page(&page, nr_inodes_in_group as u16)
        };

        let mut group = Self {
            group_idx,
            metadata: RwMutex::new(BlockGroupMetadata {
                desc: Dirty::new(group_desc),
                block_bitmap: Dirty::new(block_bitmap),
                inode_bitmap: Dirty::new(inode_bitmap),
                pending_frees: BTreeMap::new(),
            }),
            system_zones: SmallVec::new(),
            first_block: first_block_no,
            last_block: last_block_no,
            nr_inodes_per_group,
            inode_size,
            inode_table_bid: group_desc.inode_table_bid,
            metadata_cache,
            inode_cache: RwMutex::new(BTreeMap::new()),
        };
        if sb.has_super_block(group_idx) {
            let end = sb
                .group_descriptors_bid(group_idx)
                .saturating_add(sb.group_descriptor_blocks_count());
            group.system_zones.push(sb.bid(group_idx)..end);
        }
        group.add_system_zones(&[
            group_desc.block_bitmap_bid..group_desc.block_bitmap_bid + 1,
            group_desc.inode_bitmap_bid..group_desc.inode_bitmap_bid + 1,
            group_desc.inode_table_bid
                ..group_desc.inode_table_bid + nr_inode_table_blocks_per_group,
        ])?;
        Ok(group)
    }

    /// Returns the block group index.
    pub(super) fn group_idx(&self) -> usize {
        self.group_idx
    }

    /// Returns whether an inode is marked allocated in this group.
    pub(super) fn is_inode_allocated(&self, ino: Ext4Ino) -> Result<bool> {
        let inode_idx = self.inode_idx_in_group(ino);
        let meta = self.metadata.read();
        let page = self
            .metadata_cache
            .lock_page(meta.desc.inode_bitmap_bid as usize)?;
        let bitmap = meta.inode_bitmap.bitmap(&page);
        // Only part of the last group's inode bitmap may be valid.
        Ok(inode_idx < bitmap.len() && bitmap.is_allocated(inode_idx))
    }

    /// Looks up an allocated inode by inode number.
    pub(super) fn lookup_inode(&self, fs: &Ext4, ino: Ext4Ino) -> Result<Arc<Inode>> {
        let inode_idx = self.inode_idx_in_group(ino);

        // Fast path: cache hit under read lock.
        if let Some(inode) = self.inode_cache.read().get(&inode_idx) {
            return Ok(inode.clone());
        }

        // Slow path: check allocation bitmap, then load from disk.
        if !self.is_inode_allocated(ino)? {
            return Err(errno!(ENOENT));
        }

        // Revalidate under write lock since another thread may have inserted
        // the inode between the read and write lock acquisition.
        let mut inode_cache = self.inode_cache.write();
        if let Some(inode) = inode_cache.get(&inode_idx) {
            return Ok(inode.clone());
        }

        let inode_desc = self.read_inode_desc(inode_idx)?;
        if inode_desc.uses_extents() && !fs.has_extents() {
            return Err(errno!(
                EUCLEAN,
                "extent inode found on a filesystem without the extents feature"
            ));
        }
        if fs.mount_flavor() == MountFlavor::Ext4 && inode_desc.is_indexed_directory() {
            return Err(errno!(
                EOPNOTSUPP,
                "hash-indexed directories are unsupported"
            ));
        }
        let inode = Inode::new(fs, ino, inode_desc, self.group_idx);
        inode_cache.insert(inode_idx, inode.clone());
        Ok(inode)
    }

    /// Inserts an inode into this group's in-memory cache.
    pub(super) fn insert_inode(&self, inode: Arc<Inode>) {
        let inode_idx = self.inode_idx_in_group(inode.ino());
        self.inode_cache.write().insert(inode_idx, inode);
    }

    /// Removes an inode from this group's in-memory cache.
    pub(super) fn remove_inode(&self, ino: Ext4Ino) -> Option<Arc<Inode>> {
        let inode_idx = self.inode_idx_in_group(ino);
        self.inode_cache.write().remove(&inode_idx)
    }

    /// Synchronizes the inodes cached in this group at the start of the call.
    ///
    /// Flushing the inode table or checkpointing the journal is a separate step.
    pub(super) fn sync_inodes(&self) -> Result<()> {
        // Clone the `Arc` handles under the read lock, then drop the lock before
        // calling `sync`. Otherwise `sync` acquires `inner.write()` while
        // we still hold `inode_cache.read()`, creating a lock-order inversion with
        // `create`/`unlink`/`rmdir`/`rename` which take `inner.write()` first, then
        // `inode_cache.write()`.
        let inodes: Vec<Arc<Inode>> = self.inode_cache.read().values().cloned().collect();
        for inode in inodes {
            inode.sync_all()?;
        }
        Ok(())
    }

    /// Syncs the inode table back to disk.
    pub(super) fn sync_inode_table(&self) -> Result<()> {
        let size = self.nr_inodes_per_group as usize * self.inode_size;
        let start = self.inode_offset(0);
        let range = start..start + size;
        self.metadata_cache.flush_range(range)
    }

    /// Flushes the page(s) containing one inode slot, including a crossing slot.
    pub(super) fn sync_inode_slot(&self, ino: Ext4Ino) -> Result<()> {
        let offset = self.inode_offset(self.inode_idx_in_group(ino));
        self.metadata_cache
            .flush_range(offset..offset + self.inode_size)
    }

    /// Returns the first filesystem-wide block number of this group.
    pub(super) fn first_block(&self) -> u32 {
        self.first_block
    }

    /// Returns the last filesystem-wide block number of this group.
    pub(super) fn last_block(&self) -> u32 {
        self.last_block
    }

    /// Returns the number of free blocks in this group.
    pub(super) fn free_blocks_count(&self) -> u16 {
        self.metadata.read().desc.free_blocks_count
    }

    /// Returns the number of free inodes in this group.
    pub(super) fn free_inodes_count(&self) -> u16 {
        self.metadata.read().desc.free_inodes_count
    }

    /// Returns whether the group descriptor has been modified since the last writeback.
    pub(super) fn is_desc_dirty(&self) -> bool {
        self.metadata.read().desc.is_dirty()
    }

    /// Attempts to allocate up to `count` contiguous blocks within this group.
    ///
    /// Returns `Ok(range)` with filesystem-wide block numbers on success, or an empty range
    /// if no allocatable blocks are available. Returns `Err(EIO)` on bitmap corruption.
    pub(super) fn alloc_blocks(
        &self,
        update: &mut MetadataUpdate<'_>,
        count: u32,
    ) -> Result<Range<Ext4Bid>> {
        let group_size = self.last_block - self.first_block + 1;
        let mut metadata = self.metadata.write();

        let mut requested_count = count
            .min(group_size)
            .min(metadata.desc.free_blocks_count as u32) as u16;

        if requested_count == 0 {
            return Ok(0..0);
        }
        let page = update
            .fs
            .lock_metadata_page(metadata.desc.block_bitmap_bid)?;
        let bitmap = metadata.block_bitmap.bitmap(&page);

        // TODO: Improve bitmap allocation to reduce fragmentation (e.g., find the
        // first free block directly instead of retrying with smaller counts).
        let mut allocated_range = None;
        'search: while requested_count > 0 {
            let mut start = 0;
            while let Some(range) = bitmap.find_free(start, requested_count) {
                // A cleared bit may still be awaiting journal commit or cache invalidation.
                if let Some((_, &end)) = metadata.pending_frees.range(..range.end).next_back()
                    && end > range.start
                {
                    start = end;
                    continue;
                }
                allocated_range = Some(range);
                break 'search;
            }
            requested_count /= 2;
        }

        let Some(range) = allocated_range else {
            if metadata.desc.free_blocks_count > 0 && metadata.pending_frees.is_empty() {
                return Err(errno!(EIO, "block bitmap corruption detected"));
            }
            return Ok(0..0);
        };

        let range_start = range.start as u32;
        let alloc_count = range.len() as u32;

        let abs_range =
            (self.first_block + range_start)..(self.first_block + range_start + alloc_count);
        if self.overlaps_system_zone(abs_range)
            || (metadata.desc.free_blocks_count as u32) < alloc_count
        {
            return Err(errno!(EIO, "block bitmap corruption detected"));
        }

        metadata
            .block_bitmap
            .edit(update, &page, |bitmap| bitmap.mark_allocated(range.clone()))?;
        let alloc_count = alloc_count as u16;
        debug_assert!(metadata.desc.free_blocks_count >= alloc_count);
        metadata.desc.free_blocks_count -= alloc_count;

        let range_start_block = self.first_block + range.start as u32;
        let range_end_block = self.first_block + range.end as u32;
        Ok(range_start_block..range_end_block)
    }

    /// Clears the group-relative bitmap range `bit_range` and returns the
    /// number of allocated blocks freed.
    ///
    /// The caller must have validated the entire range against system zones
    /// or be rolling back an allocation returned by [`Self::alloc_blocks`].
    ///
    /// If `should_defer_reuse` is set, every bit must be allocated. The whole
    /// range stays unavailable until [`Self::release_pending_frees`].
    /// Otherwise already clear bits do not contribute to the returned count.
    pub(super) fn free_validated_blocks(
        &self,
        update: &mut MetadataUpdate<'_>,
        bit_range: Range<u32>,
        should_defer_reuse: bool,
    ) -> Result<u32> {
        let start_bit = bit_range.start;
        let group_count = bit_range.len() as u32;
        debug_assert!(self.is_data_area_range(
            (self.first_block + start_bit)..(self.first_block + bit_range.end)
        ));

        let mut metadata = self.metadata.write();

        // Count allocated blocks before changing the bitmap to check for counter overflow.
        let range_start = start_bit as u16;
        let range_end = (start_bit + group_count) as u16;
        let page = update
            .fs
            .lock_metadata_page(metadata.desc.block_bitmap_bid)?;
        let bitmap = metadata.block_bitmap.bitmap(&page);
        let nr_blocks_to_free = (range_start..range_end)
            .filter(|&bit| {
                let allocated = bitmap.is_allocated(bit);
                if !should_defer_reuse && !allocated {
                    warn!(
                        "free_blocks: bit already cleared for block {}",
                        self.first_block + u32::from(bit)
                    );
                }
                allocated
            })
            .count() as u16;
        let new_free = metadata
            .desc
            .free_blocks_count
            .checked_add(nr_blocks_to_free)
            .ok_or_else(|| errno!(EIO, "free block count overflow in group"))?;
        if metadata
            .pending_frees
            .range(..range_end)
            .next_back()
            .is_some_and(|(_, &end)| end > range_start)
        {
            return Err(errno!(EIO, "block already pending release"));
        }
        if should_defer_reuse && u32::from(nr_blocks_to_free) != group_count {
            return Err(errno!(EIO, "attempt to release unallocated blocks"));
        }
        if nr_blocks_to_free == 0 {
            return Ok(0);
        }
        metadata.block_bitmap.edit(update, &page, |bitmap| {
            bitmap.free_consecutive(range_start..range_end);
        })?;
        if should_defer_reuse {
            metadata.pending_frees.insert(range_start, range_end);
        }
        metadata.desc.free_blocks_count = new_free;
        Ok(u32::from(nr_blocks_to_free))
    }

    /// Makes a pending free available for allocation.
    ///
    /// Panics unless `bits` matches a pending range in this group's block bitmap.
    pub(super) fn release_pending_frees(&self, bits: Range<u16>) {
        let mut meta = self.metadata.write();
        assert_eq!(meta.pending_frees.remove(&bits.start), Some(bits.end));
    }

    /// Reserves the portions of `ranges` that fall in this group.
    ///
    /// Distinct metadata structures must not share a page in the metadata cache.
    /// The zones become immutable before ordinary inodes can cache mappings.
    pub(super) fn add_system_zones(&mut self, ranges: &[Range<Ext4Bid>]) -> Result<()> {
        let start = self.first_block;
        let end = self.last_block + 1;
        self.system_zones.extend(
            ranges
                .iter()
                .map(|range| range.start.max(start)..range.end.min(end))
                .filter(|range| !range.is_empty()),
        );
        self.system_zones.sort_unstable_by_key(|zone| zone.start);
        if self
            .system_zones
            .windows(2)
            .any(|pair| pair[0].end > pair[1].start)
        {
            return Err(errno!(EINVAL, "overlapping block group metadata"));
        }

        self.system_zones.dedup_by(|next, prev| {
            if next.start != prev.end {
                return false;
            }
            prev.end = next.end;
            true
        });
        Ok(())
    }

    /// Checks address bounds and protected metadata without scanning allocation bits.
    pub(super) fn is_data_area_range(&self, range: Range<Ext4Bid>) -> bool {
        if range.is_empty() || range.start < self.first_block || range.end > self.last_block + 1 {
            return false;
        }
        !self.overlaps_system_zone(range)
    }

    /// Returns whether every block in an absolute range is allocated and is
    /// outside this group's system zones.
    pub(super) fn is_allocated_data_range(&self, range: Range<Ext4Bid>) -> Result<bool> {
        if !self.is_data_area_range(range.clone()) {
            return Ok(false);
        }
        let metadata = self.metadata.read();
        let page = self
            .metadata_cache
            .lock_page(metadata.desc.block_bitmap_bid as usize)?;
        let bitmap = metadata.block_bitmap.bitmap(&page);
        Ok(range
            .into_iter()
            .all(|block| bitmap.is_allocated((block - self.first_block) as u16)))
    }

    /// Attempts to allocate one inode within this group.
    ///
    /// Returns `Some(inode_idx)` with the 0-based group-relative inode index,
    /// or `None` if no free inode is available in this group.
    pub(super) fn alloc_ino(
        &self,
        update: &mut MetadataUpdate<'_>,
        inode_type: InodeType,
    ) -> Result<Option<Ext4Ino>> {
        let mut metadata = self.metadata.write();

        if metadata.desc.free_inodes_count == 0 || metadata.inode_bitmap.is_full() {
            return Ok(None);
        }
        if inode_type.is_directory() && metadata.desc.used_dirs_count == u16::MAX {
            return Err(errno!(EIO, "group used directory counter overflow"));
        }

        let page = update
            .fs
            .lock_metadata_page(metadata.desc.inode_bitmap_bid)?;
        let Some(inode_idx) = metadata
            .inode_bitmap
            .edit(update, &page, |bitmap| bitmap.alloc())?
        else {
            return Ok(None);
        };

        metadata.desc.free_inodes_count = metadata
            .desc
            .free_inodes_count
            .checked_sub(1)
            .ok_or_else(|| errno!(EIO, "group free inode counter underflow"))?;
        if inode_type.is_directory() {
            metadata.desc.used_dirs_count += 1;
        }

        Ok(Some(inode_idx as Ext4Ino))
    }

    /// Frees one inode within this group.
    ///
    /// Returns `true` if the allocation state transitioned allocated-to-free,
    /// `false` if it was already free (logs warning).
    pub(super) fn free_inode(
        &self,
        update: &mut MetadataUpdate<'_>,
        ino: Ext4Ino,
        inode_type: InodeType,
    ) -> Result<bool> {
        let inode_idx = self.inode_idx_in_group(ino);
        let mut metadata = self.metadata.write();

        let page = update
            .fs
            .lock_metadata_page(metadata.desc.inode_bitmap_bid)?;
        let bitmap = metadata.inode_bitmap.bitmap(&page);
        if !bitmap.is_allocated(inode_idx) {
            warn!("free_inode: inode idx {} already freed", inode_idx);
            return Ok(false);
        }

        let free_inodes_count = metadata
            .desc
            .free_inodes_count
            .checked_add(1)
            .ok_or_else(|| errno!(EIO, "group free inode counter overflow"))?;
        let used_dirs_count = if inode_type.is_directory() {
            Some(
                metadata
                    .desc
                    .used_dirs_count
                    .checked_sub(1)
                    .ok_or_else(|| errno!(EIO, "group used directory counter underflow"))?,
            )
        } else {
            None
        };

        metadata
            .inode_bitmap
            .edit(update, &page, |bitmap| bitmap.free(inode_idx))?;
        metadata.desc.free_inodes_count = free_inodes_count;
        if let Some(used_dirs_count) = used_dirs_count {
            metadata.desc.used_dirs_count = used_dirs_count;
        }

        Ok(true)
    }

    /// Reads an inode descriptor from the group's inode table in `metadata_cache`.
    ///
    /// `inode_idx` is the 0-based inode index within this group.
    pub(super) fn read_inode_desc(&self, inode_idx: u16) -> Result<InodeDesc> {
        InodeDesc::try_from(&self.read_raw_inode(inode_idx)?)
    }

    /// Reads the zero-based slot `inode_idx` in this group's inode table.
    ///
    /// Leaves fields beyond the on-disk inode size zeroed. Recovery needs
    /// the raw image to follow the orphan chain through zero-link inodes.
    pub(super) fn read_raw_inode(&self, inode_idx: u16) -> Result<RawInode> {
        let offset = self.inode_offset(inode_idx);
        let mut raw_inode = RawInode::default();
        self.metadata_cache
            .read_bytes(offset, &mut raw_inode.as_mut_bytes()[..self.inode_size])?;
        Ok(raw_inode)
    }

    pub(super) fn stage_inode(
        &self,
        update: &mut MetadataUpdate<'_>,
        ino: Ext4Ino,
        raw: &RawInode,
    ) -> Result<()> {
        let (bid, offset) = self.inode_position(ino);
        update.write_bytes(bid, offset, &raw.as_bytes()[..self.inode_size])
    }

    pub(super) fn stage_metadata(&self, update: &mut MetadataUpdate<'_>) -> Result<()> {
        self.metadata.write().stage(update, self.group_idx)
    }

    /// Marks the descriptor clean after a successful primary table write.
    ///
    /// Hold the allocation sync gate exclusively through this call.
    pub(super) fn clear_desc_dirty(&self) {
        self.metadata.write().desc.clear_dirty();
    }

    /// Returns the physical table block and byte offset within it for inode `ino`.
    ///
    /// `ino` is a filesystem-wide inode number belonging to this group.
    pub(super) fn inode_position(&self, ino: Ext4Ino) -> (Ext4Bid, usize) {
        let byte = self.inode_offset(self.inode_idx_in_group(ino));
        ((byte / BLOCK_SIZE) as Ext4Bid, byte % BLOCK_SIZE)
    }

    /// Returns the 0-based group-local inode index.
    pub(super) fn inode_idx_in_group(&self, ino: Ext4Ino) -> u16 {
        debug_assert!(ino > 0);
        debug_assert_eq!(
            ((ino - 1) / self.nr_inodes_per_group) as usize,
            self.group_idx
        );
        ((ino - 1) % self.nr_inodes_per_group) as u16
    }

    /// Returns the byte offset from the start of the volume for group-local slot `idx`.
    fn inode_offset(&self, idx: u16) -> usize {
        self.inode_table_bid as usize * BLOCK_SIZE + idx as usize * self.inode_size
    }

    /// Checks the fixed metadata and the journal without taking the bitmap lock.
    fn overlaps_system_zone(&self, range: Range<Ext4Bid>) -> bool {
        let next = self
            .system_zones
            .partition_point(|zone| zone.end <= range.start);
        self.system_zones
            .get(next)
            .is_some_and(|zone| ranges_overlap(&range, zone))
    }
}

#[cfg(ktest)]
mod test {
    use ostd::prelude::ktest;

    use super::*;
    use crate::fs::fs_impls::ext4::test_utils::{ExtFixtureBuilder, RawInodeBuilder};

    impl BlockGroup {
        pub(in super::super) fn used_dirs_count(&self) -> u16 {
            self.metadata.read().desc.used_dirs_count
        }
    }

    #[ktest]
    fn allocation_metadata_retries_only_unwritten_bitmaps() {
        let fixture = ExtFixtureBuilder::new(1, 2048)
            .with_free_blocks(8, 8)
            .with_free_inodes(16, 16)
            .build()
            .unwrap();
        let group = fixture.fs.block_group(0);
        let data = group
            .alloc_blocks(&mut fixture.fs.unjournaled_update(), 1)
            .unwrap();
        assert!(!data.is_empty());
        // Geometry validation is independent of mutable allocation metadata.
        {
            let _metadata = group.metadata.write();
            assert!(group.is_data_area_range(data));
            for zone in &group.system_zones {
                assert!(!group.is_data_area_range(zone.clone()));
            }
            assert!(!group.is_data_area_range(group.last_block..group.last_block + 2));
        }
        assert!(
            group
                .alloc_ino(&mut fixture.fs.unjournaled_update(), InodeType::Dir)
                .unwrap()
                .is_some()
        );
        let (block_bid, inode_bid, expected_descriptor) = {
            let metadata = group.metadata.read();
            (
                metadata.desc.block_bitmap_bid,
                metadata.desc.inode_bitmap_bid,
                RawBlockGroup::from(*metadata.desc),
            )
        };
        fixture.disk.fail_write_block(Some(block_bid as usize));
        assert!(fixture.fs.sync_allocation_metadata().is_err());
        assert!(group.metadata.read().block_bitmap.is_dirty());
        assert!(group.metadata.read().inode_bitmap.is_dirty());
        assert_eq!(fixture.disk.block_writes(inode_bid as usize), 0);

        fixture.disk.fail_write_block(Some(inode_bid as usize));
        assert!(fixture.fs.sync_allocation_metadata().is_err());
        assert!(!group.metadata.read().block_bitmap.is_dirty());
        assert!(group.metadata.read().inode_bitmap.is_dirty());
        assert!(group.is_desc_dirty());
        let block_writes = fixture.disk.block_writes(block_bid as usize);

        fixture.disk.fail_write_block(None);
        fixture.fs.sync_allocation_metadata().unwrap();
        assert_eq!(fixture.disk.block_writes(block_bid as usize), block_writes);
        assert!(!group.metadata.read().inode_bitmap.is_dirty());
        assert!(!group.is_desc_dirty());
        let offset = fixture.sb.group_descriptors_bid(0) as usize * BLOCK_SIZE;
        let staged = fixture
            .disk
            .segment()
            .read_val::<RawBlockGroup>(offset)
            .unwrap();
        assert_eq!(staged.as_bytes(), expected_descriptor.as_bytes());
    }

    #[ktest]
    fn inode_slot_read_update_write_preserves_layout_and_unknown_bytes() {
        for inode_size in [128, 256] {
            const INO: Ext4Ino = 12;

            let fixture = ExtFixtureBuilder::new(1, 256)
                .with_inode_size(inode_size)
                .with_inodes_per_group(32)
                .build()
                .unwrap();
            assert_eq!(fixture.sb.inode_size(), inode_size);

            let group = fixture.fs.block_group(0);
            let inode_idx = (INO - 1) as usize;
            let inode_offset = group.inode_offset(inode_idx as u16);

            let mut first_raw = RawInodeBuilder::new(0o100644).size_lo(17).build();
            first_raw.osd1 = 0x1122_3344;
            first_raw.osd2_reserved = 0x5566;
            if inode_size == 256 {
                first_raw.as_mut_bytes()[160..].fill(0x5A);
            }
            let first_slot = first_raw.as_bytes()[..inode_size].to_vec();
            let second_slot = vec![0xA5; inode_size];

            group
                .metadata_cache
                .write_bytes(inode_offset, &first_slot)
                .unwrap();
            group
                .metadata_cache
                .write_bytes(inode_offset + inode_size, &second_slot)
                .unwrap();

            let desc = group.read_inode_desc(inode_idx as u16).unwrap();
            let mut updated = RawInode::from(&desc);
            updated.size_lo = 4096;
            fixture.fs.write_back_inode_desc(INO, &updated).unwrap();

            let mut read_back_slots = vec![0u8; inode_size * 2];
            group
                .metadata_cache
                .read_bytes(inode_offset, &mut read_back_slots)
                .unwrap();

            let mut expected_first_slot = first_slot;
            expected_first_slot[4..8].copy_from_slice(&4096u32.to_ne_bytes());
            assert_eq!(
                &read_back_slots[..inode_size],
                expected_first_slot.as_slice()
            );
            assert_eq!(&read_back_slots[inode_size..], &second_slot);
            let reloaded = group.read_inode_desc(inode_idx as u16).unwrap();
            assert_eq!(RawInode::from(&reloaded).size_lo, 4096);
        }
    }
}
