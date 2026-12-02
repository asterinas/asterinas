// SPDX-License-Identifier: MPL-2.0

//! Block input cache ownership and cache-strategy state.

use core::sync::atomic::Ordering;

use aster_block::BlockDevice;

use super::super::super::{
    block_backend::RawPageBackend,
    fs::{AtomicCacheStrategy, CacheStrategy},
};
use crate::{
    prelude::{Arc, Result},
    vm::page_cache::PageCache,
};

/// Maximum number of block input pages read in one contiguous range.
pub(super) const MAX_INPUT_RANGE_PAGES: usize = 32;

/// Ordinary pcluster input pages, separate from the metadata VMO.
#[derive(Debug)]
pub(super) struct PclusterBlockInputCache {
    // Retention policy used by completed block-backed rounds.
    cache_strategy: AtomicCacheStrategy,
    // Cached block-backed pcluster input pages, dropped before `_backend`.
    pub(super) cache: PageCache,
    // The VMO weakly references its backend, so this owner keeps it available.
    _backend: Arc<RawPageBackend>,
}

impl PclusterBlockInputCache {
    pub(super) fn new(device: Arc<dyn BlockDevice>, cache_strategy: CacheStrategy) -> Result<Self> {
        let backend = Arc::new(RawPageBackend::new(device)?);
        let cache = PageCache::new_with_backend(
            backend.page_cache_capacity_bytes(),
            Arc::downgrade(&backend) as _,
        )?;
        Ok(Self {
            cache_strategy: AtomicCacheStrategy::new(cache_strategy),
            cache,
            _backend: backend,
        })
    }

    pub(super) fn cache_strategy(&self) -> CacheStrategy {
        self.cache_strategy.load(Ordering::Relaxed)
    }

    pub(super) fn set_cache_strategy(&self, cache_strategy: CacheStrategy) {
        self.cache_strategy.store(cache_strategy, Ordering::Relaxed);
    }
}
