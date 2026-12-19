// SPDX-License-Identifier: MPL-2.0

//! Page caching for block-backed pcluster input.
//!
//! When a pcluster supplies data to several file pages, reads of those pages
//! can reuse the same cached input block.

use core::ops::Range;

use super::super::super::device::ImageDevice;
use crate::{
    prelude::{Arc, Result, Vec, VmWriter},
    vm::page_cache::{CachePage, PageCache, VmoMapMode},
};

/// The input cache shared by all block-backed pclusters in a mounted filesystem.
#[derive(Debug)]
pub(super) struct PclusterBlockInputCache {
    /// Input pages indexed by their offset in the EROFS image.
    cache: PageCache,
    /// The image device backing the page cache.
    pub(super) device: Arc<ImageDevice>,
}

impl PclusterBlockInputCache {
    pub(super) fn new(cache: PageCache, device: Arc<ImageDevice>) -> Self {
        Self { cache, device }
    }

    pub(super) fn cache(&self) -> &PageCache {
        &self.cache
    }

    /// Returns the input page at `offset` if it is ready.
    pub(super) fn get_ready_page(&self, offset: usize) -> Option<CachePage> {
        self.cache
            .as_vmo()
            .try_commit_page(offset, VmoMapMode::SharedRead)
            .ok()
            .map(|(page, _)| page)
    }

    /// Reads input blocks from `offset`, advancing `writer` as data is copied.
    pub(super) fn read_to_writer(&self, offset: usize, writer: &mut VmWriter) -> Result<()> {
        self.cache.as_vmo().read(offset, writer, None)
    }

    /// Evicts the specified ranges of input blocks.
    pub(super) fn evict_ranges(&self, ranges: Vec<Range<usize>>) {
        for range in ranges {
            let _ = self.cache.evict_range(range);
        }
    }
}
