// SPDX-License-Identifier: MPL-2.0

//! Symlink storage and access for EXT2/EXT4 inodes.
//!
//! Both storage formats reserve one byte for a trailing NUL. The inode's
//! file size counts only the target bytes.
//!
//! - A **fast symlink** stores up to 59 target bytes in the inode's 60-byte
//!   block pointer area without allocating a data block.
//! - A **slow symlink** stores a longer target in one data block through
//!   the page cache.
//!
//! Reference: <https://docs.kernel.org/filesystems/ext4/ifork.html#symbolic-links>

#![short_vis_path::add(ext4)]

use super::{
    Inode, InodeInner, InodePayload, MAX_FAST_SYMLINK_LEN, NewInodeType, RAW_BLOCK_PTRS_LEN,
};
use crate::fs::ext4::{FilePerm, journal::MetadataUpdate, prelude::*, utils};

/// A symlink target stored inline in the inode.
#[derive(Debug)]
pub(super) struct FastSymlinkTarget {
    block_ptrs: [u32; RAW_BLOCK_PTRS_LEN],
}

impl FastSymlinkTarget {
    pub(super) fn new(block_ptrs: [u32; RAW_BLOCK_PTRS_LEN]) -> Self {
        Self { block_ptrs }
    }

    fn write(&mut self, target: &[u8]) {
        debug_assert!(target.len() < MAX_FAST_SYMLINK_LEN);
        self.block_ptrs.as_mut_bytes()[..target.len()].copy_from_slice(target);
    }

    fn read(&self, len: usize) -> Vec<u8> {
        self.block_ptrs.as_bytes()[..len].to_vec()
    }

    pub(super) fn block_ptrs(&self) -> [u32; RAW_BLOCK_PTRS_LEN] {
        self.block_ptrs
    }
}

impl Inode {
    /// Reads symbolic link target bytes and decodes them as UTF-8.
    pub(in ext4) fn read_link(&self) -> Result<String> {
        if self.type_ != InodeType::SymLink {
            return Err(errno!(EINVAL));
        }

        let inner = self.inner.read();
        inner.read_link()
    }

    /// Creates a symbolic-link inode with its target under this directory.
    pub(in ext4) fn create_symlink(
        &self,
        name: &str,
        target: &str,
        perm: FilePerm,
    ) -> Result<Arc<Inode>> {
        if target.len() >= BLOCK_SIZE {
            return Err(errno!(ENAMETOOLONG));
        }

        self.create_initialized_child(name, NewInodeType::SymLink, perm, |child, update| {
            let mut child_inner = child.inner.write();
            child_inner.write_symlink_target(update, target)?;
            child_inner.set_mtime_ctime(utils::now());
            Ok(())
        })
    }
}

impl InodeInner {
    /// Returns whether this symlink uses fast (inline) storage.
    pub(super) fn is_fast_symlink(&self) -> bool {
        matches!(self.payload, InodePayload::FastSymlink { .. })
    }

    /// Initializes the target of a newly created symlink.
    fn write_symlink_target(
        &mut self,
        update: &mut MetadataUpdate<'_>,
        target: &str,
    ) -> Result<()> {
        debug_assert_eq!(self.file_size(), 0);
        let InodePayload::FastSymlink { target: inline } = &mut self.payload else {
            unreachable!("a new symlink starts with an empty inline target");
        };
        let target_len = target.len();

        // The trailing NUL must fit alongside the target.
        if target_len < MAX_FAST_SYMLINK_LEN {
            inline.write(target.as_bytes());
        } else {
            self.payload = InodePayload::new_data_backed(update.fs, &self.desc);
            self.prepare_write(update, 0, target_len)?;
            self.page_cache().write_bytes(0, target.as_bytes())?;
            self.flush_data_before_commit(update, 0..target_len)?;
        }

        self.set_file_size(target_len);
        Ok(())
    }

    fn read_link(&self) -> Result<String> {
        let link_size = self.file_size();

        if let InodePayload::FastSymlink { target } = &self.payload {
            // Never return the byte reserved for the trailing NUL.
            let read_len = link_size.min(MAX_FAST_SYMLINK_LEN - 1);
            let target_bytes = target.read(read_len);
            return String::from_utf8(target_bytes)
                .map_err(|_| errno!(EIO, "symlink target is not valid UTF-8"));
        }

        let mut target = vec![0u8; link_size];
        self.page_cache()
            .read_bytes(0, &mut target)
            .map_err(|_| errno!(EIO, "failed to read symlink target from page cache"))?;

        String::from_utf8(target).map_err(|_| errno!(EIO, "symlink target is not valid UTF-8"))
    }
}
