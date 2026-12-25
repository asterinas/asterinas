// SPDX-License-Identifier: MPL-2.0

//! Filesystem operations on a running transaction.
//!
//! Each call to [`Journal::begin`](super::Journal::begin) returns a separate
//! [`Handle`]. All handles in a transaction contribute to the same set of
//! block images and revokes.

use alloc::collections::BTreeSet;

use aster_block::id::Bid;

use super::{TransactionId, journal::JournalInner};
use crate::{
    prelude::{Result, errno},
    vm::page_cache::{CachePageExt, LockedCachePage},
};

/// One filesystem operation's participation in the running transaction.
///
/// Share a handle with all helpers whose changes must commit together.
/// Each distinct home block costs one credit, even if the handle edits it
/// several times and then revokes it. Exceeding the reservation returns
/// `E2BIG` and leaves earlier changes intact.
///
/// The transaction cannot commit until all its handles finish. JBD2 cannot
/// roll back one handle's edits independently. Dropping a handle that made
/// changes without calling [`Self::finish`] aborts the journal.
#[must_use]
pub(in crate::fs) struct Handle<'j> {
    journal: &'j JournalInner,
    transaction_id: TransactionId,
    credits: usize,
    // A block shared with another handle counts toward this handle's
    // credits but occupies only one entry in the transaction.
    unused_reservations: usize,
    touched: BTreeSet<Bid>,
    is_finished: bool,
}

impl<'j> Handle<'j> {
    /// Returns the ID of the transaction this handle joined.
    ///
    /// The filesystem can save this ID under an inode lock so a concurrent
    /// `fsync` can find the transaction before [`Self::finish`] runs.
    pub(in crate::fs) fn transaction_id(&self) -> TransactionId {
        self.transaction_id
    }

    /// Returns how many additional distinct home blocks this handle can touch.
    ///
    /// Another handle may already have registered one of our blocks in the
    /// transaction. That saves a log slot but still costs us a credit.
    pub(in crate::fs) fn remaining_credits(&self) -> usize {
        self.credits - self.touched.len()
    }

    /// Edits the locked cache page for the home block identified by `home_bid`.
    ///
    /// Use a single initialized, attached page for each home block. Exclude
    /// user mappings and route all changes through handles. Keep the cache
    /// alive and the page mapping stable until checkpoint or a committed
    /// [revoke](Self::revoke).
    ///
    /// Make all changes inside `edit_fn`, even when replacing a whole block.
    /// An earlier transaction may still need the previous image. The edit
    /// becomes visible when the caller unlocks the page and can reach the
    /// home block only after commit.
    ///
    /// Validate the change first. The callback must take no filesystem or
    /// journal locks. Returning an error from it cannot undo the edit.
    pub(in crate::fs) fn edit<R>(
        &mut self,
        page: &LockedCachePage,
        home_bid: Bid,
        edit_fn: impl FnOnce(&LockedCachePage) -> R,
    ) -> Result<R> {
        self.check_credit(home_bid)?;

        if page.state().is_uninit() {
            return Err(errno!(EUCLEAN, "journal page is uninitialized"));
        }
        page.wait_until_finish_writing_back();
        self.journal
            .record_edit(home_bid, page, &mut self.unused_reservations)?;
        self.touched.insert(home_bid);
        page.set_managed_dirty();
        Ok(edit_fn(page))
    }

    /// Records a revoke for `home_bid` even if its page is no longer cached.
    ///
    /// Stop users of the block and journal its release in this transaction.
    /// The revoke replaces any edit to this block in the same transaction.
    /// Further edits return `EBUSY` until the revoke commits.
    /// Once committed, the revoke suppresses replay of older images of this block.
    /// After commit, discard the old cache entry and drain its I/O before reuse.
    pub(in crate::fs) fn revoke(&mut self, home_bid: Bid) -> Result<()> {
        self.check_credit(home_bid)?;
        self.journal
            .record_revoke(home_bid, &mut self.unused_reservations)?;
        self.touched.insert(home_bid);
        Ok(())
    }

    /// Releases unused credits and returns the transaction ID.
    ///
    /// This neither requests nor waits for a commit. Other handles may still
    /// edit pages in this transaction. Use
    /// [`Journal::wait_for_commit`](super::Journal::wait_for_commit) to wait
    /// for durability after releasing filesystem locks.
    pub(in crate::fs) fn finish(mut self) -> Result<TransactionId> {
        self.is_finished = true;
        self.journal.leave(self.unused_reservations)?;
        Ok(self.transaction_id)
    }

    pub(super) fn new(
        journal: &'j JournalInner,
        transaction_id: TransactionId,
        credits: usize,
    ) -> Self {
        Self {
            journal,
            transaction_id,
            credits,
            unused_reservations: credits,
            touched: BTreeSet::new(),
            is_finished: false,
        }
    }

    fn check_credit(&self, home_bid: Bid) -> Result<()> {
        self.journal.validate_home_block(home_bid)?;
        if self.touched.len() == self.credits && !self.touched.contains(&home_bid) {
            return Err(errno!(E2BIG, "journal handle has exhausted its credits"));
        }
        Ok(())
    }
}

impl Drop for Handle<'_> {
    fn drop(&mut self) {
        if self.is_finished {
            return;
        }
        if !self.touched.is_empty() {
            self.journal.abort(errno!(
                EIO,
                "unfinished journal handle dropped after changes"
            ));
        }
        let _ = self.journal.leave(self.unused_reservations);
    }
}
