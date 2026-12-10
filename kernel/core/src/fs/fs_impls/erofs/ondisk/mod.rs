// SPDX-License-Identifier: MPL-2.0

//! EROFS on-disk structures, format constants, and parsing helpers.
//!
//! The submodules cover superblocks, inodes, compression indexes, directory
//! entries, extended attributes, and superblock checksums.

pub(super) mod checksum;
pub(super) mod compression;
pub(super) mod dir_entry;
pub(super) mod inode;
pub(super) mod super_block;
pub(super) mod xattr;
