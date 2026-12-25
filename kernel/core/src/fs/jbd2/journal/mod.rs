// SPDX-License-Identifier: MPL-2.0

//! Transaction admission and progress for a mounted journal.
//!
//! At most one transaction accepts new handles. A commit request, the commit
//! deadline, or a shortage of log space closes it to new handles. Existing
//! handles may still edit pages until they finish.
//!
//! The worker moves that transaction from `running` to `committing` before
//! admitting the next one. A new writer can then find the earlier image
//! under the page lock and preserve it if the worker still needs it.

use alloc::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
use core::time::Duration;

use aster_block::id::Bid;
use ostd::{
    mm::HasPaddr,
    sync::{Mutex, WaitQueue},
    timer::Jiffies,
};

use super::{
    Handle, JournalOptions, JournalStorage, MAX_RECOVERY_ENTRIES, TransactionId, format, log::Log,
    page::JournalPage,
};
use crate::{
    prelude::{Error, Result, errno},
    vm::page_cache::{CachePageExt, ErrorRecord, LockedCachePage},
};

mod worker;

/// The journal state shared by transaction handles and the worker.
pub(super) struct JournalInner {
    io: Arc<dyn JournalStorage>,
    write_errors: Arc<ErrorRecord>,
    options: JournalOptions,
    ring_slots: usize,
    // An editor may take the state lock while holding the page lock.
    // Release the state lock before taking a page lock, waiting for data, or doing I/O.
    state: Mutex<State>,
    changed: WaitQueue,
}

impl JournalInner {
    pub(super) fn new(
        io: Arc<dyn JournalStorage>,
        write_errors: Arc<ErrorRecord>,
        options: JournalOptions,
        log: &Log,
    ) -> Self {
        Self {
            io,
            write_errors,
            options,
            ring_slots: log.ring_slots(),
            state: Mutex::new(State::default()),
            changed: WaitQueue::new(),
        }
    }

    pub(super) fn credit_limit(&self) -> usize {
        self.ring_slots
            .saturating_sub(reserved_log_slots(0) + 1)
            .min(format::MAX_DESCRIPTOR_TAGS)
            .min(MAX_RECOVERY_ENTRIES)
    }

    pub(super) fn begin(&self, credits: usize) -> Result<Handle<'_>> {
        let limit = self.credit_limit();
        if credits == 0 || credits > limit {
            return Err(errno!(E2BIG, "invalid journal credit reservation"));
        }

