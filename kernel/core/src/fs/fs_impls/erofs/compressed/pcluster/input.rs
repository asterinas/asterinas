// SPDX-License-Identifier: MPL-2.0

//! Page caching for block-backed pcluster input.
//!
//! When a pcluster supplies data to several file pages, reads of those pages
//! can reuse the same cached input block.

use super::super::super::device::ImageDevice;
use crate::{
    prelude::Arc,
    vm::page_cache::{CachePage, PageCache, VmoMapMode},
};

/// The input cache shared by all block-backed pclusters in a mounted filesystem.
#[derive(Debug)]
pub(super) struct PclusterBlockInputCache {
    /// Input pages indexed by their offset in the EROFS image.
    cache: PageCache,
    /// The image device backing the page cache.
    device: Arc<ImageDevice>,
}

impl PclusterBlockInputCache {
    pub(super) fn new(cache: PageCache, device: Arc<ImageDevice>) -> Self {
        Self { cache, device }
    }

    pub(super) fn cache(&self) -> &PageCache {
        &self.cache
    }

    /// Returns the image device backing the input cache.
    pub(super) fn device(&self) -> &Arc<ImageDevice> {
        &self.device
    }

    /// Returns the input page at `offset` if it is ready.
    pub(super) fn get_ready_page(&self, offset: usize) -> Option<CachePage> {
        self.cache
            .as_vmo()
            .try_commit_page(offset, VmoMapMode::SharedRead)
            .ok()
            .map(|(page, _)| page)
    }
}
