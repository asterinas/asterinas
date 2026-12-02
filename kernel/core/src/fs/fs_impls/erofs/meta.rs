// SPDX-License-Identifier: MPL-2.0

//! Metadata and inline-data page cache for EROFS.
//!
//! [`MetadataCache`] is the filesystem-wide cache for inode records, xattrs,
//! compression indexes, and inline file data.
//! These objects can occupy the same
//! image page, so all of their readers share one VMO and reuse pages loaded by
//! one another.
//!
//! Linux EROFS reads metadata through the block device's page-cache mapping.
//! This module provides the corresponding per-filesystem cache with a VMO backed
//! by [`RawPageBackend`].
//!
//! Reference: <https://github.com/torvalds/linux/blob/v6.12/fs/erofs/data.c>

use aster_block::BlockDevice;
use ostd::mm::VmWriter;

use super::block_backend::RawPageBackend;
use crate::{
    prelude::{Arc, Result},
    vm::page_cache::{PageCache, VmoMapMode},
};

/// An instance-local raw-image page cache that retains its backing reader.
pub(super) struct MetadataCache {
    // Fields drop in declaration order: retire `cache` pages before `backend`.
    cache: PageCache,
    // The VMO reads from the device through `RawPageBackend`.
    backend: Arc<RawPageBackend>,
}

impl MetadataCache {
    pub(super) fn new(device: Arc<dyn BlockDevice>) -> Result<Self> {
        let backend = Arc::new(RawPageBackend::new(device)?);
        let cache = PageCache::new_with_backend(
            backend.page_cache_capacity_bytes(),
            Arc::downgrade(&backend) as _,
        )?;
        Ok(Self { cache, backend })
    }

    pub(super) fn backend(&self) -> &Arc<RawPageBackend> {
        &self.backend
    }

    /// Returns whether the page containing `offset_bytes` is already available in the cache.
    pub(super) fn is_page_ready(&self, offset_bytes: usize) -> bool {
        self.cache
            .as_vmo()
            .try_commit_page(offset_bytes, VmoMapMode::SharedRead)
            .is_ok()
    }

    /// Reads a complete byte range from the image through the metadata cache.
    pub(super) fn read(&self, offset_bytes: usize, writer: &mut VmWriter) -> Result<()> {
        self.backend
            .check_image_range(offset_bytes, writer.avail())?;
        self.cache.as_vmo().read(offset_bytes, writer, None)
    }
}
