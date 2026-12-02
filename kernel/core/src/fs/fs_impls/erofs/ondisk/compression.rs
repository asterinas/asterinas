// SPDX-License-Identifier: MPL-2.0

//! EROFS compression metadata and logical-cluster indexes.
//!
//! This module describes full and compact logical-cluster indexes.
//! Full layouts using encoded extent records belong to the 48-bit extension,
//! which this reader rejects during mounting.
//!
//! An index is a table of entries.
//! Each entry describes one logical cluster.
//! The record kinds in [`LclusterType`] are PLAIN (literal data), HEAD1 and
//! HEAD2 (compressed extent starts), and NONHEAD (continuations).
//! A compact pack groups several entries,
//! and a slot identifies an entry's position within its pack.
//! The inode's data layout selects full or compact encoding when the image is created.
//!
//! In these layouts, an eight-byte [`RawCompressionMapHeader`] follows
//! the inode and local xattrs at an eight-byte-aligned offset.
//! Before the index table,
//! it supplies the inline pcluster size, format flags, algorithm slots, and
//! logical-cluster size used by the compressed file.
//!
//! Full logical-cluster indexes store one eight-byte record per logical cluster.
//! Sizes in the diagram are in bytes:
//!
//! ```text
//! +-------------+-------------------------+--------------------------------+
//! | advise (2B) | cluster offset (2B)     | block address or deltas (4B)  |
//! +-------------+-------------------------+--------------------------------+
//! ```
//!
//! `advise` is a 16-bit format field.
//! Its low two bits select PLAIN, HEAD1,
//! NONHEAD, or HEAD2; its higher bits select additional representations such as
//! holes and partial references.
//! For HEAD and PLAIN records, the cluster offset
//! is the decoded extent's starting byte offset within its logical cluster, and
//! the last field contains the block address of the on-disk data.
//! For NONHEAD records, the last field instead contains two `u16` distances
//! measured in logical clusters:
//! `delta[0]` goes back to the containing HEAD,
//! while `delta[1]` goes forward to the next HEAD.
//! A flagged `delta[0]` in the first NONHEAD can encode the compressed block
//! count instead of a backward distance; this reader currently rejects that form.
//!
//! EROFS supports using two compression algorithms within one file.
//! HEAD1 and HEAD2 select the two algorithm slots in the compression map header.
//! `algorithm_type` stores HEAD1's algorithm in its low nibble
//! and HEAD2's algorithm in its high nibble.
//! NONHEAD inherits the algorithm of its containing HEAD;
//! PLAIN does not use a compression algorithm.
//!
//! Compact indexes share a block base across each pack:
//!
//! ```text
//! 4 bytes/entry: [ slot 0: 16 bits | slot 1: 16 bits | block base: 4 bytes ]
//! 2 bytes/entry: [ slots 0..15: 14 bits each         | block base: 4 bytes ]
//!                 <--------- 28 bytes ----------->
//! ```
//!
//! Packing averages four bytes per entry in 4-byte packs and two bytes per
//! entry in 2-byte packs, including the shared block base.
//! In the supported format, bits 0-11 hold the payload,
//! while bits 12-13 select PLAIN, HEAD1, NONHEAD, or HEAD2.
//! A 2-byte slot uses all fourteen bits; a 4-byte slot leaves bits 14-15 unused.
//! PLAIN and both HEAD variants act as extent heads; NONHEAD is the continuation record.
//! HEAD slots use the payload as their offset within
//! a logical cluster, while NONHEAD slots use it as a backward or forward
//! distance, depending on their position in the pack.
//!
//! With two-byte packing enabled, the compact index has three consecutive regions:
//!
//! ```text
//! Index start
//! │
//! ├─ Initial region
//! │  ├─ entry 0 (4B)
//! │  ├─ ...
//! │  └─ entry N-1 (4B)
//! │     Stops at the first 32-byte-aligned pack.
//! │
//! ├─ Compacted region
//! │  ├─ pack 0: sixteen entries (2B each)
//! │  ├─ ...
//! │  └─ pack N-1: sixteen entries (2B each)
//! │
//! └─ Final region
//!    └─ Remaining entries in an incomplete group (4B each)
//! ```
//!
//! If the table already starts at a 32-byte boundary, the initial region is
//! empty.
//! Only complete sixteen-entry groups can use the compact 2-byte form;
//! the final incomplete group retains 4-byte entries.
//!
//! [`CompactIndexGeometry`] records these boundaries and uses them to locate the
//! pack containing a logical-cluster entry.
//!
//! Reference: <https://github.com/gregkh/linux/blob/v7.3.8/Documentation/filesystems/erofs.rst#data-compression>
//! Reference: <https://github.com/gregkh/linux/blob/v7.3.8/fs/erofs/erofs_fs.h>
//! Reference: <https://github.com/gregkh/linux/blob/v7.3.8/fs/erofs/zmap.c>

