// SPDX-License-Identifier: MPL-2.0

#![short_vis_path::add(block_mapping)]

use ostd::mm::io::util::HasVmReaderWriter;

use super::{
    super::{TruncateBudget, TruncateProgress},
    AllocationMode, ExtentTree, MappingChange, RawBlockPtrs, SECTORS_PER_BLOCK,
    node::{
        EXTERNAL_NODE_CAPACITY, Extent, ExtentIdx, ExtentNode, INLINE_NODE_CAPACITY,
        MAX_EXTENT_DEPTH, MAX_INITIALIZED_EXTENT_LEN, MAX_UNWRITTEN_EXTENT_LEN, NodeEntries,
    },
    path::{ExtentMappingRange, ExtentPath},
};
use crate::{
    fs::fs_impls::ext4::{fs::Ext4, journal::MetadataUpdate, prelude::*, utils},
    vm::page_cache::{CachePage, CachePageExt},
};

impl ExtentTree {
    pub(in block_mapping) fn allocate_range(
        &mut self,
        update: &mut MetadataUpdate<'_>,
        start: usize,
        end: usize,
        mode: AllocationMode,
    ) -> Result<MappingChange> {
        if end as u128 > u128::from(Iblock::MAX) || start > end {
            return Err(errno!(EINVAL, "invalid logical allocation range"));
        }
        let mut change = MappingChange::Unchanged;
        let mut current = start as Iblock;
        while current < end as Iblock {
            let (next, effect) = self.allocate_run(update, current, end as Iblock, mode)?;
            if effect == MappingChange::Changed {
                change = effect;
            }
            current = next;
        }
        Ok(change)
    }

    /// Prepares at most one insertion or unwritten conversion. A short physical
    /// allocation ends the run even if the logical hole continues.
    pub(in block_mapping) fn allocate_run(
        &mut self,
        update: &mut MetadataUpdate<'_>,
        current: Iblock,
        end: Iblock,
        mode: AllocationMode,
    ) -> Result<(Iblock, MappingChange)> {
        let fs = update.fs;
        let unwritten = mode == AllocationMode::Unwritten;
        if self.lookup_cache.lock().covers_initialized(current..end) {
            return Ok((end, MappingChange::Unchanged));
        }
        match self.lookup_mapping_range(fs, current, end)? {
            ExtentMappingRange::Mapped { logical, extent } => {
                if !unwritten && extent.is_unwritten() {
                    let bid = extent.physical_block(current);
                    zero_new_blocks(fs, &(bid..bid + (logical.end - current)))?;
                    self.mark_written(update, current as usize, logical.end as usize)?;
                    return Ok((logical.end, MappingChange::Changed));
                }
                Ok((logical.end, MappingChange::Unchanged))
            }
            ExtentMappingRange::Hole(hole) => {
                let mut path = self.lookup_path(fs, current)?;
                let NodeEntries::Leaf(entries) = &path.levels.last().unwrap().node.entries else {
                    unreachable!()
                };
                let predecessor =
                    entries.partition_point(|extent| extent.logical_end() <= u64::from(current));
                let goal = predecessor
                    .checked_sub(1)
                    .map(|slot| entries[slot].start() + u32::from(entries[slot].len()))
                    .unwrap_or_else(|| {
                        *self
                            .allocation_goal
                            .get_or_insert_with(|| fs.extent_allocation_goal())
                    });
                let mut pending = PendingExtentUpdate::new(
                    update,
                    path.levels[0].node.clone(),
                    self.raw_block_ptrs.sector_count,
                );
                let max_len = if unwritten {
                    MAX_UNWRITTEN_EXTENT_LEN
                } else {
                    MAX_INITIALIZED_EXTENT_LEN
                };
                let data =
                    pending.allocate((hole.end - current).min(u32::from(max_len)), Some(goal))?;
                if !unwritten {
                    zero_new_blocks(fs, &data)?;
                }
                let extent = Extent::new(current, (data.end - data.start) as u16, data.start)
                    .with_unwritten(unwritten);

                let NodeEntries::Leaf(entries) = &mut path.levels.last_mut().unwrap().node.entries
                else {
                    unreachable!()
                };
                let at = entries.partition_point(|e| e.block() < extent.block());
                entries.insert(at, extent);
                merge_adjacent_extents(entries);
                Self::finish_leaf_update(path, &mut pending)?;
                let update_end = current
                    .checked_add(u32::from(extent.len()))
                    .ok_or_else(|| errno!(EINVAL, "extent logical range overflow"))?;
                pending.invalidated_range = current..update_end;
                pending.account(self.raw_block_ptrs.sector_count)?;
                self.accept_update(pending)?;
                Ok((update_end, MappingChange::Changed))
            }
        }
    }

