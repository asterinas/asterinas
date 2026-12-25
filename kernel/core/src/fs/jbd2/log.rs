// SPDX-License-Identifier: MPL-2.0

//! Durable commits and checkpoints in the JBD2 log ring.
//!
//! The worker appends records at `head` and leaves one slot for an end marker.
//! The journal superblock records the first slot needed for replay,
//! or zero when the log is empty.
//! Each checkpoint persists the new start position before the worker reuses the old slots.

use alloc::collections::{BTreeMap, BTreeSet};

use aster_block::id::Bid;
use ostd::mm::{FrameAllocOptions, UFrame, VmIo};

use super::{
    BLOCK_SIZE, BlockImages, JournalStorage,
    device::WriteBatch,
    format::{self, BlockType, Superblock, Tag, TagFlags},
    page::JournalPage,
};
use crate::{
    prelude::{Result, errno},
    util,
};

/// The circular log owned by the journal worker.
///
/// The worker appends transactions contiguously and retires them in order.
/// An I/O error can leave the in-memory and on-disk boundaries out of sync.
/// The worker must abort the journal and discard the log on failure.
pub(super) struct Log {
    /// The journal format, ring bounds, and recovery boundary.
    superblock: Superblock,
    /// The slot where the next transaction starts.
    head: u32,
    /// The on-disk sequence number of the next transaction.
    next_sequence: u32,
}

impl Log {
    /// Opens an empty log at the position left by replay or the last checkpoint.
    pub(super) fn new(superblock: Superblock) -> Self {
        debug_assert_eq!(superblock.start, 0);
        let head = superblock.head_hint;
        let next_sequence = superblock.sequence.wrapping_add(1);
        Self {
            superblock,
            head,
            next_sequence,
        }
    }

    /// Appends one transaction after the newest durable commit.
    pub(super) fn append(
        &mut self,
        io: &dyn JournalStorage,
        pages: &BTreeMap<Bid, JournalPage>,
        revokes: &BTreeSet<Bid>,
    ) -> Result<LogRange> {
        if pages.len().saturating_add(revokes.len()) > format::MAX_DESCRIPTOR_TAGS {
            return Err(errno!(
                E2BIG,
                "transaction exceeds the journal descriptor limit"
            ));
        }
        let slots =
            pages.len() + usize::from(!pages.is_empty()) + usize::from(!revokes.is_empty()) + 1;
        if slots > self.available_slots() {
            return Err(errno!(E2BIG, "transaction exceeds the available log space"));
        }

        let superblock = &mut self.superblock;
        let start = self.head;
        let sequence = self.next_sequence;
        let commit_slot = superblock.advance_by(start, slots - 1);
        let next_head = superblock.advance_by(commit_slot, 1);

        // A stale commit can have the expected ID after sequence wrap.
        let marker: UFrame = FrameAllocOptions::new().alloc_frame()?.into();
        io.write_log(commit_slot, &marker)?;
        let first_record = io.write_batch(|batch| {
            let marker_bid = batch.map_log_block(next_head)?;
            batch.write_log(marker_bid, &marker)?;
            let first = write_body(batch, superblock, sequence, start, pages, revokes)?;
            if let Some(record) = &first {
                // A scan from an older commit can already reach this slot.
                // Keep the magic zero until the entire record, including its
                // checksum in the last sector, is durable.
                if superblock.start != 0 {
                    format::write_u32(record, 0, 0);
                }
                batch.write_log(batch.map_log_block(start)?, record)?;
            }
            Ok(first)
        })?;
        // This also persists earlier filesystem writes on the same device.
        io.flush()?;

        if superblock.start == 0 {
            // The first transaction becomes visible through the superblock.
            persist_boundary(io, superblock, sequence, start, next_head)?;
        } else if let Some(first_record) = first_record {
            // Only the magic changes, so a torn write cannot expose a
            // valid header with a stale descriptor or revoke checksum.
            format::write_u32(&first_record, 0, format::MAGIC);
            io.write_log(start, &first_record)?;
            io.flush()?;
        }

        let commit = format::new_record(BlockType::Commit, sequence)?;
        format::set_checksum(
            superblock.seed,
            &commit,
            format::COMMIT_CHECKSUM_OFFSET,
            BLOCK_SIZE,
        );
        io.write_log(commit_slot, &commit)?;
        io.flush()?;

        self.head = next_head;
        self.next_sequence = sequence.wrapping_add(1);
        Ok(LogRange {
            sequence,
            start,
            slots,
        })
    }

    /// Retires the oldest range after the worker has made its replacement durable.
    pub(super) fn retire(&mut self, io: &dyn JournalStorage, range: &LogRange) -> Result<()> {
        debug_assert!(range.slots <= self.occupied_slots());
        let superblock = &mut self.superblock;
        debug_assert_eq!(range.start, superblock.start);
        debug_assert_eq!(range.sequence, superblock.sequence);

        // The next slot holds either the end marker or the next transaction.
        let next_start = superblock.advance_by(range.start, range.slots);
        let (sequence, start) = if next_start == self.head {
            (range.sequence, 0)
        } else {
            (range.sequence.wrapping_add(1), next_start)
        };
        // Only after the new boundary is durable can the old range be reused.
        persist_boundary(io, superblock, sequence, start, self.head)
    }

    /// Returns the total number of ring slots, including the end marker.
    pub(super) fn ring_slots(&self) -> usize {
        (self.superblock.end - self.superblock.first) as usize
    }

