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
    locked_page: Option<LockedCachePage>,
    // Number of unfinished fragments, including the zero-fill tail at EOF.
    remaining_fragment_count: usize,
    // First fragment failure, reported to all waiters once the count reaches zero.
    first_error: Option<IoError>,
}

/// A data range of one output page filled by pcluster processing.
pub(in super::super) struct PclusterOutputPageRange {
    // Completion task that owns the destination page lock.
    page_task: Arc<OutputPageTask>,
    // Source relative to the start of the pcluster output.
    pcluster_output_range_bytes: Range<usize>,
    // Destination relative to the start of the locked cache page.
    page_range_bytes: Range<usize>,
}

/// A zero-fill fragment for the part of a file-cache page beyond EOF.
pub(in super::super) struct ZeroFillPageRange {
    // Completion task that owns the destination page lock.
    page_task: Arc<OutputPageTask>,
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
    /// Creates the completion task for a locked page.
    ///
    /// Preparation sets its fragment count before registering the fragments.
    pub(in super::super) fn new(locked_page: LockedCachePage) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(OutputPageState {
                locked_page: Some(locked_page),
                remaining_fragment_count: 0,
                first_error: None,
            }),
            completed: WaitQueue::new(),
        })
    }

    /// Sets the number of fragments that will complete this page.
    ///
    /// Preparation sets the count before registering any fragment for processing.
    pub(in super::super) fn set_fragment_count(&self, fragment_count: usize) {
        self.state.lock().remaining_fragment_count = fragment_count;
    }

    fn copy_range(&self, page_range_bytes: Range<usize>, fragment_bytes: &[u8]) {
        let state = self.state.lock();
        let locked_page = state.locked_page.as_ref().unwrap();
        let mut writer = locked_page.writer();
        writer
            .skip(page_range_bytes.start)
            .limit(page_range_bytes.len());
        writer.write(&mut VmReader::from(fragment_bytes));
    }

    fn zero_range(&self, page_range_bytes: Range<usize>) {
        let state = self.state.lock();
        let locked_page = state.locked_page.as_ref().unwrap();
        let mut writer = locked_page.writer();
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

            let locked_page = state.locked_page.take().unwrap();
            if state.first_error.is_none() {
                locked_page.set_up_to_date();
            }
            // Release the page lock before a waiter can observe the final count.
            drop(locked_page);
        }
        self.completed.wake_all();
    }
}

impl PclusterOutputPageRange {
    /// Maps a range of pcluster output to its destination in the locked page.
    ///
    /// Data fragments use equal-length source and page ranges.
    /// Together with any zero-fill tail, the fragment ranges partition the page.
    pub(in super::super) fn new_data(
        page_task: Arc<OutputPageTask>,
        pcluster_output_range_bytes: Range<usize>,
        page_range_bytes: Range<usize>,
    ) -> Self {
        Self {
            page_task,
            pcluster_output_range_bytes,
            page_range_bytes,
        }
    }

    /// Returns the fragment's byte range within the pcluster output.
    pub(super) fn pcluster_output_range_bytes(&self) -> &Range<usize> {
        &self.pcluster_output_range_bytes
    }

    /// Copies a data fragment without reporting its completion.
    pub(super) fn write(&self, pcluster_output: &[u8]) {
        self.page_task.copy_range(
            self.page_range_bytes.clone(),
            &pcluster_output[self.pcluster_output_range_bytes.clone()],
        );
    }

    /// Reports this fragment's result to the page waiting for it.
    pub(super) fn finish(self, result: Result<(), IoError>) {
        self.page_task.finish_one(result);
    }
}

impl ZeroFillPageRange {
    /// Describes the part of the last page that must be zeroed beyond EOF.
    pub(in super::super) fn new(
        page_task: Arc<OutputPageTask>,
        page_range_bytes: Range<usize>,
    ) -> Self {
        Self {
            page_task,
            page_range_bytes,
        }
    }

    /// Zeroes this EOF tail and reports its completion.
    pub(in super::super) fn zero_and_finish(self) {
        let Self {
            page_task,
            page_range_bytes,
        } = self;
        page_task.zero_range(page_range_bytes);
        page_task.finish_one(Ok(()));
    }
}
