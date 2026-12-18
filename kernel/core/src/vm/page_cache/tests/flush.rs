// SPDX-License-Identifier: MPL-2.0

//! Tests for writing cached data to the backend with `PageCache::flush_range`.
//!
//! These cover pages changed during a flush, flushes running at the same time,
//! and writes that the backend rejects or fails to complete successfully.

use alloc::vec;

use aster_block::bio::BioStatus;
use ostd::{mm::VmIo, prelude::ktest};

use super::base::{self, IoCompletion, IoKind, MockPageCacheBackend, WriteSubmission};
use crate::{
    prelude::*,
    vm::page_cache::{CachePageExt, PageCache, PageCacheBackend, VmoMapMode},
};

/// Checks that finishing a write leaves any newer changes to the page dirty.
/// The next flush must write those changes to the backend.
#[ktest]
fn preserves_redirty() {
    let backend = MockPageCacheBackend::new(1);
    backend.set_completion(IoKind::Write, IoCompletion::Deferred);
    let page_cache = base::new_locked_backend_page_cache(&backend, 1);
    let vmo = page_cache.read().as_vmo().clone_handle();
    let first_pattern = vec![0x11; PAGE_SIZE];
    let latest_pattern = vec![0x33; PAGE_SIZE];
    page_cache.write().write_bytes(0, &first_pattern).unwrap();
    let (page, _) = vmo.try_commit_page(0, VmoMapMode::SharedRead).unwrap();

    let flush_thread = base::spawn_thread(page_cache.clone(), |page_cache| {
        page_cache.read().flush_range(0..PAGE_SIZE)
    });

    backend.wait_for_deferred_bios(IoKind::Write, 1);
    {
        let locked_page = page.lock_guard();
        assert!(locked_page.state().is_up_to_date());
        assert!(locked_page.is_writing_back());
    }
    // The flush is in flight; a mapped store bypasses its outer lock.
    base::write_first_page_via_vmo(&vmo, &latest_pattern);
    assert!(page.state().is_dirty());
    assert!(backend.complete_next_deferred_bio(IoKind::Write, BioStatus::Complete));
    assert!(flush_thread.join().is_ok());
    {
        let locked_page = page.lock_guard();
        assert!(locked_page.state().is_dirty());
        assert!(!locked_page.is_writing_back());
    }
    // Completing writeback must leave the newest cached bytes readable.
    let mut read_buffer = vec![0; PAGE_SIZE];
    page_cache.read().read_bytes(0, &mut read_buffer).unwrap();
    assert_eq!(read_buffer, latest_pattern);
    assert_eq!(backend.read_count(0), 0);
    assert_eq!(backend.write_count(0), 1);

    // The remaining dirty data is eligible for a later writeback.
    backend.set_completion(IoKind::Write, IoCompletion::Immediate);
    page_cache.read().flush_range(0..PAGE_SIZE).unwrap();
    assert_eq!(backend.write_count(0), 2);
    assert_eq!(backend.persisted_page_bytes(0), latest_pattern);
    {
        let locked_page = page.lock_guard();
        assert!(locked_page.state().is_up_to_date());
        assert!(!locked_page.is_writing_back());
    }
    page_cache.read().flush_range(0..PAGE_SIZE).unwrap();
    assert_eq!(backend.write_count(0), 2);
}

