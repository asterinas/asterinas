// SPDX-License-Identifier: MPL-2.0

//! The mount's index of a large file's block list.
//!
//! A block list states one stored length per block, so reaching a block means walking the
//! list from its first entry; this index records a point every so many entries for a few
//! large files, and a reader asks for the closest point at or before its target.
//! A point is a block number, the position of that block's entry (a byte offset from the
//! inode table), and the block's absolute data position.
//! Declining to serve a target, a slot, or a position only costs a walk, never an error.

#![short_vis_path::add(squashfs)]

use super::super::{
    super::format::{
        block::{BlockListEntry, METADATA_BLOCK_SIZE},
        metadata_ref::MetadataRef,
        superblock::ImageOffset,
    },
    ReadContext,
    metadata::MetadataReader,
};
use crate::prelude::*;

/// How many block list entries one metadata block holds.
const ITEMS_PER_METADATA_BLOCK: usize = METADATA_BLOCK_SIZE / BlockListEntry::SIZE;

/// How many points one slot stores.
const ENTRIES_PER_SLOT: usize = 127;

/// How many slots the index keeps.
const SLOT_COUNT: usize = 8;

/// The largest number of metadata blocks between two points.
const MAX_SKIP: usize = 7;

/// The mount's index of a large file's block list, holding a few slots of points.
pub(in squashfs) struct MetaIndex {
    inode_table_start: ImageOffset,
    state: Mutex<MetaIndexState>,
}

impl MetaIndex {
    pub(in squashfs) fn new(inode_table_start: ImageOffset) -> Self {
        Self {
            inode_table_start,
            state: Mutex::new(MetaIndexState {
                slots: None,
                next: 0,
            }),
        }
    }

    pub(in squashfs) fn position(
        &self,
        inode_number: u32,
        block_list: &BlockListStart,
        target_block: usize,
        context: ReadContext<'_>,
    ) -> Result<Option<MetaIndexPosition>> {
        if target_block >= block_list.block_count() {
            return Ok(None);
        }

        // A point is recorded every `skip` metadata blocks, i.e. every `step` block list
        // entries, so the target is addressed by its step index.
        let skip = Self::skip(block_list.block_count());
        let step = skip * ITEMS_PER_METADATA_BLOCK;
        let scaled_target = target_block / step;
        // A target inside the first step has no point before it to resume from.
        if scaled_target == 0 {
            return Ok(None);
        }

        // Fill one slot at a time; a slot that cannot reach the target leaves its last
        // point as the floor for the next claim.
        let mut from: Option<MetaIndexPosition> = None;
        loop {
            let lower_scaled = match from {
                Some(point) => point.data_block_index() / step + 1,
                None => 1,
            };
            let Some(claim) =
                self.acquire(inode_number, block_list, lower_scaled, scaled_target, skip)
            else {
                return Ok(from);
            };
            let Some(point) = claim.fill(block_list, from, target_block, context)? else {
                return Ok(from);
            };

            if point.data_block_index() / step == scaled_target {
                return Ok(Some(point));
            }
            if from.is_some_and(|last| point.data_block_index() <= last.data_block_index()) {
                return Ok(from);
            }
            from = Some(point);
        }
    }

    fn skip(blocks: usize) -> usize {
        // The trailing `+ 1` keeps a short list from computing a zero step, and the divisor
        // counts one point more than a slot holds.
        (blocks / ((ENTRIES_PER_SLOT + 1) * ITEMS_PER_METADATA_BLOCK) + 1).min(MAX_SKIP)
    }

    /// Locks a slot for the lookup: the one already covering the range, or a free slot,
    /// which then starts a fresh point set.
    fn acquire(
        &self,
        inode_number: u32,
        block_list: &BlockListStart,
        lower_scaled: usize,
        scaled_target: usize,
        skip: usize,
    ) -> Option<MetaIndexClaim<'_>> {
        let mut state = self.state.lock();
        if state.slots.is_none() {
            state.slots = Some(Box::new(core::array::from_fn(|_| MetaSlot::new())));
        }

        let matched = state.locate(inode_number, block_list, lower_scaled, scaled_target);
        let index = match matched {
            Some(index) => index,
            None => {
                let index = {
                    let slots = state.slots.as_ref().expect("the slots were just allocated");
                    (0..SLOT_COUNT)
                        .map(|offset| (state.next + offset) % SLOT_COUNT)
                        .find(|&candidate| !slots[candidate].locked)?
                };
                state.next = (index + 1) % SLOT_COUNT;
                index
            }
        };

        let slot = &mut state.slots.as_mut().expect("the slots were just allocated")[index];
        let fresh = matched.is_none();
        slot.inode_number = inode_number;
        slot.locked = true;
        if fresh {
            slot.first_scaled_block = lower_scaled;
            slot.skip = skip;
            slot.block_count = block_list.block_count();
            slot.block_list_position = block_list.block_list_position();
            slot.data_block_start = block_list.data_block_start();
        }
        let claim_skip = slot.skip;
        let first_scaled_block = slot.first_scaled_block;
        let points = Arc::clone(&slot.points);
        drop(state);

