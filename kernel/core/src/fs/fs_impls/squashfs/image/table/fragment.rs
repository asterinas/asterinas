// SPDX-License-Identifier: MPL-2.0

//! The fragment table a mount reads once, and the fragment blocks it names.
//!
//! A file whose size is not a multiple of the block size keeps its tail in a fragment
//! block, and several files may share one.
//! The table maps the index an inode states to the 16-byte entry naming that block: its
//! position, stored length, and compression flag.
//! The index is read whole at mount and entries on demand; a block is fetched through the
//! data cache under the mount's block size, since it may decode to less.

#![short_vis_path::add(squashfs)]

use alloc::vec::Vec;

use super::super::{
    super::format::{
        block::METADATA_BLOCK_SIZE, fragment::FragmentEntry, metadata_ref::MetadataRef,
        superblock::ImageOffset,
    },
    Image, ReadContext,
    data::data_cache::BlockHold,
    metadata::MetadataReader,
};
use crate::prelude::*;

/// The bytes one fragment index entry occupies on the image.
const FRAGMENT_INDEX_ENTRY_SIZE: usize = size_of::<ImageOffset>();

/// How many fragment entries one metadata block holds.
const FRAGMENT_ENTRIES_PER_BLOCK: usize = METADATA_BLOCK_SIZE / size_of::<FragmentEntry>();

/// The fragment index a mount reads once, and the fragment count it covers.
///
/// The index names the metadata blocks that hold the fragment entries;
/// the count bounds the fragment indexes an inode may state.
pub(in squashfs) struct FragmentTable {
    /// The absolute image position of each fragment metadata block.
    index: Vec<ImageOffset>,
    /// The number of fragment entries the image states.
    count: u32,
}

impl FragmentTable {
    /// Reads the fragment index at mount.
    ///
    /// An image that states no fragments yields an empty table and reads nothing.
    pub(in squashfs) fn load(image: &Image) -> Result<Self> {
        let super_block = image.super_block();
        let count = super_block.fragments();
        if count == 0 {
            return Ok(Self {
                index: Vec::new(),
                count: 0,
            });
        }

        // The index holds one 8-byte position per metadata block of fragment entries.
        let fragment_entry_bytes = u64::from(count) * size_of::<FragmentEntry>() as u64;
        let index_entries = fragment_entry_bytes.div_ceil(METADATA_BLOCK_SIZE as u64);
        let index_len = index_entries * FRAGMENT_INDEX_ENTRY_SIZE as u64;

        // A missing lookup or xattr table states `NO_TABLE_START`, past every position.
        let next_table = super_block
            .stored_bytes()
            .min(super_block.lookup_table_start())
            .min(super_block.id_table_start())
            .min(super_block.xattr_id_table_start());

        let fragment_table_start = super_block.fragment_table_start();
        let index_end = fragment_table_start
            .checked_add(index_len)
            .ok_or_else(|| errno!(EINVAL, "the fragment index table end overflows the image"))?;
        if index_end > next_table {
            return Err(errno!(
                EINVAL,
                "the fragment index table does not fit before the next table"
            ));
        }

        let block_count = usize::try_from(index_entries)
            .expect("one index position per metadata block fits usize");
        let index = super::read_offset_index(image, fragment_table_start, block_count)?;

        if let Some(&first) = index.first()
            && first >= fragment_table_start
        {
            return Err(errno!(
                EINVAL,
                "the first fragment block starts at or after the fragment index table"
            ));
        }

        Ok(Self { index, count })
    }

    /// Returns the number of fragment entries the image states.
    pub(in squashfs) fn count(&self) -> u32 {
        self.count
    }

    /// Finds the fragment block that one fragment index names.
    ///
    /// The entry is read from the metadata block the index names,
    /// and its stored length and compression flag travel with the result.
    pub(in squashfs) fn lookup(
        &self,
        fragment_index: u32,
        context: ReadContext<'_>,
    ) -> Result<FragmentBlockDescriptor> {
        debug_assert!(
            fragment_index < self.count,
            "the record's fragment index was bounded at read"
        );

        let entry_index = fragment_index as usize;
        let block_index = entry_index / FRAGMENT_ENTRIES_PER_BLOCK;
        let in_block_offset =
            (entry_index % FRAGMENT_ENTRIES_PER_BLOCK) * size_of::<FragmentEntry>();
        let block_position = *self
            .index
            .get(block_index)
            .expect("every fragment index below the count names a loaded block");

        // `FRAGMENT_ENTRIES_PER_BLOCK` divides the metadata block, so an entry never
        // straddles a block.
        let reference = MetadataRef::new(block_position, in_block_offset)
            .expect("a fragment entry starts inside its metadata block");
        let mut entry_bytes = [0u8; size_of::<FragmentEntry>()];
        MetadataReader::read_at(context, reference, &mut entry_bytes)?;
        let entry = FragmentEntry::decode(&entry_bytes)
            .ok_or_else(|| errno!(EIO, "the fragment entry is invalid"))?;

        Ok(FragmentBlockDescriptor {
            block_position: entry.block_start(),
            stored_len: entry.stored_len(),
            is_uncompressed: entry.is_uncompressed(),
        })
    }
}

/// The fragment block that one fragment entry names.
///
/// The position is absolute in the image, and the stored length is not the decoded
/// one: a fragment block decodes to at most the mount's block size.
pub(in squashfs) struct FragmentBlockDescriptor {
    /// The absolute image position of the fragment block.
    block_position: ImageOffset,
    /// The number of bytes the fragment block occupies on the image.
    stored_len: usize,
    /// Whether the stored bytes of the fragment block are uncompressed.
    is_uncompressed: bool,
}

impl FragmentBlockDescriptor {
    /// Loads the block's decoded bytes into the mount's data cache.
    ///
    /// The whole fragment block is decompressed (or copied whole) and cached, and the
    /// caller slices it at `fragment_in_block_offset` plus the page's offset.
    /// The cache key's expected length is the mount's block size, so a block that
    /// decodes to less still fills; the caller checks the slice it reads against
    /// the decoded length.
    pub(in squashfs) fn load<'c>(&self, context: ReadContext<'c>) -> Result<BlockHold<'c>> {
        context.data_cache().fetch_fragment(
            context.image(),
            context.decompressor(),
            self.block_position,
            self.stored_len,
            self.is_uncompressed,
        )
    }
}
