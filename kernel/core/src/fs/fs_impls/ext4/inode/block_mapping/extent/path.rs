// SPDX-License-Identifier: MPL-2.0

#![short_vis_path::add(inode, block_mapping)]

use super::{
    ExtentReader, ExtentTree,
    node::{Extent, ExtentNode, NodeEntries, VerifiedExtentNodeView},
};
use crate::fs::fs_impls::ext4::{fs::Ext4, metadata::MetadataReader, prelude::*};

/// One operation's path, retained under the owning mapping lock.
#[derive(Debug)]
pub(super) struct ExtentPath {
    pub(super) levels: Vec<PathLevel>,
}

/// A selected node and child slot, with the exclusive parent-imposed upper bound.
/// A missing block ID identifies the inode-resident root.
#[derive(Debug)]
pub(super) struct PathLevel {
    pub(super) bid: Option<Ext4Bid>,
    pub(super) node: ExtentNode,
    pub(super) slot: usize,
    pub(super) upper: Iblock,
}

/// A mapped logical interval or a proven hole, clipped to the query bounds.
/// Mapped intervals include both initialized and unwritten extents.
#[derive(Clone, Debug)]
pub(in inode) enum ExtentMappingRange {
    Mapped {
        logical: Range<Iblock>,
        extent: Extent,
    },
    Hole(Range<Iblock>),
}

impl ExtentTree {
    pub(in block_mapping) fn next_io_range(
        &self,
        range: &mut Range<Iblock>,
        cursor: &mut ExtentRangeCursor,
    ) -> Result<crate::fs::ext4::inode::io_range::IoRange> {
        use crate::fs::ext4::inode::io_range::{Backing, IoRange};
        let start = range.start;
        match cursor.next_range(self, range.clone())? {
            ExtentMappingRange::Mapped { logical, extent } => {
                range.start = logical.end;
                let bid = extent.physical_block(start);
                Ok(IoRange {
                    logical,
                    backing: if extent.is_unwritten() {
                        Backing::Unwritten {
                            physical_start: bid,
                        }
                    } else {
                        Backing::Written {
                            physical_start: bid,
                        }
                    },
                })
            }
            ExtentMappingRange::Hole(hole) => {
                range.start = hole.end;
                Ok(IoRange {
                    logical: hole,
                    backing: Backing::Hole,
                })
            }
        }
    }

    /// Returns the path to the leaf where `iblock` belongs, even for a hole.
    pub(super) fn lookup_path(&self, fs: &impl ExtentReader, iblock: Iblock) -> Result<ExtentPath> {
        let mut levels = Vec::new();
        let mut node = self.root_node(fs)?;
        let mut bid = None;
        let mut lower = 0;
        let mut upper = Iblock::MAX;
        loop {
            node.validate_bounds(u64::from(lower), u64::from(upper), bid.is_none())?;
            let NodeEntries::Index(entries) = &node.entries else {
                // Only index nodes have a selected child slot.
                levels.push(PathLevel {
                    bid,
                    node,
                    slot: 0,
                    upper,
                });
                return Ok(ExtentPath { levels });
            };
            let slot = entries
                .partition_point(|e| e.block() <= iblock)
                .saturating_sub(1);
            let child_bid = entries[slot].leaf();
            lower = entries[slot].block();
            let child_upper = entries.get(slot + 1).map_or(upper, |e| e.block());
            let child_depth = node.depth - 1;
            levels.push(PathLevel {
                bid,
                node,
                slot,
                upper,
            });
            node = ExtentNode::load(fs, child_bid, child_depth)?;
            bid = Some(child_bid);
            upper = child_upper;
        }
    }

    pub(super) fn lookup_mapping_range(
        &self,
        fs: &Ext4,
        iblock: Iblock,
        end: Iblock,
    ) -> Result<ExtentMappingRange> {
        self.lookup_range(fs, iblock..end, &mut None)
    }

    pub(super) fn root_node(&self, fs: &impl MetadataReader) -> Result<ExtentNode> {
        let node = ExtentNode::parse(self.raw_block_ptrs.block_ptrs.as_bytes())?;
        node.validate_addresses(fs)?;
        Ok(node)
    }

    fn lookup_range(
        &self,
        fs: &Ext4,
        range: Range<Iblock>,
        cursor: &mut Option<ExtentChildRef>,
    ) -> Result<ExtentMappingRange> {
        if range.is_empty() {
            return Err(errno!(EINVAL, "invalid extent query range"));
        }
        if cursor.is_none()
            && let Some(hit) = self.lookup_cache.lock().lookup(range.start, range.end)
        {
            return Ok(hit);
        }
        let mapping = self.lookup_range_in_tree(fs, range, cursor)?;
        self.lookup_cache.lock().record(mapping.clone());
        Ok(mapping)
    }

