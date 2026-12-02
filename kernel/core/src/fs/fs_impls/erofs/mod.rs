// SPDX-License-Identifier: MPL-2.0

//! Read-only support for the Enhanced Read-Only File System (EROFS).
//!
//! An EROFS image stores filesystem metadata and file contents on a block device.
//! File contents may be stored in LZ4-compressed physical clusters (pclusters).
//!
//! Mounting validates the superblock, creates an [`fs::Erofs`] instance, and opens
//! its root inode.
//! The instance owns the block device and filesystem-wide caches.
//! Each [`inode::ErofsInode`] represents a file, directory, or symbolic link, and
//! the VFS adapters expose these objects through the filesystem and inode traits.
//!
//! File reads fill the inode's logical page cache.
//! Plain extents read their image ranges directly.
//! Compressed extents map requested output ranges to pclusters and share each
//! block-backed pcluster's on-disk input page.
//! LZ4 decodes into a reusable batch buffer,
//! then the requested ranges are copied into file-cache pages.
//! Metadata and inline file data use the shared raw-image
//! page cache.
//!
//! # Module structure
//!
//! | Module            | Responsibility                                         |
//! |-------------------|--------------------------------------------------------|
//! | [`fs_type`]       | Mount requests and per-device instance reuse           |
//! | [`fs`]            | Filesystem state, shared caches, and mount policies     |
//! | [`super_block`]   | Superblock and compression configuration loading        |
//! | [`ondisk`]        | On-disk layouts, constants, and metadata decoding        |
//! | [`inode`]         | Inode loading, file reads, directories, and symlinks    |
//! | [`impl_for_vfs`]  | Wires EROFS types into the VFS trait interfaces         |
//! | [`meta`]          | Raw-image page cache for metadata and inline file data  |
//! | [`block_backend`] | Block-device page reads and image-range checks          |
//! | [`compressed`]    | Compressed mapping, shared pclusters, and completion    |
//! | [`decompressor`]  | LZ4 input preparation and decompression                 |
//! | [`systree_node`]  | Per-device decompression policy exposed through sysfs   |

use crate::fs::vfs::registry;

mod block_backend;
mod compressed;
mod decompressor;
mod fs;
mod fs_type;
mod impl_for_vfs;
mod inode;
mod meta;
mod ondisk;
mod super_block;
mod systree_node;

/// Registers the EROFS filesystem type with the VFS registry.
pub(super) fn init() {
    registry::register(&fs_type::EROFS_TYPE).unwrap();
}
