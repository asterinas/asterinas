// SPDX-License-Identifier: MPL-2.0

//! Extended attributes stored in inode-local and shared on-disk regions.
//!
//! [`XattrsBuilder`] assembles inline entries and their shared references into an
//! immutable [`Xattrs`] description held by
//! [`InodeDesc`](super::super::inode::desc::InodeDesc).
//!
//! # On-disk layout
//!
//! A zero `i_xattr_icount` means that an inode has no xattr region.
//! Otherwise,
//! the region follows the 32-byte or 64-byte inode record and occupies
//! `(i_xattr_icount - 1) * 4 + 12` bytes:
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
//! The body header contains `h_name_filter` (4B), `h_shared_count` (1B), and
//! seven reserved bytes.
//! When compatible `EROFS_FEATURE_COMPAT_XATTR_FILTER` is set, `h_name_filter`
//! stores an inverted Bloom filter: a set bit rules out a matching name, while
//! a clear bit requires a full scan.
//! This reader does not support the filter.
//! The shared index array precedes all inline entries.
//! Compression headers or
//! inline data that follow the inode are located after the entire region,
//! including all inline xattr records.
//!
//! Inline and shared entries use the same layout:
//!
//! ```text
//! +----------------------------------+
//! | e_name_len (1B)                  |
//! +----------------------------------+
//! | e_name_index (1B)                |
//! +----------------------------------+
//! | e_value_size (2B, little-endian) |
//! +----------------------------------+
//! | name suffix (variable length)    |
//! +----------------------------------+
//! | value (variable length)          |
//! +----------------------------------+
//! | alignment padding (0-3B)         |
//! +----------------------------------+
//! ```
//!
//! `e_name_len` and `e_value_size` determine the name and value lengths.
//! An entry occupies `align_up(4 + e_name_len + e_value_size, 4)` bytes.
//!
//! # Names and shared entries
//!
//! Short name indices use the same namespace mapping as Linux.
//! The ACL indices store complete names with empty suffixes;
//! other short prefixes are joined with the suffix.
//! Indices with the high bit set select the long-prefix
//! extension.
//! This reader rejects access ACLs, Lustre attributes, long prefixes,
//! and unknown indices.
//!
//! Normally, the shared xattr area starts at `xattr_blkaddr`.
//! A shared index is the entry's byte offset within that area divided by four,
//! so its absolute image offset is `xattr_blkaddr * block_size + index * 4`.
//! With compatible
//! `EROFS_FEATURE_COMPAT_SHARED_EA_IN_METABOX`, the area instead resides in the
//! metabox inode's decoded data; this reader rejects inodes that reference
//! shared entries in that form.
//!
//! # Loading and ownership
//!
//! The inode description owns inline values.
//! Shared values remain on the device
//! and are read by VFS xattr operations on demand.
//! Access ACLs are not supported;
//! default ACL and capability values are stored as byte strings.
//!
//! Reference: <https://erofs.docs.kernel.org/en/latest/ondisk/xattrs.html>

#![short_vis_path::add(erofs)]

use core::{mem::offset_of, ops::Range, str};

use ostd::const_assert;

use crate::{
    fs::vfs::xattr as vfs_xattr,
    prelude::{Box, Pod, Result, Vec, errno},
};

const BODY_HEADER_SIZE_BYTES: usize = 12;
/// The fixed byte length of a traditional xattr entry header.
pub(in erofs) const ENTRY_HEADER_SIZE_BYTES: usize = 4;
const XATTR_ALIGNMENT_BYTES: usize = 4;
const LONG_PREFIX_FLAG: u8 = 0x80;

/// The header at the start of an inode-local xattr region.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
struct RawXattrBodyHeader {
    /// Inverted Bloom filter valid with `EROFS_FEATURE_COMPAT_XATTR_FILTER`; unsupported by this reader.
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
    pub(in erofs) name_len_bytes: u8,
    /// Namespace or long-prefix index.
    name_index: u8,
    /// Byte length of the value following the name suffix.
    value_size_bytes: u16,
}

