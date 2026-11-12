// SPDX-License-Identifier: MPL-2.0

//! Block mappings and reserved space for the internal EXT4 journal.
//!
//! JBD2 addresses the log by logical block number.
//! [`Ext4JournalStorage`] also identifies the physical blocks that must never
//! become replay targets or be allocated to ordinary files.

use super::JOURNAL_INO;
use crate::fs::{
    fs_impls::ext4::{
        fs::Ext4,
        inode::{ExtentMapSnapshot, ExtentReader, InodeDesc, OnDemandExtentReader},
        metadata::MetadataReader,
        prelude::*,
        super_block::{RawSuperBlock, SuperBlock},
    },
    jbd2::JournalStorage,
};

/// A fixed mapping from journal offsets to physical filesystem blocks.
///
/// The mapping remains usable even if replay overwrites the inode table
/// from which it was read.
pub(super) struct Ext4JournalStorage {
    device: Arc<dyn AnyBlockDevice>,
    mapping: ExtentMapSnapshot,
    /// Exclusive upper bound on physical block numbers in this volume.
    nr_volume_blocks: u32,
    /// The journal's disjoint block ranges in ascending physical order.
    ///
    /// These ranges include the external extent nodes.
    /// Overwriting even one of those nodes could make the log unreachable
    /// on the next mount.
    reserved: Box<[Range<Ext4Bid>]>,
}

impl Ext4JournalStorage {
    /// Opens the journal for replay before other block groups are usable.
    ///
    /// Call [`Self::verify_layout`] on the recovered volume
    /// before using this mapping for new transactions.
    pub(super) fn open_for_recovery(
        super_block: &SuperBlock,
        device: Arc<dyn AnyBlockDevice>,
        raw: &RawSuperBlock,
    ) -> Result<Arc<Self>> {
        let reader = OnDemandExtentReader::new(super_block, device.clone())?;
        Self::open(&reader, device, raw)
    }

    /// Opens the internal journal from one consistent view of `device`.
    ///
    /// `fs` and `raw` must describe the same volume at the same point in recovery.
    pub(super) fn open(
        fs: &impl ExtentReader,
        device: Arc<dyn AnyBlockDevice>,
        raw: &RawSuperBlock,
    ) -> Result<Arc<Self>> {
        if raw.blocks_count as usize > device.metadata().nr_sectors / (BLOCK_SIZE / SECTOR_SIZE) {
            return Err(errno!(EUCLEAN, "ext4 volume exceeds device capacity"));
        }
        let (mapping, reserved) = Self::read_layout(fs, raw)?;
        Ok(Arc::new(Self {
            device,
            mapping,
            nr_volume_blocks: fs.super_block().total_blocks(),
            reserved,
        }))
    }

    /// Checks that replay preserved the journal's location and volume size.
    ///
    /// Both the logical mapping and the reserved physical ranges must match.
    /// Two log blocks could trade places without changing the reserved ranges.
    pub(super) fn verify_layout(&self, fs: &Ext4, raw: &RawSuperBlock) -> Result<()> {
        let (mapping, reserved) = Self::read_layout(fs, raw)?;
        if mapping != self.mapping
            || reserved != self.reserved
            || fs.super_block().total_blocks() != self.nr_volume_blocks
        {
            return Err(errno!(EUCLEAN, "journal mapping changed during replay"));
        }
        Ok(())
    }

    /// Returns the journal data and extent tree blocks in physical order.
    pub(super) fn reserved_blocks(&self) -> &[Range<Ext4Bid>] {
        &self.reserved
    }

