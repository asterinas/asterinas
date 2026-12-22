// SPDX-License-Identifier: MPL-2.0

//! The id table: the owners and groups an image names.
//!
//! An inode record states an index into this table rather than a numerical owner.
//! An index table of 8-byte entries names, in increasing order, the metadata blocks that
//! hold the 4-byte values; a uid and a gid share one table and one index space.
//! The index is read once at mount and kept; the blocks it points at are read on demand.

#![short_vis_path::add(squashfs)]

use alloc::vec::Vec;

use super::super::{
    super::format::{
        block::METADATA_BLOCK_SIZE,
        metadata_ref::MetadataRef,
        superblock::{ImageOffset, NO_TABLE_START},
    },
    Image, ReadContext,
    metadata::MetadataReader,
};
use crate::prelude::*;

/// The bytes one id value occupies.
const ID_VALUE_SIZE: usize = 4;

/// The bytes one id index entry occupies.
const ID_INDEX_ENTRY_SIZE: usize = 8;

/// The id table: where the blocks of id values start, and how many values exist.
pub(in squashfs) struct IdTable {
    index: Vec<ImageOffset>,
    count: u16,
}

impl IdTable {
    /// Reads the id position index at mount; the id blocks it names are read on demand.
    pub(in squashfs) fn load(image: &Image) -> Result<Self> {
        let super_block = image.super_block();
        let count = super_block.no_ids();
        let index_bytes = usize::from(count) * ID_VALUE_SIZE;
        let block_count = index_bytes.div_ceil(METADATA_BLOCK_SIZE);
        // The index holds one 8-byte position per metadata block of id values.
        let index_len = block_count * ID_INDEX_ENTRY_SIZE;

        let next_table = match super_block.xattr_id_table_start() {
            NO_TABLE_START => super_block.stored_bytes(),
            start => {
                // The id index table is followed by the xattr data area; the xattr id
                // table header at the image's end records where that area begins.
                let mut header = [0u8; size_of::<u64>()];
                image.read_exact_at(start, &mut header)?;
                // A table start is a bare position, so the bytes are one number
                // rather than a record's fields.
                let xattr_data_start = u64::from_le_bytes(header);
                if xattr_data_start > super_block.stored_bytes() {
                    return Err(errno!(EIO, "the xattr data area starts past the image"));
                }
                xattr_data_start
            }
        };
        if next_table.checked_sub(super_block.id_table_start()) != Some(index_len as u64) {
            return Err(errno!(
                EINVAL,
                "the id index table length does not match the tables it lies between"
            ));
        }

        let index = super::read_offset_index(image, super_block.id_table_start(), block_count)?;
        super::validate_block_index(&index, super_block.id_table_start())?;

        Ok(Self { index, count })
    }

    /// Returns the id value that an inode's id index names.
    pub(in squashfs) fn value(&self, index: u16, context: ReadContext<'_>) -> Result<u32> {
        debug_assert!(
            index < self.count,
            "the record's id index was bounded at read"
        );

        let byte_offset = usize::from(index) * ID_VALUE_SIZE;
        let block_index = byte_offset / METADATA_BLOCK_SIZE;
        let in_block_offset = byte_offset % METADATA_BLOCK_SIZE;
        let block_position = *self
            .index
            .get(block_index)
            .expect("an id index below the count names a loaded block");

        // An id is 4 bytes and a metadata block holds a whole number of them, so a value
        // never straddles a block.
        let reference = MetadataRef::new(block_position, in_block_offset)
            .expect("an id value starts inside its metadata block");
        let mut value_bytes = [0u8; ID_VALUE_SIZE];
        MetadataReader::read_at(context, reference, &mut value_bytes)?;

        Ok(u32::from_le_bytes(value_bytes))
    }
}