/// Checks that a second flush waits for the first write before writing the page again.
#[ktest]
fn serializes_flushes() {
    let backend = MockPageCacheBackend::new(1);
    backend.set_completion(IoKind::Write, IoCompletion::Deferred);
    let page_cache = base::new_locked_backend_page_cache(&backend, 1);
    let vmo = page_cache.read().as_vmo().clone_handle();
    let first_dirty_pattern = vec![0x11; PAGE_SIZE];
    let latest_dirty_pattern = vec![0x33; PAGE_SIZE];

    // Start one deferred writeback, then dirty the page again before it
    // completes so a second flush must wait for `is_writing_back` to clear.
    page_cache
        .write()
        .write_bytes(0, &first_dirty_pattern)
        .unwrap();

    let first_flush_thread = base::spawn_thread(page_cache.clone(), |page_cache| {
        page_cache.read().flush_range(0..PAGE_SIZE)
    });

    backend.wait_for_deferred_bios(IoKind::Write, 1);

    base::write_first_page_via_vmo(&vmo, &latest_dirty_pattern);
    let (page, _) = vmo.try_commit_page(0, VmoMapMode::SharedRead).unwrap();

    let second_flush_thread = base::spawn_thread(page_cache.clone(), |page_cache| {
        page_cache.read().flush_range(0..PAGE_SIZE)
    });

    // The second flush prepares the re-dirtied page as clean and holds its
    // lock while waiting for the first writeback. Neither can finish until
    // this test completes the deferred I/O below.
    base::wait_until(
        || page.wait_queue().wake_all() > 0,
        "timed out waiting for the second flush to wait on page 0 writeback",
    );
    assert!(page.state().is_up_to_date());
    assert_eq!(backend.write_count(0), 1);
    assert!(!second_flush_thread.has_finished());

    // Complete the first and second writebacks one by one. This exercises the
    // ownership hand-off in async writeback and the wait-for-writeback path.
    assert!(backend.complete_next_deferred_bio(IoKind::Write, BioStatus::Complete));
    backend.wait_for_deferred_bios(IoKind::Write, 1);
    assert_eq!(backend.write_count(0), 2);
    assert!(!second_flush_thread.has_finished());

    assert!(backend.complete_next_deferred_bio(IoKind::Write, BioStatus::Complete));
    assert!(first_flush_thread.join().is_ok());
    assert!(second_flush_thread.join().is_ok());
    assert_eq!(backend.persisted_page_bytes(0), latest_dirty_pattern);
}

/// Checks that a flush notices a page marked dirty again while it waits for the page lock.
#[ktest]
fn rechecks_after_lock() {
    let backend = MockPageCacheBackend::new(1);
    let page_cache = Arc::new(base::new_backend_page_cache(&backend, 1));
    let pattern = vec![0xb9; PAGE_SIZE];
    page_cache.write_bytes(0, &pattern).unwrap();
    let (page, _) = page_cache
        .as_vmo()
        .try_commit_page(0, VmoMapMode::SharedRead)
        .unwrap();

    // Simulate a submitter holding a page it has just marked clean.
    let mut prepared_page = page.clone().lock();
    prepared_page.prepare_writeback();
    let flush_thread = base::spawn_thread(page_cache.clone(), |page_cache| {
        page_cache.flush_range(0..PAGE_SIZE)
    });

    // Wake the flush while the page is still locked. It must keep waiting
    // until the submitter drops the page and restores dirty.
    base::wait_until(
        || page.wait_queue().wake_all() > 0,
        "timed out waiting to wake the flush while page 0 is prepared",
    );
    assert!(!flush_thread.has_finished());
    drop(prepared_page);

    assert!(flush_thread.join().is_ok());
    assert_eq!(backend.write_count(0), 1);
    assert_eq!(backend.persisted_page_bytes(0), pattern);
}

