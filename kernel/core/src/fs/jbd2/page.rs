// SPDX-License-Identifier: MPL-2.0

//! Sources of block images for the committing transaction.
//!
//! Two transactions can share a cache page. Each has its own [`JournalPage`]
//! so the committing transaction can keep its image while the next one
//! edits the page.

use core::mem;

use ostd::{
    mm::{HasPaddr, UFrame},
    sync::Mutex,
};

use crate::{
    prelude::{Result, errno},
    util,
    vm::page_cache::{CachePage, CachePageExt, LockedCachePage},
};

/// One transaction's view of a journaled cache page.
pub(super) struct JournalPage {
    pub(super) page: CachePage,
    source: Mutex<LogSource>,
}

/// The source of the block image for this transaction's log write.
enum LogSource {
    /// The live cache page still holds the image.
    Original,
    /// A later writer saved the image before editing the live page.
    Snapshot(UFrame),
    /// The worker has taken the image. The write may still be in flight.
    Submitted,
}

impl JournalPage {
    pub(super) fn new(page: CachePage) -> Self {
        Self {
            page,
            source: Mutex::new(LogSource::Original),
        }
    }

    /// Preserves the block image under the page lock before a later edit.
    ///
    /// If the worker took the original page first, its log write completes
    /// before the next writer acquires the lock, so no copy is needed.
    pub(super) fn preserve(&self, locked: &LockedCachePage) -> Result<()> {
        if locked.paddr() != self.page.paddr() {
            return Err(errno!(EUCLEAN, "home block is bound to another page"));
        }

        let mut source = self.source.lock();
        if matches!(*source, LogSource::Original) {
            // A managed page cannot be reclaimed before log submission.
            *source = LogSource::Snapshot(util::duplicate_frame(locked)?);
        }

        Ok(())
    }

    /// Takes the log payload from the cache page or a private snapshot.
    ///
    /// For zero-copy I/O the completion callback must release the page lock after DMA.
    pub(super) fn take_payload(&self) -> (UFrame, Option<LockedCachePage>) {
        let page = self.page.clone().lock();
        match mem::replace(&mut *self.source.lock(), LogSource::Submitted) {
            LogSource::Original => (page.clone().into(), Some(page)),
            LogSource::Snapshot(frame) => (frame, None),
            LogSource::Submitted => unreachable!("each payload is logged once"),
        }
    }
}