        // Emptying the points is unobservable once the slot is held: no search sees it.
        if fresh {
            points.lock().entries = 0;
        }

        Some(MetaIndexClaim {
            index: self,
            slot: index,
            points,
            skip: claim_skip,
            first_scaled_block,
        })
    }
}

/// The slots and the slot a fresh claim tries first, in round-robin order.
struct MetaIndexState {
    slots: Option<Box<[MetaSlot; SLOT_COUNT]>>,
    next: usize,
}

impl MetaIndexState {
    /// Returns the slot whose recorded points cover the scaled range, if one does.
    fn locate(
        &self,
        inode_number: u32,
        block_list: &BlockListStart,
        lower_scaled: usize,
        scaled_target: usize,
    ) -> Option<usize> {
        let slots = self.slots.as_ref()?;
        let mut found = None;
        let mut latest = 0;
        for (index, slot) in slots.iter().enumerate() {
            if slot.locked
                || slot.inode_number != inode_number
                || slot.block_count != block_list.block_count()
                || slot.block_list_position != block_list.block_list_position()
                || slot.data_block_start != block_list.data_block_start()
            {
                continue;
            }
            if slot.first_scaled_block < lower_scaled || slot.first_scaled_block > scaled_target {
                continue;
            }
            if scaled_target - slot.first_scaled_block >= ENTRIES_PER_SLOT {
                continue;
            }
            if found.is_none() || slot.first_scaled_block >= latest {
                found = Some(index);
                latest = slot.first_scaled_block;
            }
        }
        found
    }
}

/// One slot: up to [`ENTRIES_PER_SLOT`] points of one block list, plus the identity that
/// lets a later lookup reuse them.
struct MetaSlot {
    inode_number: u32,
    first_scaled_block: usize,
    skip: usize,
    locked: bool,
    /// The number of blocks in the indexed list.
    block_count: usize,
    /// The position of the indexed list's first entry.
    block_list_position: MetadataRef,
    /// The image position of the indexed list's first data block.
    data_block_start: ImageOffset,
    points: Arc<Mutex<MetaSlotPoints>>,
}

impl MetaSlot {
    /// Returns a slot that belongs to no file and holds no point.
    fn new() -> Self {
        Self {
            inode_number: 0,
            first_scaled_block: 0,
            skip: 0,
            locked: false,
            block_count: 0,
            block_list_position: MetadataRef::new(0, 0)
                .expect("a zero in-block offset is inside a metadata block"),
            data_block_start: 0,
            points: Arc::new(Mutex::new(MetaSlotPoints {
                entries: 0,
                points: core::array::from_fn(|_| MetaEntry {
                    data_block_start: 0,
                    inode_table_offset: 0,
                    in_block_offset: 0,
                }),
            })),
        }
    }
}

struct MetaSlotPoints {
    entries: usize,
    points: [MetaEntry; ENTRIES_PER_SLOT],
}

/// A recorded point as stored: its data block's start and its block list entry's position.
struct MetaEntry {
    data_block_start: ImageOffset,
    inode_table_offset: u32,
    in_block_offset: u16,
}

impl MetaEntry {
    fn record(
        position: MetadataRef,
        data_block_start: ImageOffset,
        inode_table_start: ImageOffset,
    ) -> Option<Self> {
        debug_assert!(
            position.block_position() >= inode_table_start,
            "a point lies at or after the inode table"
        );
        let inode_table_offset = position.block_position() - inode_table_start;
        let inode_table_offset = u32::try_from(inode_table_offset).ok()?;
        let in_block_offset = u16::try_from(position.in_block_offset())
            .expect("an in-block offset fits its 16-bit field");
        Some(Self {
            data_block_start,
            inode_table_offset,
            in_block_offset,
        })
    }

    fn position(&self, inode_table_start: ImageOffset) -> MetadataRef {
        MetadataRef::from_table_offset(
            self.inode_table_offset,
            self.in_block_offset,
            inode_table_start,
        )
        .expect("a recorded point lies inside the inode table")
    }
}

/// One recorded point: a block index, its block list entry's position, and its data position.
#[derive(Clone, Copy, Debug)]
pub(in squashfs) struct MetaIndexPosition {
    data_block_index: usize,
    block_list_position: MetadataRef,
    data_block_start: ImageOffset,
}

impl MetaIndexPosition {
    pub(in squashfs) fn data_block_index(&self) -> usize {
        self.data_block_index
    }

    pub(in squashfs) fn block_list_position(&self) -> MetadataRef {
        self.block_list_position
    }

    pub(in squashfs) fn data_block_start(&self) -> ImageOffset {
        self.data_block_start
    }
}

/// Where a file's block list starts and how many blocks it holds.
#[derive(Clone, Copy, Debug)]
pub(in squashfs) struct BlockListStart {
    block_count: usize,
    block_list_position: MetadataRef,
    data_block_start: ImageOffset,
}

