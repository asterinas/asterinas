// SPDX-License-Identifier: MPL-2.0

//! A read-only snapshot of a fully initialized extent file.

#![short_vis_path::add(ext4, inode)]

use super::{
    ExtentReader, ExtentTree,
    node::{Extent, NodeEntries},
};
use crate::fs::fs_impls::ext4::prelude::*;

/// Logical extents that remain available independently of the inode and its caches.
///
/// The file contents can change, but the caller must keep the mapping and
/// ownership of the physical blocks stable for the lifetime of the snapshot.
#[derive(Debug, PartialEq, Eq)]
pub(in ext4) struct ExtentMapSnapshot {
    extents: Box<[Extent]>,
    nr_blocks: u32,
}

impl ExtentMapSnapshot {
    /// Returns the file length in blocks, excluding external extent tree nodes.
    pub(in ext4) fn nr_blocks(&self) -> u32 {
        self.nr_blocks
    }

    /// Returns the physical block for `iblock`, or `None` past the end of the file.
    pub(in ext4) fn lookup_block(&self, iblock: Iblock) -> Option<Ext4Bid> {
        let (prev, _) = Extent::neighbors(&self.extents, iblock);
        prev.filter(|extent| extent.covers(iblock))
            .map(|extent| extent.physical_block(iblock))
    }
}

impl ExtentTree {
    /// Maps the entire file and returns the physical ranges it occupies.
    ///
    /// `nr_blocks` is the file length in filesystem blocks.
    /// Initialized extents must cover exactly `0..nr_blocks` without holes.
    /// The map preserves logical order for reads and writes.
    /// The ranges cover each data extent and each distinct external tree node,
    /// so the caller can check physical overlap and allocation across both.
    pub(in inode) fn snapshot_map(
        &self,
        fs: &impl ExtentReader,
        nr_blocks: u32,
    ) -> Result<(ExtentMapSnapshot, Vec<Range<Ext4Bid>>)> {
        let mut extents = Vec::new();
        let mut tree_blocks = BTreeSet::new();
        let mut ranges = Vec::new();
        let mut next = 0;
        while next < nr_blocks {
            let path = self.lookup_path(fs, next)?;
            tree_blocks.extend(path.levels.iter().filter_map(|level| level.bid));
            let leaf = path.levels.last().unwrap();
            let NodeEntries::Leaf(entries) = &leaf.node.entries else {
                unreachable!()
            };
            for extent in entries {
                if extent.block() != next
                    || extent.is_unwritten()
                    || extent.logical_end() > u64::from(nr_blocks)
                {
                    return Err(errno!(EUCLEAN, "expected a fully initialized extent file"));
                }
                next = extent.logical_end() as Iblock;
                extents.push(*extent);
                ranges.push(extent.start()..extent.start() + u32::from(extent.len()));
            }
            if next != leaf.upper.min(nr_blocks)
                || (leaf.upper != Iblock::MAX && leaf.upper >= nr_blocks)
            {
                return Err(errno!(EUCLEAN, "extents do not cover the file"));
            }
        }
        ranges.extend(tree_blocks.into_iter().map(|bid| bid..bid + 1));
        let mapping = ExtentMapSnapshot {
            extents: extents.into_boxed_slice(),
            nr_blocks,
        };
        Ok((mapping, ranges))
    }
}
