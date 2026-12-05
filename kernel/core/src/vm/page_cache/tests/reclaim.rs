// SPDX-License-Identifier: MPL-2.0

//! Reclaim eligibility, second chances, mapping coverage, and owner teardown.

use ostd::{mm::VmIo, prelude::ktest, task::disable_preempt};

use super::base::{self, IoCompletion, IoKind, MockPageCacheBackend};
use crate::{
    fs::pseudofs::SockFs,
    prelude::*,
    process::ProcessVm,
    thread::kernel_thread::ThreadOptions,
    vm::{
        page_cache::{
            CachePage, CachePageExt, PageCacheBackend, Vmo, VmoFlags, VmoMapMode, VmoOptions,
            vmo::ReclaimResult,
        },
        perms::VmPerms,
        vmar::{MmapMode, VmarHandle, VmarMapOffset},
    },
};

fn commit(vmo: &Arc<Vmo>, index: usize) -> CachePage {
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
    let pages = [commit(vmo, 0), commit(vmo, 1), commit(vmo, 2)];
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
    let page = commit(vmo, 0);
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
    let page = commit(cache.as_vmo(), 0);
    let writer = {
        let cache = cache.clone();
        ThreadOptions::new(move || cache.flush_range(0..PAGE_SIZE).unwrap()).spawn()
    };
    backend.wait_for_deferred_bios(IoKind::Write, 1);
    assert!(page.state().is_up_to_date());
    assert_eq!(cache.as_vmo().try_reclaim_page(&page), ReclaimResult::Busy);
    assert!(backend.complete_next_deferred_bio(IoKind::Write, true));
    writer.join();
    assert_eq!(
        cache.as_vmo().try_reclaim_page(&page),
        ReclaimResult::Referenced
    );
    assert_eq!(
        cache.as_vmo().try_reclaim_page(&page),
        ReclaimResult::Removed
    );
}

#[ktest]
fn last_handle_clears_pages_despite_temporary_arc() {
    let backend = MockPageCacheBackend::new(1);
    let cache = base::new_backend_page_cache(&backend, 1);
    let handle = cache.as_vmo().clone_handle();
    let page = commit(&handle, 0);
    let temporary = handle.clone_weak().upgrade().unwrap();
    drop(cache);
    assert!(!page.metadata().is_cancelled());
    drop(handle);
    assert!(page.metadata().is_cancelled());
    assert!(
        temporary
            .pages
            .cursor(&disable_preempt(), 0)
            .load()
            .is_none()
    );
    assert_eq!(temporary.try_reclaim_page(&page), ReclaimResult::Stale);
}

fn new_vmar() -> VmarHandle {
    crate::time::clocks::init_for_ktest();
    crate::util::random::init();
    VmarHandle::new(ProcessVm::new(SockFs::new_path()))
}

#[ktest]
fn shared_and_private_ranges_protect_only_covered_offsets() {
    for mode in [MmapMode::Shared, MmapMode::Private] {
        let backend = MockPageCacheBackend::new(3);
        let cache = base::new_backend_page_cache(&backend, 3);
        let vmo = cache.as_vmo();
        let vmar = new_vmar();
        let addr = 0x100_0000;
        vmar.new_map(PAGE_SIZE, VmPerms::READ | VmPerms::WRITE)
            .offset(VmarMapOffset::FixedNoReplace(addr))
            .map_mode(mode)
            .vmo(vmo.clone_handle())
            .vmo_offset(PAGE_SIZE)
            .build()
            .unwrap();
        let pages = [commit(vmo, 0), commit(vmo, 1), commit(vmo, 2)];
        assert_eq!(vmo.try_reclaim_page(&pages[1]), ReclaimResult::Mapped);
        vmar.discard_pages(addr..addr + PAGE_SIZE).unwrap();
        assert_eq!(vmo.try_reclaim_page(&pages[1]), ReclaimResult::Mapped);
        for index in [0, 2] {
            assert_eq!(
                vmo.try_reclaim_page(&pages[index]),
                ReclaimResult::Referenced
            );
            assert_eq!(vmo.try_reclaim_page(&pages[index]), ReclaimResult::Removed);
        }
        vmar.remove_mapping(addr..addr + PAGE_SIZE);
        assert_eq!(vmo.try_reclaim_page(&pages[1]), ReclaimResult::Referenced);
        assert_eq!(vmo.try_reclaim_page(&pages[1]), ReclaimResult::Removed);
    }
}

