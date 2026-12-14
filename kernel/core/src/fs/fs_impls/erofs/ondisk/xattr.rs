// SPDX-License-Identifier: MPL-2.0

//! Extended attributes stored in inode-local and shared on-disk regions.
//!
//! Attribute initialization and scanning are handled by the
//! `inode` implementation.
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
//! | body header (12B)              | -> RawXattrBodyHeader
//! +--------------------------------+
//! | shared indices (4B each)       |
//! +--------------------------------+
//! | inline entries (4B-aligned)    |
//! +--------------------------------+
//! ```
//!
//! The body header ([`RawXattrBodyHeader`]) contains a four-byte name filter,
//! a one-byte shared-entry count, and seven reserved bytes. This reader ignores
//! the optional filter and looks up attributes by their stored names.
//! The shared index array precedes all inline entries.
//! Compression headers or
//! inline data that follow the inode are located after the entire region,
//! including all inline xattr records.
//!
//! Inline and shared entries start with a [`RawXattrEntryHeader`] and use the same layout:
//!
//! ```text
//! +----------------------------------+
//! | name_suffix_len (1B)             | \
//! +----------------------------------+  |
//! | name_prefix_index (1B)           |  |-> RawXattrEntryHeader
//! +----------------------------------+  |
//! | value_size (2B, LE)              | /
//! +----------------------------------+
//! | name suffix (variable length)    |
//! +----------------------------------+
//! | value (variable length)          |
//! +----------------------------------+
//! | alignment padding (0-3B)         |
//! +----------------------------------+
//! ```
//!
//! `name_suffix_len` and `value_size` give the name-suffix and value lengths.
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

pub(in erofs) const BODY_HEADER_SIZE: usize = 12;
/// The fixed byte length of a traditional xattr entry header.
pub(in erofs) const ENTRY_HEADER_SIZE: usize = 4;
const XATTR_ALIGN: usize = 4;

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

impl RawXattrBodyHeader {
    pub(in erofs) const fn shared_count(&self) -> u8 {
        self.shared_count
    }
}

/// The fixed header preceding an xattr name and value.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in erofs) struct RawXattrEntryHeader {
    /// Byte length of the name suffix following the header.
    name_suffix_len: u8,
    /// Namespace or long-prefix index.
    name_prefix_index: u8,
    /// Byte length of the value following the name suffix.
    value_size: u16,
}

impl RawXattrEntryHeader {
    /// Returns the combined header, name, and value length rounded up to four bytes.
    pub(in erofs) const fn aligned_entry_size(&self) -> usize {
        let size = ENTRY_HEADER_SIZE + self.name_suffix_len as usize + self.value_size() as usize;
        size.next_multiple_of(XATTR_ALIGN)
    }

    pub(in erofs) const fn name_suffix_len(&self) -> u8 {
        self.name_suffix_len
    }

    pub(in erofs) const fn name_prefix_index(&self) -> u8 {
        self.name_prefix_index
    }

    pub(in erofs) const fn value_size(&self) -> u16 {
        u16::from_le(self.value_size)
    }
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
    pub(in erofs) fn from_index(index: u8) -> Option<Self> {
        Self::try_from(index).ok()
    }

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
}

/// Returns the total byte size of an inode-local xattr region, including its
/// body header, shared index array, inline entries, and alignment padding.
pub(in erofs) fn inline_xattr_size(xattr_icount: u16) -> usize {
    if xattr_icount == 0 {
        return 0;
    }
    (usize::from(xattr_icount) - 1) * XATTR_ALIGN + BODY_HEADER_SIZE
}

const_assert!(size_of::<RawXattrBodyHeader>() == BODY_HEADER_SIZE);
const_assert!(offset_of!(RawXattrBodyHeader, name_filter) == 0);
const_assert!(offset_of!(RawXattrBodyHeader, shared_count) == 4);
const_assert!(offset_of!(RawXattrBodyHeader, reserved) == 5);

const_assert!(size_of::<RawXattrEntryHeader>() == ENTRY_HEADER_SIZE);
const_assert!(offset_of!(RawXattrEntryHeader, name_suffix_len) == 0);
const_assert!(offset_of!(RawXattrEntryHeader, name_prefix_index) == 1);
const_assert!(offset_of!(RawXattrEntryHeader, value_size) == 2);
