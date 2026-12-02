// SPDX-License-Identifier: MPL-2.0

//! On-disk representations of compact and extended EROFS inodes.
//!
//! EROFS stores each inode as either a 32-byte compact record or a 64-byte
//! extended record.
//! Bit 0 of `format` selects the representation and its read length.
//! The loader reads the first 32 bytes to determine the format, then
//! reads the trailing 32 bytes only for an extended inode.
//!
//! ```text
//! format bit 0 = 0: compact inode
//! 0                                32
//! [ compact record fields   (32B)  ]
//!
//! format bit 0 = 1: extended inode
//! 0                                32                               64
//! [ extended record, first  (32B)  ][ extended record, trailing 32B  ]
//! ```
//!
//! Reference: <https://erofs.docs.kernel.org/en/latest/ondisk/core_ondisk.html>

#![short_vis_path::add(erofs)]

use core::mem::offset_of;

use ostd::const_assert;

pub(in erofs) const COMPACT_INODE_SIZE_BYTES: usize = 32;
pub(in erofs) const EXTENDED_INODE_SIZE_BYTES: usize = 64;

/// Selects bit 0: zero for a compact inode and one for an extended inode.
pub(in erofs) const INODE_VERSION_MASK: u16 = 0x0001;
/// Selects reserved bits 5-15; bit 4 belongs to the 48-bit layout extension.
pub(in erofs) const FORMAT_RESERVED_MASK: u16 = 0xffe0;
/// Selects the three-bit data-layout field in bits 1-3.
pub(in erofs) const DATA_LAYOUT_MASK: u16 = 0x000e;
/// Converts the selected data-layout field into its numeric layout value.
pub(in erofs) const DATA_LAYOUT_SHIFT: u32 = 1;
const DATA_LAYOUT_FLAT_PLAIN: u16 = 0;
const DATA_LAYOUT_COMPRESSED_FULL: u16 = 1;
const DATA_LAYOUT_FLAT_INLINE: u16 = 2;
const DATA_LAYOUT_COMPRESSED_COMPACT: u16 = 3;

/// The data-layout value encoded in an inode's format field.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in erofs) enum RawDataLayout {
    FlatPlain,
    CompressedFull,
    FlatInline,
    CompressedCompact,
}

impl RawDataLayout {
    pub(in erofs) fn from_bits(bits: u16) -> Option<Self> {
        match bits {
            DATA_LAYOUT_FLAT_PLAIN => Some(Self::FlatPlain),
            DATA_LAYOUT_COMPRESSED_FULL => Some(Self::CompressedFull),
            DATA_LAYOUT_FLAT_INLINE => Some(Self::FlatInline),
            DATA_LAYOUT_COMPRESSED_COMPACT => Some(Self::CompressedCompact),
            _ => None,
        }
    }
}

/// An on-disk inode record selected by its format bit.
#[derive(Debug)]
pub(in erofs) enum RawInode {
    Compact(RawInodeCompact),
    Extended(RawInodeExtended),
}

/// A 32-byte compact inode record.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in erofs) struct RawInodeCompact {
    /// Inode record version and data-layout bits.
    pub(in erofs) format: u16,
    /// Encoded size of the inode-local xattr region; zero means no region.
    pub(in erofs) xattr_icount: u16,
    /// File type and permission bits.
    pub(in erofs) mode: u16,
    /// Number of hard links.
    pub(in erofs) nlink: u16,
    /// Logical file size in bytes.
    pub(in erofs) size_bytes: u32,
    /// Reserved word at `0x0c`, ignored by the core format.
    dontcare_0c: u32,
    /// Data block address, compressed block count, or device number, selected by the inode.
    pub(in erofs) union_value: u32,
    /// Serial number stored in the inode, distinct from its locating NID.
    inode_serial: u32,
    /// Owner user ID.
    pub(in erofs) uid: u16,
    /// Owner group ID.
    pub(in erofs) gid: u16,
    /// The trailing reserved word.
    reserved_1c: u32,
}

const_assert!(size_of::<RawInodeCompact>() == COMPACT_INODE_SIZE_BYTES);
const_assert!(offset_of!(RawInodeCompact, format) == 0x00);
const_assert!(offset_of!(RawInodeCompact, xattr_icount) == 0x02);
const_assert!(offset_of!(RawInodeCompact, mode) == 0x04);
const_assert!(offset_of!(RawInodeCompact, nlink) == 0x06);
const_assert!(offset_of!(RawInodeCompact, size_bytes) == 0x08);
const_assert!(offset_of!(RawInodeCompact, dontcare_0c) == 0x0c);
const_assert!(offset_of!(RawInodeCompact, union_value) == 0x10);
const_assert!(offset_of!(RawInodeCompact, inode_serial) == 0x14);
const_assert!(offset_of!(RawInodeCompact, uid) == 0x18);
const_assert!(offset_of!(RawInodeCompact, gid) == 0x1a);
const_assert!(offset_of!(RawInodeCompact, reserved_1c) == 0x1c);

/// A 64-byte extended inode record.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in erofs) struct RawInodeExtended {
    /// Inode record version and data-layout bits.
    pub(in erofs) format: u16,
    /// Encoded size of the inode-local xattr region; zero means no region.
    pub(in erofs) xattr_icount: u16,
    /// File type and permission bits.
    pub(in erofs) mode: u16,
    /// A reserved field occupying the compact inode's link-count slot.
    reserved_06: u16,
    /// The file size, widened from the compact inode's 32 bits.
    pub(in erofs) size_bytes: u64,
    /// Data block address, compressed block count, or device number, selected by the inode.
    pub(in erofs) union_value: u32,
    /// Serial number stored in the inode, distinct from its locating NID.
    inode_serial: u32,
    /// The user ID, widened from the compact inode's 16 bits.
    pub(in erofs) uid: u32,
    /// The group ID, widened from the compact inode's 16 bits.
    pub(in erofs) gid: u32,
    /// The inode's timestamp in seconds; compact inodes use the superblock time.
    pub(in erofs) time_seconds: u64,
    /// The nanosecond component of the inode's timestamp.
    pub(in erofs) time_nsec: u32,
    /// The link count, widened to 32 bits and moved from the compact offset `0x06`.
    pub(in erofs) nlink: u32,
    /// The extended inode's trailing reserved bytes.
    reserved_30: [u8; 16],
}

const_assert!(size_of::<RawInodeExtended>() == EXTENDED_INODE_SIZE_BYTES);
const_assert!(offset_of!(RawInodeExtended, format) == 0x00);
const_assert!(offset_of!(RawInodeExtended, xattr_icount) == 0x02);
const_assert!(offset_of!(RawInodeExtended, mode) == 0x04);
const_assert!(offset_of!(RawInodeExtended, reserved_06) == 0x06);
const_assert!(offset_of!(RawInodeExtended, size_bytes) == 0x08);
const_assert!(offset_of!(RawInodeExtended, union_value) == 0x10);
const_assert!(offset_of!(RawInodeExtended, inode_serial) == 0x14);
const_assert!(offset_of!(RawInodeExtended, uid) == 0x18);
const_assert!(offset_of!(RawInodeExtended, gid) == 0x1c);
const_assert!(offset_of!(RawInodeExtended, time_seconds) == 0x20);
const_assert!(offset_of!(RawInodeExtended, time_nsec) == 0x28);
const_assert!(offset_of!(RawInodeExtended, nlink) == 0x2c);
const_assert!(offset_of!(RawInodeExtended, reserved_30) == 0x30);
