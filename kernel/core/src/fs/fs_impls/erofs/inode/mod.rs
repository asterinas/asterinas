// SPDX-License-Identifier: MPL-2.0

//! EROFS inode implementation.
//!
//! [`ErofsInode`] represents one live inode.
//! It owns the decoded [`InodeDesc`](desc::InodeDesc)
//! and the logical page cache used for file data.
//! [`Erofs`] shares a live inode by NID,
//! and the VFS adapter exposes it through the inode traits.
//!
//! # Read path
//!
//! Regular-file reads enter through [`ErofsInode::read_at()`] and read the logical
//! page cache.
//! On a cache miss, the backend fills the page according to the inode's data layout:
//! plain image data, inline data in [`MetadataCache`](super::meta::MetadataCache),
//! or the compressed pcluster pipeline.
//!
//! # Module structure
//!
//! | Submodule   | Responsibility                                           |
//! |-------------|----------------------------------------------------------|
//! | [`desc`]    | Inode loading, attributes, and flat-page mapping          |
//! | [`backend`] | Page filling and read submissions for each data layout   |
//! | [`dir`]     | Directory lookup and iteration                           |
//! | [`symlink`] | Symlink target reads                                     |
//! | [`xattr`]   | On-demand initialization, lookup, and listing of xattrs   |

mod backend;
pub(super) mod desc;
mod dir;
mod symlink;
mod xattr;

use ostd::mm::{self, VmWriter};

use super::{block_backend::RawPageBackend, fs::Erofs};
use crate::{
    fs::{file::InodeType, vfs::inode::Extension},
    prelude::{Arc, Result, Weak, errno},
    vm::page_cache::{PageCache, PageCacheBackend, Readahead},
};

/// A read-only EROFS inode and its logical page cache.
#[derive(Debug)]
pub(super) struct ErofsInode {
    /// NID identifying this inode within the image.
    ino: u64,
    /// Decoded attributes, extended attributes, and data locations.
    inode_desc: desc::InodeDesc,
    /// VFS extension slot shared by all references to this inode.
    extension: Extension,
    /// Filesystem that supplied this inode's description and data.
    fs: Weak<Erofs>,
    /// Logical page cache with a weak reference to this inode as its backend.
    data_cache: PageCache,
    /// Raw device reader used for page-cache read submissions.
    raw_backend: Arc<RawPageBackend>,
}

impl ErofsInode {
    /// Creates a runtime inode and its empty page cache.
    pub(super) fn new(
        ino: u64,
        inode_desc: desc::InodeDesc,
        fs: Weak<Erofs>,
        raw_backend: Arc<RawPageBackend>,
    ) -> Arc<Self> {
        Arc::new_cyclic(|inode_ref: &Weak<Self>| {
            let capacity_bytes = match inode_desc.data_layout() {
                desc::InodeDataLayout::Plain { .. }
                | desc::InodeDataLayout::Inline { .. }
                | desc::InodeDataLayout::Compressed(_) => {
                    inode_desc.size_bytes().next_multiple_of(mm::PAGE_SIZE)
                }
                desc::InodeDataLayout::Device(_) | desc::InodeDataLayout::NoData => 0,
            };
            let cache_backend: Weak<dyn PageCacheBackend> = inode_ref.clone();
            let data_cache = PageCache::new_with_backend(capacity_bytes, cache_backend)
                .expect("page-cache VMO construction should not fail");
            Self {
                ino,
                inode_desc,
                extension: Extension::new(),
                fs,
                data_cache,
                raw_backend,
            }
        })
    }

    /// Reads file data at byte offset `offset_bytes` into `writer` through the inode's page cache.
    ///
    /// If the read fails, returns the error without advancing `writer`.
    /// Bytes copied before the error remain in the destination.
    pub(super) fn read_at(
        &self,
        offset_bytes: usize,
        writer: &mut VmWriter,
        readahead: Option<&Readahead>,
    ) -> Result<usize> {
        match self.inode_desc().inode_type() {
            InodeType::File => (),
            InodeType::Dir => return Err(errno!(EISDIR)),
            _ => return Err(errno!(EINVAL)),
        }

        let size_bytes = self.inode_desc().size_bytes();
        if offset_bytes >= size_bytes {
            return Ok(0);
        }
        let read_len_bytes = writer.avail().min(size_bytes - offset_bytes);

        self.data_cache
            .read_buffered_with_len(offset_bytes, writer, read_len_bytes, readahead)?;
        Ok(read_len_bytes)
    }

    /// Returns this inode's NID.
    pub(super) const fn ino(&self) -> u64 {
        self.ino
    }

    /// Returns this inode's validated description.
    pub(super) fn inode_desc(&self) -> &desc::InodeDesc {
        &self.inode_desc
    }

    /// Returns this inode's filesystem.
    pub(super) fn file_system(&self) -> Result<Arc<Erofs>> {
        self.fs
            .upgrade()
            .ok_or_else(|| errno!(EIO, "filesystem already dropped"))
    }

    /// Returns the extension slot shared by all references to this inode.
    pub(super) fn extension(&self) -> &Extension {
        &self.extension
    }

    /// Returns the page cache for a regular file.
    pub(super) fn file_cache(&self) -> Option<&PageCache> {
        (self.inode_desc().inode_type() == InodeType::File).then_some(&self.data_cache)
    }
}
