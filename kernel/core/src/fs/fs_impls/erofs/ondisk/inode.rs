// SPDX-License-Identifier: MPL-2.0

//! On-disk representations of compact and extended EROFS inodes.
//!
//! EROFS stores each inode as either a 32-byte compact record ([`RawInodeCompact`])
//! or a 64-byte extended record ([`RawInodeExtended`]).
//!
//! The 16-bit `format` field encodes the record version and data layout:
//! - bit 0: record version (`0` = compact 32B, `1` = extended 64B)
//! - bits 1–3: data layout ([`RawDataLayout`])
//! - bit 4 (48-bit layout): an omitted `.` entry for directories or an implicit
//!   link count of 1 for compact non-directory inodes
//! - bits 5–15: reserved
//!
//! Reference: <https://erofs.docs.kernel.org/en/latest/ondisk/core_ondisk.html>

#![short_vis_path::add(erofs)]

use core::mem::offset_of;

use ostd::const_assert;

pub(in erofs) const COMPACT_INODE_SIZE: usize = 32;
pub(in erofs) const EXTENDED_INODE_SIZE: usize = 64;

/// Selects bit 0: zero for a compact inode and one for an extended inode.
pub(in erofs) const INODE_VERSION_MASK: u16 = 0x0001;
/// Selects unsupported bit 4 and reserved bits 5–15.
pub(in erofs) const FORMAT_UNSUPPORTED_MASK: u16 = 0xfff0;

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
    format: u16,
    /// Encoded size of the inode-local xattr region; zero means no region.
    xattr_icount: u16,
    /// File type and permission bits.
    mode: u16,
    /// Number of hard links.
    nlink: u16,
    /// Logical file size in bytes.
    size: u32,
    /// Word at `0x0c`, unused by the core format.
    dontcare_0c: u32,
    /// Data block address, compressed block count, or device number, selected by the inode.
    union_value: u32,
    /// Serial number stored in the inode, distinct from its locating NID.
    inode_serial: u32,
    /// Owner user ID.
    uid: u16,
    /// Owner group ID.
    gid: u16,
    /// The trailing reserved word.
    reserved_1c: u32,
}

impl RawInodeCompact {
    /// Returns the inode format bits in host byte order.
    pub(in erofs) const fn format(&self) -> u16 {
        u16::from_le(self.format)
    }

    pub(in erofs) const fn xattr_icount(&self) -> u16 {
        u16::from_le(self.xattr_icount)
    }

    pub(in erofs) const fn mode(&self) -> u16 {
        u16::from_le(self.mode)
    }

    pub(in erofs) fn nlink(&self) -> u32 {
        u32::from(u16::from_le(self.nlink))
    }

    pub(in erofs) fn size(&self) -> u64 {
        u64::from(u32::from_le(self.size))
    }

    pub(in erofs) const fn union_value(&self) -> u32 {
        u32::from_le(self.union_value)
    }

    pub(in erofs) fn uid(&self) -> u32 {
        u32::from(u16::from_le(self.uid))
    }

    pub(in erofs) fn gid(&self) -> u32 {
        u32::from(u16::from_le(self.gid))
    }
}

/// A 64-byte extended inode record.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in erofs) struct RawInodeExtended {
    /// Inode record version and data-layout bits.
    format: u16,
    /// Encoded size of the inode-local xattr region; zero means no region.
    xattr_icount: u16,
    /// File type and permission bits.
    mode: u16,
    /// Reserved field required to be zero by the on-disk format.
    reserved_06: u16,
    /// Logical file size in bytes.
    size: u64,
    /// Data block address, compressed block count, or device number, selected by the inode.
    union_value: u32,
    /// Serial number stored in the inode, distinct from its locating NID.
    inode_serial: u32,
    /// Owner user ID.
    uid: u32,
    /// Owner group ID.
    gid: u32,
    /// Timestamp in seconds since the Unix epoch.
    time_sec: u64,
    /// The nanosecond component of the inode's timestamp.
    time_nsec: u32,
    /// Number of hard links.
    nlink: u32,
    /// The extended inode's trailing reserved bytes.
    reserved_30: [u8; 16],
}

impl RawInodeExtended {
    /// Returns the inode format bits in host byte order.
    pub(in erofs) const fn format(&self) -> u16 {
        u16::from_le(self.format)
    }

    pub(in erofs) const fn xattr_icount(&self) -> u16 {
        u16::from_le(self.xattr_icount)
    }