impl RawXattrEntryHeader {
    fn checked_name(&self, suffix_bytes: &[u8]) -> Result<(ShortXattrNamespace, Box<str>)> {
        let namespace = ShortXattrNamespace::from_index(self.name_index)?;
        let suffix = str::from_utf8(suffix_bytes)
            .map_err(|_| errno!(EOPNOTSUPP, "non-UTF-8 erofs xattr names are not supported"))?;
        if suffix_bytes.contains(&0) {
            return Err(errno!(
                EOPNOTSUPP,
                "NUL-containing erofs xattr names are not supported",
            ));
        }
        if namespace == ShortXattrNamespace::DefaultAcl {
            if !suffix.is_empty() {
                return Err(errno!(EUCLEAN, "erofs default ACL has a name suffix"));
            }
        } else if suffix.is_empty() {
            return Err(errno!(
                EOPNOTSUPP,
                "empty erofs xattr name suffixes are not supported",
            ));
        }
        let name_size = namespace.prefix().len() + suffix_bytes.len();
        if name_size > vfs_xattr::XATTR_NAME_MAX_LEN {
            return Err(errno!(EOPNOTSUPP, "erofs xattr name is too long"));
        }
        Ok((namespace, Box::from(suffix)))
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

/// Returns the inode-local byte size, including its header and shared index array.
pub(in erofs) fn inline_xattr_size_bytes(icount: u16) -> usize {
    if icount == 0 {
        return 0;
    }
    (usize::from(icount) - 1) * XATTR_ALIGNMENT_BYTES + BODY_HEADER_SIZE_BYTES
}

/// Returns an entry's total size, including its header, name, value, and any
/// 4-byte alignment padding.
fn aligned_entry_size_bytes(header: &RawXattrEntryHeader) -> usize {
    let size = ENTRY_HEADER_SIZE_BYTES
        + usize::from(header.name_len_bytes)
        + usize::from(u16::from_le(header.value_size_bytes));
    size.next_multiple_of(XATTR_ALIGNMENT_BYTES)
}

/// The validated inline and shared extended attributes of one inode.
///
/// Inline values are owned by the inode.
/// Shared values retain their device
/// ranges and are read on demand.
#[derive(Debug)]
pub(in erofs) struct Xattrs {
    /// Byte size of the inode-local attribute region.
    local_size_bytes: usize,
    /// Inline and shared entries sorted by namespace and suffix.
    entries: Vec<XattrEntry>,
}

impl Xattrs {
    /// Returns all attributes in namespace and name-suffix order.
    pub(in erofs) fn entries(&self) -> &[XattrEntry] {
        &self.entries
    }

    /// Finds an inode attribute by namespace and name suffix.
    pub(in erofs) fn find(
        &self,
        namespace: ShortXattrNamespace,
        suffix: &str,
    ) -> Option<&XattrEntry> {
        self.entries
            .binary_search_by(|entry| (entry.namespace, entry.suffix()).cmp(&(namespace, suffix)))
            .ok()
            .map(|index| &self.entries[index])
    }

    /// Returns the inode-local disk footprint in bytes.
    pub(in erofs) const fn local_size_bytes(&self) -> usize {
        self.local_size_bytes
    }
}

/// A builder for an inode's inline and shared extended attributes.
#[derive(Debug)]
pub(in erofs) struct XattrsBuilder {
    /// Complete footprint of the original inode-local attribute region.
    local_size_bytes: usize,
    /// Checked entries accumulated from local bytes and loaded shared references.
    entries: Vec<XattrEntry>,
}

impl XattrsBuilder {
    /// Parses an inode-local xattr region and returns its shared indices for later loading.
    pub(in erofs) fn parse(bytes: Vec<u8>) -> Result<(Self, Vec<u32>)> {
        let local_size_bytes = bytes.len();
        if local_size_bytes == BODY_HEADER_SIZE_BYTES {
            return Err(errno!(
                EOPNOTSUPP,
                "header-only erofs inline xattrs are not supported",
            ));
        }
        if local_size_bytes == 0 {
            return Ok((
                Self {
                    local_size_bytes,
                    entries: Vec::new(),
                },
                Vec::new(),
            ));
        }
        let body_header = RawXattrBodyHeader::from_bytes(&bytes[..BODY_HEADER_SIZE_BYTES]);
        let array_end =
            BODY_HEADER_SIZE_BYTES + usize::from(body_header.shared_count) * size_of::<u32>();
        let indices = bytes
            .get(BODY_HEADER_SIZE_BYTES..array_end)
            .ok_or_else(|| {
                ostd::error!(
                    "erofs shared xattr index array ends at {}, beyond region length {}",
                    array_end,
                    bytes.len(),
                );
                errno!(EUCLEAN)
            })?;
        let shared_indices = indices
            .as_chunks::<{ size_of::<u32>() }>()
            .0
            .iter()
            .map(|raw| u32::from_le_bytes(*raw))
            .collect::<Vec<_>>();
        let entries = parse_inline_entries(&bytes, array_end)?;

        Ok((
            Self {
                local_size_bytes,
                entries,
            },
            shared_indices,
        ))
    }

    /// Adds a shared reference after reading its header and name suffix.
    pub(in erofs) fn add_shared(&mut self, input: SharedXattrInput) -> Result<()> {
        let entry = input.into_entry()?;
        self.entries.push(entry);
        Ok(())
    }

    /// Sorts entries by namespace and suffix, rejects duplicates, and builds queryable `Xattrs`.
    pub(in erofs) fn finish(mut self) -> Result<Xattrs> {
        // Sorting enables binary lookups and places duplicate names next to each other.
        self.entries.sort_unstable_by(|left, right| {
            (left.namespace, left.suffix()).cmp(&(right.namespace, right.suffix()))
        });
        if self.entries.windows(2).any(|entries| {
            entries[0].namespace == entries[1].namespace
                && entries[0].suffix() == entries[1].suffix()
        }) {
            return Err(errno!(
                EOPNOTSUPP,
                "duplicate erofs xattr names are not supported",
            ));
        }
        Ok(Xattrs {
            local_size_bytes: self.local_size_bytes,
            entries: self.entries,
        })
    }
}

/// Parses inline entries after the shared index array.
fn parse_inline_entries(bytes: &[u8], inline_start_bytes: usize) -> Result<Vec<XattrEntry>> {
    let mut entries = Vec::new();
    let mut cursor = inline_start_bytes;
    // The region and every entry are four-byte aligned, so any remaining
    // bytes include a complete header.
    while let Some(header_bytes) = bytes[cursor..].first_chunk::<ENTRY_HEADER_SIZE_BYTES>() {
        let invalid_entry_fn = || {
            ostd::error!(
                "erofs inline xattr entry at offset {} exceeds region length {}",
                cursor,
                bytes.len(),
            );
            errno!(EUCLEAN)
        };
        if *header_bytes == [0; ENTRY_HEADER_SIZE_BYTES] {
            cursor += ENTRY_HEADER_SIZE_BYTES;
            continue;
        }
        let header = RawXattrEntryHeader::from_bytes(header_bytes);
        let end = cursor + aligned_entry_size_bytes(&header);
        let payload = bytes
            .get(cursor + ENTRY_HEADER_SIZE_BYTES..end)
            .ok_or_else(invalid_entry_fn)?;
        let (name, value_and_padding) = payload.split_at(usize::from(header.name_len_bytes));
        let (namespace, suffix) = header.checked_name(name)?;
        let value_len = usize::from(u16::from_le(header.value_size_bytes));
        entries.push(XattrEntry {
            namespace,
            suffix,
            value: StoredXattrValue::Inline(Box::from(&value_and_padding[..value_len])),
        });
        cursor = end;
    }
    Ok(entries)
}

/// An attribute name and either an owned or device-backed value.
#[derive(Debug)]
pub(in erofs) struct XattrEntry {
    /// Namespace selected by the on-disk name index.
    namespace: ShortXattrNamespace,
    /// The UTF-8 name suffix stored in the xattr entry.
    suffix: Box<str>,
    /// Inode-owned inline bytes or the image location of a shared value.
    value: StoredXattrValue,
}

impl XattrEntry {
    pub(in erofs) const fn namespace(&self) -> ShortXattrNamespace {
        self.namespace
    }
    pub(in erofs) fn suffix(&self) -> &str {
        &self.suffix
    }
    pub(in erofs) fn value(&self) -> XattrValue<'_> {
        match &self.value {
            StoredXattrValue::Inline(value) => XattrValue::Inline(value.as_ref()),
            StoredXattrValue::Shared(range) => XattrValue::Shared(range.clone()),
        }
    }
}

/// An inline value or the image location of a shared value.
pub(in erofs) enum XattrValue<'a> {
    Inline(&'a [u8]),
    Shared(Range<usize>),
}

impl XattrValue<'_> {
    pub(in erofs) fn len(&self) -> usize {
        match self {
            Self::Inline(value) => value.len(),
            Self::Shared(range) => range.len(),
        }
    }
}