    /// Publishes only initialized intervals after their data I/O has completed.
    pub(in block_mapping) fn mark_written(
        &mut self,
        update: &mut MetadataUpdate<'_>,
        start: usize,
        end: usize,
    ) -> Result<()> {
        let fs = update.fs;
        if start > end || end as u128 > u128::from(Iblock::MAX) {
            return Err(errno!(EINVAL, "invalid logical conversion range"));
        }
        let mut current = start as u64;
        while current < end as u64 {
            let mut path = self.lookup_path(fs, current as Iblock)?;

            let NodeEntries::Leaf(entries) = &mut path.levels.last_mut().unwrap().node.entries
            else {
                unreachable!()
            };
            let Some(at) = entries.iter().position(|e| e.covers(current as Iblock)) else {
                return Err(errno!(EIO, "unmapped range during unwritten conversion"));
            };
            let extent = entries[at];
            let stop = extent.logical_end().min(end as u64);
            if extent.is_unwritten() {
                let mut replacement = Vec::new();
                if u64::from(extent.block()) < current {
                    replacement.push(extent.slice(extent.block(), current));
                }
                replacement.push(extent.slice(current as Iblock, stop).with_unwritten(false));
                if stop < extent.logical_end() {
                    replacement.push(extent.slice(stop as Iblock, extent.logical_end()));
                }
                entries.splice(at..at + 1, replacement);
                merge_adjacent_extents(entries);
                let mut pending = PendingExtentUpdate::new(
                    update,
                    path.levels[0].node.clone(),
                    self.raw_block_ptrs.sector_count,
                );
                Self::finish_leaf_update(path, &mut pending)?;
                pending.invalidated_range = current as Iblock..stop as Iblock;
                pending.account(self.raw_block_ptrs.sector_count)?;
                self.accept_update(pending)?;
            }
            current = stop;
        }
        Ok(())
    }

    /// Removes only the suffix subtrees intersecting the new end.
    /// Preparation errors leave the mapping unchanged; release errors after
    /// acceptance leave the new mapping dirty and may leave blocks allocated.
    pub(in block_mapping) fn truncate_to_byte_len(
        &mut self,
        update: &mut MetadataUpdate<'_>,
        new_size: usize,
    ) -> Result<()> {
        let mut budget = TruncateBudget::new(update, InodeType::File);
        let pending = self.prepare_truncate(update, new_size, &mut budget)?;
        if budget.progress == TruncateProgress::More {
            return Err(errno!(
                E2BIG,
                "mapping cleanup requires another transaction"
            ));
        }
        self.commit_truncate(pending, InodeType::File)
    }

