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
//! | [`desc`]    | Inode loading, attributes, xattrs, and flat-page mapping |
//! | [`backend`] | Page filling and read submissions for each data layout   |
//! | [`dir`]     | Directory lookup and iteration                           |
//! | [`symlink`] | Symlink target reads                                     |

mod backend;
pub(super) mod desc;
mod dir;
mod symlink;

use ostd::mm::{self, VmWriter};

use super::{block_backend::RawPageBackend, fs::Erofs};
use crate::{
    fs::{
        file::{InodeType, StatusFlags},
        vfs::inode::Extension,
    },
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
    data_cache: Arc<PageCache>,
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
            let data_cache = Arc::new(
                PageCache::new_with_backend(capacity_bytes, cache_backend)
                    .expect("page-cache VMO construction should not fail"),
            );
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

    /// Reads file data at `offset` into `writer` through the inode's page cache.
    pub(super) fn read_at(
        &self,
        offset: usize,
        writer: &mut VmWriter,
        status_flags: StatusFlags,
        readahead: Option<&Readahead>,
    ) -> Result<usize> {
        match self.inode_desc().inode_type() {
            InodeType::File => (),
            InodeType::Dir => return Err(errno!(EISDIR)),
            _ => return Err(errno!(EINVAL)),
        }

        if status_flags.contains(StatusFlags::O_DIRECT) {
            return Err(errno!(EOPNOTSUPP));
        }

        let size = self.inode_desc().size_bytes();
        if offset >= size || writer.avail() == 0 {
            return Ok(0);
        }
        let read_len = writer.avail().min(size - offset);

        let (result, copied) = {
            let mut limited = writer.clone_exclusive();
            limited.limit(read_len);
            let result = self
                .data_cache
                .as_vmo()
                .read(offset, &mut limited, readahead);
            let copied = read_len - limited.avail();
            (result, copied)
        };

        writer.skip(copied);
        // Report bytes already copied when a later read fails.
        match result {
            Err(error) if copied == 0 => Err(error),
            _ => Ok(copied),
        }
    }
}