impl BlockListStart {
    pub(in squashfs) fn new(
        block_count: usize,
        block_list_position: MetadataRef,
        data_block_start: ImageOffset,
    ) -> Self {
        Self {
            block_count,
            block_list_position,
            data_block_start,
        }
    }

    pub(in squashfs) fn block_count(&self) -> usize {
        self.block_count
    }

    pub(in squashfs) fn block_list_position(&self) -> MetadataRef {
        self.block_list_position
    }

    pub(in squashfs) fn data_block_start(&self) -> ImageOffset {
        self.data_block_start
    }
}

/// A locked slot being filled; dropping the claim releases the slot.
struct MetaIndexClaim<'a> {
    index: &'a MetaIndex,
    slot: usize,
    points: Arc<Mutex<MetaSlotPoints>>,
    skip: usize,
    /// The scaled block number of the slot's first point.
    first_scaled_block: usize,
}

impl MetaIndexClaim<'_> {
    fn push(&self, point: &MetaIndexPosition) -> bool {
        let Some(entry) = MetaEntry::record(
            point.block_list_position(),
            point.data_block_start(),
            self.index.inode_table_start,
        ) else {
            return false;
        };

        let mut points = self.points.lock();
        if points.entries == ENTRIES_PER_SLOT {
            return false;
        }
        let index = points.entries;
        points.points[index] = entry;
        points.entries += 1;
        true
    }

    fn fill(
        &self,
        block_list: &BlockListStart,
        from: Option<MetaIndexPosition>,
        target_block: usize,
        context: ReadContext<'_>,
    ) -> Result<Option<MetaIndexPosition>> {
        let step = self.skip * ITEMS_PER_METADATA_BLOCK;
        let scaled_target = target_block / step;
        debug_assert!(self.first_scaled_block <= scaled_target);
        debug_assert!(from.is_none_or(|point| point.data_block_index() / step < scaled_target));

        // The target's point, when this slot recorded it on an earlier fill.
        let stored = {
            let points = self.points.lock();
            let offset = scaled_target.saturating_sub(self.first_scaled_block);
            if self.first_scaled_block <= scaled_target && offset < points.entries {
                let entry = &points.points[offset];
                Some(MetaIndexPosition {
                    data_block_index: scaled_target * step,
                    block_list_position: entry.position(self.index.inode_table_start),
                    data_block_start: entry.data_block_start,
                })
            } else {
                None
            }
        };
        if let Some(point) = stored {
            return Ok(Some(point));
        }

        // Continue from the slot's last point, or from `from` when it has none.
        let (mut scaled, mut data_block_start, block_list_position) = {
            let points = self.points.lock();
            if points.entries > 0 {
                let entry = &points.points[points.entries - 1];
                (
                    self.first_scaled_block + points.entries - 1,
                    entry.data_block_start,
                    entry.position(self.index.inode_table_start),
                )
            } else if let Some(point) = from {
                (
                    point.data_block_index() / step,
                    point.data_block_start(),
                    point.block_list_position(),
                )
            } else {
                (
                    0,
                    block_list.data_block_start(),
                    block_list.block_list_position(),
                )
            }
        };

        // Each turn reads one step of entries and records a point at the block reached.
        let block_size = context.image().super_block().block_size();
        let mut reader = MetadataReader::new(context, block_list_position);
        let mut buffer = vec![0u8; step * BlockListEntry::SIZE];
        let mut entries = self.points.lock().entries;
        let mut point = None;
        while entries < ENTRIES_PER_SLOT && scaled < scaled_target {
            reader.read_exact(&mut buffer)?;
            for word in buffer.as_chunks::<{ BlockListEntry::SIZE }>().0 {
                let entry = BlockListEntry::decode(word)
                    .ok_or_else(|| errno!(EIO, "the block list entry is invalid"))?;
                if entry.stored_len() > block_size {
                    return Err(errno!(
                        EIO,
                        "the block list entry states more bytes than a block holds"
                    ));
                }
                data_block_start = data_block_start
                    .checked_add(entry.stored_len() as u64)
                    .ok_or_else(|| errno!(EIO, "the data block position overflows"))?;
            }

            scaled += 1;
            let reached = MetaIndexPosition {
                data_block_index: scaled * step,
                block_list_position: reader.position(),
                data_block_start,
            };
            let recorded = self.push(&reached);
            point = Some(reached);
            if !recorded {
                break;
            }
            entries += 1;
        }

        Ok(point)
    }

    fn release(&self) {
        let entries = self.points.lock().entries;
        let mut state = self.index.state.lock();
        let slot = &mut state.slots.as_mut().expect("a claimed slot exists")[self.slot];
        // A slot without a point states nothing any later search can reuse.
        if entries == 0 {
            slot.inode_number = 0;
            slot.first_scaled_block = 0;
            slot.skip = 0;
        }
        slot.locked = false;
    }
}

impl Drop for MetaIndexClaim<'_> {
    fn drop(&mut self) {
        self.release();
    }
}
