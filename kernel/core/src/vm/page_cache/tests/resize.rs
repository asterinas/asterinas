// SPDX-License-Identifier: MPL-2.0

//! Resizing coordinates with in-flight VMO commits.
//!
//! Resize holds the caller's exclusive inode-style lock; VMO commits bypass it.

use alloc::vec;

use aster_block::bio::BioStatus;
use ostd::{mm::VmIo, prelude::ktest};

use super::base::{self, IoCompletion, IoKind, MockPageCacheBackend};
use crate::{prelude::*, vm::page_cache::VmoMapMode};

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

#[ktest]
fn grow_without_zeroing_keeps_backend_bytes() {
    let backend = MockPageCacheBackend::new(2);
    let backend_bytes = vec![0x5a; PAGE_SIZE];
    backend.set_persisted_page_bytes(0, &backend_bytes);

    // Cache the page that holds the old EOF.
    let page_cache = base::new_locked_backend_page_cache(&backend, 1);
    let old_file_size = PAGE_SIZE / 2;
    let mut read_buffer = vec![0; old_file_size];
    page_cache.read().read_bytes(0, &mut read_buffer).unwrap();

    page_cache
        .write()
        .resize_without_zeroing(PAGE_SIZE + old_file_size)
        .unwrap();
    assert_eq!(page_cache.read().size(), 2 * PAGE_SIZE);

    page_cache.read().flush_range(0..2 * PAGE_SIZE).unwrap();
    assert_eq!(backend.write_count(0), 0);
    assert_eq!(backend.persisted_page_bytes(0), backend_bytes);
}

#[ktest]
fn shrink_without_zeroing_writes_nothing() {
    let backend = MockPageCacheBackend::new(2);
    let backend_bytes = vec![0x5a; PAGE_SIZE];
    backend.set_persisted_page_bytes(0, &backend_bytes);

    let page_cache = base::new_locked_backend_page_cache(&backend, 2);
    let mut read_buffer = vec![0; 2 * PAGE_SIZE];
    page_cache.read().read_bytes(0, &mut read_buffer).unwrap();

    page_cache
        .write()
        .resize_without_zeroing(PAGE_SIZE / 2)
        .unwrap();
    assert_eq!(page_cache.read().size(), PAGE_SIZE);
    let vmo = page_cache.read().as_vmo().clone();
    assert_eq!(
        vmo.commit_on(1, VmoMapMode::SharedRead)
            .unwrap_err()
            .error(),
        Errno::EINVAL
    );

    page_cache.read().flush_range(0..PAGE_SIZE).unwrap();
    assert_eq!(backend.write_count(0), 0);
    assert_eq!(backend.persisted_page_bytes(0), backend_bytes);
}
