// SPDX-License-Identifier: MPL-2.0

//! The xattr records: the id table header and id entry, the attribute entry, and its value.
//!
//! An inode carries an index into the xattr id table rather than its attributes; the
//! 16-byte header states the data area's position and the id entry count, and the 8-byte
//! index entry names the metadata block that holds one 16-byte id entry.
//! A group is a 4-byte entry header whose type word holds the prefix and an out-of-line
//! bit, then the bare name, then a 4-byte stored length and that many bytes: the value, or
//! in the out-of-line form an `XattrRef` counted from the data area's position.

#![short_vis_path::add(squashfs)]

use ostd::const_assert;
use zerocopy::byteorder::little_endian::{U16, U32, U64};

use super::{
    DirectReadRecord,
    metadata_ref::{MetadataRef, TableRef},
    superblock::ImageOffset,
};
use crate::prelude::FromBytes;

/// The type word's low byte, which names the namespace prefix.
const XATTR_PREFIX_MASK: u16 = 0x00ff;

/// The type word's bit 8, set when the value is stored out of line.
const XATTR_OUT_OF_LINE_BIT: u16 = 1 << 8;

/// The `user.` namespace prefix, selected by a prefix byte of 0.
const XATTR_USER_PREFIX: &str = "user.";

/// The `trusted.` namespace prefix, selected by a prefix byte of 1.
pub(in squashfs) const XATTR_TRUSTED_PREFIX: &str = "trusted.";

/// The `security.` namespace prefix, selected by a prefix byte of 2.
pub(in squashfs) const XATTR_SECURITY_PREFIX: &str = "security.";

/// A reference to one inode's xattr records inside the xattr data area.
///
/// The eight bytes are the shared reference's, so `size_of::<XattrRef>()` is the
/// record's width; without that the id entry would not be sixteen bytes.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct XattrRef(TableRef);

impl DirectReadRecord for XattrRef {}

impl XattrRef {
    /// Returns the offset inside the xattr table.
    pub(in squashfs) fn xattr_table_offset(&self) -> u64 {
        self.0.table_offset()
    }

    /// Returns the offset inside the decoded metadata block.
    pub(in squashfs) fn in_block_offset(&self) -> u16 {
        self.0.in_block_offset()
    }

    /// Resolves the reference against the xattr table's image position.
    pub(in squashfs) fn to_metadata_ref(
        self,
        xattr_table_start: ImageOffset,
    ) -> Option<MetadataRef> {
        MetadataRef::from_relative(
            self.xattr_table_offset(),
            self.in_block_offset(),
            xattr_table_start,
        )
    }
}

/// The 16-byte header of the xattr id table.
///
/// The header states where the data area starts and how many id entries follow; the
/// last word is reserved.
/// A header stating no id entries is rejected, because an id table without entries cannot
/// describe any inode's attributes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct XattrIdTableHeader {
    /// The position of the xattr data area.
    xattr_table_start: U64,
    /// The number of id entries in the table.
    xattr_ids: U32,
    /// Four bytes the format reserves.
    unused: U32,
}

impl XattrIdTableHeader {
    /// Decodes the header from exactly `size_of::<Self>()` bytes.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        let header = Self::read_from_bytes(bytes).ok()?;
        if header.xattr_ids.get() == 0 {
            return None;
        }
        Some(header)
    }

    /// Returns the position of the xattr data area.
    pub(in squashfs) fn xattr_table_start(&self) -> ImageOffset {
        self.xattr_table_start.get()
    }

    /// Returns the number of id entries in the table.
    pub(in squashfs) fn xattr_ids(&self) -> u32 {
        self.xattr_ids.get()
    }
}

const_assert!(size_of::<XattrIdTableHeader>() == 16);

/// One 16-byte xattr id-table entry: the reference to the attributes' data area,
/// their count, and the bytes that area occupies.
///
/// The bytes are the format's own, so `size_of::<XattrIdEntry>()` is the record's
/// width and the type can be read straight out of the image; the reference is the
/// shared eight-byte one, [`XattrRef`].
///
/// # Invariants
///
/// A value returned by [`XattrIdEntry::decode`] was decoded from exactly its 16
/// image bytes.
/// The reference's own invariant is [`XattrRef`]'s.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct XattrIdEntry {
    xattr: XattrRef,
    entry_count: U32,
    stored_xattr_len: U32,
}

const_assert!(size_of::<XattrIdEntry>() == 16);

