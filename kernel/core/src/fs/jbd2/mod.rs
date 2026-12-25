// SPDX-License-Identifier: MPL-2.0

//! Write-ahead logging for filesystems with an internal JBD2 journal.
//!
//! # Key Concepts
//!
//! - A **home block** is the physical block where the filesystem normally
//!   stores data or metadata. Its device block number is `home_bid`.
//! - A **journal block** belongs to the journal on the same device.
//!   [`JournalStorage`] maps its logical index (`log_index`) to a device
//!   block number (`log_bid`). Index zero holds the journal superblock.
//!   The usable journal blocks form the slots of a circular **log**.
//! - A **block image** captures the contents of one home block at a point
//!   in time. It occupies one 4 KiB page. A descriptor in the log pairs
//!   each logged image with its home block number.
//! - A **transaction** groups changes under one commit record. A [`Handle`]
//!   lets one filesystem operation contribute changes to that transaction.
//!   One **credit** covers one distinct home block the handle may change.
//! - A **revoke** records that a home block no longer needs its old contents.
//!   It cancels any image of that block in the same transaction and, once
//!   committed, prevents replay of older images.
//!
//! # Overview
//!
//! Consider a rename that removes an entry from home block 120 and adds
//! it to home block 340. The filesystem edits both cached pages through
//! one handle. JBD2 writes the two images to separate journal blocks and
//! records 120 and 340 in the descriptor.
//!
//! - **Commit** makes the transaction durable in the log. After a crash,
//!   both changes can be recovered even if neither home block was updated.
//! - **Checkpoint** frees the transaction's log space once each change is
//!   durable in its home block or superseded by a later commit.
//! - **Replay** restores the latest applicable committed image of each home
//!   block at mount time. A crash before the rename commits leaves both
//!   edits out of replay. A crash between the two home writes is safe
//!   because the log still contains both images.
//!
//! # Responsibility Boundary
//!
//! The filesystem supplies the block mapping and owns the
//! [`PageCache`](crate::vm::page_cache::PageCache) for each journaled page.
//! [`ReplayedJournal::replay`] writes directly to home blocks before the
//! filesystem loads the affected metadata into its live caches.
//! [`ReplayedJournal::start`] then opens a [`Journal`] whose worker commits
//! transactions in order and checkpoints them through the original caches.
//!
//! For ordered metadata journaling, the filesystem writes file data to
//! its home blocks. It must wait for any data writes that the new metadata
//! will expose before calling [`Handle::finish`]. The commit flush covers
//! those writes because the journal and file data share a device.
//!
//! # Synchronization Model
//!
//! The filesystem serializes conflicting operations. It calls [`Journal::begin`]
//! before taking locks that other handles may need and [`Handle::edit`] under
//! the page lock. Releasing the page lock makes the edit visible in memory.
//! JBD2 marks the page `MANAGED_DIRTY` so ordinary writeback and reclaim
//! skip it until commit.
//!
//! At commit, JBD2 switches the page to `DIRTY` for ordinary writeback
//! unless a newer transaction has already edited or revoked the block.
//! If two transactions overlap, JBD2 preserves the image needed by the
//! earlier commit before allowing the later edit.
//!
//! After finishing the handle and releasing filesystem locks, use
//! [`Journal::wait_for_commit`] to wait for durability or [`Journal::flush`]
//! to wait for checkpoint. Call [`Journal::shutdown`] before releasing the
//! caches or journal mapping.

use alloc::{collections::BTreeMap, sync::Arc};
use core::time::Duration;

use aster_block::{BLOCK_SIZE, id::Bid};
use ostd::mm::UFrame;

use self::{journal::JournalInner, log::Log};
use crate::{
    prelude::{Result, errno},
    thread::kernel_thread::ThreadOptions,
    vm::page_cache::ErrorRecord,
};

mod device;
mod format;
mod journal;
mod log;
mod page;
mod recovery;
mod transaction;

#[cfg(ktest)]
mod test;

pub(in crate::fs) use device::JournalStorage;
pub(in crate::fs) use transaction::Handle;

