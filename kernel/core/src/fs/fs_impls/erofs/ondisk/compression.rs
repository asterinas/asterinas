// SPDX-License-Identifier: MPL-2.0

//! On-disk map header and logical-cluster index formats for compressed EROFS files.
//!
//! A compressed file's logical byte space is divided into fixed-size logical clusters
//! ([`LCLUSTER_SIZE`]).
//! Each extent starts with a head entry
//! ([`LclusterType::Head1`], [`LclusterType::Head2`], or [`LclusterType::Plain`])
//! followed by zero or more [`LclusterType::Nonhead`] entries.
//!
//! The 8-byte [`RawCompressionMapHeader`] follows the inode and its inline xattrs
//! at `header_offset`, aligned to [`MAP_HEADER_ALIGN`].
//! The index table has one entry per logical cluster.
//! Its starting offset depends on the [`CompressionIndexFormat`].
//!
//! - The full index starts at `header_offset + 16`, after the header and
//!   8 bytes of padding ([`FULL_INDEX_HEADER_SIZE`]).
//! - The compact index starts at `header_offset + 8`, immediately after
//!   the header ([`COMPACT_INDEX_HEADER_SIZE`]).
//!
//! # Map Header
//!
//! [`RawCompressionMapHeader`] describes the file's compression parameters:
//! - `inline_size`: size of the tail-packed inline pcluster after the index table.
//! - `header_advise`: inode-level format flags (such as 2-byte compact packing and inline pcluster).
//! - `algorithm_type`: two 4-bit algorithm IDs.
//!   [`LclusterType::Head1`] uses the low four bits and [`LclusterType::Head2`] the high four bits.
//!   [`LclusterType::Plain`] marks uncompressed data and uses neither ID.
//!   [`LclusterType::Nonhead`] entries use the encoding of their extent's head.
//! - `cluster_bits`: logical-cluster size shift (only 0, i.e. 1 block, is supported).
//!
//! # Full Index
//!
//! A full index stores one 8-byte [`RawFullIndexEntry`] per logical cluster:
//!
//! ```text
//! +-------------------+--------------------+----------------------------------+
//! | entry_advise (2B) | cluster_offset (2B)| block_addr or deltas (4B)        |
//! +-------------------+--------------------+----------------------------------+
//! ```
//!
//! - `entry_advise`: the low 2 bits encode [`LclusterType`] (`Plain`, `Head1`, `Nonhead`,
//!   `Head2`). [`FULL_INDEX_HOLE_FLAG`] applies only to head entries.
//!   An inline tail still uses its inline data even when this bit is set.
//!   Partial references remain unsupported.
//! - For HEAD / PLAIN entries: `cluster_offset` is the extent's starting byte offset
//!   within this logical cluster. The last 4 bytes hold `block_addr`, ignored for holes.
//! - For NONHEAD entries: the last 4 bytes hold two `u16` distances measured in
//!   logical clusters — backward to this extent's HEAD, and forward to the next
//!   extent's HEAD.
//!
//! # Compact Index
//!
//! ## Pack Encoding
//!
//! A compact index groups entries into fixed-size packs ([`RawCompactPack`]), each
//! ending with a 4-byte shared `block_base`:
//!
//! ```text
//! 4B/entry (8B pack):  [ slot 0: 16 bits | slot 1: 16 bits   | block_base: 4B ]
//! 2B/entry (32B pack): [ slots 0..15: 14 bits each (28B)     | block_base: 4B ]
//! ```
//!
//! In every slot, bits 0..11 hold the payload and bits 12..13 hold [`LclusterType`]
//! (4B slots leave bits 14..15 unused):
//! - For HEAD / PLAIN slots: the payload is `cluster_offset`, and the physical block
//!   address is derived from `block_base` plus the count of HEAD / PLAIN slots up to
//!   this slot.
//! - For NONHEAD slots: non-final slots store the backward distance to this extent's
//!   HEAD, while the final slot in a pack stores the forward distance to the next
//!   extent's HEAD.
//!
//! Compact holes require a zero block count in a big pcluster. This reader
//! supports only single-block encoding.
//!
//! ## Region Layout
//!
//! When 2-byte packing is enabled ([`HEADER_ADVISE_COMPACTED_2B`]), [`CompactIndexLayout`]
//! divides the index table into up to three regions:
//!
//! ```text
//! Index table start
//! ├─ Initial region (4B/entry): entries before the first 32B-aligned boundary
//! ├─ Compacted region (2B/entry): complete 16-entry (32B) packs
//! └─ Final region (4B/entry): trailing entries forming an incomplete 16-entry group
//! ```
//!
//! Reference: <https://github.com/gregkh/linux/blob/v7.3.8/Documentation/filesystems/erofs.rst#data-compression>
//! Reference: <https://github.com/gregkh/linux/blob/v7.3.8/fs/erofs/erofs_fs.h>
//! Reference: <https://github.com/gregkh/linux/blob/v7.3.8/fs/erofs/zmap.c>