impl XattrIdEntry {
    /// Decodes the entry from exactly `size_of::<Self>()` bytes.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        Self::read_from_bytes(bytes).ok()
    }

    /// Returns the reference to the id entry's attributes.
    pub(in squashfs) fn xattr(&self) -> XattrRef {
        self.xattr
    }

    /// Returns the number of attributes the id entry describes.
    pub(in squashfs) fn entry_count(&self) -> u32 {
        self.entry_count.get()
    }

    /// Returns the number of bytes the attributes occupy.
    pub(in squashfs) fn stored_xattr_len(&self) -> u32 {
        self.stored_xattr_len.get()
    }
}

/// The 4-byte header that opens one attribute: the type word and the name's length.
///
/// The entries are read first and interpreted only when the caller asks for an
/// extended attribute, so a reserved bit or an unknown prefix is reported rather than
/// rejected at decode.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct XattrEntryHeader {
    /// The prefix byte and the out-of-line flag.
    xattr_type: U16,
    /// The name's stored byte count.
    stored_name_len: U16,
}

impl DirectReadRecord for XattrEntryHeader {}

impl XattrEntryHeader {
    /// Returns the namespace prefix the type word names, or `None` for a byte the
    /// format does not define.
    pub(in squashfs) fn prefix_name(&self) -> Option<&'static str> {
        match self.prefix() {
            0 => Some(XATTR_USER_PREFIX),
            1 => Some(XATTR_TRUSTED_PREFIX),
            2 => Some(XATTR_SECURITY_PREFIX),
            _ => None,
        }
    }

    /// Returns whether the value is stored out of line.
    pub(in squashfs) fn is_out_of_line(&self) -> bool {
        self.xattr_type.get() & XATTR_OUT_OF_LINE_BIT != 0
    }

    /// Returns whether any bit outside the prefix and the out-of-line flag is set.
    pub(in squashfs) fn has_reserved_bits(&self) -> bool {
        self.xattr_type.get() & !(XATTR_PREFIX_MASK | XATTR_OUT_OF_LINE_BIT) != 0
    }

    /// Returns the name's stored byte count.
    pub(in squashfs) fn stored_name_len(&self) -> usize {
        usize::from(self.stored_name_len.get())
    }

    /// Returns the type word's prefix byte.
    fn prefix(&self) -> u8 {
        (self.xattr_type.get() & XATTR_PREFIX_MASK) as u8
    }
}

const_assert!(size_of::<XattrEntryHeader>() == 4);

/// The 4-byte length word in front of one attribute's value.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct XattrValueHeader {
    /// The value's stored byte count.
    stored_value_len: U32,
}

impl DirectReadRecord for XattrValueHeader {}

impl XattrValueHeader {
    /// Returns the value's stored byte count.
    pub(in squashfs) fn stored_value_len(&self) -> usize {
        self.stored_value_len.get() as usize
    }
}

const_assert!(size_of::<XattrValueHeader>() == 4);

#[cfg(ktest)]
mod tests {
    use core::mem::offset_of;

    use ostd::prelude::ktest;

    use super::*;

    // The offsets are the format's; an id entry reordered to look tidier still fits 16.
    const_assert!(offset_of!(XattrIdEntry, xattr) == 0x00);
    const_assert!(offset_of!(XattrIdEntry, entry_count) == 0x08);
    const_assert!(offset_of!(XattrIdEntry, stored_xattr_len) == 0x0c);

    #[ktest]
    fn xattr_id_entry_tiles_its_sixteen_bytes() {
        let mut bytes = [0u8; 16];
        // The reference: table offset 0x0abc, in-block offset 9.
        bytes[0x00..0x08].copy_from_slice(&0x0000_0000_0abc_0009u64.to_le_bytes());
        // entry count
        bytes[0x08..0x0c].copy_from_slice(&5u32.to_le_bytes());
        // stored bytes
        bytes[0x0c..0x10].copy_from_slice(&0x0000_0100u32.to_le_bytes());

        let entry = XattrIdEntry::decode(&bytes).expect("the image is a valid xattr id entry");
        assert_eq!(entry.xattr().xattr_table_offset(), 0x0abc);
        assert_eq!(entry.xattr().in_block_offset(), 9);
        assert_eq!(entry.entry_count(), 5);
        assert_eq!(entry.stored_xattr_len(), 0x100);
        assert_eq!(size_of::<XattrIdEntry>(), 16);
    }
}
