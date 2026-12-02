// SPDX-License-Identifier: MPL-2.0

//! Metadata and inline-data page cache for EROFS.
//!
//! [`MetadataCache`] is the filesystem-wide cache for inode records, xattrs,
//! compression indexes, and inline file data.
//! These objects can occupy the same image page, so their readers share cached
//! pages through one VMO backed by [`RawPageBackend`].

use aster_block::BlockDevice;
use ostd::mm::VmWriter;

use super::{
    block_backend::RawPageBackend,
    ondisk::inode::{self as raw, RawInode, RawInodeCompact, RawInodeExtended},
};
use crate::{
    prelude::{Arc, Pod, Result},
    vm::page_cache::{PageCache, VmoMapMode},
};

/// A filesystem-wide page cache for metadata and inline file data.
pub(super) struct MetadataCache {
    cache: PageCache,
    // The VMO holds only a weak reference, so keep its backend alive here.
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

    /// Reads a compact or extended inode record at `offset_bytes`.
    pub(super) fn read_raw_inode(&self, offset_bytes: usize) -> Result<RawInode> {
        let mut bytes = [0; raw::EXTENDED_INODE_SIZE_BYTES];
        let (prefix, suffix) = bytes.split_at_mut(raw::COMPACT_INODE_SIZE_BYTES);
        self.read(
            offset_bytes,
            &mut VmWriter::from(&mut *prefix).to_fallible(),
        )?;
        let compact = RawInodeCompact::from_bytes(prefix);
        let format = u16::from_le(compact.format);
        if format & raw::INODE_VERSION_MASK == 0 {
            return Ok(RawInode::Compact(compact));
        }

        self.read(
            offset_bytes + raw::COMPACT_INODE_SIZE_BYTES,
            &mut VmWriter::from(suffix).to_fallible(),
        )?;
        Ok(RawInode::Extended(RawInodeExtended::from_bytes(&bytes)))
    }

    /// Reads a complete byte range from the image through the metadata cache.
    pub(super) fn read(&self, offset_bytes: usize, writer: &mut VmWriter) -> Result<()> {
        self.backend
            .check_image_range(offset_bytes, writer.avail())?;
        self.cache.as_vmo().read(offset_bytes, writer, None)
    }
}
