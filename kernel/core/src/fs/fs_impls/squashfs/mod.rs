// SPDX-License-Identifier: MPL-2.0

//! A read-only Squashfs 4.0 implementation.
//!
//! A Squashfs image packs a whole directory tree into one compressed byte range on a
//! block device: metadata blocks hold the inode and directory tables, and each file's
//! block list records the lengths of its data blocks.
//!
//! # Module map
//!
//! | Submodule | Responsibility |
//! |---|---|
//! | [`format`] | The on-disk records, decoded from bytes without I/O or allocation |
//! | [`fs`] | The filesystem state one instance owns and the validation a mount performs |
//! | [`fs_type`] | The `squashfs` registration entry |
//! | [`image`] | Reading the image, its metadata stream, and the records built on them |
//! | [`impl_for_vfs`] | The `FileSystem`, `Inode`, and `FileOps` implementations |
//! | [`inode`] | One inode's state, directory walk, and page cache backend |

mod format;
mod fs;
mod fs_type;
mod image;
mod impl_for_vfs;
mod inode;

pub(in crate::fs::fs_impls) use self::fs_type::init;
