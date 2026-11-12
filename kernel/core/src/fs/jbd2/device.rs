// SPDX-License-Identifier: MPL-2.0

//! Block mapping and I/O for an internal journal.
//!
//! The filesystem implements [`JournalStorage`] to locate journal blocks and
//! validate home blocks. Both kinds of writes reach the same device, so a
//! single flush can order them.

use alloc::{boxed::Box, vec};
use core::mem;

use aster_block::{
    AnyBlockDevice,
    bio::{BioCompleteFn, BioDirection, BioSegment, BioStatus},
    id::Bid,
};
use io_util::batch::IoBatch;
use ostd::mm::{FrameAllocOptions, UFrame, USegment};

use crate::{
    prelude::{Result, errno},
    vm::page_cache::LockedCachePage,
};

/// The device and block mapping of an internal journal.
///
/// From replay through shutdown, the filesystem must keep the device, its
/// size, and the journal mapping stable. It must prevent ordinary writes
/// and frees from reaching the journal or the blocks that map it.
pub(in crate::fs) trait JournalStorage: Send + Sync {
    /// Returns the device shared by journal blocks and home blocks.
    fn block_device(&self) -> &dyn AnyBlockDevice;

    /// Returns the number of journal blocks, including the superblock at index zero.
    fn log_blocks(&self) -> u32;

    /// Maps a logical journal block index to a physical device block number.
    ///
    /// Each index in `0..self.log_blocks()` must map to a distinct, initialized
    /// block. Reject holes and out-of-range indices. A lookup may read metadata
    /// but must never allocate blocks, start a transaction, or join one.
    fn map_log_block(&self, log_index: u32) -> Result<Bid>;

    /// Checks whether `home_bid` identifies a valid home block.
    ///
    /// A home block must lie within the volume and outside the journal and
    /// its mapping blocks. This check applies to edits and revokes as well
    /// as addresses read from the log during replay. It can run under a
    /// page lock and must not perform I/O.
    fn is_valid_home_block(&self, home_bid: Bid) -> bool;
}

impl dyn JournalStorage + '_ {
    /// Reads the journal block at logical index `log_index` into a new frame.
    ///
    /// The caller can modify the returned frame without changing the block on disk.
    pub(super) fn read_log(&self, log_index: u32) -> Result<UFrame> {
        let log_bid = self.map_log_block(log_index)?;
        let frame: UFrame = FrameAllocOptions::new().alloc_frame()?.into();
        let segment =
            BioSegment::new_from_segment(USegment::from(frame.clone()), BioDirection::FromDevice);
        let status = self.block_device().read_blocks(log_bid, vec![segment])?;
        check_bio_status(status)?;
        Ok(frame)
    }

    /// Writes `frame` to the journal block at logical index `log_index`.
    ///
    /// This call waits for the write to complete.
    /// Call [`flush`](#method.flush) when the write must be durable.
    pub(super) fn write_log(&self, log_index: u32, frame: &UFrame) -> Result<()> {
        let log_bid = self.map_log_block(log_index)?;
        self.write_batch(|batch| batch.write_log(log_bid, frame))
    }

    /// Waits for all writes submitted by `submit_fn` before returning.
    pub(super) fn write_batch<T>(
        &self,
        submit_fn: impl FnOnce(&mut WriteBatch<'_>) -> Result<T>,
    ) -> Result<T> {
        let mut batch = WriteBatch {
            io: self,
            pending: IoBatch::new(),
        };

        let result = submit_fn(&mut batch);
        // Even a failed submission must not leave earlier writes in flight.
        batch.wait()?;
        result
    }

    /// Flushes journal and filesystem writes on the shared device.
    pub(super) fn flush(&self) -> Result<()> {
        check_bio_status(self.block_device().sync()?)
    }
}