    /// Builds and validates a candidate without changing mappings or freeing blocks.
    pub(in block_mapping) fn prepare_truncate<'a, 'fs>(
        &self,
        update: &'a mut MetadataUpdate<'fs>,
        new_size: usize,
        budget: &mut TruncateBudget,
    ) -> Result<Option<PendingExtentUpdate<'a, 'fs>>> {
        let fs = update.fs;
        let keep = new_size.div_ceil(BLOCK_SIZE) as u64;
        if keep >= u64::from(Iblock::MAX) {
            return Ok(None);
        }
        let root = self.root_node(fs)?;
        root.validate_bounds(0, u64::from(Iblock::MAX), true)?;
        let mut pending =
            PendingExtentUpdate::new(update, root.clone(), self.raw_block_ptrs.sector_count);
        pending.invalidated_range = keep as Iblock..Iblock::MAX;
        let result = Self::prune_node(
            &root,
            0..u64::from(Iblock::MAX),
            true,
            keep,
            &mut pending,
            budget,
        )?;
        if budget.progress == TruncateProgress::More && pending.blocks_to_free.is_empty() {
            return Err(errno!(E2BIG, "insufficient credits for one extent path"));
        }
        pending.root = match result {
            PruneResult::Unchanged => return Ok(None),
            PruneResult::Removed => ExtentNode {
                depth: 0,
                capacity: INLINE_NODE_CAPACITY,
                entries: NodeEntries::Leaf(Vec::new()),
            },
            PruneResult::Replaced(root) => root,
        };
        while let NodeEntries::Index(entries) = &pending.root.entries {
            // Collapsing the root is optional. It can retire an additional
            // node from a subtree that was untouched by pruning.
            if entries.len() != 1 || budget.remaining < TruncateBudget::NODE_CREDITS {
                break;
            }
            let bid = entries[0].leaf();
            let child = match pending.nodes.get(&bid) {
                Some(node) => node.clone(),
                None => ExtentNode::load(fs, bid, pending.root.depth - 1)?,
            };
            if child.len() > INLINE_NODE_CAPACITY {
                break;
            }
            pending.root = child;
            pending.root.capacity = INLINE_NODE_CAPACITY;
            budget.take_node();
            pending.retire_node(bid);
        }
        pending.account(self.raw_block_ptrs.sector_count)?;
        pending.validate_and_reserve_node_pages()?;
        Ok(Some(pending))
    }

    /// Publishes a prepared truncation. A failure to free retired blocks
    /// after publication leaves the shorter mapping in effect.
    pub(in block_mapping) fn commit_truncate(
        &mut self,
        pending: Option<PendingExtentUpdate<'_, '_>>,
        type_: InodeType,
    ) -> Result<()> {
        let Some(pending) = pending else {
            return Ok(());
        };
        if type_ == InodeType::Dir && pending.update.is_journaled() {
            // Directory data is metadata too. Node revokes are deduplicated.
            for range in &pending.blocks_to_free {
                for bid in range.clone() {
                    pending.update.retire_metadata_block(bid)?;
                }
            }
        }
        self.accept_validated_update(pending)
    }

    /// Stages changed nodes, propagating only new indexes or changed first keys.
    fn finish_leaf_update(
        mut path: ExtentPath,
        pending: &mut PendingExtentUpdate<'_, '_>,
    ) -> Result<()> {
        while let Some(level) = path.levels.pop() {
            let mut node = level.node;
            if let Some(bid) = level.bid {
                let mut carry = None;
                if node.len() > node.capacity {
                    let right_bid = pending.alloc_node_block()?;
                    let middle = node.len() / 2;
                    let right_entries = match &mut node.entries {
                        NodeEntries::Leaf(e) => NodeEntries::Leaf(e.split_off(middle)),
                        NodeEntries::Index(e) => NodeEntries::Index(e.split_off(middle)),
                    };
                    let right = ExtentNode {
                        depth: node.depth,
                        capacity: EXTERNAL_NODE_CAPACITY,
                        entries: right_entries,
                    };
                    debug_assert!(node.len() <= node.capacity);
                    debug_assert!(right.len() <= right.capacity);
                    carry = Some(ExtentIdx::new(right.first_key().unwrap(), right_bid));
                    pending.nodes.insert(right_bid, right);
                }
                let key = node.first_key().unwrap();
                pending.nodes.insert(bid, node);
                let parent = path.levels.last_mut().unwrap();
                let NodeEntries::Index(entries) = &mut parent.node.entries else {
                    unreachable!()
                };
                let key_changed = entries[parent.slot].block() != key;
                if !key_changed && carry.is_none() {
                    break;
                }
                if key_changed {
                    entries[parent.slot] = ExtentIdx::new(key, bid);
                }
                if let Some(index) = carry {
                    entries.insert(parent.slot + 1, index);
                }
            } else {
                if node.len() > node.capacity {
                    if node.depth == MAX_EXTENT_DEPTH {
                        return Err(errno!(EFBIG, "extent tree depth limit reached"));
                    }
                    let bid = pending.alloc_node_block()?;
                    let key = node.first_key().unwrap();
                    node.capacity = EXTERNAL_NODE_CAPACITY;
                    let depth = node.depth + 1;
                    pending.nodes.insert(bid, node);
                    node = ExtentNode {
                        depth,
                        capacity: INLINE_NODE_CAPACITY,
                        entries: NodeEntries::Index(vec![ExtentIdx::new(key, bid)]),
                    };
                }
                pending.root = node;
                break;
            }
        }
        Ok(())
    }

