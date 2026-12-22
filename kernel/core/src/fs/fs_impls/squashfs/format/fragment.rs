// SPDX-License-Identifier: MPL-2.0

//! The fragment entry that describes a fragment block.
//!
//! A regular file's tail, the bytes past its last full data block, lives in a fragment
//! block: the inode names a fragment index, and the fragment table maps it to a 16-byte
//! entry stating the block's absolute position and a 24-bit stored length and flag.
//! The table's index is an array of 8-byte absolute positions, each naming a metadata
//! block that holds fragment entries back to back, 512 to a block.
//! Neither record checks where it points; the table's bounds belong to the mount.

#![short_vis_path::add(squashfs)]

use ostd::const_assert;
use zerocopy::byteorder::little_endian::{U32, U64};

use super::{block::FragmentSizeWord, superblock::ImageOffset};
use crate::prelude::FromBytes;

/// One 16-byte fragment-table entry: where the fragment block starts, its size
/// word, and four bytes the format reserves.
///
/// The bytes are the format's own, so `size_of::<FragmentEntry>()` is the record's
/// width and the type can be read straight out of the image.
/// The stored length and the compression flag are not fields: they are the two halves of
/// the size word, split by [`FragmentSizeWord`].
///
/// # Invariants
///
/// A value returned by [`FragmentEntry::decode`] holds a size word whose reserved
/// bits are clear and whose stored length is non-zero.
/// A value built by `Pod::from_bytes` holds neither guarantee.
/// The type cannot tell the two apart, so readers must only obtain one through `decode`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct FragmentEntry {
    block_start: U64,
    size_word: U32,
    unused: U32,
}

const_assert!(size_of::<FragmentEntry>() == 16);

impl FragmentEntry {
    /// Decodes one fragment entry from its 16 image bytes.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        let record = Self::read_from_bytes(bytes).ok()?;
        FragmentSizeWord::decode_word(record.size_word.get())?;
        Some(record)
    }

    /// Returns the fragment block's absolute image position.
    pub(in squashfs) fn block_start(&self) -> ImageOffset {
        self.block_start.get()
    }

    /// Returns the number of bytes the fragment block occupies on the image.
    pub(in squashfs) fn stored_len(&self) -> usize {
        self.size().stored_len()
    }

    /// Returns whether the fragment block is stored uncompressed.
    pub(in squashfs) fn is_uncompressed(&self) -> bool {
        self.size().is_uncompressed()
    }

    /// Decodes the size word the record was validated with.
    fn size(&self) -> FragmentSizeWord {
        FragmentSizeWord::decode_word(self.size_word.get())
            .expect("decode checked the fragment's size word")
    }
}

#[cfg(ktest)]
mod tests {
    use core::mem::offset_of;

    use ostd::prelude::ktest;

    use super::*;

    // The offsets are the format's, so a reordered record does not pass by fitting 16 bytes.
    const_assert!(offset_of!(FragmentEntry, block_start) == 0x00);
    const_assert!(offset_of!(FragmentEntry, size_word) == 0x08);
    const_assert!(offset_of!(FragmentEntry, unused) == 0x0c);

    #[ktest]
    fn fragment_entry_tiles_its_sixteen_bytes() {
        let mut bytes = [0u8; 16];
        bytes[0x00..0x08].copy_from_slice(&0x1122_3344_5566_7788u64.to_le_bytes());
        // stored length 7, uncompressed.
        bytes[0x08..0x0c].copy_from_slice(&(7u32 | (1 << 24)).to_le_bytes());
        // reserved, must be ignored
        bytes[0x0c..0x10].copy_from_slice(&0xdead_beefu32.to_le_bytes());

        let entry = FragmentEntry::decode(&bytes).expect("the image is a valid fragment entry");
        assert_eq!(entry.block_start(), 0x1122_3344_5566_7788);
        assert_eq!(entry.stored_len(), 7);
        assert!(entry.is_uncompressed());
        assert_eq!(size_of::<FragmentEntry>(), 16);
    }
}
