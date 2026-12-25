// SPDX-License-Identifier: MPL-2.0

//! Commit and checkpoint work for one mounted journal.
//!
//! The worker owns the circular [`Log`] and a queue of committed transactions
//! awaiting checkpoint. It reclaims the oldest transaction first. If a
//! newer edit or revoke blocks that checkpoint, the worker must process
//! the newer commit before retrying the checkpoint.

use alloc::{
    collections::{BTreeMap, VecDeque},
    sync::Arc,
    vec::Vec,
};

use aster_block::id::Bid;
use keyable_arc::KeyableWeak;
use ostd::timer::Jiffies;

use super::{
    super::{
        BLOCK_SIZE, TransactionId,
        device::MAX_PENDING_WRITES,
        log::{Log, LogRange},
    },
    JournalInner, Transaction, reserved_log_slots,
};
use crate::{
    prelude::{Result, errno},
    time::wait::WaitTimeout,
    vm::page_cache::{CachePageExt, ErrorObserver, Vmo},
};

// Let a second commit supersede writes to home blocks shared with the first.
// Once two commits await checkpoint, prioritize reclaiming log space.
// A conflicting edit may still need to commit before checkpoint can proceed.
// TODO: Adjust this threshold automatically based on free log space and writeback progress.
const MAX_COMMITTED_BACKLOG: usize = 2;

impl JournalInner {
    pub(in crate::fs::jbd2) fn run(&self, mut log: Log) {
        // Wake waiters even on unwind.
        let mut exit = WorkerExit {
            journal: self,
            result: Err(errno!(EIO, "journal worker exited unexpectedly")),
        };
        let mut queue = VecDeque::new();
        let mut errors = self.write_errors.sample();
        exit.result = loop {
            let result = match self.next_work(&queue) {
                Work::Commit(tx) => self.commit(&mut log, &mut queue, tx),
                Work::Checkpoint => self.checkpoint(&mut log, &mut queue, &mut errors),
                Work::Stop => break Ok(()),
                Work::Recheck => continue,
            };
            if result.is_err() {
                break result;
            }
        };
    }

    fn next_work(&self, queue: &VecDeque<Checkpoint>) -> Work {
        let deadline = self.state.lock().deadline();
        let poll_fn = || {
            let mut state = self.state.lock();
            if state.failure.is_some() {
                return Some(Work::Stop);
            }
            let urgent = queue.len() >= MAX_COMMITTED_BACKLOG
                || state.checkpoint_requested > state.reclaimed;
            let blocked = queue
                .front()
                .is_some_and(|oldest| state.running.as_ref().is_some_and(|tx| oldest.overlaps(tx)));
            if urgent && !queue.is_empty() && !blocked {
                return Some(Work::Checkpoint);
            }
            if let Some(running) = &mut state.running {
                running.is_sealing |=
                    (blocked && urgent) || Jiffies::elapsed().as_duration() >= running.deadline;
                if running.is_sealing && running.handles == 0 {
                    let tx = Arc::new(state.running.take().unwrap());
                    // Publish before reopening admission. Any later editor
                    // must now preserve the bytes needed by this commit.
                    let nr_blocks = tx.pages.len() + tx.revokes.len();
                    state.retained_blocks += nr_blocks;
                    state.reserved_slots += reserved_log_slots(nr_blocks);
                    state.committing = Some(tx.clone());
                    return Some(Work::Commit(tx));
                }
            }
            if !queue.is_empty() && !blocked {
                return Some(Work::Checkpoint);
            }
            if state.is_closing && state.running.is_none() {
                return Some(Work::Stop);
            }
            (state.deadline() != deadline).then_some(Work::Recheck)
        };
        match deadline {
            Some(end) => self
                .changed
                .wait_until_or_timeout(
                    poll_fn,
                    &end.saturating_sub(Jiffies::elapsed().as_duration()),
                )
                .unwrap_or(Work::Recheck),
            None => self.changed.wait_until(poll_fn),
        }
    }

    fn commit(
        &self,
        log: &mut Log,
        queue: &mut VecDeque<Checkpoint>,
        tx: Arc<Transaction>,
    ) -> Result<()> {
        self.changed.wake_all();
        self.healthy()?;
        let range = log.append(self.io.as_ref(), &tx.pages, &tx.revokes)?;

        // Only a durable replacement (including a revoke) can take over
        // responsibility from an older transaction.
        for older in queue.iter_mut() {
            older.remove_superseded(&tx);
        }
        for (&home_bid, entry) in &tx.pages {
            let page = entry.page.lock_guard();
            let state = self.state.lock();
            state.healthy()?;
            if !state
                .running
                .as_ref()
                .is_some_and(|next| next.contains(home_bid))
            {
                debug_assert!(page.state().is_managed_dirty());
                page.set_dirty();
            }
        }
        queue.push_back(Checkpoint::new(&tx, range));
        let mut state = self.state.lock();
        state.healthy()?;
        // Reopen revoked blocks for edits only after removing their older
        // pending writes, in the same critical section that publishes the commit.
        state.committing = None;
        state.committed = tx.transaction_id;
        self.changed.wake_all();
        Ok(())
    }

