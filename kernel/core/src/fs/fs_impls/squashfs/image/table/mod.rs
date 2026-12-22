// SPDX-License-Identifier: MPL-2.0

//! The five tables of the format and the reader that walks each: the inode, directory,
//! fragment, id, and xattr tables.
//!
//! Shared helpers here decode the 8-byte block-position index used by the fragment, id, and
//! xattr tables and validate the monotonic block layout of the id and xattr tables.
//!
//! # Module map
//!
//! | Submodule | Responsibility |
//! |---|---|
//! | [`dir`] | Directory entries, directory index seek, and directory stream reads |
//! | [`fragment`] | The fragment table and fragment block lookup |
//! | [`id`] | The id table mapping owner and group indexes to uid and gid |
//! | [`inode_record`] | Reading and validating inode headers and bodies |
//! | [`xattr`] | The xattr id table and attribute group listing and lookup |

use alloc::vec;

use super::{
    super::format::{
        block::{METADATA_BLOCK_SIZE, MetadataBlockHeader},
        superblock::ImageOffset,
    },
    Image,
};
use crate::prelude::*;

pub(super) mod dir;
pub(super) mod fragment;
pub(super) mod id;
pub(super) mod inode_record;
pub(super) mod xattr;

/// Reads `count` 8-byte little-endian image offsets starting at `start`.
fn read_offset_index(image: &Image, start: ImageOffset, count: usize) -> Result<Vec<ImageOffset>> {
    const INDEX_ENTRY_SIZE: usize = size_of::<ImageOffset>();

    let mut bytes = vec![0u8; count * INDEX_ENTRY_SIZE];
    image.read_exact_at(start, &mut bytes)?;

    let mut index = Vec::with_capacity(count);
    for entry in bytes.as_chunks::<INDEX_ENTRY_SIZE>().0 {
        index.push(u64::from_le_bytes(*entry));
    }
    Ok(index)
}

/// Validates that a table's metadata blocks precede `table_start`, are strictly increasing,
/// and lie at most one stored metadata block apart.
fn validate_block_index(index: &[ImageOffset], table_start: ImageOffset) -> Result<()> {
    let max_block_span = METADATA_BLOCK_SIZE as u64 + MetadataBlockHeader::SIZE as u64;
    let mut previous = None;
    for &position in index {
        if position >= table_start {
            return Err(errno!(
                EINVAL,
                "a table block starts at or after its index table"
            ));
        }
        // Consecutive metadata blocks lie at most one stored block apart: a 2-byte header
        // plus a payload of at most `METADATA_BLOCK_SIZE` bytes.
        if let Some(previous) = previous
            && (position <= previous || position - previous > max_block_span)
        {
            return Err(errno!(
                EINVAL,
                "the table block positions are out of order or too far apart"
            ));
        }
        previous = Some(position);
    }
    if let Some(&last) = index.last()
        && table_start - last > max_block_span
    {
        return Err(errno!(
            EINVAL,
            "the last table block is too far from its index table"
        ));
    }
    Ok(())
}
