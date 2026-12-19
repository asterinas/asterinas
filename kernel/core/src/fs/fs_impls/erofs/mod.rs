// SPDX-License-Identifier: MPL-2.0

//! Read-only support for the Enhanced Read-Only File System (EROFS).
//!
//! An EROFS image stores filesystem metadata and file contents on a block device.
//! A physical cluster (pcluster) stores the on-disk input for a range of file contents.
//! This range can span multiple file-cache pages.
//! Processing the input fills the requested file ranges in the file cache
//! by LZ4 decompression or by copying uncompressed bytes.
//! Block-backed pclusters store their input in data blocks.
//! Inline pclusters store their input after the inode's compression indexes.
//!
//! Opening a new [`fs::Erofs`] instance validates the device capacity,
//! the superblock, and the root inode descriptor.
//! The VFS then requests the root inode for the mount.
//! The instance and its two image caches share one [`device::ImageDevice`].
//! Each [`inode::ErofsInode`] represents a file, directory, or symbolic link.
//! The VFS adapters expose these objects through the filesystem and inode traits.
//!
//! File reads fill the inode's logical page cache.
//! Flat file data blocks are read directly into the inode's page cache.
//! Reads mapped to block-backed pclusters share their cached on-disk input pages.
//! LZ4 processing uses a reusable buffer before copying the requested file ranges
//! into file-cache pages.
//! Inline pcluster input, other inline file data, and metadata
//! use the metadata cache.
//!
//! # Module structure
//!
//! | Module           | Responsibility                                         |
//! |------------------|--------------------------------------------------------|
//! | [`fs_type`]      | Mount requests and per-device instance reuse           |
//! | [`fs`]           | Filesystem state, shared caches, and mount policies    |
//! | [`super_block`]  | Superblock and compression configuration loading       |
//! | [`ondisk`]       | On-disk layouts, constants, and metadata decoding      |
//! | [`inode`]        | Inode loading, file reads, directories, and symlinks   |
//! | [`impl_for_vfs`] | Wires EROFS types into the VFS trait interfaces        |
//! | [`meta`]         | Raw-image page cache for metadata and inline file data |
//! | [`device`]       | Image capacity, page reads, and range checks           |
//! | [`compressed`]   | Compressed mapping, shared pclusters, and completion   |
//! | [`decompressor`] | LZ4 input preparation and decompression                |

use crate::fs::vfs::registry;

mod compressed;
mod decompressor;
mod device;
mod fs;
mod fs_type;
mod impl_for_vfs;
mod inode;
mod meta;
mod ondisk;
mod super_block;

/// Registers the EROFS filesystem type with the VFS registry.
pub(super) fn init() {
    registry::register(&fs_type::EROFS_TYPE).unwrap();
}