        self.changed.wait_until(|| {
            let mut state = self.state.lock();
            if state.failure.is_some() {
                return Some(Err(errno!(EIO, "journal aborted")));
            }
            if state.is_closing {
                return Some(Err(errno!(ESHUTDOWN, "journal is shutting down")));
            }

            let mut nr_blocks = credits;
            if let Some(running) = &mut state.running {
                // The worker may be blocked in an older commit past this deadline.
                if !running.is_sealing && Jiffies::elapsed().as_duration() >= running.deadline {
                    running.is_sealing = true;
                    self.changed.wake_all();
                }
                if running.is_sealing {
                    return None;
                }
                nr_blocks += running.reserved;
            }

            // Leave one slot free for the end marker.
            let fits = nr_blocks <= limit
                && nr_blocks <= MAX_RECOVERY_ENTRIES - state.retained_blocks
                && reserved_log_slots(nr_blocks) < self.ring_slots - state.reserved_slots;
            if !fits {
                if let Some(running) = &mut state.running {
                    running.is_sealing = true;
                    self.changed.wake_all();
                }
                return None;
            }

            if state.running.is_none() {
                let Some(transaction_id) = state.issued.checked_add(1) else {
                    return Some(Err(errno!(EOVERFLOW, "journal transaction ID overflow")));
                };
                let deadline = Jiffies::elapsed()
                    .as_duration()
                    .saturating_add(self.options.commit_interval);
                state.issued = transaction_id;
                state.running = Some(Transaction::new(transaction_id, deadline));
                self.changed.wake_all();
            }
            let running = state.running.as_mut().unwrap();
            running.reserved = nr_blocks;
            running.handles += 1;
            Some(Ok(Handle::new(self, running.transaction_id, credits)))
        })
    }

    pub(super) fn healthy(&self) -> Result<()> {
        self.state.lock().healthy()
    }

    pub(super) fn validate_home_block(&self, home_bid: Bid) -> Result<()> {
        if !self.io.is_valid_home_block(home_bid) {
            return Err(errno!(EUCLEAN, "invalid journal home block"));
        }
        Ok(())
    }

    /// Registers the cache page for `home_bid` while the page lock protects the old image.
    pub(super) fn record_edit(
        &self,
        home_bid: Bid,
        page: &LockedCachePage,
        unused_reservations: &mut usize,
    ) -> Result<()> {
        if !page.is_attached() {
            return Err(errno!(EUCLEAN, "journal page is detached"));
        }
        let mapping = page
            .metadata()
            .owner()
            .upgrade()
            .ok_or_else(|| errno!(EUCLEAN, "journal page has no mapping"))?;
        let backed = mapping
            .as_backed_vmo()
            .ok_or_else(|| errno!(EUCLEAN, "journal page has no backing store"))?;
        if !Arc::ptr_eq(backed.fs_error_record(), &self.write_errors) {
            return Err(errno!(
                EUCLEAN,
                "journal page belongs to another filesystem"
            ));
        }

        let mut state = self.state.lock();
        state.healthy()?;
        let running = state.running.as_ref().unwrap();
        if state.is_revoke_committing(home_bid) || running.revokes.contains(&home_bid) {
            return Err(errno!(EBUSY, "home block has an uncommitted revoke"));
        }

        // The first edit already preserved any previous version.
        if let Some(entry) = running.pages.get(&home_bid) {
            if entry.page.paddr() != page.paddr() {
                return Err(errno!(EUCLEAN, "home block is bound to another page"));
            }
            return Ok(());
        }
        if let Some(committing) = &state.committing
            && committing.pages.contains_key(&home_bid)
        {
            let committing = committing.clone();
            drop(state);
            committing.pages[&home_bid].preserve(page)?;
            drop(committing);
            state = self.state.lock();
            state.healthy()?;
        } else if page.state().is_managed_dirty() {
            // An outstanding edit already bound this page to a different home block.
            return Err(errno!(EUCLEAN, "page is bound to another home block"));
        }

        // The caller holds the page lock and excludes freeing or remapping
        // the block. Its handle keeps the same transaction running.
        let running = state.running.as_mut().unwrap();
        running
            .pages
            .insert(home_bid, JournalPage::new((*page).clone()));
        *unused_reservations -= 1;
        Ok(())
    }

    /// Replaces any edit to this home block with a revoke.
    pub(super) fn record_revoke(
        &self,
        home_bid: Bid,
        unused_reservations: &mut usize,
    ) -> Result<()> {
        let mut state = self.state.lock();
        state.healthy()?;
        if state.is_revoke_committing(home_bid) {
            return Err(errno!(EBUSY, "home block has an uncommitted revoke"));
        }
        let running = state.running.as_mut().unwrap();
        let removed = running.pages.remove(&home_bid);
        if running.revokes.insert(home_bid) && removed.is_none() {
            *unused_reservations -= 1;
        }
        // Release the frame and any snapshot outside the journal lock.
        drop(state);
        drop(removed);
        Ok(())
    }

    pub(super) fn leave(&self, unused_reservations: usize) -> Result<()> {
        let mut state = self.state.lock();
        // Abort can discard the transaction while handles are still unwinding.
        state.healthy()?;
        let running = state.running.as_mut().unwrap();
        running.handles -= 1;
        running.reserved -= unused_reservations;
        self.changed.wake_all();
        Ok(())
    }

    pub(super) fn wait_for_commit(&self, transaction_id: TransactionId) -> Result<()> {
        {
            let mut state = self.state.lock();
            if transaction_id > state.issued {
                return Err(errno!(EINVAL, "journal transaction ID has not been issued"));
            }
            if state.committed >= transaction_id {
                return Ok(());
            }
            state.healthy()?;
            // Waiting on an older commit must leave the current transaction open.
            if let Some(running) = &mut state.running
                && running.transaction_id == transaction_id
                && !running.is_sealing
            {
                running.is_sealing = true;
                self.changed.wake_all();
            }
        }
        self.wait_until(|state| state.committed >= transaction_id)
    }

    pub(super) fn flush(&self) -> Result<()> {
        let target = {
            let mut state = self.state.lock();
            if state.reclaimed == state.issued {
                return Ok(());
            }
            state.healthy()?;
            // Seal and snapshot together so later writers join a new transaction.
            // A concurrent flush can raise the worker's target without changing ours.
            state.seal_running();
            state.checkpoint_requested = state.issued;
            state.issued
        };
        self.changed.wake_all();
        self.wait_until(|state| state.reclaimed >= target)
    }

    fn wait_until(&self, reached_fn: impl Fn(&State) -> bool) -> Result<()> {
        self.changed.wait_until(|| {
            let state = self.state.lock();
            if reached_fn(&state) {
                Some(Ok(()))
            } else {
                state.failure.map(Err)
            }
        })
    }

    pub(super) fn abort(&self, error: Error) {
        self.state.lock().failure.get_or_insert(error);
        self.changed.wake_all();
    }

    pub(super) fn shutdown(&self) -> Result<()> {
        {
            let mut state = self.state.lock();
            state.is_closing = true;
            state.seal_running();
        }
        self.changed.wake_all();
        self.changed.wait_until(|| {
            let state = self.state.lock();
            state.has_exited.then(|| state.healthy())
        })
    }
}