/// Checks that eviction while a flush waits for the page lock prevents writeback.
#[ktest]
fn skips_page_evicted_while_waiting_for_lock() {
    let backend = MockPageCacheBackend::new(1);
    let page_cache = Arc::new(base::new_backend_page_cache(&backend, 1));
    page_cache.write_bytes(0, &[0x57; PAGE_SIZE]).unwrap();
    let (page, _) = page_cache
        .as_vmo()
        .try_commit_page(0, VmoMapMode::SharedRead)
        .unwrap();

    let locked_page = page.lock_guard();
    let flush_thread = base::spawn_thread(page_cache.clone(), |page_cache| {
        page_cache.flush_range(0..PAGE_SIZE)
    });

    base::wait_until(
        || page.wait_queue().wake_all() > 0,
        "timed out waiting for the flush to lock page 0",
    );
    assert!(!flush_thread.has_finished());
    // Discard modified contents, keeping the entry visible to exercise eviction
    // independently of XArray removal.
    locked_page.clear_dirty();
    locked_page.set_evicted();
    assert!(page.try_lock_guard().is_none());
    drop(locked_page);

    assert!(flush_thread.join().is_ok());
    assert!(page.state().is_evicted());
    assert!(!page.state().is_dirty());
    assert!(
        page.ensure_init(|_| panic!("reinitialized an evicted page"))
            .unwrap()
    );

    // A later flush must also skip the page during candidate selection.
    page_cache.flush_range(0..PAGE_SIZE).unwrap();
    assert_eq!(backend.write_count(0), 0);
    assert_eq!(backend.persisted_page_bytes(0), vec![0; PAGE_SIZE]);
}

/// Tests for a flush whose first write is rejected by the backend.
///
/// The flush must stop submitting writes and leave all dirty pages ready for another flush.
/// Once the backend accepts writes again, the next flush must write all of them.
mod first_rejection {
    use super::*;

    #[ktest]
    fn per_page_sparse() {
        run(WriteSubmission::PerPage, &[0, 2]);
    }

    #[ktest]
    fn per_page_multiple_runs() {
        run(WriteSubmission::PerPage, &[0, 1, 3, 4]);
    }

    #[ktest]
    fn contiguous_sparse() {
        run(WriteSubmission::Contiguous, &[0, 2]);
    }

    #[ktest]
    fn contiguous_multiple_runs() {
        run(WriteSubmission::Contiguous, &[0, 1, 3, 4]);
    }

    fn run(submission: WriteSubmission, dirty_pages: &[usize]) {
        let backend = MockPageCacheBackend::new(5);
        backend.set_write_submission(submission);
        let page_cache = base::new_backend_page_cache(&backend, 5);
        let pattern = vec![0x71; PAGE_SIZE];
        for &idx in dirty_pages {
            page_cache.write_bytes(idx * PAGE_SIZE, &pattern).unwrap();
        }
        backend.set_write_submit_failure(0, true);

        assert_eq!(
            page_cache
                .flush_range(0..5 * PAGE_SIZE)
                .unwrap_err()
                .error(),
            Errno::EBUSY
        );
        for &idx in &dirty_pages[1..] {
            assert_eq!(
                backend.write_count(idx),
                0,
                "{submission:?}, dirty pages {dirty_pages:?}, page {idx}"
            );
        }

        for &idx in dirty_pages {
            assert_rolled_back(&page_cache, idx);
        }
        backend.set_write_submit_failure(0, false);
        page_cache.flush_range(0..5 * PAGE_SIZE).unwrap();
        for &idx in dirty_pages {
            assert_eq!(
                backend.persisted_page_bytes(idx),
                pattern,
                "{submission:?}, dirty pages {dirty_pages:?}, page {idx}"
            );
            assert_eq!(backend.write_count(idx), if idx == 0 { 2 } else { 1 });
        }
    }
}

/// Tests for a flush that writes one page before the backend rejects the next write.
///
/// The rejected page and the pages not yet submitted must stay dirty for the next flush.
/// The page already written should not be written again.
mod partial_rejection {
    use super::*;

    #[ktest]
    fn per_page() {
        run(WriteSubmission::PerPage);
    }

    #[ktest]
    fn contiguous() {
        run(WriteSubmission::Contiguous);
    }