    fn checkpoint(
        &self,
        log: &mut Log,
        queue: &mut VecDeque<Checkpoint>,
        errors: &mut ErrorObserver,
    ) -> Result<()> {
        let oldest = queue.front().unwrap();
        // A concurrent editor can change DIRTY back to MANAGED_DIRTY. VM
        // writeback then skips that page. Recheck ownership after waiting.
        oldest.writeback()?;
        {
            let state = self.state.lock();
            state.healthy()?;
            if state.running.as_ref().is_some_and(|tx| oldest.overlaps(tx)) {
                return Ok(());
            }
        }
        if !oldest.pending.is_empty() {
            self.io.flush()?;
        }
        // A failed background write can leave a clean page. Observe errors
        // since mount, including writes not submitted by this worker.
        self.write_errors.check_and_update(errors)?;
        self.healthy()?;
        log.retire(self.io.as_ref(), &oldest.range)?;
        let oldest = queue.pop_front().unwrap();
        let mut state = self.state.lock();
        state.healthy()?;
        state.retained_blocks -= oldest.nr_blocks;
        state.reserved_slots -= reserved_log_slots(oldest.nr_blocks);
        state.reclaimed = oldest.transaction_id;
        self.changed.wake_all();
        Ok(())
    }
}

enum Work {
    Commit(Arc<Transaction>),
    Checkpoint,
    Stop,
    Recheck,
}

/// A home block awaiting writeback through its original cache mapping.
///
/// A newer transaction can supersede the update by targeting the same `home_bid`.
/// Writeback locates the page by its VMO and `page_index`.
struct CheckpointPage {
    home_bid: Bid,
    page_index: usize,
}

struct Checkpoint {
    transaction_id: TransactionId,
    range: LogRange,
    // Each VMO has a nonempty list of pages sorted by page index.
    pending: BTreeMap<KeyableWeak<Vmo>, Vec<CheckpointPage>>,
    // Count revokes and superseded images until the on-disk tail moves.
    nr_blocks: usize,
}

impl Checkpoint {
    fn new(tx: &Transaction, range: LogRange) -> Self {
        let mut pending = BTreeMap::<_, Vec<_>>::new();
        for (&home_bid, entry) in &tx.pages {
            let meta = entry.page.metadata();
            pending
                .entry(KeyableWeak::from(meta.owner().clone()))
                .or_default()
                .push(CheckpointPage {
                    home_bid,
                    page_index: meta.index(),
                });
        }
        // The transaction orders pages by home block, which can differ
        // from the order needed to flush contiguous ranges in a VMO.
        for pages in pending.values_mut() {
            pages.sort_unstable_by_key(|page| page.page_index);
        }

        Self {
            transaction_id: tx.transaction_id,
            range,
            pending,
            nr_blocks: tx.pages.len() + tx.revokes.len(),
        }
    }

    fn remove_superseded(&mut self, tx: &Transaction) {
        self.pending.retain(|_, pages| {
            pages.retain(|page| !tx.contains(page.home_bid));
            !pages.is_empty()
        });
    }

    fn writeback(&self) -> Result<()> {
        for (owner, pages) in &self.pending {
            let vmo: Arc<Vmo> = owner
                .upgrade()
                .ok_or_else(|| errno!(EIO, "journal page mapping no longer exists"))?
                .into();
            if pages.last().unwrap().page_index >= vmo.size() / BLOCK_SIZE {
                return Err(errno!(EUCLEAN, "checkpoint range exceeds the page mapping"));
            }
            let mapping = vmo
                .as_backed_vmo()
                .ok_or_else(|| errno!(EIO, "checkpoint mapping has no backing store"))?;
            for run in pages.chunk_by(|left, right| left.page_index + 1 == right.page_index) {
                for batch in run.chunks(MAX_PENDING_WRITES) {
                    let start = batch[0].page_index * BLOCK_SIZE;
                    let end = start + batch.len() * BLOCK_SIZE;
                    mapping.flush_dirty_pages(&(start..end))?;
                }
            }
        }
        Ok(())
    }

    fn overlaps(&self, tx: &Transaction) -> bool {
        self.pending
            .values()
            .flatten()
            .any(|page| tx.contains(page.home_bid))
    }
}

struct WorkerExit<'a> {
    journal: &'a JournalInner,
    result: Result<()>,
}

impl Drop for WorkerExit<'_> {
    fn drop(&mut self) {
        let mut state = self.journal.state.lock();
        if let Err(error) = self.result {
            state.failure.get_or_insert(error);
        }
        state.has_exited = true;
        // Release pages retained by aborted transactions outside the state lock.
        let abandoned = (state.committing.take(), state.running.take());
        drop(state);
        self.journal.changed.wake_all();
        drop(abandoned);
    }
}