/// A write-ahead log shared by all operations on a writable mount.
///
/// # Transactions
///
/// A filesystem operation calls [`Self::begin`] to obtain a [`Handle`]
/// for editing pages and revoking blocks.
/// Several operations can join the same transaction through separate handles.
/// The transaction can commit only after all its handles finish.
///
/// Each transaction has a [`TransactionId`] local to the mount.
/// The journal commits transactions in increasing ID order.
///
/// | State | Progress |
/// |-------|----------|
/// | Running | New handles can join and edit pages. |
/// | Sealing | Existing handles can finish their edits. New callers wait. |
/// | Committing | The worker writes the log. The next transaction can start. |
/// | Committed | [`Self::wait_for_commit`] can return even if home writes are pending. |
/// | Checkpointed | The journal can reuse the log space. A [`Self::flush`] targeting this transaction can return. |
///
/// # Shutdown
///
/// Call [`Self::shutdown`] to drain the journal. Dropping a live journal
/// requests an abort without waiting for outstanding I/O.
pub(in crate::fs) struct Journal {
    inner: Arc<JournalInner>,
}

impl Journal {
    /// Returns a [`Handle`] for editing pages and revoking blocks.
    ///
    /// The journal reserves `credits` for the handle in the running transaction,
    /// starting a new transaction if needed.
    ///
    /// Count each home block the operation may edit or revoke once,
    /// including changes made by helpers.
    /// A request for zero credits or more than
    /// [`Self::credit_limit`] returns `E2BIG`.
    /// A closing journal returns `ESHUTDOWN` and an aborted journal returns `EIO`.
    ///
    /// This call may wait for a commit or checkpoint to free space.
    /// Call it before acquiring locks that other handles need to finish.
    pub(in crate::fs) fn begin(&self, credits: usize) -> Result<Handle<'_>> {
        self.inner.begin(credits)
    }

    /// Requests a commit and waits until the transaction is durable in the log.
    ///
    /// If the transaction is running, this closes it to new handles. The
    /// worker can commit once the last handle finishes. Waiting for an older
    /// transaction leaves the current one open. An already committed ID
    /// returns immediately. An ID greater than the last issued ID returns `EINVAL`.
    ///
    /// Finish outstanding handles and release filesystem locks before waiting.
    pub(in crate::fs) fn wait_for_commit(&self, transaction_id: TransactionId) -> Result<()> {
        self.inner.wait_for_commit(transaction_id)
    }

    /// Waits for all transactions started before this call to reach checkpoint.
    ///
    /// This requests a commit if needed. Later transactions do not change
    /// the checkpoint target, but a newer commit may supersede an earlier
    /// home write. Finish your handles first. Checkpoint may depend on
    /// their commit.
    pub(in crate::fs) fn flush(&self) -> Result<()> {
        self.inner.flush()
    }

    /// Closes the journal and waits for the worker to exit.
    ///
    /// Stop writers and finish outstanding handles first. A healthy journal
    /// drains accepted work. After an abort, this returns the cause of the
    /// failure once the worker exits.
    pub(in crate::fs) fn shutdown(&self) -> Result<()> {
        self.inner.shutdown()
    }

    /// Aborts the journal and wakes waiters.
    ///
    /// Outstanding I/O can still complete. Call [`Self::shutdown`] before
    /// reopening the journal.
    pub(in crate::fs) fn abort(&self) {
        self.inner.abort(errno!(EIO, "journal aborted"));
    }

    /// Returns the maximum number of credits one handle can reserve.
    pub(in crate::fs) fn credit_limit(&self) -> usize {
        self.inner.credit_limit()
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        self.abort();
    }
}

/// A transaction ID local to one mounted journal.
///
/// Pass the ID to [`Journal::wait_for_commit`] on the journal that issued it.
/// The on-disk sequence number advances independently across mounts.
pub(in crate::fs) type TransactionId = u64;

/// Journal settings supplied by the filesystem at mount time.
#[derive(Clone, Copy, Debug)]
pub(in crate::fs) struct JournalOptions {
    /// The maximum time a transaction accepts new handles.
    pub commit_interval: Duration,
}

impl JournalOptions {
    /// The default commit interval.
    /// Reference: <https://elixir.bootlin.com/linux/v6.18/source/include/linux/jbd2.h#L48>
    pub(in crate::fs) const DEFAULT_COMMIT_INTERVAL: Duration = Duration::from_secs(5);
}