    fn run(submission: WriteSubmission) {
        let backend = MockPageCacheBackend::new(6);
        backend.set_write_submission(submission);
        let page_cache = base::new_backend_page_cache(&backend, 6);
        let pattern = vec![0x83; PAGE_SIZE];
        for idx in [0, 1, 2, 4, 5] {
            page_cache.write_bytes(idx * PAGE_SIZE, &pattern).unwrap();
        }
        backend.set_write_submit_failure(1, true);

        assert_eq!(
            page_cache
                .flush_range(0..6 * PAGE_SIZE)
                .unwrap_err()
                .error(),
            Errno::EBUSY
        );
        assert_eq!(backend.persisted_page_bytes(0), pattern);
        for idx in [2, 4, 5] {
            assert_eq!(backend.write_count(idx), 0, "{submission:?}, page {idx}");
        }

        for idx in [1, 2, 4, 5] {
            assert_rolled_back(&page_cache, idx);
        }
        backend.set_write_submit_failure(1, false);
        page_cache.flush_range(0..6 * PAGE_SIZE).unwrap();
        for idx in [0, 1, 2, 4, 5] {
            assert_eq!(
                backend.persisted_page_bytes(idx),
                pattern,
                "{submission:?}, page {idx}"
            );
            assert_eq!(backend.write_count(idx), if idx == 1 { 2 } else { 1 });
        }
    }
}

/// Tests for a flush whose later write is rejected while an earlier write is still in progress.
///
/// The flush must wait for the earlier write to finish before returning the rejection error.
/// Even if that earlier write also fails, the flush must still report the rejection error.
mod drains_accepted_io {
    use super::*;

    #[ktest]
    fn separate_runs() {
        run(&[0, 2, 4]);
    }

    #[ktest]
    fn same_run() {
        run(&[0, 1, 2, 4]);
    }

    fn run(dirty_pages: &[usize]) {
        let rejected_idx = dirty_pages[1];
        let backend = MockPageCacheBackend::new(5);
        backend.set_completion(IoKind::Write, IoCompletion::Deferred);
        backend.set_write_submit_failure(rejected_idx, true);
        let page_cache = Arc::new(base::new_backend_page_cache(&backend, 5));
        for &idx in dirty_pages {
            page_cache
                .write_bytes(idx * PAGE_SIZE, &vec![0x95; PAGE_SIZE])
                .unwrap();
        }
        let flush_thread = base::spawn_thread(page_cache.clone(), |page_cache| {
            page_cache.flush_range(0..5 * PAGE_SIZE)
        });

        // Check that flush is still running after it starts waiting for page 0.
        base::wait_until(
            || backend.write_wait_count(0) > 0,
            "timed out waiting for the rejected flush to drain page 0 I/O",
        );
        assert!(!flush_thread.has_finished());
        assert_eq!(backend.write_count(rejected_idx), 1);

        assert!(backend.complete_next_deferred_bio(IoKind::Write, BioStatus::IoError));
        assert_eq!(flush_thread.join().unwrap_err().error(), Errno::EBUSY);
        assert!(!backend.complete_next_deferred_bio(IoKind::Write, BioStatus::Complete));
    }
}

/// Tests for a flush that fails while a previous flush still has a write in progress.
///
/// The failing flush must wait for that write before returning, even if the page was changed again.
/// These cases cover both a rejected write and a write that is accepted but later fails.
mod drains_previous_on_error {
    use super::*;

    #[derive(Clone, Copy, Debug)]
    enum OldPageState {
        Clean,
        Redirtied,
    }

    #[derive(Clone, Copy, Debug)]
    enum FailureStage {
        Submission,
        Completion,
    }

    #[ktest]
    fn clean_submit_rejected() {
        run(OldPageState::Clean, FailureStage::Submission);
    }

    #[ktest]
    fn redirtied_submit_rejected() {
        run(OldPageState::Redirtied, FailureStage::Submission);
    }

    #[ktest]
    fn clean_completion_failed() {
        run(OldPageState::Clean, FailureStage::Completion);
    }

    #[ktest]
    fn redirtied_completion_failed() {
        run(OldPageState::Redirtied, FailureStage::Completion);
    }

