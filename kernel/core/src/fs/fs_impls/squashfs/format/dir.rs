// SPDX-License-Identifier: MPL-2.0

//! Directory headers, directory entries, and directory index entries.
//!
//! A directory is a sequence of runs: a header naming at most
//! [`MAX_ENTRIES_PER_HEADER`] entries and the inode each entry's number is counted
//! from, then entries back to back, each a fixed prefix plus a name of its own
//! length, with no padding and no terminator.
//! A header above that entry count or a name above [`MAX_NAME_LEN`] is reported to the
//! reader, which turns it into EIO for a lookup or ends a listing.

#![short_vis_path::add(squashfs)]

use ostd::const_assert;
use zerocopy::byteorder::little_endian::{I16, U16, U32};

use super::DirectReadRecord;

/// The largest number of entries one directory header may name.
pub(in squashfs) const MAX_ENTRIES_PER_HEADER: u32 = 256;

/// The longest name a directory entry may carry.
pub(in squashfs) const MAX_NAME_LEN: usize = 256;

/// The header that opens one run of directory entries.
///
/// The entry count is stored minus one, so a header always names at least one
/// entry.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct DirHeader {
    /// The entry count minus one.
    count_minus_one: U32,
    /// The table-relative position of the metadata block holding the entries' inodes.
    inode_table_offset: U32,
    /// The inode number the first entry's delta is counted from.
    first_entry_inode_number: U32,
}

impl DirectReadRecord for DirHeader {}

impl DirHeader {
    /// Returns the entry count.
    pub(in squashfs) fn entry_count(&self) -> u32 {
        self.count_minus_one.get().saturating_add(1)
    }

    /// Returns the table-relative position of the entries' inode metadata block.
    pub(in squashfs) fn inode_table_offset(&self) -> u32 {
        self.inode_table_offset.get()
    }

    /// Returns the inode number the first entry's delta is counted from.
    pub(in squashfs) fn first_entry_inode_number(&self) -> u32 {
        self.first_entry_inode_number.get()
    }
}

const_assert!(size_of::<DirHeader>() == 12);

/// The fixed prefix of one directory entry, which the entry's name follows.
///
/// The name length is stored minus one, and the inode number is a signed delta from
/// the previous entry's number, the first entry counting from the header's
/// `first_entry_inode_number`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct DirEntryHeader {
    /// The inode's offset inside its metadata block.
    in_block_offset: U16,
    /// The inode number's delta from the previous entry's number.
    inode_number_delta: I16,
    /// The entry's file type.
    entry_type: U16,
    /// The name's byte count minus one.
    name_len_minus_one: U16,
}

impl DirectReadRecord for DirEntryHeader {}

impl DirEntryHeader {
    /// Returns the name's byte count.
    pub(in squashfs) fn name_len(&self) -> usize {
        usize::from(self.name_len_minus_one.get()) + 1
    }

    /// Returns the inode's offset inside its metadata block.
    pub(in squashfs) fn in_block_offset(&self) -> u16 {
        self.in_block_offset.get()
    }

    /// Returns the inode number's delta from the previous entry's number.
    pub(in squashfs) fn inode_number_delta(&self) -> i16 {
        self.inode_number_delta.get()
    }

    /// Returns the entry's file type.
    pub(in squashfs) fn entry_type(&self) -> u16 {
        self.entry_type.get()
    }
}

const_assert!(size_of::<DirEntryHeader>() == 8);

/// The fixed part of one directory index entry.
///
/// The name's bytes follow the header with no padding.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct DirIndexEntryHeader {
    /// The byte offset in the directory data that this index names.
    index: U32,
    /// The table-relative position of the metadata block it points at.
    start_block: U32,
    /// The name's length minus one.
    name_len_minus_one: U32,
}

impl DirectReadRecord for DirIndexEntryHeader {}

impl DirIndexEntryHeader {
    /// Returns the byte offset in the directory data that this index names.
    pub(in squashfs) fn index(&self) -> u32 {
        self.index.get()
    }

    /// Returns the table-relative position of the metadata block it points at.
    pub(in squashfs) fn start_block(&self) -> u32 {
        self.start_block.get()
    }

    /// Returns the name's length, which the record stores minus one.
    pub(in squashfs) fn name_len(&self) -> usize {
        self.name_len_minus_one.get() as usize + 1
    }
}

const_assert!(size_of::<DirIndexEntryHeader>() == 12);
