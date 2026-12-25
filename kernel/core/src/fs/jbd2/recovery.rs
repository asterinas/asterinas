// SPDX-License-Identifier: MPL-2.0

//! Offline replay of the committed journal prefix.
//!
//! [`scan_log`] stages images and revokes in a [`PendingTransaction`].
//! On each valid commit, it merges the staged changes into the set of
//! images to replay. Once the scan succeeds, [`replay`] writes the
//! surviving images to their home blocks.

use alloc::collections::BTreeMap;
use core::mem;

use aster_block::id::Bid;
use ostd::mm::{UFrame, VmIo};

use super::{
    BLOCK_SIZE, BlockImages, JournalStorage, MAX_RECOVERY_ENTRIES,
    format::{self, BlockType, Superblock, Tag, TagFlags},
    log,
};
use crate::prelude::{Error, Result, errno};

/// Replays a nonempty journal and marks it empty once the home writes are durable.
pub(super) fn replay(io: &dyn JournalStorage, superblock: &mut Superblock) -> Result<()> {
    let result = scan_log(io, superblock)?;

    log::write_home_images(io, &result.committed_images)?;
    log::persist_boundary(io, superblock, result.sequence, 0, result.head)
}

/// The images to replay and the log position to save after replay.
struct ScanResult {
    /// The latest committed image of each home block that needs replay.
    committed_images: BlockImages,
    /// The first uncommitted sequence, which the next writer must skip.
    sequence: u32,
    /// The slot where the scan stopped and the next writer can start.
    head: u32,
}

/// Collects committed changes without writing to the device.
///
/// A header with an unexpected magic number or sequence ends the scan.
/// The scan discards any incomplete transaction and its deferred errors.
/// I/O errors and malformed records fail the scan immediately.
fn scan_log(io: &dyn JournalStorage, superblock: &Superblock) -> Result<ScanResult> {
    let mut cursor = LogCursor {
        slot: superblock.start,
        remaining_slots: superblock.end - superblock.first,
    };
    let mut sequence = superblock.sequence;
    let mut committed_images = BlockImages::new();
    let mut pending = PendingTransaction::default();

    let head = loop {
        let slot = cursor.next_slot(superblock)?;
        let record = io.read_log(slot)?;
        let Some(record_type) = format::record_type(&record, sequence)? else {
            break slot;
        };

        let entry_limit = MAX_RECOVERY_ENTRIES - committed_images.len();
        match record_type {
            BlockType::Descriptor => pending.scan_descriptor(
                io,
                superblock,
                &mut cursor,
                &record,
                sequence,
                entry_limit,
            )?,
            BlockType::Revoke => pending.stage_revokes(io, superblock, &record, entry_limit)?,
            BlockType::Commit => {
                format::verify_checksum(
                    superblock.seed,
                    &record,
                    format::COMMIT_CHECKSUM_OFFSET,
                    BLOCK_SIZE,
                )?;
                mem::take(&mut pending).merge_into(&mut committed_images)?;
                sequence = sequence.wrapping_add(1);
            }
            BlockType::SuperblockV2 => {
                return Err(errno!(
                    EOPNOTSUPP,
                    "unexpected superblock in the journal log"
                ));
            }
        }
    };

    Ok(ScanResult {
        committed_images,
        sequence,
        head,
    })
}

/// Changes staged for one transaction while awaiting its commit record.
///
/// A revoke supersedes every image of the same home block in this
/// transaction, regardless of the order in which they appear in the log.
#[derive(Default)]
struct PendingTransaction {
    changes: BTreeMap<Bid, BlockChange>,
    /// The first staging error, reported only on a verified commit.
    ///
    /// An incomplete transaction can contain stale payloads, reference
    /// invalid home blocks, or exceed the replay budget.
    deferred_error: Option<Error>,
}

impl PendingTransaction {
    /// Validates a descriptor and stages the block images named by its tags.
    ///
    /// Each tag consumes one payload slot even when a deferred error prevents
    /// staging. The cursor must reach the next record to find the commit.
    fn scan_descriptor(
        &mut self,
        io: &dyn JournalStorage,
        superblock: &Superblock,
        cursor: &mut LogCursor,
        record: &UFrame,
        sequence: u32,
        entry_limit: usize,
    ) -> Result<()> {
        format::verify_checksum(
            superblock.seed,
            record,
            format::TAIL_CHECKSUM_OFFSET,
            BLOCK_SIZE,
        )?;
        let payload_seed = superblock.payload_seed(sequence);
        let mut offset = format::HEADER_SIZE;
        loop {
            if offset + Tag::SIZE > format::TAIL_CHECKSUM_OFFSET {
                return Err(errno!(EUCLEAN, "journal tag exceeds the descriptor"));
            }
            let tag = Tag::read(record, offset, superblock)?;
            offset += Tag::SIZE;
            if !tag.flags.contains(TagFlags::SAME_UUID) {
                // Skip the legacy UUID because some versions of `debugfs` leave it zeroed.
                offset += superblock.uuid.len();
                if offset > format::TAIL_CHECKSUM_OFFSET {
                    return Err(errno!(EUCLEAN, "journal UUID exceeds the descriptor"));
                }
            }

            let slot = cursor.next_slot(superblock)?;
            self.stage_image(io, slot, &tag, payload_seed, entry_limit)?;

            if tag.flags.contains(TagFlags::LAST_TAG) {
                return Ok(());
            }
        }
    }

