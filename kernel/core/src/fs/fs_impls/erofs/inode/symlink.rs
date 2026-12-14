// SPDX-License-Identifier: MPL-2.0

//! Reading and decoding EROFS symbolic-link targets.
//!
//! Fast symlinks supply the target from the inode. Slow symlinks use the
//! logical page cache. Both paths validate the target when it is read.

use ostd::mm::VmWriter;

use super::{ErofsInode, InodePayload};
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
        let target_len = self.inode_desc().size();
        if target_len > utils::PATH_MAX {
            return Err(errno!(ENAMETOOLONG));
        }

        let target_bytes = match &self.payload {
            InodePayload::FastSymlink(target) => target.to_vec(),
            InodePayload::DataBacked(cache) => {
                let mut target_buf = vec![0; target_len];
                cache.read_buffered(
                    0,
                    &mut VmWriter::from(target_buf.as_mut_slice()).to_fallible(),
                    None,
                )?;
                target_buf
            }
            InodePayload::NoData => return Err(errno!(EINVAL)),
        };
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
