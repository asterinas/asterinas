// SPDX-License-Identifier: MPL-2.0

//! EROFS directory blocks used by directory lookup and iteration.
//!
//! Each block contains fixed-size entries followed by variable-length names:
//!
//! ```text
//! 0              ┌────────────────────────────┐
//!                │ entry 0 (12B)              │
//!                │ ...                        │
//!                │ entry N - 1 (12B)          │
//! names start ──►├────────────────────────────┤
//!                │ name 0                     │
//!                │ ...                        │
//!                │ name N - 1                 │
//!                │ optional NUL padding       │
//! block end ────►└────────────────────────────┘
//! ```
//!
//! With `N` entries, the first name starts at `N * 12` bytes, immediately after
//! the entry table.
//! For every name except the last, the next entry's name offset marks its end.
//! The last name ends at its first NUL or at the block's logical end.
//!
//! Reference: <https://erofs.docs.kernel.org/en/latest/ondisk/core_ondisk.html>

#![short_vis_path::add(erofs)]

use core::mem::offset_of;

use int_to_c_enum::TryFromInt;
use ostd::const_assert;

pub(in erofs) const DIR_ENTRY_SIZE: usize = 12;

/// A 12-byte EROFS directory entry.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in erofs) struct RawDirEntry {
    /// Target inode NID stored as little-endian bytes.
    nid: [u8; 8],
    /// Little-endian name offset from the block start, in bytes.
    name_offset: [u8; 2],
    /// On-disk file-type code used as a hint for directory iteration.
    file_type: u8,
    /// Reserved byte ignored by the reader.
    reserved: u8,
}

impl RawDirEntry {
    pub(in erofs) fn nid(self) -> u64 {
        u64::from_le_bytes(self.nid)
    }

    pub(in erofs) fn name_offset(self) -> usize {
        usize::from(u16::from_le_bytes(self.name_offset))
    }

    pub(in erofs) fn file_type(self) -> DirEntryType {
        DirEntryType::try_from(self.file_type).unwrap_or(DirEntryType::Unknown)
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

const_assert!(size_of::<RawDirEntry>() == DIR_ENTRY_SIZE);
const_assert!(offset_of!(RawDirEntry, nid) == 0);
const_assert!(offset_of!(RawDirEntry, name_offset) == 8);
const_assert!(offset_of!(RawDirEntry, file_type) == 10);
const_assert!(offset_of!(RawDirEntry, reserved) == 11);
