// SPDX-License-Identifier: MPL-2.0

//! EROFS directory blocks used by directory lookup and iteration.
//!
//! Each block contains fixed-size records followed by variable-length names:
//!
//! ```text
//! 0              ┌────────────────────────────┐
//!                │ record 0 (12B)             │
//!                │ ...                        │
//!                │ record N - 1 (12B)         │
//! nameoff[0] ───►├────────────────────────────┤
//!                │ name 0                     │
//!                │ ...                        │
//!                │ name N - 1                 │
//!                │ optional NUL padding       │
//! block end ────►└────────────────────────────┘
//! ```
//!
//! `nameoff[0]` is `N * 12B`, marking the end of the record table.
//! For every name except the last, the next record's name offset marks its end.
//! The last name ends at its first NUL or at the block's logical end.
//!
//! [`CheckedDirBlock`] owns a block's bytes and parses its record table and names.
//! Indexed access and binary search return [`DirEntry`] views that borrow names
//! from the block.
//! Directory inode operations load the target inodes and pass
//! names to the VFS visitor.
//!
//! Reference: <https://erofs.docs.kernel.org/en/latest/ondisk/core_ondisk.html>

#![short_vis_path::add(erofs)]

use core::{cmp::Ordering, mem::offset_of};

use int_to_c_enum::TryFromInt;
use ostd::const_assert;

use crate::prelude::{Pod, Result, Vec, errno};

pub(in erofs) const DIRECTORY_ENTRY_SIZE_BYTES: usize = 12;
const MAX_NAME_SIZE_BYTES: usize = 255;

/// A 12-byte EROFS directory record.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
struct RawDirEntry {
    /// Target inode NID stored as little-endian bytes.
    nid: [u8; 8],
    /// Little-endian name offset from the block start, in bytes.
    name_offset_bytes: [u8; 2],
    /// On-disk file-type code used as a hint for directory iteration.
    file_type: u8,
    /// Reserved byte ignored by the reader.
    reserved: u8,
}

const_assert!(size_of::<RawDirEntry>() == DIRECTORY_ENTRY_SIZE_BYTES);
const_assert!(offset_of!(RawDirEntry, nid) == 0);
const_assert!(offset_of!(RawDirEntry, name_offset_bytes) == 8);
const_assert!(offset_of!(RawDirEntry, file_type) == 10);
const_assert!(offset_of!(RawDirEntry, reserved) == 11);

/// An owned EROFS directory block with validated entries and names.
#[derive(Debug)]
pub(in erofs) struct CheckedDirBlock {
    /// Block bytes within the directory's logical size, including a short final block.
    bytes: Vec<u8>,
    /// Record count decoded from the first record's name offset.
    entry_count: usize,
}

impl CheckedDirBlock {
    /// Parses a directory block from the bytes within the directory's logical size.
    pub(in erofs) fn parse(bytes: Vec<u8>) -> Result<Self> {
        // A directory block contains at least one record and one name byte.
        if bytes.len() < DIRECTORY_ENTRY_SIZE_BYTES + 1 {
            return Err(errno!(EUCLEAN));
        }
        let first_record = RawDirEntry::from_bytes(&bytes[..DIRECTORY_ENTRY_SIZE_BYTES]);
        let names_start_bytes = usize::from(u16::from_le_bytes(first_record.name_offset_bytes));
        // The first name follows a nonempty table of fixed-size records.
        if names_start_bytes == 0 || !names_start_bytes.is_multiple_of(DIRECTORY_ENTRY_SIZE_BYTES) {
            return Err(errno!(EUCLEAN));
        }
        let entry_count = names_start_bytes / DIRECTORY_ENTRY_SIZE_BYTES;
        let dir_block = Self { bytes, entry_count };
        dir_block.validate_record_table(names_start_bytes)?;
        dir_block.validate_names()?;
        Ok(dir_block)
    }

    /// Returns the directory block's logical byte length.
    pub(in erofs) fn len_bytes(&self) -> usize {
        self.bytes.len()
    }

    /// Returns the number of directory records.
    pub(in erofs) fn entry_count(&self) -> usize {
        self.entry_count
    }