#![short_vis_path::add(erofs)]

use core::mem::offset_of;

use ostd::const_assert;

use super::super_block;

/// Size of a single-block logical cluster in bytes.
pub(in erofs) const LCLUSTER_SIZE: usize = super_block::SUPPORTED_BLOCK_SIZE;
/// On-disk size of a single-block pcluster in bytes.
pub(in erofs) const PCLUSTER_SIZE: usize = super_block::SUPPORTED_BLOCK_SIZE;

pub(in erofs) const HEADER_ADVISE_COMPACTED_2B: u16 = 0x0001;
pub(in erofs) const HEADER_ADVISE_INLINE_PCLUSTER: u16 = 0x0008;
const CLUSTER_FRAGMENT_INODE_FLAG: u8 = 0x80;
const LOGICAL_CLUSTER_BITS_MASK: u8 = 0x0f;
/// Byte alignment of the compression map header following inode metadata.
pub(in erofs) const MAP_HEADER_ALIGN: usize = 8;

/// Size of the full-index header (8-byte map header plus 8 bytes of padding).
pub(in erofs) const FULL_INDEX_HEADER_SIZE: usize = 16;
/// Size of the compact-index header (8-byte map header without padding).
pub(in erofs) const COMPACT_INDEX_HEADER_SIZE: usize = 8;

/// LZ4 identifier in a compression map header's algorithm slot.
pub(in erofs) const ALGORITHM_LZ4_ID: u8 = 0;

/// Marks a full-index HEAD with no backing block.
pub(in erofs) const FULL_INDEX_HOLE_FLAG: u16 = 1 << 14;

/// Marks a full-index HEAD that uses only part of the decoded pcluster.
pub(in erofs) const PARTIAL_DECODED_DATA_REF_FLAG: u16 = 1 << 15;

const COMPACT_4B_ENTRY_SIZE: usize = 4;
const COMPACT_2B_ENTRY_SIZE: usize = 2;
const COMPACT_4B_PACK_SIZE: usize = 8;
const COMPACT_2B_PACK_SIZE: usize = 32;
const COMPACT_4B_ENTRIES_PER_PACK: usize = COMPACT_4B_PACK_SIZE / COMPACT_4B_ENTRY_SIZE;
const COMPACT_2B_ENTRIES_PER_PACK: usize = COMPACT_2B_PACK_SIZE / COMPACT_2B_ENTRY_SIZE;

/// The eight-byte compression map header preceding a file's lcluster index table.
///
/// Only standard full and compact lcluster indexes are supported; fragment and
/// 48-bit extent header variants are rejected.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in erofs) struct RawCompressionMapHeader {
    /// Reserved header bytes.
    reserved: u16,
    /// Size of the inline pcluster in bytes, or zero if absent.
    inline_size: u16,
    /// Inode-level compression-format flags, such as 2-byte compact packing and inline pclusters.
    header_advise: u16,
    /// Algorithm identifiers for HEAD1 in the low nibble and HEAD2 in the high nibble.
    algorithm_type: u8,
    /// Bits 0-3 encode the logical-cluster size shift, bits 4-6 are reserved,
    /// and bit 7 marks an unsupported whole-file fragment.
    cluster_bits: u8,
}

