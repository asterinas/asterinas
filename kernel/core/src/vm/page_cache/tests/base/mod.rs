// SPDX-License-Identifier: MPL-2.0

//! Shared cache construction, test threads, mapped-write simulation, and bounded waits.

use ostd::mm::io::util::HasVmReaderWriter;

use crate::{
    prelude::*,
    thread::{Thread, kernel_thread::ThreadOptions},
    vm::page_cache::{PageCache, PageCacheBackend, Vmo, VmoMapMode},
};

mod backend;

pub(super) use backend::{IoCompletion, IoKind, MockPageCacheBackend, WriteSubmission};

/// Maximum number of cooperative yields before a test wait times out.
const MAX_WAIT_YIELDS: usize = 1_000_000;

/// A test thread whose return value can be retrieved after it exits.
#[must_use]
pub(super) struct TestThread<T> {
    thread: Arc<Thread>,
    result: Arc<Mutex<Option<T>>>,
}

impl<T> TestThread<T> {
    /// Returns whether the thread has exited, including after a panic.
    pub(super) fn has_finished(&self) -> bool {
        self.thread.is_exited()
    }

    /// Waits for the thread to exit and returns its result, failing on timeout or panic.
    #[track_caller]
    pub(super) fn join(self) -> T {
        wait_until(
            || self.has_finished(),
            "timed out waiting for a test thread",
        );
        self.result
            .lock()
            .take()
            .expect("test thread exited without returning a result")
    }
}

/// Spawns a test operation with owned input and a return value.
pub(super) fn spawn_thread<D, T>(
    data: D,
    task_fn: impl FnOnce(D) -> T + Send + 'static,
) -> TestThread<T>
where
    D: Send + 'static,
    T: Send + 'static,
{
    let result = Arc::new(Mutex::new(None));
    let thread_result = result.clone();
    let thread = ThreadOptions::new(move || {
        let result = task_fn(data);
        *thread_result.lock() = Some(result);
    })
    .spawn();

    TestThread { thread, result }
}

/// Creates a page cache with `num_pages` backend pages for test scenarios.
pub(super) fn new_backend_page_cache(
    backend: &Arc<MockPageCacheBackend>,
    num_pages: usize,
) -> PageCache {
    let backend_dyn: Arc<dyn PageCacheBackend> = backend.clone();
    PageCache::new_with_backend(num_pages * PAGE_SIZE, Arc::downgrade(&backend_dyn)).unwrap()
}

/// Creates a locked page cache that models the inode-level lock held by
/// filesystem callers before touching the page cache.
pub(super) fn new_locked_backend_page_cache(
    backend: &Arc<MockPageCacheBackend>,
    num_pages: usize,
) -> Arc<RwMutex<PageCache>> {
    Arc::new(RwMutex::new(new_backend_page_cache(backend, num_pages)))
}

/// Simulates shared mapped stores to the first VMO page without a page table.
///
/// A store page fault first commits page 0 for shared writes, which marks an
/// up-to-date backend page dirty. The actual byte copy then writes the
/// committed frame directly, matching mapped-memory stores without routing
/// through the page-cache write API.
pub(super) fn write_first_page_via_vmo(vmo: &Arc<Vmo>, bytes: &[u8]) {
    assert!(!bytes.is_empty());
    assert!(bytes.len() <= PAGE_SIZE);

    vmo.commit_on(0, VmoMapMode::SharedWrite).unwrap();
    let (page, _) = vmo.try_commit_page(0, VmoMapMode::SharedWrite).unwrap();

    let mut reader = VmReader::from(bytes);
    let mut writer = page.writer();
    assert_eq!(writer.write(&mut reader), bytes.len());
}

/// Waits until a test predicate becomes true.
#[track_caller]
pub(super) fn wait_until(mut condition: impl FnMut() -> bool, failure_message: &str) {
    assert!(try_wait_until(&mut condition), "{failure_message}");
}

/// Waits for a predicate without panicking, so a test can clean up on timeout.
pub(super) fn try_wait_until(mut condition_fn: impl FnMut() -> bool) -> bool {
    for _ in 0..MAX_WAIT_YIELDS {
        if condition_fn() {
            return true;
        }

        Thread::yield_now();
    }

    false
}
