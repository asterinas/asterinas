// SPDX-License-Identifier: MPL-2.0

//! Background reclamation of file-cache pages using second chance.
//!
//! A worker periodically checks free memory. Below a low watermark, it reclaims
//! eligible clean, unmapped pages in bounded scans, aiming to reach a higher watermark.
//!
//! Two queues separate scan rounds: `current` holds candidates for this round,
//! while new pages and retained candidates enter `next`.
//! When `current` is empty, the queues swap.
//!
//! New pages and cache accesses set a reference bit.
//! Scanning an eligible page with this bit set clears it and keeps the page for
//! another round; a page with the bit clear is reclaimed.
//! This gives recently accessed pages a second chance to stay cached.
//!
//! For eligible pages (`*` marks a set reference bit):
//! ```text
//! current [A*, B, C*] -> reclaim B; next [A, C]
//! access A            -> next [A*, C]
//! next round [A*, C]  -> reclaim C; next [A]
//! ```

use core::time::Duration;

use ostd::{
    mm::frame::linked_list::SharedFrameList,
    sync::{LocalIrqDisabled, Waiter},
};

use super::{CachePage, CachePageExt, CachePageMeta, Vmo, vmo::ReclaimResult};
use crate::{
    prelude::*,
    thread::{Thread, kernel_thread::ThreadOptions},
};

static ROOT: ReclaimDomain = ReclaimDomain::new();

const SCAN_PAGE_LIMIT: usize = 1024;

/// Starts the reclaim worker during initialization of the first kernel thread.
pub(in crate::vm) fn init_in_first_kthread() {
    ThreadOptions::new(worker).spawn();
}

/// Publishes a newly indexed page while its XArray lock is held.
pub(super) fn publish(page: &CachePage) {
    ROOT.publish(page);
}

/// Ends reclaim tracking, including if the scanner currently holds the page.
pub(super) fn cancel(page: &CachePage) {
    ROOT.cancel(page);
}

fn worker() {
    // Start below 10% and stop at 12.5% to avoid repeatedly toggling reclaim near
    // one threshold. Both watermarks include CPU-local free memory.
    const LOW_WATERMARK_DIVISOR: usize = 10;
    const HIGH_WATERMARK_DIVISOR: usize = 8;
    let total_size = crate::vm::mem_total();
    let low_watermark = total_size / LOW_WATERMARK_DIVISOR;
    let high_watermark = total_size / HIGH_WATERMARK_DIVISOR;
    let (sleep_waiter, _) = Waiter::new_pair();

    loop {
        const CHECK_INTERVAL: Duration = Duration::from_millis(100);
        let _ = sleep_waiter.wait_until_or_timeout(|| -> Option<()> { None }, &CHECK_INTERVAL);
        // Reading the total sums per-CPU counters, so keep it off the page-publication path.
        if osdk_frame_allocator::load_total_free_size() >= low_watermark {
            continue;
        }

        const MAX_PAGES_INSPECTED_PER_CHECK: usize = 32 * SCAN_PAGE_LIMIT;
        let mut inspected = 0;
        let mut round_progress = 0;
        while inspected < MAX_PAGES_INSPECTED_PER_CHECK
            && osdk_frame_allocator::load_total_free_size() < high_watermark
        {
            let scan = ROOT.scan();
            inspected += scan.inspected;
            round_progress += scan.removed + scan.referenced;
            if scan.inspected == 0 || (scan.round_finished && round_progress == 0) {
                break;
            }
            if scan.round_finished {
                round_progress = 0;
            }
            Thread::yield_now();
        }
    }
}

/// Candidate queues and second-chance scan coordination.
struct ReclaimDomain {
    queues: SpinLock<Queues, LocalIrqDisabled>,
}

struct Queues {
    current: SharedFrameList<CachePageMeta>,
    next: SharedFrameList<CachePageMeta>,
}

#[derive(Default)]
struct ScanResult {
    inspected: usize,
    removed: usize,
    referenced: usize,
    round_finished: bool,
}

impl ReclaimDomain {
    const fn new() -> Self {
        Self {
            queues: SpinLock::new(Queues {
                current: SharedFrameList::new(),
                next: SharedFrameList::new(),
            }),
        }
    }

    fn publish(&self, page: &CachePage) {
        page.metadata().mark_referenced();
        self.put_back(page.clone());
    }

    fn cancel(&self, page: &CachePage) {
        let removed = {
            let mut queues = self.queues.lock();
            page.metadata().cancel_reclaim();
            queues
                .current
                .remove(page)
                .or_else(|| queues.next.remove(page))
        };
        drop(removed);
    }

    fn put_back(&self, page: CachePage) {
        let rejected = {
            let mut queues = self.queues.lock();
            if page.metadata().is_cancelled() {
                Some(page)
            } else {
                queues.next.push_back(page).err()
            }
        };
        drop(rejected);
    }

    /// Inspects part of one round. Only the worker may scan the root domain.
    fn scan(&self) -> ScanResult {
        const SCAN_TIME_LIMIT: Duration = Duration::from_millis(2);
        let start = aster_time::read_monotonic_time();
        self.scan_until(|| {
            aster_time::read_monotonic_time().saturating_sub(start) >= SCAN_TIME_LIMIT
        })
    }

    fn scan_until(&self, mut should_stop_fn: impl FnMut() -> bool) -> ScanResult {
        {
            let mut queues = self.queues.lock();
            if queues.current.is_empty() {
                let Queues { current, next } = &mut *queues;
                core::mem::swap(current, next);
            }
        }

        let mut result = ScanResult::default();
        while result.inspected < SCAN_PAGE_LIMIT {
            if should_stop_fn() {
                break;
            }
            let page = self.queues.lock().current.pop_front();
            let Some(page) = page else { break };
            let mut candidate = PageRequeueGuard {
                domain: self,
                page: Some(page),
            };
            result.inspected += 1;

            let page = candidate.page.as_ref().unwrap();
            let outcome = page
                .metadata()
                .owner()
                .upgrade()
                .as_ref()
                .and_then(Vmo::as_backed_vmo)
                .map_or(ReclaimResult::Stale, |vmo| vmo.try_reclaim_page(page));
            match outcome {
                ReclaimResult::Removed | ReclaimResult::Stale => {
                    // Also prevents a stale isolated page from ever being republished.
                    self.cancel(page);
                    candidate.page.take();
                    result.removed += usize::from(outcome == ReclaimResult::Removed);
                }
                ReclaimResult::Referenced => result.referenced += 1,
                ReclaimResult::Mapped | ReclaimResult::Busy => (),
            }
        }
        result.round_finished = self.queues.lock().current.is_empty();
        result
    }
}

/// A guard that requeues its page on drop unless the page is taken.
struct PageRequeueGuard<'a> {
    domain: &'a ReclaimDomain,
    page: Option<CachePage>,
}

impl Drop for PageRequeueGuard<'_> {
    fn drop(&mut self) {
        if let Some(page) = self.page.take() {
            self.domain.put_back(page);
        }
    }
}