    /// Walks the tree to find the mapping or hole at `range.start`, clipped
    /// to `range.end`. A cursor can reuse a leaf while the mapping is stable.
    fn lookup_range_in_tree(
        &self,
        fs: &Ext4,
        range: Range<Iblock>,
        cursor: &mut Option<ExtentChildRef>,
    ) -> Result<ExtentMappingRange> {
        let mut child =
            if let Some(leaf) = cursor.as_ref().filter(|l| l.bounds.contains(&range.start)) {
                leaf.clone()
            } else {
                let root = self.root_node(fs)?;
                root.validate_bounds(0, u64::from(Iblock::MAX), true)?;
                match root.entries {
                    NodeEntries::Leaf(entries) => {
                        let (prev, next) = Extent::neighbors(&entries, range.start);
                        return Ok(ExtentMappingRange::from_leaf(range, prev, next));
                    }
                    NodeEntries::Index(entries) => {
                        let slot = entries
                            .partition_point(|e| e.block() <= range.start)
                            .saturating_sub(1);
                        let end = entries.get(slot + 1).map_or(Iblock::MAX, |e| e.block());
                        ExtentChildRef {
                            bid: entries[slot].leaf(),
                            depth: root.depth - 1,
                            bounds: entries[slot].block()..end,
                        }
                    }
                }
            };

        loop {
            let page = fs.lock_metadata_page(child.bid)?;
            let view =
                VerifiedExtentNodeView::from_locked_page(fs, &page, child.depth, &child.bounds)?;
            let next = view.upper_bound(range.start)?;
            if child.depth == 0 {
                let stop = view.key_or_end(next, child.bounds.end)?;
                let prev = next.checked_sub(1).map(|i| view.extent(i)).transpose()?;
                // Keep the old cursor usable if loading a sibling failed.
                *cursor = Some(child);
                return Ok(ExtentMappingRange::from_leaf(range, prev, Some(stop)));
            }
            let slot = next.saturating_sub(1);
            let index = view.index(slot)?;
            let end = view.key_or_end(slot + 1, child.bounds.end)?;
            child = ExtentChildRef {
                bid: index.leaf(),
                depth: child.depth - 1,
                bounds: index.block()..end,
            };
        }
    }
}

/// Forward traversal of extent mappings under a stable mapping read guard.
/// Keeps the filesystem alive while loading and validating extent nodes.
#[derive(Debug)]
pub(in inode) struct ExtentRangeCursor {
    fs: Arc<Ext4>,
    leaf: Option<ExtentChildRef>,
}

impl ExtentRangeCursor {
    pub(in block_mapping) fn new(fs: Arc<Ext4>) -> Self {
        Self { fs, leaf: None }
    }

    /// Returns the mapped or hole interval beginning at the requested start.
    fn next_range(
        &mut self,
        tree: &ExtentTree,
        range: Range<Iblock>,
    ) -> Result<ExtentMappingRange> {
        tree.lookup_range(&self.fs, range, &mut self.leaf)
    }
}

impl ExtentMappingRange {
    pub(super) fn bounds(&self) -> &Range<Iblock> {
        match self {
            Self::Mapped { logical, .. } => logical,
            Self::Hole(range) => range,
        }
    }

    pub(super) fn clip(mut self, start: Iblock, end: Iblock) -> Self {
        let range = match &mut self {
            Self::Mapped { logical, .. } => logical,
            Self::Hole(range) => range,
        };
        range.start = start.max(range.start);
        range.end = end.min(range.end);
        self
    }

    fn from_leaf(range: Range<Iblock>, prev: Option<Extent>, next: Option<Iblock>) -> Self {
        if let Some(extent) = prev.filter(|e| e.covers(range.start)) {
            return Self::Mapped {
                logical: range.start..range.end.min(extent.logical_end() as Iblock),
                extent,
            };
        }
        Self::Hole(range.start..range.end.min(next.unwrap_or(Iblock::MAX)))
    }
}

/// A child block and the constraints imposed by its parent.
#[derive(Clone, Debug)]
struct ExtentChildRef {
    bid: Ext4Bid,
    depth: u16,
    bounds: Range<Iblock>,
}

#[cfg(ktest)]
mod tests {
    use ostd::prelude::ktest;

    use super::{
        super::{RawBlockPtrs, node::ExtentIdx},
        *,
    };
    use crate::fs::ext4::{fs::MountFlavor, test_utils::ExtFixtureBuilder};