#![short_vis_path::add(erofs)]

use core::mem::offset_of;

use ostd::const_assert;

use super::super_block;

const COMPACT_4B_ENTRY_BYTES: usize = 4;
const COMPACT_2B_ENTRY_BYTES: usize = 2;
const COMPACT_4B_PACK_BYTES: usize = 8;
pub(in erofs) const COMPACT_2B_PACK_BYTES: usize = 32;
const COMPACT_2B_ENTRIES_PER_PACK: usize = COMPACT_2B_PACK_BYTES / COMPACT_2B_ENTRY_BYTES;
pub(in erofs) const COMPACT_ENTRY_TYPE_SHIFT: u32 = 12;
pub(in erofs) const COMPACT_ENTRY_PAYLOAD_MASK: u32 = 0x0fff;

/// Marks bit 11 in the first NONHEAD's `delta[0]`.
/// When set, the field carries
/// the number of compressed blocks in the pcluster; otherwise, it is the backward
/// distance to the containing HEAD.
pub(in erofs) const DELTA0_COMPRESSED_BLOCK_COUNT_FLAG: usize = 1 << 11;

/// Marks a full-index HEAD whose extent reads as zeros without reading on-disk data.
pub(in erofs) const FULL_INDEX_HOLE_FLAG: u16 = 1 << 14;

/// Marks a full-index HEAD that uses only part of the decoded pcluster.
pub(in erofs) const PARTIAL_DECODED_DATA_REF_FLAG: u16 = 1 << 15;

/// Location of one compact-index pack and the requested entry within it.
pub(in erofs) struct CompactPackLocation {
    /// Absolute byte offset of the pack in the image.
    start_bytes: usize,
    /// Encoded byte length of the pack.
    len_bytes: usize,
    /// Number of logical-cluster entries in the pack.
    slot_count: usize,
    /// Zero-based position of the requested entry in the pack.
    slot: usize,
}

impl CompactPackLocation {
    /// Returns the pack's absolute byte offset in the image.
    pub(in erofs) const fn start_bytes(&self) -> usize {
        self.start_bytes
    }

    /// Returns the encoded byte length of the pack.
    pub(in erofs) const fn len_bytes(&self) -> usize {
        self.len_bytes
    }

    /// Returns the number of logical-cluster entries in the pack.
    pub(in erofs) const fn slot_count(&self) -> usize {
        self.slot_count
    }

    /// Returns the requested entry's zero-based position in the pack.
    pub(in erofs) const fn slot(&self) -> usize {
        self.slot
    }
}

/// On-disk compact-index geometry used to locate each logical cluster's pack.
pub(in erofs) struct CompactIndexGeometry {
    /// Absolute image byte offset at which the index table begins.
    start_bytes: usize,
    /// Four-byte entries before the first aligned 32-byte compact pack.
    initial_4b_count: usize,
    /// Two-byte entries occupying complete 32-byte compact packs.
    compacted_2b_count: usize,
}

/// Entry packing used by a compact logical-cluster index.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in erofs) enum CompactPackFormat {
    FourByteOnly,
    CompactedTwoByte,
}