    /// Returns the directory entry at the given zero-based index.
    pub(in erofs) fn entry(&self, index: usize) -> Option<DirEntry<'_>> {
        if index >= self.entry_count {
            return None;
        }
        let record = self.record(index);
        Some(DirEntry {
            nid: u64::from_le_bytes(record.nid),
            file_type: DirEntryType::try_from(record.file_type).unwrap_or(DirEntryType::Unknown),
            name: self.name_at(index),
        })
    }

    /// Returns the first name for block-level binary search.
    pub(in erofs) fn first_name(&self) -> &[u8] {
        self.name_at(0)
    }

    /// Finds the entry whose name exactly matches the given bytes.
    pub(in erofs) fn find_entry(&self, name: &[u8]) -> Option<DirEntry<'_>> {
        let (mut lower_bound, mut upper_bound) = (0, self.entry_count);
        while lower_bound < upper_bound {
            let middle = lower_bound + (upper_bound - lower_bound) / 2;
            let entry = self.entry(middle)?;
            match entry.name().cmp(name) {
                Ordering::Less => lower_bound = middle + 1,
                Ordering::Greater => upper_bound = middle,
                Ordering::Equal => return Some(entry),
            }
        }
        None
    }

    /// Checks the record table's name offsets.
    fn validate_record_table(&self, names_start_bytes: usize) -> Result<()> {
        let mut previous_name_offset_bytes = None;
        for index in 0..self.entry_count {
            let record_start_bytes = index * DIRECTORY_ENTRY_SIZE_BYTES;
            let record = RawDirEntry::from_bytes(
                self.bytes
                    .get(record_start_bytes..record_start_bytes + DIRECTORY_ENTRY_SIZE_BYTES)
                    .ok_or(errno!(EUCLEAN))?,
            );
            let name_offset_bytes = usize::from(u16::from_le_bytes(record.name_offset_bytes));
            // Names occupy consecutive, nonempty ranges after the record table.
            if name_offset_bytes < names_start_bytes
                || name_offset_bytes >= self.bytes.len()
                || previous_name_offset_bytes
                    .is_some_and(|previous_bytes| previous_bytes >= name_offset_bytes)
            {
                return Err(errno!(EUCLEAN));
            }
            previous_name_offset_bytes = Some(name_offset_bytes);
        }
        Ok(())
    }

    /// Checks each name's length, component syntax, and strict byte order.
    fn validate_names(&self) -> Result<()> {
        let mut previous_name = None;
        for index in 0..self.entry_count {
            let name = self.name_at(index);
            if !(1..=MAX_NAME_SIZE_BYTES).contains(&name.len())
                || name.contains(&b'/')
                || name.contains(&0)
                || previous_name.is_some_and(|previous| previous >= name)
            {
                return Err(errno!(EUCLEAN));
            }
            previous_name = Some(name);
        }
        Ok(())
    }

    fn record(&self, index: usize) -> RawDirEntry {
        let record_start_bytes = index * DIRECTORY_ENTRY_SIZE_BYTES;
        RawDirEntry::from_bytes(
            &self.bytes[record_start_bytes..record_start_bytes + DIRECTORY_ENTRY_SIZE_BYTES],
        )
    }

    fn name_offset_bytes(&self, index: usize) -> usize {
        usize::from(u16::from_le_bytes(self.record(index).name_offset_bytes))
    }

    /// Borrows the name at the given zero-based index.
    fn name_at(&self, index: usize) -> &[u8] {
        let start = self.name_offset_bytes(index);
        if index + 1 < self.entry_count {
            &self.bytes[start..self.name_offset_bytes(index + 1)]
        } else {
            let remaining = &self.bytes[start..];
            let length = remaining
                .iter()
                .position(|&byte| byte == 0)
                .unwrap_or(remaining.len());
            &remaining[..length]
        }
    }
}

/// A decoded directory entry and its borrowed name.
#[derive(Debug)]
pub(in erofs) struct DirEntry<'a> {
    /// Target NID decoded from the record's little-endian bytes.
    nid: u64,
    /// File-type hint decoded from the record, with unknown codes mapped to `Unknown`.
    file_type: DirEntryType,
    /// Name bytes borrowed from the directory block.
    name: &'a [u8],
}

impl<'a> DirEntry<'a> {
    /// Returns the target inode NID.
    pub(in erofs) fn nid(&self) -> u64 {
        self.nid
    }

    /// Returns the directory entry's file type.
    pub(in erofs) fn file_type(&self) -> DirEntryType {
        self.file_type
    }

    /// Returns the name bytes.
    pub(in erofs) fn name(&self) -> &'a [u8] {
        self.name
    }
}

/// The core format's directory-entry type codes, independent of VFS types.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, TryFromInt)]
pub(in erofs) enum DirEntryType {
    Unknown = 0,
    File = 1,
    Dir = 2,
    CharDevice = 3,
    BlockDevice = 4,
    NamedPipe = 5,
    Socket = 6,
    SymLink = 7,
}