    fn prune_node(
        node: &ExtentNode,
        bounds: Range<u64>,
        root: bool,
        keep: u64,
        pending: &mut PendingExtentUpdate<'_, '_>,
        budget: &mut TruncateBudget,
    ) -> Result<PruneResult> {
        node.validate_bounds(bounds.start, bounds.end, root)?;
        // No candidate is needed for an unchanged node or a fully retired one.
        let entries = match &node.entries {
            NodeEntries::Leaf(entries) => {
                // Choose a suffix from the right. Keep all unprocessed extents
                // reachable from the root, including any partially removed run.
                let mut boundary = keep;
                for &e in entries.iter().rev().take_while(|e| e.logical_end() > keep) {
                    let start = e.physical_block(keep.max(u64::from(e.block())) as Iblock);
                    let end = e.start() + u32::from(e.len());
                    let cut = budget.take_data(pending.update.fs, start..end);
                    if cut > start {
                        boundary = u64::from(e.block()) + u64::from(cut - e.start());
                        break;
                    }
                }
                let keep = boundary;
                let first_removed = entries.partition_point(|e| e.logical_end() <= keep);
                if first_removed == entries.len() {
                    return Ok(PruneResult::Unchanged);
                }
                let boundary_kept = u64::from(entries[first_removed].block()) < keep;
                let mut kept = Vec::with_capacity(first_removed + usize::from(boundary_kept));
                kept.extend_from_slice(&entries[..first_removed]);
                for &e in &entries[first_removed..] {
                    let len = keep
                        .saturating_sub(u64::from(e.block()))
                        .min(u64::from(e.len())) as u16;
                    if len != 0 {
                        kept.push(e.slice(e.block(), u64::from(e.block()) + u64::from(len)));
                    }
                    pending
                        .blocks_to_free
                        .push(e.start() + u32::from(len)..e.start() + u32::from(e.len()));
                }
                NodeEntries::Leaf(kept)
            }
            NodeEntries::Index(entries) => {
                // Only the child spanning the boundary and its right siblings
                // can change. Retained subtrees are never loaded.
                let fs = pending.update.fs;
                let first = entries
                    .partition_point(|e| u64::from(e.block()) <= keep)
                    .saturating_sub(1);
                let mut nr_kept = entries.len();
                let mut changed = false;
                'siblings: for indexes in entries[first..].rchunks(READ_BATCH_NODES) {
                    let mut batch = IoBatch::with_capacity(indexes.len());
                    utils::submit_and_wait(&mut batch, |batch| {
                        for index in indexes {
                            fs.metadata_cache
                                .read_page_async(index.leaf() as usize, batch)?;
                        }
                        Ok(())
                    })?;
                    for &e in indexes.iter().rev() {
                        if !budget.take_node() {
                            break 'siblings;
                        }
                        let child = ExtentNode::load(fs, e.leaf(), node.depth - 1)?;
                        let end = entries
                            .get(nr_kept)
                            .map_or(bounds.end, |e| u64::from(e.block()));
                        let result = Self::prune_node(
                            &child,
                            u64::from(e.block())..end,
                            false,
                            keep,
                            pending,
                            budget,
                        )?;
                        match result {
                            PruneResult::Unchanged => break 'siblings,
                            PruneResult::Removed => {
                                nr_kept -= 1;
                                changed = true;
                                pending.retire_node(e.leaf());
                            }
                            PruneResult::Replaced(child) => {
                                // A retained child keeps its first key. All
                                // earlier siblings belong to the retained prefix.
                                pending.nodes.insert(e.leaf(), child);
                                changed = true;
                                break 'siblings;
                            }
                        }
                    }
                }
                if !changed {
                    return Ok(PruneResult::Unchanged);
                }
                NodeEntries::Index(entries[..nr_kept].to_vec())
            }
        };
        let empty = match &entries {
            NodeEntries::Leaf(entries) => entries.is_empty(),
            NodeEntries::Index(entries) => entries.is_empty(),
        };
        Ok(if empty {
            PruneResult::Removed
        } else {
            PruneResult::Replaced(ExtentNode {
                depth: node.depth,
                capacity: node.capacity,
                entries,
            })
        })
    }

    fn accept_update(&mut self, mut pending: PendingExtentUpdate<'_, '_>) -> Result<()> {
        pending.validate_and_reserve_node_pages()?;
        self.accept_validated_update(pending)
    }

    fn accept_validated_update(&mut self, mut pending: PendingExtentUpdate<'_, '_>) -> Result<()> {
        for bid in &pending.removed_node_bids {
            pending.update.retire_metadata_block(*bid)?;
        }
        // Splits and merges preserve mappings outside the logical edit span.
        self.lookup_cache
            .lock()
            .invalidate(pending.invalidated_range.clone());
        for bid in &pending.removed_node_bids {
            self.dirty_nodes.remove(bid);
        }
        for reserved in pending.reserved_pages.drain(..) {
            let page = reserved.page.lock();
            let bid = page.metadata().index() as Ext4Bid;
            let node = &pending.nodes[&bid];
            debug_assert!(page.is_attached() && page.state().is_managed_dirty());
            node.write_page(&page);
            if !pending.update.is_journaled() {
                self.dirty_nodes.insert(bid, node.depth);
            }
        }
        let mut root = [0u32; super::RAW_BLOCK_PTRS_LEN];
        pending.root.write_into(root.as_mut_bytes());
        // Leaf-only edits need not dirty inode metadata when neither the root
        // nor sector accounting changes.
        if self.raw_block_ptrs.block_ptrs != root
            || self.raw_block_ptrs.sector_count != pending.sectors
        {
            *self.raw_block_ptrs = RawBlockPtrs::new(pending.sectors, root);
        }
        // All new blocks now belong to this mapping. Drop must not release them.
        pending.allocated.clear();
        for range in &pending.blocks_to_free {
            pending
                .update
                .free_blocks(range.start, range.end - range.start)?;
        }
        Ok(())
    }
}