    /// Counts the slots from the recovery start up to the end marker.
    fn occupied_slots(&self) -> usize {
        let start = self.superblock.start;
        if start == 0 {
            return 0;
        }

        if self.head >= start {
            (self.head - start) as usize
        } else {
            self.ring_slots() - (start - self.head) as usize
        }
    }

    /// Returns the space left for records after reserving one slot for the end marker.
    fn available_slots(&self) -> usize {
        self.ring_slots() - self.occupied_slots() - 1
    }
}

/// The record range of a durable commit, retained until checkpoint.
pub(super) struct LogRange {
    sequence: u32,
    start: u32,
    slots: usize,
}

fn write_body(
    batch: &mut WriteBatch<'_>,
    superblock: &Superblock,
    sequence: u32,
    start: u32,
    pages: &BTreeMap<Bid, JournalPage>,
    revokes: &BTreeSet<Bid>,
) -> Result<Option<UFrame>> {
    let revoke = (!revokes.is_empty())
        .then(|| encode_revokes(superblock, sequence, revokes))
        .transpose()?;
    if pages.is_empty() {
        return Ok(revoke);
    }

    let descriptor_slot = if revoke.is_some() {
        superblock.advance_by(start, 1)
    } else {
        start
    };
    let descriptor = write_payloads(batch, superblock, sequence, descriptor_slot, pages)?;
    if let Some(revoke) = revoke {
        let descriptor_bid = batch.map_log_block(descriptor_slot)?;
        batch.write_log(descriptor_bid, &descriptor)?;
        Ok(Some(revoke))
    } else {
        Ok(Some(descriptor))
    }
}

// Each descriptor tag pairs a home block number with the checksum of its payload.
// Escaping the JBD2 magic prefix requires a private copy of the block image.
fn write_payloads(
    batch: &mut WriteBatch<'_>,
    superblock: &Superblock,
    sequence: u32,
    descriptor_slot: u32,
    pages: &BTreeMap<Bid, JournalPage>,
) -> Result<UFrame> {
    let descriptor = format::new_record(BlockType::Descriptor, sequence)?;
    let mut offset = format::HEADER_SIZE;
    let mut payload_slot = superblock.advance_by(descriptor_slot, 1);
    let seed = superblock.payload_seed(sequence);

    for (index, (&home_bid, page)) in pages.iter().enumerate() {
        // Mapping may read metadata, so resolve the log slot before locking the cache page.
        let log_bid = batch.map_log_block(payload_slot)?;
        let (mut payload, mut guard) = page.take_payload();
        let needs_escape = format::read_u32(&payload, 0) == format::MAGIC;
        if needs_escape {
            // An existing snapshot is already private to this commit.
            if guard.is_some() {
                payload = util::duplicate_frame(&payload)?;
                drop(guard.take());
            }
            format::write_u32(&payload, 0, 0);
        }
        let mut flags = TagFlags::empty();
        flags.set(TagFlags::ESCAPE, needs_escape);
        flags.set(TagFlags::SAME_UUID, index > 0);
        flags.set(TagFlags::LAST_TAG, index + 1 == pages.len());
        Tag {
            home_bid,
            flags,
            checksum: format::frame_crc32c(seed, &payload, 0, BLOCK_SIZE),
        }
        .write(&descriptor, offset);
        offset += Tag::SIZE;
        if index == 0 {
            descriptor.write_bytes(offset, &superblock.uuid).unwrap();
            offset += superblock.uuid.len();
        }

        if let Some(locked_page) = guard {
            batch.write_log_with_lock(log_bid, locked_page)?;
        } else {
            batch.write_log(log_bid, &payload)?;
        }
        payload_slot = superblock.advance_by(payload_slot, 1);
    }
    format::set_checksum(
        superblock.seed,
        &descriptor,
        format::TAIL_CHECKSUM_OFFSET,
        BLOCK_SIZE,
    );

    Ok(descriptor)
}

fn encode_revokes(
    superblock: &Superblock,
    sequence: u32,
    revokes: &BTreeSet<Bid>,
) -> Result<UFrame> {
    let record = format::new_record(BlockType::Revoke, sequence)?;
    let mut offset = format::REVOKE_HEADER_SIZE;
    for home_bid in revokes {
        if superblock.has_64bit {
            let bytes = home_bid.to_raw().to_be_bytes();
            record.write_bytes(offset, &bytes).unwrap();
            offset += bytes.len();
        } else {
            format::write_u32(&record, offset, home_bid.to_raw() as u32);
            offset += size_of::<u32>();
        }
    }
    format::write_u32(&record, format::HEADER_SIZE, offset as u32);
    format::set_checksum(
        superblock.seed,
        &record,
        format::TAIL_CHECKSUM_OFFSET,
        BLOCK_SIZE,
    );
    Ok(record)
}

pub(super) fn write_home_images(io: &dyn JournalStorage, images: &BlockImages) -> Result<()> {
    if images.is_empty() {
        return Ok(());
    }

    io.write_batch(|batch| {
        for (&home_bid, image) in images {
            batch.write_home(home_bid, image)?;
        }
        Ok(())
    })?;
    io.flush()
}

pub(super) fn persist_boundary(
    io: &dyn JournalStorage,
    superblock: &mut Superblock,
    sequence: u32,
    start: u32,
    head: u32,
) -> Result<()> {
    io.write_log(0, superblock.set_boundary(sequence, start, head))?;
    io.flush()
}