impl RawCompressionMapHeader {
    pub(in erofs) const fn inline_size(&self) -> u16 {
        u16::from_le(self.inline_size)
    }

    pub(in erofs) const fn header_advise(&self) -> u16 {
        u16::from_le(self.header_advise)
    }

    pub(in erofs) const fn is_fragment_inode(&self) -> bool {
        self.cluster_bits & CLUSTER_FRAGMENT_INODE_FLAG != 0
    }

    pub(in erofs) const fn logical_cluster_shift(&self) -> u8 {
        self.cluster_bits & LOGICAL_CLUSTER_BITS_MASK
    }

    /// Returns the algorithm IDs for [`LclusterType::Head1`] and [`LclusterType::Head2`], in order.
    pub(in erofs) const fn algorithm_types(&self) -> [u8; 2] {
        const ALGORITHM_TYPE_MASK: u8 = 0x0f;

        [
            self.algorithm_type & ALGORITHM_TYPE_MASK,
            self.algorithm_type >> (u8::BITS / 2),
        ]
    }
}

/// The physical representation of the logical-cluster index table.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in erofs) enum CompressionIndexFormat {
    Full,
    Compact(CompactPackFormat),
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

/// The on-disk entry for one logical cluster in a full compression index.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in erofs) struct RawFullIndexEntry {
    /// Bits 0-1 encode [`LclusterType`]; higher bits hold optional flags (e.g. hole, partial ref).
    entry_advise: u16,
    /// Byte offset of the extent's start within this logical cluster.
    /// Unused for [`LclusterType::Nonhead`] entries.
    cluster_offset: u16,
    /// Physical block address for a head entry, or the backward and forward
    /// distances in logical clusters for a [`LclusterType::Nonhead`] entry.
    union_value: [u8; 4],
}

impl RawFullIndexEntry {
    pub(in erofs) const fn entry_advise(&self) -> u16 {
        u16::from_le(self.entry_advise)
    }

    pub(in erofs) const fn cluster_offset(&self) -> u16 {
        u16::from_le(self.cluster_offset)
    }

    /// Returns the physical block address stored in a head entry.
    pub(in erofs) const fn block_addr(&self) -> u32 {
        u32::from_le_bytes(self.union_value)
    }

    /// Returns the backward and forward distances for a [`LclusterType::Nonhead`] entry.
    /// Both distances are measured in logical clusters.
    pub(in erofs) const fn deltas(&self) -> [u16; 2] {
        let [delta0_low, delta0_high, delta1_low, delta1_high] = self.union_value;
        [
            u16::from_le_bytes([delta0_low, delta0_high]),
            u16::from_le_bytes([delta1_low, delta1_high]),
        ]
    }
}

/// Entry packing used by a compact logical-cluster index.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in erofs) enum CompactPackFormat {
    FourByteOnly,
    CompactedTwoByte,
}

/// On-disk compact-index layout used to locate each logical cluster's pack.
pub(in erofs) struct CompactIndexLayout {
    /// Absolute image byte offset at which the index table begins.
    start_offset: usize,
    /// Total number of logical-cluster entries in the table.
    lcluster_count: usize,
    /// Four-byte entries before the first aligned 32-byte compact pack.
    initial_4b_count: usize,
    /// Two-byte entries occupying complete 32-byte compact packs.
    compacted_2b_count: usize,
}

impl CompactIndexLayout {
    /// Computes the compact index layout for a file of the given size.
    ///
    /// `start_offset` is the absolute image offset of the index table.
    /// The pack format selects whether complete aligned packs use two-byte entries.
    pub(in erofs) fn new(
        start_offset: usize,
        file_size: usize,
        pack_format: CompactPackFormat,
    ) -> Self {
        let lcluster_count = file_size.div_ceil(LCLUSTER_SIZE);
        let initial_4b_size = start_offset.next_multiple_of(COMPACT_2B_PACK_SIZE) - start_offset;
        let initial_4b_count = (initial_4b_size / COMPACT_4B_ENTRY_SIZE).min(lcluster_count);

        let compacted_2b_count = if pack_format == CompactPackFormat::CompactedTwoByte {
            let remaining_count = lcluster_count - initial_4b_count;
            remaining_count / COMPACT_2B_ENTRIES_PER_PACK * COMPACT_2B_ENTRIES_PER_PACK
        } else {
            0
        };

        Self {
            start_offset,
            lcluster_count,
            initial_4b_count,
            compacted_2b_count,
        }
    }