#[ktest]
fn private_split_keeps_reverse_mapping_coverage() {
    let backend = MockPageCacheBackend::new(3);
    let cache = base::new_backend_page_cache(&backend, 3);
    let vmo = cache.as_vmo();
    let parent = new_vmar();
    let addr = 0x100_0000;
    parent
        .new_map(3 * PAGE_SIZE, VmPerms::READ | VmPerms::WRITE)
        .offset(VmarMapOffset::FixedNoReplace(addr))
        .map_mode(MmapMode::Private)
        .vmo(vmo.clone_handle())
        .build()
        .unwrap();
    parent
        .protect(VmPerms::READ, addr + PAGE_SIZE..addr + 2 * PAGE_SIZE)
        .unwrap();

    let page = commit(vmo, 1);
    assert_eq!(vmo.try_reclaim_page(&page), ReclaimResult::Mapped);
    parent.remove_mapping(addr + PAGE_SIZE..addr + 2 * PAGE_SIZE);
    assert_eq!(vmo.try_reclaim_page(&page), ReclaimResult::Referenced);
    assert_eq!(vmo.try_reclaim_page(&page), ReclaimResult::Removed);
    assert!(vmo.rmap().lock().covers_offset(0));
    assert!(vmo.rmap().lock().covers_offset(2 * PAGE_SIZE));
    drop(parent);
    assert!(!vmo.rmap().lock().covers_offset(0));
}

#[ktest]
fn anonymous_dma_and_contiguous_pages_are_excluded() {
    let backend = MockPageCacheBackend::new(1);
    let backend_dyn: Arc<dyn PageCacheBackend> = backend;
    for flags in [VmoFlags::empty(), VmoFlags::CONTIGUOUS] {
        let anon = VmoOptions::new(PAGE_SIZE).flags(flags).alloc().unwrap();
        assert_eq!(
            anon.try_reclaim_page(&commit(&anon, 0)),
            ReclaimResult::Busy
        );
    }
    for flags in [VmoFlags::DMA, VmoFlags::CONTIGUOUS] {
        let vmo = VmoOptions::new_page_cache(PAGE_SIZE, Arc::downgrade(&backend_dyn))
            .flags(flags)
            .alloc()
            .unwrap();
        let page = commit(&vmo, 0);
        assert_eq!(vmo.try_reclaim_page(&page), ReclaimResult::Busy);
        assert_eq!(page.reference_count(), 2);
    }
}

#[ktest]
fn buffered_write_retries_at_first_reclaimed_page() {
    let backend = MockPageCacheBackend::new(3);
    let cache = Arc::new(base::new_backend_page_cache(&backend, 3));
    let pages = [
        commit(cache.as_vmo(), 0),
        commit(cache.as_vmo(), 1),
        commit(cache.as_vmo(), 2),
    ];
    let pattern: Vec<_> = (0..3)
        .flat_map(|index| vec![0x40 + index; PAGE_SIZE])
        .collect();
    let first_guard = pages[0].lock_guard();
    let last_refs = pages[2].reference_count();
    let writer = {
        let cache = cache.clone();
        let pattern = pattern.clone();
        ThreadOptions::new(move || cache.write_bytes(0, &pattern).unwrap()).spawn()
    };
    // The writer has collected its whole batch and is blocked on the first page.
    base::wait_until(
        || pages[2].reference_count() > last_refs,
        "writer did not collect its batch",
    );
    assert_eq!(
        cache.as_vmo().try_reclaim_page(&pages[1]),
        ReclaimResult::Referenced
    );
    assert_eq!(
        cache.as_vmo().try_reclaim_page(&pages[1]),
        ReclaimResult::Removed
    );
    drop(first_guard);
    writer.join();

    let mut bytes = vec![0; pattern.len()];
    cache.read_bytes(0, &mut bytes).unwrap();
    assert_eq!(bytes, pattern);
    cache.flush_range(0..pattern.len()).unwrap();
    assert_eq!(backend.persisted_page_bytes(1), vec![0x41; PAGE_SIZE]);
    assert_eq!(backend.persisted_page_bytes(2), vec![0x42; PAGE_SIZE]);
}
