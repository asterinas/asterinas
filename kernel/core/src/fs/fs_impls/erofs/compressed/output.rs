// SPDX-License-Identifier: MPL-2.0

//! Output-page ownership shared by independently completed pcluster fragments.
//!
//! The inode backend creates an [`OutputPageTask`] for each locked cache page,
//! splits valid contents into [`PclusterOutputPageRange`] data fragments,
//! and represents an optional EOF tail with [`ZeroFillPageRange`].
//! Pcluster jobs fill and finish data fragments,
//! while the task tracks failures and completion,
//! marks successful pages up to date,
//! and releases the page after all fragments finish.

use core::ops::Range;

use io_util::{IoError, batch::IoCompletion};
use ostd::{
    mm::{VmReader, io::util::HasVmReaderWriter},
    sync::WaitQueue,
};

use crate::{
    prelude::{Arc, Mutex},
    vm::page_cache::LockedCachePage,
};

/// Completion of a locked cache page shared by all its data and zero-fill fragments.
pub(in super::super) struct OutputPageTask {
    // Serializes fragment writes and completion on this page.
    state: Mutex<OutputPageState>,
    // Woken after the last fragment releases the page lock.
    completed: WaitQueue,
}

struct OutputPageState {
    // Held until every fragment finishes, even if an earlier one failed.
    page: Option<LockedCachePage>,
    // Number of unfinished fragments, including the zero-fill tail at EOF.
    remaining_fragment_count: usize,
    // First fragment failure, reported to all waiters once the count reaches zero.
    first_error: Option<IoError>,
}

/// A data range of one output page filled by pcluster processing.
pub(in super::super) struct PclusterOutputPageRange {
    // Completion task that owns the destination page lock.
    page: Arc<OutputPageTask>,
    // Source relative to the start of the pcluster output.
    source_range_bytes: Range<usize>,
    // Destination relative to the start of the locked cache page.
    page_range_bytes: Range<usize>,
}

/// A range beyond EOF that is zeroed after pcluster groups are registered.
pub(in super::super) struct ZeroFillPageRange {
    // Completion task that owns the destination page lock.
    page: Arc<OutputPageTask>,
    // Destination relative to the start of the locked cache page.
    page_range_bytes: Range<usize>,
}

impl IoCompletion for OutputPageTask {
    fn wait(&self) -> Result<(), IoError> {
        self.completed.wait_until(|| {
            let state = self.state.lock();
            (state.remaining_fragment_count == 0).then(|| state.first_error.map_or(Ok(()), Err))
        })
    }
}

impl OutputPageTask {
    /// Takes ownership of the page lock until all its fragments finish.
    ///
    /// Page preparation counts every data fragment and any zero-fill tail before submitting work.
    /// The count must be nonzero, and each fragment must report completion exactly once.
    pub(in super::super) fn new(page: LockedCachePage, fragment_count: usize) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(OutputPageState {
                page: Some(page),
                remaining_fragment_count: fragment_count,
                first_error: None,
            }),
            completed: WaitQueue::new(),
        })
    }

    fn copy_range(&self, page_range_bytes: Range<usize>, bytes: &[u8]) {
        let state = self.state.lock();
        let page = state.page.as_ref().unwrap();
        let mut writer = page.writer();
        writer
            .skip(page_range_bytes.start)
            .limit(page_range_bytes.len());
        writer.write(&mut VmReader::from(bytes));
    }

    fn zero_range(&self, page_range_bytes: Range<usize>) {
        let state = self.state.lock();
        let page = state.page.as_ref().unwrap();
        let mut writer = page.writer();
        writer
            .skip(page_range_bytes.start)
            .limit(page_range_bytes.len());
        writer.fill_zeros(page_range_bytes.len());
    }

    fn finish_one(&self, result: Result<(), IoError>) {
        {
            let mut state = self.state.lock();
            if let Err(error) = result {
                state.first_error.get_or_insert(error);
            }
            state.remaining_fragment_count -= 1;
            if state.remaining_fragment_count != 0 {
                return;
            }

            let page = state.page.take().unwrap();
            if state.first_error.is_none() {
                page.set_up_to_date();
            }
            // Release the page lock before a waiter can observe the final count.
            drop(page);
        }
        self.completed.wake_all();
    }
}

impl PclusterOutputPageRange {
    /// Returns the range in decoded data for a data fragment.
    pub(super) fn source_range_bytes(&self) -> &Range<usize> {
        &self.source_range_bytes
    }

    /// Maps a range of pcluster output to its destination in the locked page.
    ///
    /// Data fragments use equal-length source and page ranges.
    /// Together with any zero-fill tail, the fragment ranges partition the page.
    pub(in super::super) fn new_data(
        page: Arc<OutputPageTask>,
        source_range_bytes: Range<usize>,
        page_range_bytes: Range<usize>,
    ) -> Self {
        Self {
            page,
            source_range_bytes,
            page_range_bytes,
        }
    }

    /// Copies a data fragment without reporting its completion.
    pub(super) fn write(&self, source: &[u8]) {
        self.page.copy_range(
            self.page_range_bytes.clone(),
            &source[self.source_range_bytes.clone()],
        );
    }

    /// Reports this fragment's result to the page waiting for it.
    pub(super) fn finish(self, result: Result<(), IoError>) {
        self.page.finish_one(result);
    }
}

impl ZeroFillPageRange {
    /// Describes the part of the last page that must be zeroed beyond EOF.
    pub(in super::super) fn new(page: Arc<OutputPageTask>, page_range_bytes: Range<usize>) -> Self {
        Self {
            page,
            page_range_bytes,
        }
    }

    /// Zeroes this EOF tail and reports its completion.
    pub(in super::super) fn zero_and_finish(self) {
        let Self {
            page,
            page_range_bytes,
        } = self;
        page.zero_range(page_range_bytes);
        page.finish_one(Ok(()));
    }
}