    /// Returns the absolute image byte offset immediately after the last pack.
    pub(in erofs) fn end_offset(&self) -> usize {
        if self.lcluster_count == 0 {
            return self.start_offset;
        }
        let (pack_offset, _, pack) = self.locate(self.lcluster_count - 1);
        pack_offset + pack.len()
    }

    /// Locates the encoded pack, slot index, and raw pack buffer for a logical cluster.
    pub(in erofs) fn locate(&self, lcluster_idx: usize) -> (usize, usize, RawCompactPack) {
        let final_4b_start_idx = self.initial_4b_count + self.compacted_2b_count;

        let (rel_offset, is_2b_entry) = if lcluster_idx < self.initial_4b_count {
            (lcluster_idx * COMPACT_4B_ENTRY_SIZE, false)
        } else if lcluster_idx < final_4b_start_idx {
            let offset = self.initial_4b_count * COMPACT_4B_ENTRY_SIZE
                + (lcluster_idx - self.initial_4b_count) * COMPACT_2B_ENTRY_SIZE;
            (offset, true)
        } else {
            let offset = self.initial_4b_count * COMPACT_4B_ENTRY_SIZE
                + self.compacted_2b_count * COMPACT_2B_ENTRY_SIZE
                + (lcluster_idx - final_4b_start_idx) * COMPACT_4B_ENTRY_SIZE;
            (offset, false)
        };

        let (entry_size, pack) = if is_2b_entry {
            (
                COMPACT_2B_ENTRY_SIZE,
                RawCompactPack::TwoByte([0; COMPACT_2B_PACK_SIZE]),
            )
        } else {
            (
                COMPACT_4B_ENTRY_SIZE,
                RawCompactPack::FourByte([0; COMPACT_4B_PACK_SIZE]),
            )
        };
        let abs_offset = self.start_offset + rel_offset;
        let pack_offset = abs_offset / pack.len() * pack.len();
        let slot_idx = (abs_offset - pack_offset) / entry_size;
        (pack_offset, slot_idx, pack)
    }
}

/// The on-disk bytes of one compact compression-index pack.
pub(in erofs) enum RawCompactPack {
    /// Two 16-bit slots followed by a 4-byte shared block base.
    FourByte([u8; COMPACT_4B_PACK_SIZE]),
    /// Sixteen 14-bit slots followed by a 4-byte shared block base.
    TwoByte([u8; COMPACT_2B_PACK_SIZE]),
}

impl RawCompactPack {
    /// Returns the pack's raw byte slice for reading from the image.
    pub(in erofs) fn as_mut_bytes(&mut self) -> &mut [u8] {
        match self {
            Self::FourByte(bytes) => bytes,
            Self::TwoByte(bytes) => bytes,
        }
    }

    /// Returns the backward and forward distances for a compact [`LclusterType::Nonhead`] entry.
    ///
    /// Each such slot stores only one distance.
    /// Non-final slots store the backward distance to this extent's HEAD.
    /// The final slot stores the forward distance to the next extent's HEAD.
    pub(in erofs) fn nonhead_deltas(&self, slot_idx: usize, value: usize) -> (usize, usize) {
        let slot_count = self.slot_count();
        let last_slot_idx = slot_count - 1;
        if slot_idx == last_slot_idx {
            // Derive backward distance from the predecessor slot.
            let backward_delta = match self.entry(slot_idx - 1) {
                (LclusterType::Nonhead, prev_value) => prev_value + 1,
                _ => 1,
            };
            return (backward_delta, value);
        }

        // If the final slot is also `LclusterType::Nonhead`, its forward distance
        // reaches the next HEAD in a later pack.
        let mut forward_delta = 1;
        for next_slot_idx in slot_idx + 1..slot_count {
            let (next_kind, next_value) = self.entry(next_slot_idx);
            if next_kind != LclusterType::Nonhead {
                break;
            }
            forward_delta += if next_slot_idx == last_slot_idx {
                next_value
            } else {
                1
            };
        }
        (value, forward_delta)
    }

