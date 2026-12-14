// SPDX-License-Identifier: MPL-2.0

//! EROFS inode implementation.
//!
//! [`ErofsInode`] represents one live inode.
//! It owns the decoded `InodeDesc` and an [`InodePayload`].
//! Regular files, directories, and slow symlinks use a logical page cache.
//! Fast symlinks store the target directly in the inode.
//! [`Erofs`] shares a live inode by NID,
//! and the VFS adapter exposes it through the inode traits.
//!
//! # Read path
//!
//! Regular-file reads enter through [`ErofsInode::read_at()`] and read the logical
//! page cache.
//! On a cache miss, the backend fills the page according to the inode's data layout:
//! plain image data, inline data in [`MetadataCache`],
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

use ostd::mm::VmWriter;

use self::desc::InodeDataLayout;
use super::{fs::Erofs, meta::MetadataCache};
use crate::{
    fs::{file::InodeType, vfs::inode::Extension},
    prelude::{Arc, Box, Result, Weak, errno, vec},
    vm::page_cache::{ErrorRecord, PageCache, PageCacheBackend, Readahead},
};

/// A read-only EROFS inode.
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
    /// Writeback error record shared with the image device.
    fs_error_record: Arc<ErrorRecord>,
    /// Logical page cache or inline target, if any.
    payload: InodePayload,
}

impl ErofsInode {
    /// Creates a runtime inode with the payload required by its data layout.
    pub(super) fn new(
        ino: u64,
        inode_desc: desc::InodeDesc,
        fs: Weak<Erofs>,
        metadata_cache: &MetadataCache,
        fs_error_record: Arc<ErrorRecord>,
    ) -> Result<Arc<Self>> {
        let fast_target = if let Some(offset) = inode_desc.fast_symlink_offset() {
            let mut target = vec![0; inode_desc.size()].into_boxed_slice();
            metadata_cache.read_bytes(offset, &mut target)?;
            Some(target)
        } else {
            None
        };

        Ok(Arc::new_cyclic(|inode_ref: &Weak<Self>| {
            let payload = match (fast_target, inode_desc.data_layout()) {
                (Some(target), _) => InodePayload::FastSymlink(target),
                (None, InodeDataLayout::Device(_) | InodeDataLayout::NoData) => {
                    InodePayload::NoData
                }
                (None, _) => {
                    let backend: Weak<dyn PageCacheBackend> = inode_ref.clone();
                    let cache = PageCache::new_with_backend(inode_desc.size(), backend)
                        .expect("page-cache VMO construction should not fail");
                    InodePayload::DataBacked(cache)
                }
            };

            Self {
                ino,
                inode_desc,
                extension: Extension::new(),
                fs,
                fs_error_record,
                payload,
            }
        }))
    }

    /// Reads file data at byte offset `offset` into `writer` through the inode's page cache.
    ///
    /// If the read fails, returns the error without advancing `writer`.
    /// Bytes copied before the error remain in the destination.
    pub(super) fn read_at(
        &self,
        offset: usize,
        writer: &mut VmWriter,
        readahead: Option<&Readahead>,
    ) -> Result<usize> {
        let Some(cache) = self.file_cache() else {
            return Err(match self.inode_desc.inode_type() {
                InodeType::Dir => errno!(EISDIR),
                _ => errno!(EINVAL),
            });
        };

        let file_size = self.inode_desc().size();
        if offset >= file_size {
            return Ok(0);
        }
        let read_len = writer.avail().min(file_size - offset);

        cache.read_buffered_with_len(offset, writer, read_len, readahead)?;
        Ok(read_len)
    }

    /// Returns the page cache for a regular file.
    pub(super) fn file_cache(&self) -> Option<&PageCache> {
        if self.inode_desc.inode_type() == InodeType::File {
            self.data_cache()
        } else {
            None
        }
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

    /// Returns the inode's data page cache, including directories and slow symlinks.
    fn data_cache(&self) -> Option<&PageCache> {
        match &self.payload {
            InodePayload::DataBacked(cache) => Some(cache),
            InodePayload::FastSymlink(_) | InodePayload::NoData => None,
        }
    }
}

/// Runtime data selected from the inode type and on-disk layout.
#[derive(Debug)]
enum InodePayload {
    /// Logical pages backed by a weak reference to this inode.
    DataBacked(PageCache),
    /// Inline symlink target copied from the inode's metadata block.
    FastSymlink(Box<[u8]>),
    /// Device nodes, named pipes, and sockets have no file data.
    NoData,
}