    fn run(old_state: OldPageState, failure: FailureStage) {
        let backend = MockPageCacheBackend::new(3);
        backend.set_completion(IoKind::Write, IoCompletion::Deferred);
        let page_cache = Arc::new(base::new_backend_page_cache(&backend, 3));
        let first_pattern = vec![0xa7; PAGE_SIZE];
        let latest_pattern = vec![0xb8; PAGE_SIZE];
        page_cache
            .write_bytes(2 * PAGE_SIZE, &first_pattern)
            .unwrap();
        let (old_page, _) = page_cache
            .as_vmo()
            .try_commit_page(2 * PAGE_SIZE, VmoMapMode::SharedRead)
            .unwrap();

        let first_flush = base::spawn_thread(page_cache.clone(), |page_cache| {
            page_cache.flush_range(2 * PAGE_SIZE..3 * PAGE_SIZE)
        });
        backend.wait_for_deferred_bios(IoKind::Write, 1);
        // The first flush releases the page lock before waiting for I/O.
        base::wait_until(
            || backend.write_wait_count(2) > 0,
            "timed out waiting for the first flush to wait on page 2 I/O",
        );

        if matches!(old_state, OldPageState::Redirtied) {
            page_cache
                .write_bytes(2 * PAGE_SIZE, &latest_pattern)
                .unwrap();
        }
        page_cache.write_bytes(0, &latest_pattern).unwrap();

        if matches!(failure, FailureStage::Submission) {
            // Fail the second flush's write of page 0 on BIO submission.
            backend.set_write_submit_failure(0, true);
        }
        let second_flush = base::spawn_thread(page_cache.clone(), |page_cache| {
            page_cache.flush_range(0..3 * PAGE_SIZE)
        });
        if matches!(failure, FailureStage::Completion) {
            // Fail the second flush's write of page 0 on BIO completion.
            backend.wait_for_deferred_bios(IoKind::Write, 2);
            assert!(backend.complete_last_deferred_bio(IoKind::Write, BioStatus::IoError));
        }

        // The first flush waits on its BIO, so only the second flush can wait
        // on page 2's queue. Merely observing the page lock could catch the
        // earlier preparation step, before submission or rollback has happened.
        base::wait_until(
            || old_page.wait_queue().wake_all() > 0,
            "timed out waiting for the failing flush to wait on page 2 writeback",
        );
        assert!(!second_flush.has_finished(), "{old_state:?}, {failure:?}");
        assert_eq!(backend.write_count(0), 1);

        assert!(backend.complete_next_deferred_bio(IoKind::Write, BioStatus::Complete));
        if matches!(old_state, OldPageState::Redirtied) {
            // Completion failure still allows resubmission of page 2, whereas
            // submission failure must leave it dirty for a later flush.
            if matches!(failure, FailureStage::Completion) {
                backend.wait_for_deferred_bios(IoKind::Write, 1);
                assert!(backend.complete_next_deferred_bio(IoKind::Write, BioStatus::Complete));
            } else {
                assert!(old_page.state().is_dirty());
            }
        }

        assert!(first_flush.join().is_ok());
        assert_eq!(
            second_flush.join().unwrap_err().error(),
            if matches!(failure, FailureStage::Submission) {
                Errno::EBUSY
            } else {
                Errno::EIO
            },
            "{old_state:?}, {failure:?}"
        );

        if matches!(old_state, OldPageState::Redirtied) {
            if matches!(failure, FailureStage::Submission) {
                assert_eq!(backend.write_count(2), 1);
                assert_rolled_back(&page_cache, 2);
                backend.set_completion(IoKind::Write, IoCompletion::Immediate);
                page_cache
                    .flush_range(2 * PAGE_SIZE..3 * PAGE_SIZE)
                    .unwrap();
            }
            assert_eq!(backend.write_count(2), 2);
            assert_eq!(backend.persisted_page_bytes(2), latest_pattern);
        } else {
            assert_eq!(backend.write_count(2), 1);
            assert_eq!(backend.persisted_page_bytes(2), first_pattern);
        }
    }
}

