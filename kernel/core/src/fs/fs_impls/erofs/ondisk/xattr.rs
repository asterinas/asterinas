// SPDX-License-Identifier: MPL-2.0

//! Extended attributes stored in inode-local and shared on-disk regions.
//!
//! Attribute initialization and scanning are handled by the
//! [`inode`](super::super::inode) implementation.
//!
//! # On-disk layout
//!
//! A zero `xattr_icount` means that an inode has no xattr region.
//! Otherwise,
//! the region follows the 32-byte or 64-byte inode record and occupies
//! `(xattr_icount - 1) * 4 + 12` bytes:
//!
//! ```text
//! +--------------------------------+
//! | inode record (32B or 64B)      |
//! +--------------------------------+
//! | body header (12B)              |
//! +--------------------------------+
//! | shared indices (4B each)       |
//! +--------------------------------+
//! | inline entries (4B-aligned)    |
//! +--------------------------------+
//! ```
//!
//! The body header contains a four-byte name filter, a one-byte shared-entry
//! count, and seven reserved bytes. This reader ignores the optional filter
//! and looks up attributes by their stored names.
//! The shared index array precedes all inline entries.
//! Compression headers or
//! inline data that follow the inode are located after the entire region,
//! including all inline xattr records.
//!
//! Inline and shared entries use the same layout:
//!
//! ```text
//! +----------------------------------+
//! | name_len_bytes (1B)              |
//! +----------------------------------+
//! | name_index (1B)                  |
//! +----------------------------------+
//! | value_size_bytes (2B, LE)        |
//! +----------------------------------+
//! | name suffix (variable length)    |
//! +----------------------------------+
//! | value (variable length)          |
//! +----------------------------------+
//! | alignment padding (0-3B)         |
//! +----------------------------------+
//! ```
//!
//! `name_len_bytes` and `value_size_bytes` give the name-suffix and value lengths.
//! The header, name suffix, and value are padded together to a four-byte boundary.
//!
//! # Names and shared entries
//!
//! Short namespace indices select a prefix or a complete ACL attribute name.
//! ACL entries have empty suffixes; other names append the stored suffix to
//! their namespace prefix.
//! Indices with the high bit set select the long-prefix
//! extension.
//! This implementation supports user, trusted, security, and default ACL names.
//! Other indices are skipped during short-name lookup and enumeration.
//!
//! Normally, the shared xattr area starts at `xattr_blkaddr`.
//! A shared index is the entry's byte offset within that area divided by four,
//! so its absolute image offset is `xattr_blkaddr * block_size + index * 4`.
//! Shared xattrs stored in a metabox inode are unsupported.
//!
//! Reference: <https://erofs.docs.kernel.org/en/latest/ondisk/xattrs.html>

#![short_vis_path::add(erofs)]

use core::mem::offset_of;

use int_to_c_enum::TryFromInt;
use ostd::const_assert;

pub(in erofs) const BODY_HEADER_SIZE_BYTES: usize = 12;
/// The fixed byte length of a traditional xattr entry header.
pub(in erofs) const ENTRY_HEADER_SIZE_BYTES: usize = 4;
const XATTR_ALIGNMENT_BYTES: usize = 4;

/// The header at the start of an inode-local xattr region.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in erofs) struct RawXattrBodyHeader {
    /// Optional inverted Bloom-filter bits, ignored by this reader.
    name_filter: u32,
    /// Number of shared xattr indices following the header.
    shared_count: u8,
    /// Reserved bytes in the fixed body header.
    reserved: [u8; 7],
}

/// The fixed header preceding an xattr name and value.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in erofs) struct RawXattrEntryHeader {
    /// Byte length of the name suffix following the header.
    name_len_bytes: u8,
    /// Namespace or long-prefix index.
    name_index: u8,
    /// Byte length of the value following the name suffix.
    value_size_bytes: u16,
}

impl RawXattrBodyHeader {
    pub(in erofs) const fn shared_count(&self) -> u8 {
        self.shared_count
    }
}

impl RawXattrEntryHeader {
    pub(in erofs) const fn name_len_bytes(&self) -> u8 {
        self.name_len_bytes
    }

    pub(in erofs) const fn name_index(&self) -> u8 {
        self.name_index
    }

    pub(in erofs) const fn value_size_bytes(&self) -> u16 {
        u16::from_le(self.value_size_bytes)
    }
}

const_assert!(size_of::<RawXattrEntryHeader>() == ENTRY_HEADER_SIZE_BYTES);
const_assert!(offset_of!(RawXattrEntryHeader, name_len_bytes) == 0);
const_assert!(offset_of!(RawXattrEntryHeader, name_index) == 1);
const_assert!(offset_of!(RawXattrEntryHeader, value_size_bytes) == 2);
const_assert!(size_of::<RawXattrBodyHeader>() == BODY_HEADER_SIZE_BYTES);
const_assert!(offset_of!(RawXattrBodyHeader, name_filter) == 0);
const_assert!(offset_of!(RawXattrBodyHeader, shared_count) == 4);
const_assert!(offset_of!(RawXattrBodyHeader, reserved) == 5);

/// Returns the total byte size of an inode-local xattr region, including its
/// body header, shared index array, inline entries, and alignment padding.
pub(in erofs) fn inline_xattr_size_bytes(xattr_icount: u16) -> usize {
    if xattr_icount == 0 {
        return 0;
    }
    (usize::from(xattr_icount) - 1) * XATTR_ALIGNMENT_BYTES + BODY_HEADER_SIZE_BYTES
}

/// Returns the combined header, name, and value length rounded up to four bytes.
pub(in erofs) fn aligned_entry_size_bytes(header: &RawXattrEntryHeader) -> usize {
    let size_bytes = ENTRY_HEADER_SIZE_BYTES
        + usize::from(header.name_len_bytes)
        + usize::from(u16::from_le(header.value_size_bytes));
    size_bytes.next_multiple_of(XATTR_ALIGNMENT_BYTES)
}

/// A supported short namespace index.
///
/// Default ACL selects a complete attribute name; the other namespaces use prefixes.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, TryFromInt)]
pub(in erofs) enum ShortXattrNamespace {
    User = 1,
    DefaultAcl = 3,
    Trusted = 4,
    Security = 6,
}

impl ShortXattrNamespace {
    /// Returns the standard prefix, or the complete ACL attribute name.
    pub(in erofs) const fn prefix(self) -> &'static str {
        match self {
            Self::User => "user.",
            Self::DefaultAcl => "system.posix_acl_default",
            Self::Trusted => "trusted.",
            Self::Security => "security.",
        }
    }

    pub(in erofs) const fn index(self) -> u8 {
        self as u8
    }

    pub(in erofs) fn from_index(index: u8) -> Option<Self> {
        Self::try_from(index).ok()
    }
}
