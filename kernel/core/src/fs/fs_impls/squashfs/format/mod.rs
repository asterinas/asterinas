// SPDX-License-Identifier: MPL-2.0

//! The on-disk records of a Squashfs 4.0 image.
//!
//! Every record describes a fixed-width on-disk value with no I/O, no allocation, and no state.
//! Plain `Pod` wire records are decoded directly by layout on the reader side (such as via
//! `MetadataReader::read_val`), and a record that needs no validation implements
//! [`DirectReadRecord`].
//! Records with format invariants or explicit decoders (`SuperBlock`, `FragmentEntry`,
//! `XattrIdTableHeader`, `XattrIdEntry`, `MetadataBlockHeader`, and `BlockListEntry`)
//! provide `decode` and return `None` on invalid input.
//! Multi-byte fields of the wire records are little-endian byte-order types, so they decode
//! to host integers safely on any target byte order, with no compile error and no panic.
//!
//! # Module map
//!
//! | Submodule | Responsibility |
//! |---|---|
//! | `block` | The length-and-compression word in front of every stored block |
//! | `dir` | Directory headers, directory entries, and directory index entries |
//! | `fragment` | The fragment entry |
//! | `inode` | The inode reference, the record header, and the inode record bodies |
//! | `metadata_ref` | The position inside a metadata stream and the packed table reference |
//! | `superblock` | The 96-byte superblock and the geometry it states |
//! | `xattr` | The xattr id table, its id entries, and the attribute entries and values |

#![short_vis_path::add(squashfs)]

pub(super) mod block;
pub(super) mod dir;
pub(super) mod fragment;
pub(super) mod inode;
pub(super) mod metadata_ref;
pub(super) mod superblock;
pub(super) mod xattr;

use crate::prelude::Pod;

/// A little-endian wire record that a reader may copy straight out of a byte stream.
///
/// The record carries no format invariant beyond its layout, so a reader loads it without
/// a `decode` check.
pub(in squashfs) trait DirectReadRecord: Pod {}