/// Checks that file and filesystem observers retain the writeback errno
/// after a successful flush and truncation.
#[ktest]
fn writeback_errors_survive_success_and_truncate() {
    for (status, expected_errno) in [
        (BioStatus::IoError, Errno::EIO),
        (BioStatus::NoSpace, Errno::ENOSPC),
        (BioStatus::NotSupported, Errno::EOPNOTSUPP),
    ] {
        for (num_pages, contiguous) in [(1, false), (4, false), (4, true)] {
            let backend = MockPageCacheBackend::new(num_pages);
            backend.set_write_submission(if contiguous {
                WriteSubmission::Contiguous
            } else {
                WriteSubmission::PerPage
            });
            backend.set_max_nr_segments_per_bio(2);
            backend.set_completion(IoKind::Write, IoCompletion::Deferred);
            let page_cache = Arc::new(base::new_backend_page_cache(&backend, num_pages));
            let mut first = page_cache.as_vmo().local_error_record().unwrap().sample();
            let mut second = page_cache.as_vmo().local_error_record().unwrap().sample();
            let fs_error_record = PageCacheBackend::fs_error_record(backend.as_ref());
            let mut filesystem_observer = fs_error_record.sample();
            page_cache
                .write_bytes(0, &vec![0x83; num_pages * PAGE_SIZE])
                .unwrap();
            let flush = base::spawn_thread(
                (page_cache.clone(), num_pages),
                |(page_cache, num_pages)| page_cache.flush_range(0..num_pages * PAGE_SIZE),
            );
            let bio_count = if contiguous {
                num_pages.div_ceil(2)
            } else {
                num_pages
            };
            backend.wait_for_deferred_bios(IoKind::Write, bio_count);
            for _ in 0..bio_count {
                assert!(backend.complete_next_deferred_bio(IoKind::Write, status));
            }
            assert_eq!(flush.join().unwrap_err().error(), expected_errno);

            // No observer has consumed this error yet, so a new opener also sees it.
            let mut opened_after_failure =
                page_cache.as_vmo().local_error_record().unwrap().sample();
            // Failed accepted writes stay clean; there is no implicit retry.
            page_cache.flush_range(0..num_pages * PAGE_SIZE).unwrap();
            for idx in 0..num_pages {
                let (page, _) = page_cache
                    .as_vmo()
                    .try_commit_page(idx * PAGE_SIZE, VmoMapMode::SharedRead)
                    .unwrap();
                assert!(page.state().is_up_to_date());
            }

            let mut page_cache = Arc::try_unwrap(page_cache).unwrap();
            page_cache.resize(0, num_pages * PAGE_SIZE).unwrap();
            for observer in [&mut first, &mut second, &mut opened_after_failure] {
                let local_error_record = page_cache.as_vmo().local_error_record().unwrap();
                assert_eq!(
                    local_error_record
                        .check_and_update(observer)
                        .unwrap_err()
                        .error(),
                    expected_errno
                );
                local_error_record.check_and_update(observer).unwrap();
            }
            let local_error_record = page_cache.as_vmo().local_error_record().unwrap();
            let mut opened_after_observation = local_error_record.sample();
            local_error_record
                .check_and_update(&mut opened_after_observation)
                .unwrap();
            // Consuming file errors must not consume the filesystem's history.
            assert_eq!(
                fs_error_record
                    .check_and_update(&mut filesystem_observer)
                    .unwrap_err()
                    .error(),
                expected_errno
            );
            fs_error_record
                .check_and_update(&mut filesystem_observer)
                .unwrap();
        }
    }
}

