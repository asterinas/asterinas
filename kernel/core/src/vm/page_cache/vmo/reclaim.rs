// SPDX-License-Identifier: MPL-2.0

//! Candidate eligibility and cache removal under the VMO's locks.

#![short_vis_path::add(page_cache)]

use ostd::mm::HasPaddr;

use super::{Vmo, VmoFlags};
use crate::{
    prelude::*,
    vm::page_cache::{CachePage, CachePageExt, reclaim},
};

/// The outcome of inspecting one reclaim candidate.
#[derive(Debug, Eq, PartialEq)]
pub(in page_cache) enum ReclaimResult {
    /// The page was detached from its VMO and removed from reclaim tracking.
    Removed,
    /// The page's owner is gone, its tracking was cancelled, or it was evicted
    /// or replaced in the VMO.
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

impl Vmo {
    /// Checks whether individual pages can be restored from the backend.
    pub(super) fn is_reclaimable(&self) -> bool {
        self.has_backend() && !self.flags.intersects(VmoFlags::DMA | VmoFlags::CONTIGUOUS)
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

    /// Ends reclaim tracking when the last logical owner releases its contents.
    pub(super) fn clear_pages(&self) {
        let mut pages = self.pages.lock();
        let mut cursor = pages.cursor_mut(0);
        loop {
            if let Some(page) = cursor.load() {
                reclaim::cancel(&page);
            }
            if cursor.next_present().is_none() {
                break;
            }
        }
        pages.clear();
    }
}
