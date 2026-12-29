// SPDX-License-Identifier: MPL-2.0

//! Resizing coordinates with in-flight VMO commits.
//!
//! Resize holds the caller's exclusive inode-style lock; VMO commits bypass it.

use alloc::vec;

use aster_block::bio::BioStatus;
use ostd::{mm::VmIo, prelude::ktest};

use super::base::{self, IoCompletion, IoKind, MockPageCacheBackend};
use crate::{
    prelude::*,
    vm::page_cache::{CachePageExt, VmoMapMode},
};

/// Commits a page while a concurrent truncate shrinks the page cache, ensuring
/// pages beyond the new size stay inaccessible.
#[ktest]
fn truncate_after_commit() {
    let backend = MockPageCacheBackend::new(2);
    backend.set_completion(IoKind::Read, IoCompletion::Deferred);
    backend.set_persisted_page_bytes(1, &[0x9b; PAGE_SIZE]);

    let page_cache = base::new_locked_backend_page_cache(&backend, 2);
    let vmo = page_cache.read().as_vmo().clone_handle();

    // Commit page 1 and pause its backend read so truncate can shrink the VMO
    // while that commit is still waiting for initialization to finish.
    let commit_thread = base::spawn_thread(vmo.clone_handle(), |vmo| {
        vmo.commit_on(1, VmoMapMode::SharedRead)
    });

    backend.wait_for_deferred_bios(IoKind::Read, 1);

    let resize_thread = base::spawn_thread(page_cache.clone(), |page_cache| {
        page_cache.write().resize(PAGE_SIZE, 2 * PAGE_SIZE)
    });

    // Shrinking publishes the new capacity before waiting for the removed
    // page's initialization. Observe that step rather than thread startup.
    base::wait_until(
        || vmo.size() == PAGE_SIZE,
        "timed out waiting for truncate to publish the one-page capacity",
    );
    assert_eq!(vmo.size(), PAGE_SIZE);
    assert!(!resize_thread.has_finished());

    // Let the blocked commit finish, then verify the truncated page is no
    // longer accessible through subsequent VMO operations.
    assert!(backend.complete_next_deferred_bio(IoKind::Read, BioStatus::Complete));
    assert!(commit_thread.join().is_ok());
    assert!(resize_thread.join().is_ok());
    assert_eq!(
        vmo.commit_on(1, VmoMapMode::SharedRead)
            .unwrap_err()
            .error(),
        Errno::EINVAL
    );

    let mut read_buffer = vec![0; PAGE_SIZE];
    page_cache
        .read()
        .read_bytes(PAGE_SIZE, &mut read_buffer)
        .unwrap();
    assert_eq!(read_buffer, vec![0; PAGE_SIZE]);
}

/// Checks that truncation evicts dirty, managed-dirty, and uninitialized
/// pages without writeback.
#[ktest]
fn truncate_discards_dirty_and_uninit_pages() {
    let backend = MockPageCacheBackend::new(3);
    let mut cache = base::new_backend_page_cache(&backend, 3);

    cache.write_bytes(0, &[0x5a; PAGE_SIZE]).unwrap();
    let vmo = cache.as_vmo();
    let (dirty, _) = vmo.try_commit_page(0, VmoMapMode::SharedRead).unwrap();
    assert!(dirty.state().is_dirty());

    // Reject the read so page 1 stays in the cache uninitialized.
    backend.fail_read_submission(1);
    assert_eq!(
        vmo.commit_on(1, VmoMapMode::SharedRead)
            .unwrap_err()
            .error(),
        Errno::EIO
    );

    // Simulate a second commit that has dropped the `XArray` lock
    // but has not yet locked page 1 for initialization.
    let uninit = vmo.pages.lock().load(1).unwrap().clone();
    assert!(uninit.state().is_uninit());

    let managed = cache.lock_new_page(2).unwrap();
    managed.set_managed_dirty();
    let managed = managed.unlock();
    assert!(managed.state().is_managed_dirty());

    cache.resize(0, 3 * PAGE_SIZE).unwrap();

    let uninit_state = uninit.state();
    assert!(uninit_state.is_uninit());
    assert!(!uninit_state.is_dirty());
    assert!(uninit_state.is_evicted());

    // When the commit resumes, `false` tells it to retry the lookup
    // instead of reading into the evicted page.
    assert!(
        !uninit
            .ensure_init(|_| panic!("initialized a detached page"))
            .unwrap()
    );

    let dirty_state = dirty.state();
    assert!(!dirty_state.is_uninit());
    assert!(!dirty_state.is_dirty());
    assert!(dirty_state.is_evicted());
    assert_eq!(backend.write_count(0), 0);

    let managed_state = managed.state();
    assert!(!managed_state.is_uninit());
    assert!(!managed_state.is_dirty());
    assert!(!managed_state.is_managed_dirty());
    assert!(managed_state.is_evicted());
    assert_eq!(backend.write_count(2), 0);
}