    /// Reads a logged image from `slot` and stages it for `tag.home_bid`.
    ///
    /// A checksum mismatch defers an error until commit verification,
    /// even if this transaction has already revoked the block.
    fn stage_image(
        &mut self,
        io: &dyn JournalStorage,
        slot: u32,
        tag: &Tag,
        payload_seed: u32,
        entry_limit: usize,
    ) -> Result<()> {
        if !self.can_stage(io, tag.home_bid, entry_limit) {
            return Ok(());
        }

        let image = io.read_log(slot)?;
        if format::frame_crc32c(payload_seed, &image, 0, BLOCK_SIZE) != tag.checksum {
            self.deferred_error = Some(errno!(EUCLEAN, "journal payload checksum mismatch"));
            return Ok(());
        }

        if matches!(self.changes.get(&tag.home_bid), Some(BlockChange::Revoked)) {
            return Ok(());
        }
        if tag.flags.contains(TagFlags::ESCAPE) {
            format::write_u32(&image, 0, format::MAGIC);
        }
        self.changes.insert(tag.home_bid, BlockChange::Image(image));
        Ok(())
    }

    /// Stages the revokes in `record`, replacing any images already staged
    /// for those home blocks in this transaction.
    fn stage_revokes(
        &mut self,
        io: &dyn JournalStorage,
        superblock: &Superblock,
        record: &UFrame,
        entry_limit: usize,
    ) -> Result<()> {
        format::verify_checksum(
            superblock.seed,
            record,
            format::TAIL_CHECKSUM_OFFSET,
            BLOCK_SIZE,
        )?;
        let end = format::read_u32(record, format::HEADER_SIZE) as usize;
        let entry_size = if superblock.has_64bit {
            size_of::<u64>()
        } else {
            size_of::<u32>()
        };
        let entries_len = end
            .checked_sub(format::REVOKE_HEADER_SIZE)
            .ok_or_else(|| errno!(EUCLEAN, "journal revoke record is too short"))?;
        if end > format::TAIL_CHECKSUM_OFFSET || !entries_len.is_multiple_of(entry_size) {
            return Err(errno!(EUCLEAN, "invalid journal revoke record length"));
        }

        for offset in (format::REVOKE_HEADER_SIZE..end).step_by(entry_size) {
            let number = if superblock.has_64bit {
                u64::from_be(record.read_val(offset).unwrap())
            } else {
                u64::from(format::read_u32(record, offset))
            };
            let home_bid = Bid::new(number);
            if self.can_stage(io, home_bid, entry_limit) {
                self.changes.insert(home_bid, BlockChange::Revoked);
            }
        }
        Ok(())
    }

    /// Checks whether this transaction can stage a change to `home_bid`.
    ///
    /// Each distinct home block costs one entry. If the block is invalid or
    /// adding it would exceed `entry_limit`, this records a deferred error
    /// and disables further staging for this transaction.
    fn can_stage(&mut self, io: &dyn JournalStorage, home_bid: Bid, entry_limit: usize) -> bool {
        if self.deferred_error.is_some() {
            return false;
        }
        if !io.is_valid_home_block(home_bid) {
            self.deferred_error = Some(errno!(EUCLEAN, "invalid journal home block"));
        } else if self.changes.len() >= entry_limit && !self.changes.contains_key(&home_bid) {
            self.deferred_error = Some(errno!(E2BIG, "journal replay exceeds the block budget"));
        }
        self.deferred_error.is_none()
    }

    /// Merges this transaction into `committed_images` after commit verification.
    ///
    /// Images replace older versions and revokes remove them from replay.
    /// Any deferred error is returned before changing `committed_images`.
    fn merge_into(self, committed_images: &mut BlockImages) -> Result<()> {
        if let Some(error) = self.deferred_error {
            return Err(error);
        }
        for (home_bid, change) in self.changes {
            match change {
                BlockChange::Image(image) => {
                    committed_images.insert(home_bid, image);
                }
                BlockChange::Revoked => {
                    committed_images.remove(&home_bid);
                }
            }
        }
        Ok(())
    }
}

/// The effect of one transaction on a home block.
enum BlockChange {
    Image(UFrame),
    Revoked,
}

/// A cursor that visits each slot of the circular log at most once.
struct LogCursor {
    slot: u32,
    remaining_slots: u32,
}

impl LogCursor {
    /// Returns the current slot and advances, failing if the scan has made a full lap.
    fn next_slot(&mut self, superblock: &Superblock) -> Result<u32> {
        self.remaining_slots = self
            .remaining_slots
            .checked_sub(1)
            .ok_or_else(|| errno!(EUCLEAN, "journal scan exceeds the log size"))?;
        let slot = self.slot;
        self.slot = superblock.advance_by(slot, 1);
        Ok(slot)
    }
}