    pub(in erofs) const fn mode(&self) -> u16 {
        u16::from_le(self.mode)
    }

    pub(in erofs) const fn size(&self) -> u64 {
        u64::from_le(self.size)
    }

    pub(in erofs) const fn union_value(&self) -> u32 {
        u32::from_le(self.union_value)
    }

    pub(in erofs) const fn uid(&self) -> u32 {
        u32::from_le(self.uid)
    }

    pub(in erofs) const fn gid(&self) -> u32 {
        u32::from_le(self.gid)
    }

    pub(in erofs) const fn time_sec(&self) -> u64 {
        u64::from_le(self.time_sec)
    }

    pub(in erofs) const fn time_nsec(&self) -> u32 {
        u32::from_le(self.time_nsec)
    }

    pub(in erofs) const fn nlink(&self) -> u32 {
        u32::from_le(self.nlink)
    }
}

/// The data-layout value encoded in an inode's format field.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in erofs) enum RawDataLayout {
    FlatPlain,
    CompressedFull,
    FlatInline,
    CompressedCompact,
}

impl RawDataLayout {
    /// Decodes the data-layout field from bits 1-3 of an inode's `format` field.
    pub(in erofs) const fn from_format(format: u16) -> Option<Self> {
        const DATA_LAYOUT_MASK: u16 = 0x000e;
        const DATA_LAYOUT_SHIFT: u32 = 1;
        const DATA_LAYOUT_FLAT_PLAIN: u16 = 0;
        const DATA_LAYOUT_COMPRESSED_FULL: u16 = 1;
        const DATA_LAYOUT_FLAT_INLINE: u16 = 2;
        const DATA_LAYOUT_COMPRESSED_COMPACT: u16 = 3;

        match (format & DATA_LAYOUT_MASK) >> DATA_LAYOUT_SHIFT {
            DATA_LAYOUT_FLAT_PLAIN => Some(Self::FlatPlain),
            DATA_LAYOUT_COMPRESSED_FULL => Some(Self::CompressedFull),
            DATA_LAYOUT_FLAT_INLINE => Some(Self::FlatInline),
            DATA_LAYOUT_COMPRESSED_COMPACT => Some(Self::CompressedCompact),
            _ => None,
        }
    }
}

const_assert!(size_of::<RawInodeCompact>() == COMPACT_INODE_SIZE);
const_assert!(offset_of!(RawInodeCompact, format) == 0x00);
const_assert!(offset_of!(RawInodeCompact, xattr_icount) == 0x02);
const_assert!(offset_of!(RawInodeCompact, mode) == 0x04);
const_assert!(offset_of!(RawInodeCompact, nlink) == 0x06);
const_assert!(offset_of!(RawInodeCompact, size) == 0x08);
const_assert!(offset_of!(RawInodeCompact, dontcare_0c) == 0x0c);
const_assert!(offset_of!(RawInodeCompact, union_value) == 0x10);
const_assert!(offset_of!(RawInodeCompact, inode_serial) == 0x14);
const_assert!(offset_of!(RawInodeCompact, uid) == 0x18);
const_assert!(offset_of!(RawInodeCompact, gid) == 0x1a);
const_assert!(offset_of!(RawInodeCompact, reserved_1c) == 0x1c);

const_assert!(size_of::<RawInodeExtended>() == EXTENDED_INODE_SIZE);
const_assert!(offset_of!(RawInodeExtended, format) == 0x00);
const_assert!(offset_of!(RawInodeExtended, xattr_icount) == 0x02);
const_assert!(offset_of!(RawInodeExtended, mode) == 0x04);
const_assert!(offset_of!(RawInodeExtended, reserved_06) == 0x06);
const_assert!(offset_of!(RawInodeExtended, size) == 0x08);
const_assert!(offset_of!(RawInodeExtended, union_value) == 0x10);
const_assert!(offset_of!(RawInodeExtended, inode_serial) == 0x14);
const_assert!(offset_of!(RawInodeExtended, uid) == 0x18);
const_assert!(offset_of!(RawInodeExtended, gid) == 0x1c);
const_assert!(offset_of!(RawInodeExtended, time_sec) == 0x20);
const_assert!(offset_of!(RawInodeExtended, time_nsec) == 0x28);
const_assert!(offset_of!(RawInodeExtended, nlink) == 0x2c);
const_assert!(offset_of!(RawInodeExtended, reserved_30) == 0x30);
