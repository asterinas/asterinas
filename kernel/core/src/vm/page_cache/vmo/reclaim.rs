// SPDX-License-Identifier: MPL-2.0

//! Candidate eligibility and cache removal under the VMO's locks.

#![short_vis_path::add(page_cache)]

use ostd::mm::HasPaddr;

use super::{BackedVmo, VmoFlags};
use crate::{
    prelude::*,
    vm::page_cache::{CachePage, CachePageExt, Vmo, reclaim},
};

/// The outcome of inspecting one reclaim candidate.
#[derive(Debug, Eq, PartialEq)]
pub(in page_cache) enum ReclaimResult {
    /// The page was detached from its VMO and removed from reclaim tracking.
    Removed,
    /// The owner or its backend is gone, tracking was cancelled, or the page
    /// was evicted or replaced in the VMO.
    Stale,
    /// A registered shared or private mapping range covers the page's VMO offset.
    Mapped,
    /// The page was recently accessed and is retained for another scan.
    /// Its reference hint has been cleared.
    Referenced,
    /// A required lock is unavailable, the page is dirty or uninitialized,
    /// writeback is in progress, or the VMO is excluded from reclaim.
    Busy,
}

impl BackedVmo<'_> {
    /// Checks whether the VMO flags allow reclaiming individual pages.
    pub(super) fn is_reclaimable(&self) -> bool {
        !self.flags.intersects(VmoFlags::DMA | VmoFlags::CONTIGUOUS)
    }

    /// Attempts to remove an unmapped, initialized, clean candidate without waiting.
    ///
    /// Lock order is rmap, page, XArray, then reclaim queues. The scanner must
    /// release the queue lock before entering here. Keeping rmap locked through
    /// removal prevents a new mapping from covering the candidate in between.
    pub(in page_cache) fn try_reclaim_page(&self, page: &CachePage) -> ReclaimResult {
        if page.metadata().is_cancelled() {
            return ReclaimResult::Stale;
        }
        let Some(rmap) = self.rmap.try_lock() else {
            return ReclaimResult::Busy;
        };
        let Some(locked_page) = page.try_lock_guard() else {
            return ReclaimResult::Busy;
        };
        if locked_page.state().is_evicted() {
            return ReclaimResult::Stale;
        }
        if !self.is_reclaimable()
            || !locked_page.state().is_up_to_date()
            || locked_page.is_writing_back()
        {
            return ReclaimResult::Busy;
        }

        let index = page.metadata().index();
        if rmap.covers_offset(index * PAGE_SIZE) {
            return ReclaimResult::Mapped;
        }
        if page.metadata().take_referenced() {
            return ReclaimResult::Referenced;
        }

        let mut pages = self.pages.lock();
        let mut cursor = pages.cursor_mut(index as u64);
        if !cursor
            .load()
            .is_some_and(|entry| entry.paddr() == page.paddr())
        {
            return ReclaimResult::Stale;
        }
        locked_page.set_evicted();
        let removed_page = cursor.remove().unwrap();
        reclaim::cancel(&removed_page);
        ReclaimResult::Removed
    }
}

impl Vmo {
    /// Releases all pages when the last VMO handle is dropped.
    pub(super) fn clear_pages(&self) {
        let mut pages = self.pages.lock();
        // Anonymous VMOs never publish pages. A VMO whose backend has
        // expired may still have pages in the reclaim queues.
        if self.has_backend() {
            let mut cursor = pages.cursor(0);
            loop {
                if let Some(page) = cursor.load() {
                    reclaim::cancel(&page);
                }
                if cursor.next_present().is_none() {
                    break;
                }
            }
        }
        pages.clear();
    }
}