#[track_caller]
fn check_bio_status(status: BioStatus) -> Result<()> {
    match status {
        BioStatus::Complete => Ok(()),
        BioStatus::NotSupported | BioStatus::NoSpace | BioStatus::IoError => Err(status.into()),
        BioStatus::Init | BioStatus::Submit | BioStatus::Zeros => {
            Err(errno!(EIO, "unexpected journal I/O status"))
        }
    }
}

// Bound outstanding DMA mappings during commit, replay and checkpoint.
pub(super) const MAX_PENDING_WRITES: usize = 32;

/// A batch of asynchronous block writes.
pub(super) struct WriteBatch<'a> {
    io: &'a dyn JournalStorage,
    pending: IoBatch,
}

impl WriteBatch<'_> {
    /// Maps a logical journal block index to a physical device block number.
    pub(super) fn map_log_block(&self, log_index: u32) -> Result<Bid> {
        self.io.map_log_block(log_index)
    }

    /// Writes `frame` to the physical journal block `log_bid`.
    ///
    /// The caller must keep `frame` unchanged until the write completes.
    pub(super) fn write_log(&mut self, log_bid: Bid, frame: &UFrame) -> Result<()> {
        self.write(log_bid, frame.clone(), None)
    }

    /// Writes a locked cache page to the physical journal block `log_bid`.
    ///
    /// Holds the page lock until the write completes.
    pub(super) fn write_log_with_lock(
        &mut self,
        log_bid: Bid,
        page: LockedCachePage,
    ) -> Result<()> {
        let frame = page.clone().into();
        self.write(log_bid, frame, Some(Box::new(move |_| drop(page))))
    }

    /// Submits a replayed block image for writing to its home block `home_bid`.
    pub(super) fn write_home(&mut self, home_bid: Bid, image: &UFrame) -> Result<()> {
        if !self.io.is_valid_home_block(home_bid) {
            return Err(errno!(EUCLEAN, "invalid journal home block"));
        }
        self.write(home_bid, image.clone(), None)
    }

    fn write(&mut self, bid: Bid, frame: UFrame, done: Option<BioCompleteFn>) -> Result<()> {
        if self.pending.len() == MAX_PENDING_WRITES {
            self.wait()?;
        }

        let segment = BioSegment::new_from_segment(USegment::from(frame), BioDirection::ToDevice);
        self.io
            .block_device()
            .write_blocks_async(bid, vec![segment], done, &mut self.pending)?;
        Ok(())
    }

    fn wait(&mut self) -> Result<()> {
        mem::take(&mut self.pending).wait_all()?;
        Ok(())
    }
}

#[cfg(ktest)]
mod tests {
    use ostd::prelude::ktest;

    use super::*;
    use crate::{
        fs::jbd2,
        prelude::{Errno, Error},
    };

    #[ktest]
    fn journal_validation_preserves_mapping_errors() {
        struct FailingMapping(Error);

        impl JournalStorage for FailingMapping {
            fn block_device(&self) -> &dyn AnyBlockDevice {
                unreachable!("mapping failed before device access")
            }

            fn log_blocks(&self) -> u32 {
                1024
            }

            fn map_log_block(&self, _: u32) -> Result<Bid> {
                Err(self.0)
            }

            fn is_valid_home_block(&self, _: Bid) -> bool {
                unreachable!("an empty journal has no home blocks to validate")
            }
        }

        let original = errno!(ENOMEM);
        let storage = FailingMapping(original);
        let error = jbd2::validate_empty_journal(&storage, [0; 16]).unwrap_err();
        assert_eq!(error.error(), Errno::ENOMEM);
        assert_eq!(error.location(), original.location());
    }

    #[ktest]
    fn journal_io_errors_preserve_errno_and_call_site() {
        for (status, expected) in [
            (BioStatus::NoSpace, Errno::ENOSPC),
            (BioStatus::NotSupported, Errno::EOPNOTSUPP),
            (BioStatus::IoError, Errno::EIO),
        ] {
            let line = line!() + 1;
            let error = check_bio_status(status).unwrap_err();
            assert_eq!(error.error(), expected);
            assert_eq!(error.location().line(), line);
        }
    }
}
