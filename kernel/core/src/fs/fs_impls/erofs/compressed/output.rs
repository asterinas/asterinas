// SPDX-License-Identifier: MPL-2.0

//! Output page ownership and completion for compressed reads.
//!
//! Each [`OutputPageFragment`] maps a range of pcluster output
//! to a range in a cache page.
//! The inode backend and all fragments of that page share an [`OutputPageTask`].
//!
//! The task keeps the page locked until preparation and all fragments finish.
//! It marks the page up to date on success and unlocks it before notifying waiters.

#![short_vis_path::add(erofs)]

use core::{
    ops::Range,
    sync::atomic::{AtomicBool, Ordering},
};

use io_util::{IoError, batch::IoCompletion};
use ostd::{
    mm::{self, VmReader, io::util::HasVmReaderWriter},
    sync::WaitQueue,
};
use spin::Once;

use crate::{prelude::Arc, vm::page_cache::LockedCachePage};

/// The part of an output page filled by one pcluster.
///
/// When a page spans two pclusters, each writes its decompressed data
/// to a separate range of the same page.
pub(in erofs) struct OutputPageFragment {
    /// The shared task that keeps the destination page locked for this fragment.
    task: Arc<OutputPageTask>,
    /// Source offset in the decompressed pcluster output.
    offset_in_pcluster: usize,
    /// Destination offset in the cache page.
    offset_in_page: usize,
    /// Length of this fragment in bytes.
    len: usize,
}

impl OutputPageFragment {
    /// Maps a range of pcluster output to its destination in the locked page.
    ///
    /// The fragments and zero-filled holes partition the valid bytes of the page.
    pub(in erofs) fn new(
        task: Arc<OutputPageTask>,
        offset_in_pcluster: usize,
        offset_in_page: usize,
        len: usize,
    ) -> Self {
        Self {
            task,
            offset_in_pcluster,
            offset_in_page,
            len,
        }
    }

    /// Returns the source range within the pcluster output.
    pub(super) fn pcluster_range(&self) -> Range<usize> {
        self.offset_in_pcluster..self.offset_in_pcluster + self.len
    }

    /// Copies the selected pcluster output into the page.
    pub(super) fn write(&self, pcluster_output: &[u8]) {
        let Some(fragment_bytes) = pcluster_output.get(self.pcluster_range()) else {
            self.task.completion.record_error(IoError::Failed);
            return;
        };

        // Fragments write to disjoint page ranges and can run concurrently.
        let mut writer = self.task.locked_page.as_ref().unwrap().writer();
        writer.skip(self.offset_in_page).limit(self.len);
        writer.write(&mut VmReader::from(fragment_bytes));
    }

    /// Reports the fragment's result and releases its reference to the page task.
    pub(super) fn finish(self, result: Result<(), IoError>) {
        if let Err(error) = result {
            self.task.completion.record_error(error);
        }
    }
}

/// A shared task that tracks the completion of one output page.
pub(in erofs) struct OutputPageTask {
    /// The output page, locked until preparation and all fragments finish.
    locked_page: Option<LockedCachePage>,
    /// The completion record that the I/O batch can retain after the page is unlocked.
    completion: Arc<OutputPageCompletion>,
}

impl OutputPageTask {
    /// Creates a task for the locked page and zeroes the bytes past EOF.
    pub(in erofs) fn new(locked_page: LockedCachePage, page_valid_len: usize) -> Arc<Self> {
        if page_valid_len < mm::PAGE_SIZE {
            locked_page
                .writer()
                .skip(page_valid_len)
                .fill_zeros(mm::PAGE_SIZE - page_valid_len);
        }

        Arc::new(Self {
            locked_page: Some(locked_page),
            completion: Arc::new(OutputPageCompletion {
                first_error: Once::new(),
                is_complete: AtomicBool::new(false),
                wait_queue: WaitQueue::new(),
            }),
        })
    }

    /// Returns the completion handle for this output page.
    pub(in erofs) fn completion(&self) -> Arc<dyn IoCompletion> {
        self.completion.clone()
    }

    /// Zeroes a hole during page preparation.
    pub(in erofs) fn zero_range(&self, page_range: Range<usize>) {
        let mut writer = self.locked_page.as_ref().unwrap().writer();
        writer.skip(page_range.start).fill_zeros(page_range.len());
    }

    /// Reports preparation failures and releases the preparer's reference.
    pub(in erofs) fn finish_preparation(self: Arc<Self>, result: Result<(), IoError>) {
        if let Err(error) = result {
            self.completion.record_error(error);
        }
    }
}

impl Drop for OutputPageTask {
    fn drop(&mut self) {
        let locked_page = self.locked_page.take().unwrap();
        if self.completion.first_error.get().is_none() {
            locked_page.set_initialized();
        }
        drop(locked_page);

        self.completion.is_complete.store(true, Ordering::Release);
        self.completion.wait_queue.wake_all();
    }
}

/// The completion state of one output page.
struct OutputPageCompletion {
    /// The first error reported during preparation or by a fragment.
    first_error: Once<IoError>,
    /// Whether the page has been unlocked and its result is available.
    is_complete: AtomicBool,
    /// Readers waiting for the page's final I/O result.
    wait_queue: WaitQueue,
}

impl IoCompletion for OutputPageCompletion {
    fn wait(&self) -> Result<(), IoError> {
        self.wait_queue.wait_until(|| self.result())
    }
}

impl OutputPageCompletion {
    fn record_error(&self, error: IoError) {
        self.first_error.call_once(|| error);
    }

    fn result(&self) -> Option<Result<(), IoError>> {
        self.is_complete
            .load(Ordering::Acquire)
            .then(|| self.first_error.get().copied().map_or(Ok(()), Err))
    }
}