/// A candidate mapping that owns its newly allocated blocks until accepted.
///
/// Dropping an unaccepted candidate attempts to release those blocks and logs
/// cleanup failures.
pub(in block_mapping) struct PendingExtentUpdate<'a, 'fs> {
    root: ExtentNode,
    nodes: BTreeMap<Ext4Bid, ExtentNode>,
    sectors: u32,
    invalidated_range: Range<Iblock>,
    /// Newly allocated physical ranges to free if the candidate is discarded.
    allocated: Vec<Range<Ext4Bid>>,
    /// External nodes whose cached and journaled images must be retired.
    removed_node_bids: Vec<Ext4Bid>,
    /// Data and node blocks to free only after publishing the new mapping.
    blocks_to_free: Vec<Range<Ext4Bid>>,
    reserved_pages: Vec<ReservedNodePage>,
    allocation_goal: Option<Ext4Bid>,
    update: &'a mut MetadataUpdate<'fs>,
}

impl<'a, 'fs> PendingExtentUpdate<'a, 'fs> {
    fn new(update: &'a mut MetadataUpdate<'fs>, root: ExtentNode, sectors: u32) -> Self {
        Self {
            root,
            nodes: BTreeMap::new(),
            sectors,
            invalidated_range: 0..Iblock::MAX,
            allocated: Vec::new(),
            removed_node_bids: Vec::new(),
            blocks_to_free: Vec::new(),
            reserved_pages: Vec::new(),
            allocation_goal: None,
            update,
        }
    }