impl CompactIndexGeometry {
    /// Computes the compact index layout for a file of the given size.
    ///
    /// `start_bytes` is the absolute image offset of the index table.
    /// The pack
    /// format selects whether complete aligned packs use two-byte entries.
    pub(in erofs) fn new(
        start_bytes: usize,
        logical_size_bytes: usize,
        pack_format: CompactPackFormat,
    ) -> Self {
        let index_count = logical_size_bytes.div_ceil(super_block::SUPPORTED_BLOCK_SIZE_BYTES);
        let aligned_start_bytes = start_bytes.next_multiple_of(COMPACT_2B_PACK_BYTES);
        let initial_bytes = aligned_start_bytes - start_bytes;
        let initial_4b_count = (initial_bytes / COMPACT_4B_ENTRY_BYTES).min(index_count);
        let remaining_count = index_count - initial_4b_count;
        let compacted_2b_count = if pack_format == CompactPackFormat::CompactedTwoByte {
            remaining_count / COMPACT_2B_ENTRIES_PER_PACK * COMPACT_2B_ENTRIES_PER_PACK
        } else {
            0
        };
        Self {
            start_bytes,
            initial_4b_count,
            compacted_2b_count,
        }
    }

    /// Locates the encoded pack and slot for a logical cluster.
    pub(in erofs) fn pack(&self, lcluster: usize) -> CompactPackLocation {
        let (offset_bytes, entry_bytes, pack_bytes) = if lcluster < self.initial_4b_count {
            (
                lcluster * COMPACT_4B_ENTRY_BYTES,
                COMPACT_4B_ENTRY_BYTES,
                COMPACT_4B_PACK_BYTES,
            )
        } else {
            let relative_lcluster = lcluster - self.initial_4b_count;
            let initial_bytes = self.initial_4b_count * COMPACT_4B_ENTRY_BYTES;
            if relative_lcluster < self.compacted_2b_count {
                (
                    initial_bytes + relative_lcluster * COMPACT_2B_ENTRY_BYTES,
                    COMPACT_2B_ENTRY_BYTES,
                    COMPACT_2B_PACK_BYTES,
                )
            } else {
                let remaining_lcluster = relative_lcluster - self.compacted_2b_count;
                (
                    initial_bytes
                        + self.compacted_2b_count * COMPACT_2B_ENTRY_BYTES
                        + remaining_lcluster * COMPACT_4B_ENTRY_BYTES,
                    COMPACT_4B_ENTRY_BYTES,
                    COMPACT_4B_PACK_BYTES,
                )
            }
        };
        let position_bytes = self.start_bytes + offset_bytes;
        let start_bytes = position_bytes / pack_bytes * pack_bytes;
        let slot_count = pack_bytes / entry_bytes;
        let slot = (position_bytes - start_bytes) / entry_bytes;
        CompactPackLocation {
            start_bytes,
            len_bytes: pack_bytes,
            slot_count,
            slot,
        }
    }
}

/// The physical representation of the logical-cluster index table.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in erofs) enum CompressionIndexFormat {
    Full,
    Compact,
}

pub(in erofs) const ADVISE_COMPACTED_2B: u16 = 0x0001;
pub(in erofs) const ADVISE_INLINE_PCLUSTER: u16 = 0x0008;
pub(in erofs) const CLUSTER_FRAGMENT_INODE_FLAG: u8 = 0x80;
pub(in erofs) const LOGICAL_CLUSTER_BITS_MASK: u8 = 0x0f;
/// Byte alignment of the compression map header following inode metadata.
pub(in erofs) const COMPRESSION_MAP_HEADER_ALIGNMENT_BYTES: usize = 8;

/// Byte size of the map header and the additional full-index header space.
pub(in erofs) const FULL_INDEX_HEADER_SIZE_BYTES: usize = 16;
/// Byte size of the map header preceding compact indexes.
pub(in erofs) const COMPACT_INDEX_HEADER_SIZE_BYTES: usize = 8;

const ALGORITHM_TYPE_MASK: u8 = 0x0f;
/// LZ4 identifier in a compression map header's algorithm slot.
pub(in erofs) const COMPRESSION_ALGORITHM_LZ4_ID: u8 = 0;