    #[ktest]
    fn extent_cursor_reuses_leaf_and_retries_siblings() {
        let f = ExtFixtureBuilder::new(1, 2048)
            .with_mount_flavor(MountFlavor::Ext4)
            .build()
            .unwrap();
        for (bid, extents) in [
            (40, vec![Extent::new(0, 1, 50), Extent::new(2, 1, 51)]),
            (42, vec![Extent::new(100, 1, 52)]),
            (44, vec![Extent::new(200, 1, 53)]),
        ] {
            let node = ExtentNode {
                depth: 0,
                capacity: 340,
                entries: NodeEntries::Leaf(extents),
            };
            let mut bytes = [0u8; BLOCK_SIZE];
            node.write_into(&mut bytes);
            f.disk
                .segment()
                .write_bytes(Bid::new(bid).to_offset(), &bytes)
                .unwrap();
        }
        let root = ExtentNode {
            depth: 1,
            capacity: 4,
            entries: NodeEntries::Index(vec![
                ExtentIdx::new(0, 40),
                ExtentIdx::new(100, 42),
                ExtentIdx::new(200, 44),
            ]),
        };
        let mut raw = [0u32; 15];
        root.write_into(raw.as_mut_bytes());
        let tree = ExtentTree::new(RawBlockPtrs::new(48, raw)).unwrap();
        let mut cursor = ExtentRangeCursor::new(f.fs.clone());
        cursor.next_range(&tree, 0..102).unwrap();
        assert!(
            matches!(cursor.next_range(&tree, 1..102).unwrap(),ExtentMappingRange::Hole(r) if r == (1..2))
        );
        cursor.next_range(&tree, 2..102).unwrap();
        assert!(
            matches!(cursor.next_range(&tree, 3..102).unwrap(),ExtentMappingRange::Hole(r) if r == (3..100))
        );
        // A cached sibling must not leave an established cursor on the old leaf.
        tree.lookup_mapping_range(&f.fs, 100, 102).unwrap();
        cursor.next_range(&tree, 100..102).unwrap();
        assert_eq!(
            cursor.leaf.as_ref().map(|leaf| leaf.bounds.start),
            Some(100)
        );
        assert_eq!(f.disk.block_reads(40), 1);
        assert_eq!(f.disk.block_reads(42), 1);
        // A miss after the cached sibling advances from that sibling. Failed
        // child I/O must leave the old path usable for a successful retry.
        assert!(matches!(cursor.next_range(&tree, 101..202).unwrap(),
            ExtentMappingRange::Hole(r) if r == (101..200)));
        f.disk.fail_read_block(Some(44));
        assert!(cursor.next_range(&tree, 200..202).is_err());
        assert_eq!(
            cursor.leaf.as_ref().map(|leaf| leaf.bounds.start),
            Some(100)
        );
        assert_eq!(f.disk.block_reads(40), 1);
        assert_eq!(f.disk.block_reads(42), 1);
        f.disk.fail_read_block(None);
        assert!(matches!(cursor.next_range(&tree, 200..202).unwrap(),
            ExtentMappingRange::Mapped { logical, extent }
                if logical == (200..201) && extent.physical_block(200) == 53));
        assert_eq!(
            cursor.leaf.as_ref().map(|leaf| leaf.bounds.start),
            Some(200)
        );
        assert_eq!(f.disk.block_reads(40), 1);
        assert_eq!(f.disk.block_reads(42), 1);
        assert_eq!(f.disk.block_reads(44), 2);
        // Separate data-I/O calls must retain proven mapped and hole facts,
        // even after the underlying clean node has been evicted.
        drop(cursor);
        f.evict_metadata(40);
        let mut range = 0..3;
        let mut cursor = ExtentRangeCursor::new(f.fs.clone());
        tree.next_io_range(&mut range, &mut cursor).unwrap();
        tree.next_io_range(&mut range, &mut cursor).unwrap();
        f.evict_metadata(40);
        f.disk.fail_read_block(Some(40));
        for (start, stop) in [(0, 1), (1, 2)] {
            let mut range = start..stop;
            tree.next_io_range(&mut range, &mut ExtentRangeCursor::new(f.fs.clone()))
                .unwrap();
            assert_eq!(range.start, stop);
        }
        // Cache-only calls retain no stale path. On a later miss, seek directly
        // to the requested leaf rather than loading the unreadable first leaf.
        let mut cursor = ExtentRangeCursor::new(f.fs.clone());
        cursor.next_range(&tree, 0..1).unwrap();
        assert!(cursor.leaf.is_none());
        assert!(matches!(cursor.next_range(&tree, 201..202).unwrap(),
            ExtentMappingRange::Hole(r) if r == (201..202)));
        assert_eq!(
            cursor.leaf.as_ref().map(|leaf| leaf.bounds.start),
            Some(200)
        );
        assert!(cursor.next_range(&tree, 202..202).is_err());
        assert!(
            cursor
                .next_range(
                    &tree,
                    Range {
                        start: 203,
                        end: 202
                    }
                )
                .is_err()
        );
    }
}