    fn allocate(&mut self, count: u32, goal: Option<Ext4Bid>) -> Result<Range<Ext4Bid>> {
        let goal = goal
            .or(self.allocation_goal)
            .unwrap_or_else(|| self.update.fs.extent_allocation_goal());
        let range = self.update.alloc_blocks(count, goal)?;
        self.allocation_goal = Some(range.end);
        self.allocated.push(range.clone());
        Ok(range)
    }

    /// Validates the candidate and reserves write access to its external nodes.
    ///
    /// The pages stay attached while the mapping lock is released for a
    /// file cache resize. Their contents change only when the candidate is accepted.
    fn validate_and_reserve_node_pages(&mut self) -> Result<()> {
        let update = &mut *self.update;
        self.root.validate_addresses(update.fs)?;
        for node in self.nodes.values() {
            node.validate_addresses(update.fs)?;
        }
        for &bid in self.nodes.keys() {
            let is_new_block = self.allocated.iter().any(|range| range.contains(&bid));
            let page = if is_new_block {
                update.fs.lock_new_metadata_page(bid)?
            } else {
                update.fs.lock_metadata_page(bid)?
            };
            let restore_clean_on_rollback =
                !update.is_journaled() && !page.state().is_managed_dirty();
            if update.is_journaled() {
                // Reserve write access for every node before publishing any
                // bytes. The active handle excludes commit until publication.
                update
                    .edit(&page, |_| ())
                    .inspect_err(|_| update.abort_journal())?;
            } else if restore_clean_on_rollback {
                page.wait_until_finish_writing_back();
                page.set_managed_dirty();
            }
            self.reserved_pages.push(ReservedNodePage {
                page: page.unlock(),
                is_new_block,
                restore_clean_on_rollback,
            });
        }
        Ok(())
    }

    fn alloc_node_block(&mut self) -> Result<Ext4Bid> {
        Ok(self.allocate(1, None)?.start)
    }

    fn retire_node(&mut self, bid: Ext4Bid) {
        self.nodes.remove(&bid);
        self.removed_node_bids.push(bid);
        self.blocks_to_free.push(bid..bid + 1);
    }

    fn account(&mut self, old: u32) -> Result<()> {
        let added: u64 = self
            .allocated
            .iter()
            .map(|r| u64::from(r.end - r.start))
            .sum();
        let removed: u64 = self
            .blocks_to_free
            .iter()
            .map(|r| u64::from(r.end - r.start))
            .sum();
        let sectors = i128::from(old)
            + (i128::from(added) - i128::from(removed)) * i128::from(SECTORS_PER_BLOCK);
        self.sectors = u32::try_from(sectors)
            .map_err(|_| errno!(EOVERFLOW, "extent sector accounting overflow"))?;
        Ok(())
    }
}

impl Drop for PendingExtentUpdate<'_, '_> {
    fn drop(&mut self) {
        for reserved in self.reserved_pages.drain(..) {
            if reserved.is_new_block {
                let bid = reserved.page.metadata().index() as Ext4Bid;
                if let Err(err) = self.update.retire_metadata_block(bid) {
                    warn!(
                        "failed to discard unaccepted extent node {}: {:?}",
                        bid, err
                    );
                }
            } else if reserved.restore_clean_on_rollback {
                reserved.page.lock().clear_managed_dirty();
            }
        }
        for range in &self.allocated {
            if let Err(error) = self
                .update
                .free_blocks(range.start, range.end - range.start)
            {
                self.update.abort_journal();
                warn!(
                    "failed to release unaccepted extent blocks {:?}: {:?}",
                    range, error
                );
            }
        }
    }
}