/// The eight-byte map header interpreted for full and compact lcluster indexes.
///
/// Tail-fragment layouts reuse the first four bytes for fragment addressing.
/// A whole-file fragment instead sets bit 63 of the little-endian header;
/// the other 63 bits locate its contents within the decoded packed inode data.
/// Both fragment forms are unsupported.
/// Encoded extents use other header forms under the unsupported 48-bit extension.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in erofs) struct RawCompressionMapHeader {
    /// Reserved header bytes.
    reserved: u16,
    /// Size of the inline pcluster in bytes, or zero if absent.
    pub(in erofs) inline_size_bytes: u16,
    /// Compression-format flags, such as compacted 2-byte indexes and inline pclusters.
    pub(in erofs) advise: u16,
    /// Algorithm identifiers for HEAD1 in the low nibble and HEAD2 in the high nibble.
    algorithm_type: u8,
    /// Logical-cluster size shift and whole-file fragment flag.
    ///
    /// With bit 7 clear, bits 0-3 encode the shift from the filesystem block size;
    /// bits 4-6 are reserved.
    /// Bit 7 selects the whole-file fragment header form described above.
    pub(in erofs) cluster_bits: u8,
}

impl RawCompressionMapHeader {
    /// Returns the algorithm identifiers for HEAD1 and HEAD2, in that order.
    pub(in erofs) const fn algorithm_types(&self) -> [u8; 2] {
        [
            self.algorithm_type & ALGORITHM_TYPE_MASK,
            self.algorithm_type >> (u8::BITS / 2),
        ]
    }
}

/// The on-disk record for one logical cluster in a full compression index.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in erofs) struct RawFullIndexEntry {
    /// Logical-cluster type in the low two bits, with format flags above them.
    pub(in erofs) advise: u16,
    /// Start of a HEAD's extent within its logical cluster, in bytes.
    pub(in erofs) cluster_offset_bytes: u16,
    /// A block address for HEAD/PLAIN records or two deltas for NONHEAD records.
    union_value: [u8; 4],
}

/// The two-bit on-disk logical-cluster type.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in erofs) enum LclusterType {
    /// Literal, uncompressed data.
    Plain,
    /// An extent head whose algorithm is selected by the HEAD1 slot.
    Head1,
    /// A continuation that locates its extent through backward and forward deltas.
    Nonhead,
    /// An extent head whose algorithm is selected by the HEAD2 slot.
    Head2,
}

impl LclusterType {
    /// Decodes the logical-cluster type from its on-disk bit field.
    pub(in erofs) const fn from_bits(bits: u16) -> Self {
        const LCLUSTER_TYPE_MASK: u16 = 0x0003;

        match bits & LCLUSTER_TYPE_MASK {
            0 => Self::Plain,
            1 => Self::Head1,
            2 => Self::Nonhead,
            3 => Self::Head2,
            _ => unreachable!(),
        }
    }
}

impl RawFullIndexEntry {
    pub(in erofs) const fn lcluster_type(&self) -> LclusterType {
        LclusterType::from_bits(u16::from_le(self.advise))
    }

    /// Returns the union as a block address, for PLAIN, HEAD1, or HEAD2 records.
    pub(in erofs) const fn block_address(&self) -> u32 {
        u32::from_le_bytes(self.union_value)
    }

    /// Returns the NONHEAD's backward and forward distances in logical clusters.
    ///
    /// The first value encodes a compressed block count instead when
    /// `DELTA0_COMPRESSED_BLOCK_COUNT_FLAG` is set.
    pub(in erofs) const fn deltas(&self) -> [u16; 2] {
        let [delta0_low, delta0_high, delta1_low, delta1_high] = self.union_value;
        [
            u16::from_le_bytes([delta0_low, delta0_high]),
            u16::from_le_bytes([delta1_low, delta1_high]),
        ]
    }
}

const_assert!(size_of::<RawCompressionMapHeader>() == 8);
const_assert!(offset_of!(RawCompressionMapHeader, reserved) == 0);
const_assert!(offset_of!(RawCompressionMapHeader, inline_size_bytes) == 2);
const_assert!(offset_of!(RawCompressionMapHeader, advise) == 4);
const_assert!(offset_of!(RawCompressionMapHeader, algorithm_type) == 6);
const_assert!(offset_of!(RawCompressionMapHeader, cluster_bits) == 7);

const_assert!(size_of::<RawFullIndexEntry>() == 8);
const_assert!(offset_of!(RawFullIndexEntry, advise) == 0);
const_assert!(offset_of!(RawFullIndexEntry, cluster_offset_bytes) == 2);
const_assert!(offset_of!(RawFullIndexEntry, union_value) == 4);
