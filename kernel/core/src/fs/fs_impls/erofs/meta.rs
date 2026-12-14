// SPDX-License-Identifier: MPL-2.0

//! Filesystem-wide page cache for EROFS metadata and inline data.
//!
//! [`MetadataCache`] serves on-disk inodes, xattrs, compression indexes, and
//! inline data. Because these objects can share the same image page, readers
//! access them through a shared [`PageCache`] backed by [`ImageDevice`].

use ostd::mm::VmWriter;

use super::{
    device::ImageDevice,
    ondisk::inode::{self as raw_inode, RawInode, RawInodeCompact, RawInodeExtended},
};
use crate::{
    prelude::{Arc, Pod, Result},
    vm::page_cache::{CachePage, PageCache, VmoMapMode},
};

/// A filesystem-wide page cache for metadata and inline data.
pub(super) struct MetadataCache {
    // Cached metadata and inline pages, dropped before `device`.
    cache: PageCache,
    // The VMO holds only a weak reference, so keep its device backend alive here.
    device: Arc<ImageDevice>,
}

impl MetadataCache {
    pub(super) fn new(device: Arc<ImageDevice>) -> Result<Self> {
        let cache = device.new_page_cache()?;
        Ok(Self { cache, device })
    }

    /// Returns a ready inline-input page if its requested range fits the device.
    ///
    /// The range must fit within one page.
    pub(super) fn get_ready_page(&self, offset: usize, len: usize) -> Option<CachePage> {
        self.device.check_range(offset, len).ok()?;
        self.cache
            .as_vmo()
            .try_commit_page(offset, VmoMapMode::SharedRead)
            .ok()
            .map(|(page, _)| page)
    }

    /// Reads a compact or extended on-disk inode at `offset`.
    pub(super) fn read_raw_inode(&self, offset: usize) -> Result<RawInode> {
        let mut inode_buf = [0; raw_inode::EXTENDED_INODE_SIZE];
        let (compact_buf, extended_buf) = inode_buf.split_at_mut(raw_inode::COMPACT_INODE_SIZE);
        self.read_bytes(offset, compact_buf)?;
        let compact = RawInodeCompact::from_bytes(compact_buf);
        if compact.format() & raw_inode::INODE_VERSION_MASK == 0 {
            return Ok(RawInode::Compact(compact));
        }

        self.read_bytes(offset + raw_inode::COMPACT_INODE_SIZE, extended_buf)?;
        Ok(RawInode::Extended(RawInodeExtended::from_bytes(&inode_buf)))
    }

    /// Reads a fixed-size record at `offset` in its on-disk byte order.
    pub(super) fn read_val<T: Pod>(&self, offset: usize) -> Result<T> {
        let mut value = T::new_zeroed();
        self.read_bytes(offset, value.as_mut_bytes())?;
        Ok(value)
    }

    /// Reads `output.len()` bytes from the image into `output` through the metadata cache.
    pub(super) fn read_bytes(&self, offset: usize, output: &mut [u8]) -> Result<()> {
        self.device.check_range(offset, output.len())?;
        self.cache
            .read_buffered(offset, &mut VmWriter::from(output).to_fallible(), None)?;
        Ok(())
    }

    /// Reads `len` bytes from the image into `writer` through the metadata cache,
    /// leaving any remaining capacity in `writer` intact.
    pub(super) fn read_to_writer(
        &self,
        offset: usize,
        writer: &mut VmWriter,
        len: usize,
    ) -> Result<()> {
        self.device.check_range(offset, len)?;
        self.cache
            .read_buffered_with_len(offset, writer, len, None)?;
        Ok(())
    }
}