/// An external node page held for a candidate mapping until publication or rollback.
struct ReservedNodePage {
    page: CachePage,
    /// Whether rollback must discard the page along with its newly allocated block.
    is_new_block: bool,
    /// For an existing page, whether rollback must restore its clean state.
    restore_clean_on_rollback: bool,
}

/// The effect of suffix pruning on one node.
enum PruneResult {
    Unchanged,
    Removed,
    Replaced(ExtentNode),
}

// Bound sibling I/O to 128 KiB at a time.
const READ_BATCH_NODES: usize = 32;

pub(super) const ZERO_BATCH_BLOCKS: usize = 256;

/// Coalesces compatible adjacent entries without replacing their buffer.
fn merge_adjacent_extents(entries: &mut Vec<Extent>) {
    entries.dedup_by(|next, previous| {
        let combined_len = u32::from(previous.len()) + u32::from(next.len());
        let max_len = if next.is_unwritten() {
            MAX_UNWRITTEN_EXTENT_LEN
        } else {
            MAX_INITIALIZED_EXTENT_LEN
        };
        if previous.logical_end() == u64::from(next.block())
            && previous.start() + u32::from(previous.len()) == next.start()
            && previous.is_unwritten() == next.is_unwritten()
            && combined_len <= u32::from(max_len)
        {
            *previous = Extent::new(previous.block(), combined_len as u16, previous.start())
                .with_unwritten(previous.is_unwritten());
            true
        } else {
            false
        }
    });
}

fn zero_new_blocks(fs: &Ext4, block_range: &Range<Ext4Bid>) -> Result<()> {
    let mut start = block_range.start;
    while start < block_range.end {
        let blocks = usize::try_from(block_range.end - start)
            .unwrap()
            .min(ZERO_BATCH_BLOCKS);
        let mut io_batch = IoBatch::with_capacity(1);
        let segment = BioSegment::alloc(blocks, BioDirection::ToDevice);
        segment.writer().unwrap().fill_zeros(blocks * BLOCK_SIZE);
        fs.write_blocks_async(start, segment, None, &mut io_batch)?;
        io_batch.wait_all()?;
        start += blocks as u32;
    }
    Ok(())
}

#[cfg(ktest)]
mod tests {
    use ostd::prelude::ktest;

    use super::*;

    #[ktest]
    fn extent_merge_preserves_buffer_and_length_boundaries() {
        for unwritten in [false, true] {
            let limit = if unwritten { 32767u16 } else { 32768u16 };
            let end = u32::from(limit);
            let mut entries = Vec::with_capacity(8);
            for (logical, len, physical, state) in [
                (0, 10, 100, unwritten),
                (10, 10, 110, unwritten),
                (20, limit - 20, 120, unwritten),
                (end, 1, 100 + end, unwritten),
                (end + 1, 1, 101 + end, !unwritten),
                (end + 2, 1, 200000, !unwritten),
                (end + 4, 1, 200001, !unwritten),
            ] {
                entries.push(Extent::new(logical, len, physical).with_unwritten(state));
            }
            let buffer = entries.as_ptr();
            let capacity = entries.capacity();
            merge_adjacent_extents(&mut entries);
            let merged_extents: Vec<_> = entries
                .iter()
                .map(|e| (e.block(), e.len(), e.start(), e.is_unwritten()))
                .collect();
            assert_eq!(
                merged_extents,
                vec![
                    (0, limit, 100, unwritten),
                    (end, 1, 100 + end, unwritten),
                    (end + 1, 1, 101 + end, !unwritten),
                    (end + 2, 1, 200000, !unwritten),
                    (end + 4, 1, 200001, !unwritten),
                ]
            );
            assert_eq!(entries.as_ptr(), buffer);
            assert_eq!(entries.capacity(), capacity);
        }
    }
}
