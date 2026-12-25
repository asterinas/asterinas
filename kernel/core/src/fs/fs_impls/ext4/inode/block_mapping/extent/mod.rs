// SPDX-License-Identifier: MPL-2.0

//! Per-inode EXT4 extent mapping.

#![short_vis_path::add(ext4, inode)]

use self::{
    node::{Extent, ExtentNode},
    path::ExtentMappingRange,
};
use super::{AllocationMode, MappingChange, RawBlockPtrs};
use crate::fs::fs_impls::ext4::{fs::Ext4, inode::RAW_BLOCK_PTRS_LEN, prelude::*};

mod mutation;
mod node;
mod path;
mod reader;
mod readonly;
mod status;
pub(super) use mutation::PendingExtentUpdate;
pub(super) use path::ExtentRangeCursor;
pub(in ext4) use reader::{ExtentReader, OnDemandExtentReader};
pub(in ext4) use readonly::ExtentMapSnapshot;

// An insertion can edit every external node, split each once, and move
// the inline root to one new block. Each new block (including the data
// run) can charge a different bitmap and group descriptor.
const DEPTH: usize = node::MAX_EXTENT_DEPTH as usize;
pub(super) const INSERT_CREDITS: usize = DEPTH + 3 * (DEPTH + 1) + 2;
pub(super) const CONVERSION_CREDITS: usize = INSERT_CREDITS - 2;

/// An inode's EXT4 extent mapping and sector accounting.
///
/// The root occupies the inode's 60-byte block pointer area. A depth-zero
/// root contains extents directly. Deeper roots hold indexes to child nodes.
/// Roots and external indexes can address up to five external levels:
///
/// ```text
/// Root in inode
/// +------------------+     depth = 0
/// | header | extents |--------------------------> data blocks
/// +------------------+
///
/// +------------------+     depth >= 1    indexes / leaf blocks
/// | header | indexes |--------------> +------------------+
/// +------------------+                | header | extents |--> data blocks
///                                     +------------------+
/// ```
///
/// Logical ranges use exclusive ends no greater than `Iblock::MAX`;
/// that value is an endpoint, not a mapped logical block.
/// Extents are ordered and do not overlap logically. Referenced physical
/// ranges must lie in data space, outside filesystem system metadata.
/// New data blocks are zeroed or kept unwritten until initialized.
/// Accounts for data and tree blocks in 512-byte sectors.
///
/// Failed preparation preserves the old mapping. Failed cleanup after a
/// mapping change may leave blocks allocated.
///
/// On a journaled mount, external nodes and the inode-resident root commit
/// together. Otherwise external nodes must reach disk before the root is
/// staged in the inode table.
/// Written/unwritten extents and 32-bit physical addresses are supported.
///
/// Reference: <https://docs.kernel.org/filesystems/ext4/ifork.html#extent-tree>
#[derive(Debug)]
pub(in inode) struct ExtentTree {
    raw_block_ptrs: Dirty<RawBlockPtrs>,
    allocation_goal: Option<Ext4Bid>,
    /// Physical block number to node depth for pending unjournaled writes.
    /// Depth zero identifies leaves, which must reach disk before their parents.
    dirty_nodes: BTreeMap<Ext4Bid, u16>,
    lookup_cache: Mutex<status::LookupCache>,
}

impl ExtentTree {
    /// Creates an extent mapping from an inode-resident root and sector count.
    ///
    /// This validates the inline root. External nodes are loaded and validated
    /// when an operation traverses or rewrites the tree.
    pub(in inode) fn new(raw_block_ptrs: RawBlockPtrs) -> Result<Self> {
        Self::validate_root(&raw_block_ptrs.block_ptrs)?;
        Ok(Self {
            raw_block_ptrs: Dirty::new(raw_block_ptrs),
            allocation_goal: None,
            dirty_nodes: BTreeMap::new(),
            lookup_cache: Mutex::new(status::LookupCache::default()),
        })
    }

    /// Looks up the physical block that can be read directly.
    ///
    /// Returns `None` for holes and unwritten extents, which read as zeros.
    pub(super) fn lookup_readable_block(
        &self,
        fs: &Ext4,
        iblock: Iblock,
    ) -> Result<Option<Ext4Bid>> {
        Ok(self
            .find(fs, iblock)?
            .filter(|extent| !extent.is_unwritten())
            .map(|extent| extent.physical_block(iblock)))
    }

    /// Returns the extent root and sector count to store in the raw inode.
    pub(super) fn raw_block_ptrs(&self) -> RawBlockPtrs {
        *self.raw_block_ptrs
    }

    /// Returns whether the inode-resident root or sector count needs writeback.
    pub(super) fn is_inode_dirty(&self) -> bool {
        self.raw_block_ptrs.is_dirty()
    }

    /// Returns whether the root or external extent nodes need writeback.
    pub(super) fn has_dirty_metadata(&self) -> bool {
        self.is_inode_dirty() || !self.dirty_nodes.is_empty()
    }

    /// Writes dirty external nodes from leaves towards the root.
    ///
    /// Mapping edits are excluded until each submitted batch has completed.
    /// Keep failed batches and their parents pending for the next sync.
    pub(super) fn sync_metadata(&mut self, fs: &Ext4) -> Result<()> {
        let mut pending: Vec<_> = self
            .dirty_nodes
            .iter()
            .map(|(&bid, &depth)| (depth, bid))
            .collect();
        pending.sort_unstable();
        for level in pending.chunk_by(|a, b| a.0 == b.0) {
            for batch in level.chunks(32) {
                fs.write_metadata_pages(batch.iter().map(|&(_, bid)| bid))?;
                for &(_, bid) in batch {
                    self.dirty_nodes.remove(&bid);
                }
            }
        }
        Ok(())
    }

    /// Clears only the dirty flag for the inode-resident root and sector count.
    ///
    /// External extent nodes are unaffected; `sync_metadata` writes them back
    /// and clears their dirty flags on successful completion.
    pub(super) fn clear_inode_dirty(&mut self) {
        self.raw_block_ptrs.clear_dirty();
    }
}

const SECTORS_PER_BLOCK: u32 = (BLOCK_SIZE / SECTOR_SIZE) as u32;

pub(in inode) const fn empty_extent_root() -> [u32; RAW_BLOCK_PTRS_LEN] {
    let magic = node::EXTENT_MAGIC.to_ne_bytes();
    let max = (node::INLINE_NODE_CAPACITY as u16).to_ne_bytes();
    let mut root = [0u32; RAW_BLOCK_PTRS_LEN];
    root[0] = u32::from_ne_bytes([magic[0], magic[1], 0, 0]);
    root[1] = u32::from_ne_bytes([max[0], max[1], 0, 0]);
    root
}

impl ExtentTree {
    /// Validates the inode-resident root's format and entry ordering.
    ///
    /// External nodes and filesystem-relative addresses are checked on lookup.
    pub(in inode) fn validate_root(root: &[u32; RAW_BLOCK_PTRS_LEN]) -> Result<()> {
        ExtentNode::parse(root.as_bytes())?;
        Ok(())
    }

    fn find(&self, fs: &Ext4, iblock: Iblock) -> Result<Option<Extent>> {
        match self.lookup_mapping_range(fs, iblock, Iblock::MAX)? {
            ExtentMappingRange::Mapped { extent, .. } => Ok(Some(extent)),
            ExtentMappingRange::Hole(_) => Ok(None),
        }
    }
}

#[cfg(ktest)]
mod tests;