#[derive(Default)]
struct State {
    running: Option<Transaction>,
    // Only one transaction can log block images at a time.
    // Writers consult its page map under the page lock before editing.
    committing: Option<Arc<Transaction>>,
    retained_blocks: usize,
    reserved_slots: usize,
    /// The last transaction started by a filesystem operation.
    issued: TransactionId,
    /// The last transaction whose commit record is durable.
    committed: TransactionId,
    /// The last transaction whose log space is reusable.
    reclaimed: TransactionId,
    /// The latest checkpoint requested by a flush.
    checkpoint_requested: TransactionId,
    failure: Option<Error>,
    is_closing: bool,
    has_exited: bool,
}

impl State {
    fn healthy(&self) -> Result<()> {
        self.failure.map_or(Ok(()), Err)
    }

    fn is_revoke_committing(&self, home_bid: Bid) -> bool {
        self.committing
            .as_ref()
            .is_some_and(|tx| tx.revokes.contains(&home_bid))
    }

    fn seal_running(&mut self) {
        if let Some(running) = &mut self.running {
            running.is_sealing = true;
        }
    }

    fn deadline(&self) -> Option<Duration> {
        self.running
            .as_ref()
            .filter(|tx| !tx.is_sealing)
            .map(|tx| tx.deadline)
    }
}

struct Transaction {
    transaction_id: TransactionId,
    deadline: Duration,
    is_sealing: bool,
    handles: usize,
    // Unspent reservations of active handles plus distinct entries already registered.
    reserved: usize,
    pages: BTreeMap<Bid, JournalPage>,
    revokes: BTreeSet<Bid>,
}

impl Transaction {
    fn new(transaction_id: TransactionId, deadline: Duration) -> Self {
        Self {
            transaction_id,
            deadline,
            is_sealing: false,
            handles: 0,
            reserved: 0,
            pages: BTreeMap::new(),
            revokes: BTreeSet::new(),
        }
    }

    fn contains(&self, home_bid: Bid) -> bool {
        self.pages.contains_key(&home_bid) || self.revokes.contains(&home_bid)
    }
}

// Each transaction reserves a descriptor and a commit in addition to its payload blocks.
// A revoke record fits in the payload slot released by its first revoked block.
fn reserved_log_slots(nr_blocks: usize) -> usize {
    nr_blocks + 2
}