/// Checks that a caller can observe the writeback error as soon as an
/// overlapping flush returns, even when that flush submitted no BIO.
#[ktest]
fn overlapping_flush_observes_writeback_error_before_wakeup() {
    for (status, expected_errno) in [
        (BioStatus::IoError, Errno::EIO),
        (BioStatus::NoSpace, Errno::ENOSPC),
        (BioStatus::NotSupported, Errno::EOPNOTSUPP),
    ] {
        let backend = MockPageCacheBackend::new(1);
        backend.set_completion(IoKind::Write, IoCompletion::Deferred);
        let page_cache = Arc::new(base::new_backend_page_cache(&backend, 1));
        page_cache.write_bytes(0, &vec![0xc4; PAGE_SIZE]).unwrap();
        let (page, _) = page_cache
            .as_vmo()
            .try_commit_page(0, VmoMapMode::SharedRead)
            .unwrap();
        let first = base::spawn_thread(page_cache.clone(), |page_cache| {
            page_cache.flush_range(0..PAGE_SIZE)
        });
        backend.wait_for_deferred_bios(IoKind::Write, 1);
        base::wait_until(
            || backend.write_wait_count(0) > 0,
            "timed out waiting for the first flush to wait on page 0 I/O",
        );
        let observer = page_cache.as_vmo().local_error_record().unwrap().sample();
        let second = base::spawn_thread(
            (page_cache.clone(), observer),
            |(page_cache, mut observer)| {
                page_cache.flush_range(0..PAGE_SIZE).unwrap();
                page_cache
                    .as_vmo()
                    .local_error_record()
                    .unwrap()
                    .check_and_update(&mut observer)
            },
        );
        // The first flush waits on its BIO, so a page waiter must be the second flush.
        base::wait_until(
            || page.wait_queue().wake_all() > 0,
            "timed out waiting for the overlapping flush to wait on page 0 writeback",
        );
        assert!(!second.has_finished());

        assert!(backend.complete_next_deferred_bio(IoKind::Write, status));
        assert_eq!(first.join().unwrap_err().error(), expected_errno);
        assert_eq!(second.join().unwrap_err().error(), expected_errno);
        assert_eq!(backend.write_count(0), 1);
    }
}

/// Checks that a rejected BIO leaves the page dirty and reports only the
/// immediate submission error.
#[ktest]
fn rejected_writeback_does_not_record_completed_io_error() {
    let backend = MockPageCacheBackend::new(1);
    let page_cache = base::new_backend_page_cache(&backend, 1);
    page_cache.write_bytes(0, &vec![0xd5; PAGE_SIZE]).unwrap();
    let mut observer = page_cache.as_vmo().local_error_record().unwrap().sample();
    backend.set_write_submit_failure(0, true);
    assert_eq!(
        page_cache.flush_range(0..PAGE_SIZE).unwrap_err().error(),
        Errno::EBUSY
    );
    page_cache
        .as_vmo()
        .local_error_record()
        .unwrap()
        .check_and_update(&mut observer)
        .unwrap();
    let (page, _) = page_cache
        .as_vmo()
        .try_commit_page(0, VmoMapMode::SharedRead)
        .unwrap();
    assert!(page.state().is_dirty());
    backend.set_write_submit_failure(0, false);
    page_cache.flush_range(0..PAGE_SIZE).unwrap();
    page_cache
        .as_vmo()
        .local_error_record()
        .unwrap()
        .check_and_update(&mut observer)
        .unwrap();
}

/// Checks that a page whose write was not submitted is dirty, unlocked, and not being written back.
fn assert_rolled_back(page_cache: &PageCache, page_idx: usize) {
    let (page, _) = page_cache
        .as_vmo()
        .try_commit_page(page_idx * PAGE_SIZE, VmoMapMode::SharedRead)
        .unwrap();
    let locked_page = page
        .try_lock_guard()
        .expect("unsubmitted page is still locked");
    assert!(locked_page.state().is_dirty(), "page {page_idx}");
    assert!(!locked_page.is_writing_back(), "page {page_idx}");
}