    /// Returns the journal mapping and the physical ranges reserved for it.
    ///
    /// All data blocks and external extent nodes must be allocated and disjoint.
    /// The inline root shares an inode-table block that remains a valid replay target.
    fn read_layout(
        fs: &impl ExtentReader,
        raw: &RawSuperBlock,
    ) -> Result<(ExtentMapSnapshot, Box<[Range<Ext4Bid>]>)> {
        let sb = fs.super_block();
        if raw.uuid == [0; 16] {
            return Err(errno!(
                EOPNOTSUPP,
                "cannot identify a journal without a volume UUID"
            ));
        }
        if raw.journal_dev != 0 || raw.journal_uuid != [0; 16] || raw.journal_ino != JOURNAL_INO {
            return Err(errno!(
                EOPNOTSUPP,
                "unsupported external or nonstandard journal"
            ));
        }
        let group = fs.read_group(0)?;
        if JOURNAL_INO >= sb.first_ino()
            || JOURNAL_INO > sb.total_inodes()
            || JOURNAL_INO > sb.nr_inodes_per_group()
            || !group.is_inode_allocated(JOURNAL_INO)?
        {
            return Err(errno!(EUCLEAN, "invalid internal journal inode"));
        }
        let desc = group.read_inode_desc((JOURNAL_INO - 1) as u16)?;
        let nr_blocks = Self::validate_journal_inode(sb, &desc)?;
        let (mapping, mut ranges) = desc.snapshot_extent_map(fs, nr_blocks)?;

        ranges.sort_unstable_by_key(|range| range.start);
        if ranges.windows(2).any(|pair| pair[0].end > pair[1].start) {
            return Err(errno!(EUCLEAN, "overlapping internal journal blocks"));
        }
        for range in &ranges {
            Self::check_allocated(fs, range.clone())?;
        }
        Ok((mapping, ranges.into_boxed_slice()))
    }

    /// Validates the internal journal file and returns its length in whole blocks.
    fn validate_journal_inode(sb: &SuperBlock, desc: &InodeDesc) -> Result<u32> {
        // Limit the extent map to one extent per block of a 1 GiB journal in the worst case.
        const MAX_JOURNAL_BLOCKS: usize = (1 << 30) / BLOCK_SIZE;

        let size_bytes = desc.size_bytes();
        if desc.inode_type() != InodeType::File
            || desc.link_count() != 1
            || size_bytes == 0
            || !size_bytes.is_multiple_of(BLOCK_SIZE as u64)
        {
            return Err(errno!(EUCLEAN, "invalid journal file"));
        }
        if !desc.uses_extents() {
            return Err(errno!(EOPNOTSUPP, "journal requires an extent mapping"));
        }
        let nr_blocks = size_bytes / BLOCK_SIZE as u64;
        if nr_blocks > u64::from(sb.total_blocks()) {
            return Err(errno!(EUCLEAN, "journal exceeds volume size"));
        }
        if nr_blocks > MAX_JOURNAL_BLOCKS as u64 {
            return Err(errno!(E2BIG, "journal exceeds mapping budget"));
        }

        Ok(nr_blocks as u32)
    }

    // The extent walk checked addresses and system zones.
    // A valid address can still refer to a free block.
    fn check_allocated(fs: &impl MetadataReader, mut range: Range<Ext4Bid>) -> Result<()> {
        let sb = fs.super_block();
        while !range.is_empty() {
            let idx = (range.start - sb.first_data_block()) / sb.nr_blocks_per_group();
            let group = fs.read_group(idx as usize)?;
            let end = range.end.min(group.last_block() + 1);
            if !group.is_allocated_data_range(range.start..end)? {
                return Err(errno!(EUCLEAN, "journal references an unallocated block"));
            }
            range.start = end;
        }
        Ok(())
    }
}

impl JournalStorage for Ext4JournalStorage {
    fn block_device(&self) -> &dyn AnyBlockDevice {
        self.device.as_ref()
    }

    fn log_blocks(&self) -> u32 {
        self.mapping.nr_blocks()
    }

    fn map_log_block(&self, log_index: u32) -> Result<Bid> {
        self.mapping
            .lookup_block(log_index)
            .map(|log_bid| Bid::new(log_bid.into()))
            .ok_or_else(|| errno!(EUCLEAN, "unmapped internal journal block"))
    }

    fn is_valid_home_block(&self, home_bid: Bid) -> bool {
        // A home block may contain filesystem metadata, including block zero.
        // Only the journal's own blocks are off limits within the volume.
        let Ok(bid) = Ext4Bid::try_from(home_bid.to_raw()) else {
            return false;
        };
        let next = self.reserved.partition_point(|range| range.end <= bid);
        bid < self.nr_volume_blocks
            && self
                .reserved
                .get(next)
                .is_none_or(|range| bid < range.start)
    }
}
