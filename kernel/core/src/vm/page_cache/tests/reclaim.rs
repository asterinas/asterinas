// SPDX-License-Identifier: MPL-2.0

//! Reclaim eligibility, second chances, mapping coverage, and owner teardown.

use aster_block::bio::BioStatus;
use ostd::{mm::VmIo, prelude::ktest, task::disable_preempt};

use super::base::{self, IoCompletion, IoKind, MockPageCacheBackend};
use crate::{
    prelude::*,
    vm::page_cache::{CachePage, CachePageExt, Vmo, VmoMapMode, vmo::ReclaimResult},
};

fn get_vmo_page(vmo: &Arc<Vmo>, index: usize) -> CachePage {
    vmo.commit_on(index, VmoMapMode::SharedRead).unwrap();
    vmo.try_commit_page(index * PAGE_SIZE, VmoMapMode::SharedRead)
        .unwrap()
        .0
}

#[ktest]
fn accessed_page_gets_another_chance() {
    let backend = MockPageCacheBackend::new(3);
    let cache = base::new_backend_page_cache(&backend, 3);
    let vmo = cache.as_vmo();
    let pages = [
        get_vmo_page(vmo, 0),
        get_vmo_page(vmo, 1),
        get_vmo_page(vmo, 2),
    ];
    let vmo = vmo.as_backed_vmo().unwrap();
    for page in &pages {
        assert_eq!(vmo.try_reclaim_page(page), ReclaimResult::Referenced);
    }
    let mut byte = [0];
    cache.read_bytes(PAGE_SIZE, &mut byte).unwrap();
    assert_eq!(vmo.try_reclaim_page(&pages[0]), ReclaimResult::Removed);
    assert_eq!(vmo.try_reclaim_page(&pages[1]), ReclaimResult::Referenced);
    assert_eq!(vmo.try_reclaim_page(&pages[2]), ReclaimResult::Removed);
    assert_eq!(vmo.try_reclaim_page(&pages[0]), ReclaimResult::Stale);

    backend.set_persisted_page_bytes(0, &[0x73; PAGE_SIZE]);
    cache.read_bytes(0, &mut byte).unwrap();
    assert_eq!(byte, [0x73]);
    assert_eq!(backend.read_count(0), 2);
    assert!(pages[0].state().is_evicted());
    assert!(!pages[0].state().is_uninit());
}

#[ktest]
fn busy_and_dirty_pages_keep_their_reference_hint() {
    let backend = MockPageCacheBackend::new(1);
    let cache = base::new_backend_page_cache(&backend, 1);
    let vmo = cache.as_vmo();
    let page = get_vmo_page(vmo, 0);
    let vmo = vmo.as_backed_vmo().unwrap();
    {
        let _guard = page.lock_guard();
        assert_eq!(vmo.try_reclaim_page(&page), ReclaimResult::Busy);
    }
    {
        let _guard = vmo.rmap().lock();
        assert_eq!(vmo.try_reclaim_page(&page), ReclaimResult::Busy);
    }
    cache.write_bytes(0, &[0x45]).unwrap();
    assert_eq!(vmo.try_reclaim_page(&page), ReclaimResult::Busy);
    cache.flush_range(0..PAGE_SIZE).unwrap();
    assert_eq!(vmo.try_reclaim_page(&page), ReclaimResult::Referenced);
    assert_eq!(vmo.try_reclaim_page(&page), ReclaimResult::Removed);
    assert_eq!(backend.persisted_page_bytes(0)[0], 0x45);
}

#[ktest]
fn writeback_protects_a_clean_page() {
    let backend = MockPageCacheBackend::new(1);
    backend.set_completion(IoKind::Write, IoCompletion::Deferred);
    let cache = Arc::new(base::new_backend_page_cache(&backend, 1));
    cache.write_bytes(0, &[0x62]).unwrap();
    let page = get_vmo_page(cache.as_vmo(), 0);
    let vmo = cache.as_vmo().as_backed_vmo().unwrap();
    let writer = base::spawn_thread(cache.clone(), |cache| cache.flush_range(0..PAGE_SIZE));
    backend.wait_for_deferred_bios(IoKind::Write, 1);
    assert!(page.state().is_up_to_date());
    assert_eq!(vmo.try_reclaim_page(&page), ReclaimResult::Busy);
    assert!(backend.complete_next_deferred_bio(IoKind::Write, BioStatus::Complete));
    writer.join().unwrap();
    assert_eq!(vmo.try_reclaim_page(&page), ReclaimResult::Referenced);
    assert_eq!(vmo.try_reclaim_page(&page), ReclaimResult::Removed);
}

#[ktest]
fn last_handle_clears_pages_despite_temporary_arc() {
    let backend = MockPageCacheBackend::new(1);
    let cache = base::new_backend_page_cache(&backend, 1);
    let handle = cache.as_vmo().clone_handle();
    let page = get_vmo_page(&handle, 0);
    let temporary = handle.clone_weak().upgrade().unwrap();
    drop(cache);
    assert!(!page.metadata().is_cancelled());
    drop(handle);
    assert!(page.metadata().is_cancelled());
    assert!(temporary.pages.load(&disable_preempt(), 0).is_none());
    let vmo = temporary.as_backed_vmo().unwrap();
    assert_eq!(vmo.try_reclaim_page(&page), ReclaimResult::Stale);
}

#[ktest]
fn buffered_write_retries_at_first_reclaimed_page() {
    let backend = MockPageCacheBackend::new(3);
    let cache = Arc::new(base::new_backend_page_cache(&backend, 3));
    let pages = [
        get_vmo_page(cache.as_vmo(), 0),
        get_vmo_page(cache.as_vmo(), 1),
        get_vmo_page(cache.as_vmo(), 2),
    ];
    let pattern: Vec<_> = (0..3)
        .flat_map(|index| vec![0x40 + index; PAGE_SIZE])
        .collect();
    let first_guard = pages[0].lock_guard();
    let last_refs = pages[2].reference_count();
    let writer = base::spawn_thread((cache.clone(), pattern.clone()), |(cache, pattern)| {
        cache.write_bytes(0, &pattern)
    });
    // The writer has collected its whole batch and is blocked on the first page.
    base::wait_until(
        || pages[2].reference_count() > last_refs,
        "writer did not collect its batch",
    );
    let vmo = cache.as_vmo().as_backed_vmo().unwrap();
    assert_eq!(vmo.try_reclaim_page(&pages[1]), ReclaimResult::Referenced);
    assert_eq!(vmo.try_reclaim_page(&pages[1]), ReclaimResult::Removed);
    drop(first_guard);
    writer.join().unwrap();

    let mut bytes = vec![0; pattern.len()];
    cache.read_bytes(0, &mut bytes).unwrap();
    assert_eq!(bytes, pattern);
    cache.flush_range(0..pattern.len()).unwrap();
    assert_eq!(backend.persisted_page_bytes(1), vec![0x41; PAGE_SIZE]);
    assert_eq!(backend.persisted_page_bytes(2), vec![0x42; PAGE_SIZE]);
}
