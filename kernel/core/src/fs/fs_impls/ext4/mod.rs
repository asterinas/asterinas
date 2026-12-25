// SPDX-License-Identifier: MPL-2.0

//! Shared EXT2/EXT4 filesystem implementation.
//!
//! [`Ext4`] represents a mounted filesystem; [`Inode`] provides file, directory,
//! symlink, and extended-attribute operations through `impl_for_vfs`.
//! `block_group` manages local allocation and inode tables, while `super_block`
//! validates filesystem geometry and features.
//!
//! Both filesystems use 4 KiB blocks.
//! EXT4 supports writable extents. For EXT4 volumes with an internal
//! [`JBD2`](crate::fs::jbd2) journal, the [`journal`] module implements
//! ordered metadata journaling. Newly exposed file data must reach its
//! home blocks before the journal commits the corresponding metadata.
//!
//! Inline data, metadata checksums, 64-bit block addresses, and
//! indexed directories are unsupported.
//!
//! # References
//!
//! - <https://docs.kernel.org/filesystems/ext4/journal.html>
//! - <https://www.kernel.org/doc/html/latest/filesystems/ext2.html>
//! - <https://www.nongnu.org/ext2-doc/ext2.html>

// Set this module's log prefix for `ostd::log`.
macro_rules! __log_prefix {
    () => {
        "ext2: "
    };
}

use fs::Ext4;
use inode::{FilePerm, Inode};

pub(in crate::fs) use self::fs_type::{EXT2_TYPE, EXT4_TYPE};
use crate::fs::vfs::registry;

mod allocator;
mod block_group;
mod fs;
mod fs_type;
mod impl_for_vfs;
mod inode;
mod journal;
mod metadata;
mod prelude;
mod super_block;
mod utils;
mod xattr;

#[cfg(ktest)]
mod test_utils;

/// Registers the ext2 and ext4 filesystem types with the VFS registry.
pub(super) fn init() {
    registry::register(&EXT4_TYPE).unwrap();
    registry::register(&EXT2_TYPE).unwrap();
}