/// An empty journal after replay, before the worker starts.
///
/// The filesystem can reload metadata changed by [`Self::replay`] before
/// calling [`Self::start`] on a writable mount. Both operations use the
/// same device and journal mapping.
pub(in crate::fs) struct ReplayedJournal {
    io: Arc<dyn JournalStorage>,
    log: Log,
    options: JournalOptions,
}

impl ReplayedJournal {
    /// Validates the journal and replays committed changes to their home blocks.
    ///
    /// Give replay exclusive access to the journal and its home blocks.
    /// Pass the filesystem UUID as `expected_uuid`. A mismatch with the
    /// journal UUID returns `EUCLEAN` before any writes.
    ///
    /// `needs_recovery` is the recovery flag from the filesystem superblock.
    /// When set, replay begins at the start slot recorded in the journal superblock.
    /// A start slot of zero means the log is empty.
    /// When the flag is clear, a nonempty log causes replay to return `EUCLEAN`.
    ///
    /// Replay requires a JBD2 v2 journal with 4 KiB blocks, revoke support,
    /// and checksum v3. On a clean filesystem this call may enable revokes
    /// and checksums.
    /// Use [`validate_empty_journal`] for a clean read-only mount.
    pub(in crate::fs) fn replay(
        io: Arc<dyn JournalStorage>,
        expected_uuid: [u8; 16],
        needs_recovery: bool,
        options: JournalOptions,
    ) -> Result<Self> {
        if options.commit_interval.is_zero() {
            return Err(errno!(EINVAL, "journal commit interval is zero"));
        }

        let (mut superblock, update_features) =
            read_superblock(io.as_ref(), expected_uuid, needs_recovery)?;
        if update_features {
            io.write_log(0, superblock.image())?;
            io.flush()?;
        }
        if superblock.start != 0 {
            recovery::replay(io.as_ref(), &mut superblock)?;
        }
        let log = Log::new(superblock);

        Ok(Self { io, log, options })
    }

    /// Starts the worker and opens the journal to new transactions.
    ///
    /// All participating page caches must report writeback errors to
    /// `write_errors`. An error observed at checkpoint aborts the journal
    /// so the log remains available for replay.
    pub(in crate::fs) fn start(self, write_errors: Arc<ErrorRecord>) -> Journal {
        let inner = Arc::new(JournalInner::new(
            self.io,
            write_errors,
            self.options,
            &self.log,
        ));

        let worker = inner.clone();
        ThreadOptions::new(move || worker.run(self.log)).spawn();

        Journal { inner }
    }
}

/// Validates an empty journal for a clean read-only mount without writing to disk.
///
/// An empty journal created by `mke2fs` may still lack checksums.
pub(in crate::fs) fn validate_empty_journal(
    io: &dyn JournalStorage,
    expected_uuid: [u8; 16],
) -> Result<()> {
    read_superblock(io, expected_uuid, false).map(|_| ())
}

// Only a clean filesystem can negotiate features. Prepare them on the
// in-memory image so read-only checks and replay validate identical bytes.
fn read_superblock(
    io: &dyn JournalStorage,
    expected_uuid: [u8; 16],
    needs_recovery: bool,
) -> Result<(format::Superblock, bool)> {
    let image = io.read_log(0)?;
    let update_features = !needs_recovery && format::Superblock::prepare_features(&image);
    let superblock = format::Superblock::parse(image, io.log_blocks())?;
    if superblock.uuid != expected_uuid {
        return Err(errno!(
            EUCLEAN,
            "journal UUID does not match the filesystem"
        ));
    }
    if !needs_recovery && superblock.start != 0 {
        return Err(errno!(EUCLEAN, "nonempty journal on a clean filesystem"));
    }
    Ok((superblock, update_features))
}

// Replay keeps block images in memory until it validates the committed log.
// A 16 MiB image budget covers 16 full transactions at the current descriptor
// limit without scaling memory use with the size of the journal.
// Admission uses the same limit so we can replay everything we commit.
// TODO: Adapt the budget to available memory and journal size, with a fallback
// for replaying logs committed under a larger budget.
const MAX_RECOVERY_ENTRIES: usize = (16 << 20) / BLOCK_SIZE;

type BlockImages = BTreeMap<Bid, UFrame>;
