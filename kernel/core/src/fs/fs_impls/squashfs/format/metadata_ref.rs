// SPDX-License-Identifier: MPL-2.0

//! The position of a byte inside a metadata stream and the packed table-relative reference.
//!
//! A [`MetadataRef`] is an image position of a block plus a byte offset inside its
//! decompressed payload.
//! Because blocks differ in stored length, an offset in the stream
//! cannot be turned into a position by arithmetic, so a reader walks block by block.
//! Offsets the image states relative to a table are resolved here against that table's
//! image position.
//!
//! A [`TableRef`] is the eight-byte table-relative wire reference shared inside `format`
//! by [`InodeRef`](super::inode::InodeRef) and [`XattrRef`](super::xattr::XattrRef),
//! packing a 48-bit table offset and a 16-bit in-block offset before resolution to a
//! [`MetadataRef`].

#![short_vis_path::add(squashfs)]

use zerocopy::byteorder::little_endian::U64;

use super::{block::METADATA_BLOCK_SIZE, superblock::ImageOffset};

/// An image position: the position of a metadata block plus a byte offset inside that block's
/// decompressed payload.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in squashfs) struct MetadataRef {
    block_position: ImageOffset,
    in_block_offset: usize,
}

impl MetadataRef {
    /// Builds the position from its two parts, rejecting an offset past a metadata block.
    pub(in squashfs) fn new(block_position: ImageOffset, in_block_offset: usize) -> Option<Self> {
        if in_block_offset >= METADATA_BLOCK_SIZE {
            return None;
        }

        Some(Self {
            block_position,
            in_block_offset,
        })
    }

    /// Resolves a 32-bit table-relative offset against the table's image position.
    pub(in squashfs) fn from_table_offset(
        table_relative_offset: u32,
        in_block_offset: u16,
        table_start: ImageOffset,
    ) -> Option<Self> {
        Self::from_relative(
            u64::from(table_relative_offset),
            in_block_offset,
            table_start,
        )
    }

    /// Returns the image position of the metadata block.
    pub(in squashfs) fn block_position(&self) -> ImageOffset {
        self.block_position
    }

    /// Returns the byte offset inside the block's decompressed payload.
    pub(in squashfs) fn in_block_offset(&self) -> usize {
        self.in_block_offset
    }

    /// Resolves a table-relative offset against the table's image position.
    pub(super) fn from_relative(
        relative_offset: u64,
        in_block_offset: u16,
        table_start: ImageOffset,
    ) -> Option<Self> {
        let block_position = table_start.checked_add(relative_offset)?;
        Self::new(block_position, usize::from(in_block_offset))
    }
}

/// An eight-byte reference: a 48-bit table offset in the high six bytes, a 16-bit
/// in-block offset in the low two.
///
/// The bytes are the format's own, so `size_of::<TableRef>()` is the record's width
/// and the type can be read straight out of the image.
/// The packed word is the table offset shifted above the in-block offset; the split point
/// is `u16::BITS`, derived from the in-block offset's width rather than written down.
///
/// # Invariants
///
/// The table offset is the packed word's high 48 bits, so a decoded value cannot
/// exceed the bound; [`TableRef::from_parts`] checks its argument before packing it.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Pod)]
pub(super) struct TableRef {
    packed: U64,
}

impl TableRef {
    /// The bits the packed word gives the in-block offset; the rest is the table offset.
    const IN_BLOCK_OFFSET_BITS: u32 = u16::BITS;

    /// Builds the pair from its two parts.
    ///
    /// Returns `None` when the table offset does not fit the 48 bits the format
    /// gives it, so a caller cannot silently truncate an image position.
    pub(super) fn from_parts(table_offset: u64, in_block_offset: u16) -> Option<Self> {
        if table_offset >> (u64::BITS - Self::IN_BLOCK_OFFSET_BITS) != 0 {
            return None;
        }
        Some(Self {
            packed: U64::new(
                (table_offset << Self::IN_BLOCK_OFFSET_BITS) | u64::from(in_block_offset),
            ),
        })
    }

    /// Returns the offset inside the reference's table.
    pub(super) fn table_offset(&self) -> u64 {
        self.packed.get() >> Self::IN_BLOCK_OFFSET_BITS
    }

    /// Returns the offset inside the decoded metadata block.
    pub(super) fn in_block_offset(&self) -> u16 {
        self.packed.get() as u16
    }
}