    /// Resolves a HEAD slot's physical block address from the shared base and preceding HEADs.
    pub(in erofs) fn head_block_addr(&self, slot_idx: usize) -> usize {
        // The base is the block before the first HEAD; each preceding HEAD adds one block.
        let mut blocks_from_base = 1;
        for prev_slot_idx in 0..slot_idx {
            let (kind, _) = self.entry(prev_slot_idx);
            if kind != LclusterType::Nonhead {
                blocks_from_base += 1;
            }
        }
        let bytes = match self {
            Self::FourByte(bytes) => &bytes[..],
            Self::TwoByte(bytes) => &bytes[..],
        };
        let block_base =
            u32::from_le_bytes(bytes[bytes.len() - size_of::<u32>()..].try_into().unwrap());
        block_base as usize + blocks_from_base
    }

    /// Decodes `(kind, payload)` for one slot in this pack.
    ///
    /// For [`LclusterType::Nonhead`], `payload` is a distance in logical clusters.
    /// For a head entry, it is the byte offset within the logical cluster.
    pub(in erofs) fn entry(&self, slot_idx: usize) -> (LclusterType, usize) {
        const FOUR_BYTE_ENTRY_BITS: usize = 16;
        const TWO_BYTE_ENTRY_BITS: usize = 14;
        const TYPE_SHIFT: u32 = 12;
        const PAYLOAD_MASK: u32 = 0x0fff;

        let (bytes, entry_bits) = match self {
            Self::FourByte(bytes) => (&bytes[..], FOUR_BYTE_ENTRY_BITS),
            Self::TwoByte(bytes) => (&bytes[..], TWO_BYTE_ENTRY_BITS),
        };
        let bit_offset = entry_bits * slot_idx;
        let byte_offset = bit_offset / u8::BITS as usize;
        // The trailing four-byte `block_base` keeps the four-byte read within
        // the pack even for the last slot.
        let raw_slot = u32::from_le_bytes(
            bytes[byte_offset..byte_offset + size_of::<u32>()]
                .try_into()
                .unwrap(),
        ) >> (bit_offset % u8::BITS as usize);
        let kind = LclusterType::from_bits((raw_slot >> TYPE_SHIFT) as u16);
        (kind, (raw_slot & PAYLOAD_MASK) as usize)
    }

    /// Returns the encoded byte length of this pack.
    const fn len(&self) -> usize {
        match self {
            Self::FourByte(_) => COMPACT_4B_PACK_SIZE,
            Self::TwoByte(_) => COMPACT_2B_PACK_SIZE,
        }
    }

    /// Returns the number of logical-cluster slots in this pack.
    const fn slot_count(&self) -> usize {
        match self {
            Self::FourByte(_) => COMPACT_4B_ENTRIES_PER_PACK,
            Self::TwoByte(_) => COMPACT_2B_ENTRIES_PER_PACK,
        }
    }
}

const_assert!(size_of::<RawCompressionMapHeader>() == 8);
const_assert!(offset_of!(RawCompressionMapHeader, reserved) == 0);
const_assert!(offset_of!(RawCompressionMapHeader, inline_size) == 2);
const_assert!(offset_of!(RawCompressionMapHeader, header_advise) == 4);
const_assert!(offset_of!(RawCompressionMapHeader, algorithm_type) == 6);
const_assert!(offset_of!(RawCompressionMapHeader, cluster_bits) == 7);

const_assert!(size_of::<RawFullIndexEntry>() == 8);
const_assert!(offset_of!(RawFullIndexEntry, entry_advise) == 0);
const_assert!(offset_of!(RawFullIndexEntry, cluster_offset) == 2);
const_assert!(offset_of!(RawFullIndexEntry, union_value) == 4);
