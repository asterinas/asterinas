// SPDX-License-Identifier: MPL-2.0

//! Symbolic-link targets stored in EROFS inode data.
//!
//! VFS [`Inode::read_link()`](crate::fs::vfs::inode::Inode::read_link) reads the target
//! through [`ErofsInode::read_link()`] and wraps the path string in
//! [`SymbolicLink::Plain`](crate::fs::vfs::inode::SymbolicLink::Plain).

use ostd::mm::VmWriter;

use super::ErofsInode;
use crate::{
    fs::{file::InodeType, utils},
    prelude::{Result, String, Vec, errno, vec},
};

impl ErofsInode {
    /// Reads a target within the VFS path length limit as a UTF-8 string.
    pub(in super::super) fn read_link(&self) -> Result<String> {
        if self.inode_desc().inode_type() != InodeType::SymLink {
            return Err(errno!(EINVAL));
        }
        let target_len_bytes = self.inode_desc().size_bytes();
        if target_len_bytes > utils::PATH_MAX {
            return Err(errno!(ENAMETOOLONG));
        }
        let mut target_bytes = vec![0; target_len_bytes];
        {
            let mut writer = VmWriter::from(target_bytes.as_mut_slice()).to_fallible();
            self.data_cache.as_vmo().read(0, &mut writer, None)?;
        }
        decode_symlink_target(target_bytes)
    }
}

/// Decodes on-disk symlink bytes into the path string consumed by the VFS.
fn decode_symlink_target(target_bytes: Vec<u8>) -> Result<String> {
    if target_bytes.contains(&0) {
        return Err(errno!(EUCLEAN, "erofs symlink target contains a NUL byte"));
    }
    String::from_utf8(target_bytes)
        .map_err(|_| errno!(EOPNOTSUPP, "erofs symlink target is not UTF-8"))
}