#[derive(Debug)]
enum StoredXattrValue {
    Inline(Box<[u8]>),
    Shared(Range<usize>),
}

/// The header and name bytes used to construct a shared xattr entry.
#[derive(Debug)]
pub(in erofs) struct SharedXattrInput {
    /// Absolute image byte offset of the shared entry header.
    pub(in erofs) start_bytes: usize,
    /// The shared entry header.
    pub(in erofs) header: RawXattrEntryHeader,
    /// Name-suffix bytes read from the shared entry.
    pub(in erofs) suffix_bytes: Vec<u8>,
}

impl SharedXattrInput {
    fn into_entry(self) -> Result<XattrEntry> {
        let value_start_bytes =
            self.start_bytes + ENTRY_HEADER_SIZE_BYTES + self.suffix_bytes.len();
        let value_end_bytes =
            value_start_bytes + usize::from(u16::from_le(self.header.value_size_bytes));
        let (namespace, suffix) = self.header.checked_name(&self.suffix_bytes)?;
        Ok(XattrEntry {
            namespace,
            suffix,
            value: StoredXattrValue::Shared(value_start_bytes..value_end_bytes),
        })
    }
}

/// Supported short disk name indexes; the ACL variant selects a complete name.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(in erofs) enum ShortXattrNamespace {
    User,
    DefaultAcl,
    Trusted,
    Security,
}

impl ShortXattrNamespace {
    fn from_index(index: u8) -> Result<Self> {
        let namespace = match index {
            _ if index & LONG_PREFIX_FLAG != 0 => {
                ostd::error!("erofs xattr uses unsupported long-prefix index {index:#04x}");
                return Err(errno!(EOPNOTSUPP));
            }
            1 => Self::User,
            2 => {
                return Err(errno!(EOPNOTSUPP, "erofs access ACLs are not supported"));
            }
            3 => Self::DefaultAcl,
            4 => Self::Trusted,
            5 => {
                return Err(errno!(EOPNOTSUPP, "erofs Lustre xattrs are not supported"));
            }
            6 => Self::Security,
            other => {
                ostd::error!("erofs xattr uses unsupported namespace index {other}");
                return Err(errno!(EOPNOTSUPP));
            }
        };
        Ok(namespace)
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
}
