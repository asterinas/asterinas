// SPDX-License-Identifier: MPL-2.0

//! Mappings from file offsets to compressed extents and their on-disk data.
//!
//! [`map_extent()`] locates the HEAD of an extent and its logical end,
//! then returns its file range, block or inline input, and processing kind to the inode backend.
//! Full and compact indexes both decode into [`LclusterIndex`].
//!
//! The on-disk index layouts are documented in [`compression`].
//!
//! Reference: <https://github.com/torvalds/linux/blob/v6.12/fs/erofs/zmap.c>

#![short_vis_path::add(erofs)]

use core::ops::Range;

use ostd::mm::VmWriter;

use super::super::{
    inode::desc::{CompressedLayout, InodeDesc},
    meta::MetadataCache,
    ondisk::{
        compression::{
            self, CompactIndexGeometry, CompressionIndexFormat, LclusterType, RawFullIndexEntry,
        },
        super_block,
    },
};
use crate::prelude::{Error, Pod, Result, errno};

const LCLUSTER_SIZE_BYTES: usize = super_block::SUPPORTED_BLOCK_SIZE_BYTES;
const MAX_PCLUSTER_OUTPUT_BYTES: usize = 12 * 1024 * 1024;

/// A key in `PclusterManager`'s object table, identifying on-disk data in the image.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(in erofs) enum PclusterKey {
    /// The physical block number in the EROFS device.
    Block(u64),
    /// The absolute byte offset of inline input within the device.
    Inline(u64),
}

/// The operation that produces file data from a pcluster's input.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ProcessingKind {
    Lz4,
    /// Original bytes in a pcluster that uses compressed indexes, including when
    /// `mkfs.erofs` finds that compression would not save enough space.
    PlainShifted,
}

/// A file extent and the image bytes used to produce its contents.
#[derive(Clone, Debug)]
pub(in erofs) struct PclusterMapping {
    /// Logical byte range in the file, clipped at EOF.
    file_range_bytes: Range<usize>,
    /// Absolute byte offset in the filesystem image.
    input_start_bytes: usize,
    /// Size of the on-disk data, including any LZ4 padding.
    input_len_bytes: usize,
    /// Whether the input follows the inode's index table in metadata.
    is_inline_input: bool,
    kind: ProcessingKind,
}

/// A HEAD or PLAIN index and the input location for its extent.
struct HeadIndex {
    // Literal data or the algorithm slot used to process the extent.
    kind: LclusterType,
    // Byte offset where the extent starts within its logical cluster.
    offset_bytes: usize,
    // A full index stores the head's block number. A compact pack stores a shared base.
    block_base: u32,
    // Block distance from the compact pack's shared base to this head's input block.
    // Zero for a full index.
    blocks_from_base: u32,
    // Image offset after this full entry or compact pack. The last one borders inline input.
    next_pack_bytes: usize,
}

/// A NONHEAD index and the distances to its surrounding extent heads.
struct NonheadIndex {
    // Backward and forward distances in logical clusters.
    backward_lclusters: usize,
    forward_lclusters: usize,
    // Image offset after this full entry or compact pack. The last one borders inline input.
    next_pack_bytes: usize,
}

/// A logical cluster index decoded from either on-disk format.
enum LclusterIndex {
    Head(HeadIndex),
    Nonhead(NonheadIndex),
}

impl LclusterIndex {
    fn next_pack_bytes(&self) -> usize {
        match self {
            Self::Head(index) => index.next_pack_bytes,
            Self::Nonhead(index) => index.next_pack_bytes,
        }
    }
}

impl PclusterMapping {
    pub(in erofs) fn file_range_bytes(&self) -> Range<usize> {
        self.file_range_bytes.clone()
    }

    pub(super) const fn input_start_bytes(&self) -> usize {
        self.input_start_bytes
    }

    pub(super) const fn input_len_bytes(&self) -> usize {
        self.input_len_bytes
    }

    pub(super) const fn is_inline_input(&self) -> bool {
        self.is_inline_input
    }

    pub(super) const fn kind(&self) -> ProcessingKind {
        self.kind
    }

    pub(in erofs) fn key(&self) -> PclusterKey {
        if self.is_inline_input {
            PclusterKey::Inline(self.input_start_bytes as u64)
        } else {
            PclusterKey::Block(
                (self.input_start_bytes / super_block::SUPPORTED_BLOCK_SIZE_BYTES) as u64,
            )
        }
    }

    /// Checks whether two mappings with the same key can share pcluster processing.
    pub(super) fn is_compatible_with(&self, other: &Self) -> bool {
        self.input_len_bytes == other.input_len_bytes
            && self.file_range_bytes.len() == other.file_range_bytes.len()
            && self.kind == other.kind
    }
}

/// Maps a file offset to its complete extent and the compressed or plain
/// on-disk data used to produce it.
///
/// Resolves the containing HEAD and the next extent boundary, then returns the
/// input's image offset and length, whether it is block-backed or inline, and
/// its processing kind.
pub(in erofs) fn map_extent(
    inode: &InodeDesc,
    cache: &MetadataCache,
    cursor_bytes: usize,
) -> Result<PclusterMapping> {
    let layout = inode.compressed_layout().ok_or_else(|| errno!(EINVAL))?;
    let size_bytes = inode.size_bytes();
    if cursor_bytes >= size_bytes {
        return Err(errno!(EINVAL));
    }
    // Locate the extent's logical range and bound its decoded length.
    let (head_lcluster, head) = find_head(cache, layout, size_bytes, cursor_bytes)?;
    let start_bytes = head_lcluster * LCLUSTER_SIZE_BYTES + head.offset_bytes;
    let total_lclusters = size_bytes.div_ceil(LCLUSTER_SIZE_BYTES);
    let end_bytes = find_extent_end(cache, layout, size_bytes, head_lcluster, start_bytes)?;
    let file_range_bytes = start_bytes..end_bytes;
    if end_bytes > size_bytes || !file_range_bytes.contains(&cursor_bytes) {
        return Err(corrupt_index());
    }
    if file_range_bytes.len() > MAX_PCLUSTER_OUTPUT_BYTES {
        return Err(oversized_output());
    }

    // Check whether this is the tail compressed extent whose input bytes follow the index table.
    let inline_size_bytes = layout.inline_size_bytes();
    let is_inline_input = if inline_size_bytes != 0 {
        find_head(cache, layout, size_bytes, size_bytes - 1)?.0 == head_lcluster
    } else {
        false
    };
    let (input_start_bytes, input_len_bytes) = if is_inline_input {
        let last_index = read_index(cache, layout, size_bytes, total_lclusters - 1)?;
        (last_index.next_pack_bytes(), inline_size_bytes)
    } else {
        let block = head.block_base as usize + head.blocks_from_base as usize;
        let start = block * super_block::SUPPORTED_BLOCK_SIZE_BYTES;
        (start, super_block::SUPPORTED_BLOCK_SIZE_BYTES)
    };
    if is_inline_input
        && input_start_bytes % super_block::SUPPORTED_BLOCK_SIZE_BYTES + input_len_bytes
            > super_block::SUPPORTED_BLOCK_SIZE_BYTES
    {
        return Err(corrupt_index());
    }
    cache
        .backend()
        .check_image_range(input_start_bytes, input_len_bytes)?;
    let kind = processing_kind(
        head.kind,
        layout.algorithm_types(),
        file_range_bytes.len(),
        input_len_bytes,
    )?;
    Ok(PclusterMapping {
        file_range_bytes,
        input_start_bytes,
        input_len_bytes,
        is_inline_input,
        kind,
    })
}

/// Finds the HEAD containing `cursor_bytes` by following backward distances.
///
/// A cursor before a HEAD's offset within its logical cluster belongs to the
/// preceding extent.
fn find_head(
    cache: &MetadataCache,
    layout: &CompressedLayout,
    size_bytes: usize,
    cursor_bytes: usize,
) -> Result<(usize, HeadIndex)> {
    let initial_lcluster = cursor_bytes / LCLUSTER_SIZE_BYTES;
    let mut lcluster = initial_lcluster;
    let mut index = read_index(cache, layout, size_bytes, lcluster)?;
    if let LclusterIndex::Head(head) = &index
        && cursor_bytes % LCLUSTER_SIZE_BYTES < head.offset_bytes
    {
        lcluster = lcluster.checked_sub(1).ok_or_else(corrupt_index)?;
        index = read_index(cache, layout, size_bytes, lcluster)?;
    }
    while let LclusterIndex::Nonhead(nonhead) = &index {
        lcluster = lcluster
            .checked_sub(nonhead.backward_lclusters)
            .ok_or_else(corrupt_index)?;
        // The two boundary lclusters can contribute partial output.
        if initial_lcluster - lcluster > MAX_PCLUSTER_OUTPUT_BYTES / LCLUSTER_SIZE_BYTES {
            return Err(oversized_output());
        }
        index = read_index(cache, layout, size_bytes, lcluster)?;
    }
    let LclusterIndex::Head(head) = index else {
        unreachable!()
    };
    Ok((lcluster, head))
}

/// Finds the extent's end at the next HEAD or EOF using forward distances.
fn find_extent_end(
    cache: &MetadataCache,
    layout: &CompressedLayout,
    size_bytes: usize,
    head_lcluster: usize,
    start_bytes: usize,
) -> Result<usize> {
    let total_lclusters = size_bytes.div_ceil(LCLUSTER_SIZE_BYTES);
    let mut lcluster = head_lcluster + 1;
    while lcluster < total_lclusters {
        // Bound index reads by the supported extent length.
        if lcluster * LCLUSTER_SIZE_BYTES - start_bytes > MAX_PCLUSTER_OUTPUT_BYTES {
            return Err(oversized_output());
        }
        match read_index(cache, layout, size_bytes, lcluster)? {
            LclusterIndex::Head(head) => {
                return Ok(lcluster * LCLUSTER_SIZE_BYTES + head.offset_bytes);
            }
            LclusterIndex::Nonhead(nonhead) => lcluster += nonhead.forward_lclusters,
        }
    }
    Ok(size_bytes)
}

/// Decodes a full or compact entry into a common logical-cluster index.
///
/// A HEAD supplies the extent's offset within its logical cluster
/// and its input block location.
/// A NONHEAD supplies backward and forward traversal distances.
fn read_index(
    cache: &MetadataCache,
    layout: &CompressedLayout,
    size_bytes: usize,
    lcluster: usize,
) -> Result<LclusterIndex> {
    let index = match layout.index_format() {
        CompressionIndexFormat::Full => read_full_index(cache, layout, lcluster)?,
        CompressionIndexFormat::Compact => read_compact_index(cache, layout, size_bytes, lcluster)?,
    };
    match &index {
        LclusterIndex::Nonhead(nonhead)
            if nonhead.backward_lclusters == 0 || nonhead.forward_lclusters == 0 =>
        {
            Err(corrupt_index())
        }
        LclusterIndex::Head(head) if head.offset_bytes >= LCLUSTER_SIZE_BYTES => {
            Err(corrupt_index())
        }
        _ => Ok(index),
    }
}

/// Reads a full index entry and resolves its HEAD or NONHEAD fields.
fn read_full_index(
    cache: &MetadataCache,
    layout: &CompressedLayout,
    lcluster: usize,
) -> Result<LclusterIndex> {
    // Locate the entry in the inode's full-index table.
    const ENTRY_SIZE_BYTES: usize = size_of::<RawFullIndexEntry>();
    let entry_offset_bytes = lcluster
        .checked_mul(ENTRY_SIZE_BYTES)
        .and_then(|relative_offset_bytes| {
            layout
                .indexes_start_bytes()
                .checked_add(relative_offset_bytes)
        })
        .ok_or_else(corrupt_index)?;
    let mut bytes = [0; ENTRY_SIZE_BYTES];
    cache.read(
        entry_offset_bytes,
        &mut VmWriter::from(&mut bytes[..]).to_fallible(),
    )?;
    let raw = RawFullIndexEntry::from_bytes(&bytes);
    let advise = u16::from_le(raw.advise);
    // Using only part of the decoded output or returning zeros for holes is unsupported.
    if advise & compression::PARTIAL_DECODED_DATA_REF_FLAG != 0 {
        return Err(errno!(EOPNOTSUPP));
    }
    if advise & compression::FULL_INDEX_HOLE_FLAG != 0 {
        return Err(errno!(EOPNOTSUPP));
    }
    let kind = raw.lcluster_type();
    let [backward, forward] = raw.deltas();
    // A big-pcluster block count in delta[0] is not a backward distance and is
    // not supported.
    if kind == LclusterType::Nonhead
        && usize::from(backward) & compression::DELTA0_COMPRESSED_BLOCK_COUNT_FLAG != 0
    {
        return Err(corrupt_index());
    }
    // The last full-index entry is followed by any inline pcluster.
    let next_pack_bytes = entry_offset_bytes + ENTRY_SIZE_BYTES;
    if kind == LclusterType::Nonhead {
        Ok(LclusterIndex::Nonhead(NonheadIndex {
            backward_lclusters: backward as usize,
            forward_lclusters: forward as usize,
            next_pack_bytes,
        }))
    } else {
        Ok(LclusterIndex::Head(HeadIndex {
            kind,
            offset_bytes: usize::from(u16::from_le(raw.cluster_offset_bytes)),
            block_base: raw.block_address(),
            blocks_from_base: 0,
            next_pack_bytes,
        }))
    }
}

/// Reads a compact index entry and resolves its HEAD or NONHEAD fields.
///
/// Reads the pack containing `lcluster`, then combines the selected slot with
/// the pack's shared block base or neighboring slots to resolve its fields.
fn read_compact_index(
    cache: &MetadataCache,
    layout: &CompressedLayout,
    size_bytes: usize,
    lcluster: usize,
) -> Result<LclusterIndex> {
    // Locate the pack and slot containing this logical cluster.
    let geometry = CompactIndexGeometry::new(
        layout.indexes_start_bytes(),
        size_bytes,
        layout.compact_pack_format(),
    );
    let location = geometry.pack(lcluster);
    let pack_start_bytes = location.start_bytes();
    let pack_len_bytes = location.len_bytes();
    let slot_count = location.slot_count();
    let slot = location.slot();
    // Read all slots and the shared block base at the end of the pack.
    let entry_bits = (pack_len_bytes - size_of::<u32>()) * u8::BITS as usize / slot_count;
    let mut pack = [0; compression::COMPACT_2B_PACK_BYTES];
    cache.read(
        pack_start_bytes,
        &mut VmWriter::from(&mut pack[..pack_len_bytes]).to_fallible(),
    )?;

    let (kind, value) = compact_entry(&pack, entry_bits, slot);
    // The last compact pack is followed by any inline pcluster.
    let next_pack_bytes = pack_start_bytes + pack_len_bytes;
    if kind == LclusterType::Nonhead {
        // Derive the NONHEAD's backward and forward distances.
        let (backward_lclusters, forward_lclusters) =
            compact_nonhead_deltas(&pack, entry_bits, slot_count, slot, value)?;
        Ok(LclusterIndex::Nonhead(NonheadIndex {
            backward_lclusters,
            forward_lclusters,
            next_pack_bytes,
        }))
    } else {
        // HEAD resolves its input block from the shared base and preceding HEADs.
        let block_base = u32::from_le_bytes(
            pack[pack_len_bytes - size_of::<u32>()..pack_len_bytes]
                .try_into()
                .unwrap(),
        );
        Ok(LclusterIndex::Head(HeadIndex {
            kind,
            offset_bytes: value,
            block_base,
            blocks_from_base: compact_head_blocks_from_base(&pack, entry_bits, slot),
            next_pack_bytes,
        }))
    }
}

/// Derives a compact NONHEAD entry's backward and forward distances.
fn compact_nonhead_deltas(
    pack: &[u8; compression::COMPACT_2B_PACK_BYTES],
    entry_bits: usize,
    slot_count: usize,
    slot: usize,
    value: usize,
) -> Result<(usize, usize)> {
    // This layout uses backward distances rather than big-pcluster block counts.
    if value & compression::DELTA0_COMPRESSED_BLOCK_COUNT_FLAG != 0 {
        return Err(corrupt_index());
    }

    // The final slot stores forward distance; its predecessor supplies backward distance.
    let last_slot = slot_count - 1;
    let backward = if slot == last_slot {
        let (previous_kind, previous_value) = compact_entry(pack, entry_bits, slot - 1);
        if previous_kind == LclusterType::Nonhead {
            if previous_value & compression::DELTA0_COMPRESSED_BLOCK_COUNT_FLAG != 0 {
                return Err(corrupt_index());
            }
            previous_value + 1
        } else {
            1
        }
    } else {
        value
    };

    // Count following NONHEADs, then add the final slot's distance across packs.
    let forward = if slot == last_slot {
        value
    } else {
        let mut distance = 1;
        for following_slot in slot + 1..slot_count {
            let (following_kind, following_value) = compact_entry(pack, entry_bits, following_slot);
            if following_kind != LclusterType::Nonhead {
                break;
            }
            distance += if following_slot == last_slot {
                following_value
            } else {
                1
            };
        }
        distance
    };
    Ok((backward, forward))
}

/// Returns a HEAD's block distance from the compact pack's shared base.
fn compact_head_blocks_from_base(
    pack: &[u8; compression::COMPACT_2B_PACK_BYTES],
    entry_bits: usize,
    slot: usize,
) -> u32 {
    // The base is the block before the first HEAD; each preceding HEAD adds one block.
    let mut blocks_from_base = 1;
    for previous_slot in 0..slot {
        let (kind, _) = compact_entry(pack, entry_bits, previous_slot);
        if kind != LclusterType::Nonhead {
            blocks_from_base += 1;
        }
    }
    blocks_from_base
}

/// Decodes the cluster type and payload of a compact index slot.
///
/// Uses `entry_bits` to locate `slot`, then extracts the two-bit type and
/// twelve-bit payload.
/// The payload gives a HEAD's byte offset or a NONHEAD's
/// distance in logical clusters.
fn compact_entry(
    pack: &[u8; compression::COMPACT_2B_PACK_BYTES],
    entry_bits: usize,
    slot: usize,
) -> (LclusterType, usize) {
    let bit_offset = entry_bits * slot;
    let byte_offset = bit_offset / u8::BITS as usize;
    let word = u32::from_le_bytes(
        pack[byte_offset..byte_offset + size_of::<u32>()]
            .try_into()
            .unwrap(),
    ) >> (bit_offset % u8::BITS as usize);
    let kind = LclusterType::from_bits((word >> compression::COMPACT_ENTRY_TYPE_SHIFT) as u16);
    (
        kind,
        (word & compression::COMPACT_ENTRY_PAYLOAD_MASK) as usize,
    )
}

fn processing_kind(
    head_kind: LclusterType,
    algorithm_types: [u8; 2],
    output_len_bytes: usize,
    input_len_bytes: usize,
) -> Result<ProcessingKind> {
    let algorithm_type = match head_kind {
        LclusterType::Plain => {
            if output_len_bytes > input_len_bytes {
                return Err(corrupt_index());
            }
            return Ok(ProcessingKind::PlainShifted);
        }
        LclusterType::Head1 => algorithm_types[0],
        LclusterType::Head2 => algorithm_types[1],
        LclusterType::Nonhead => unreachable!(),
    };
    if algorithm_type != compression::COMPRESSION_ALGORITHM_LZ4_ID {
        return Err(errno!(
            EOPNOTSUPP,
            "erofs compression algorithm is not supported"
        ));
    }
    Ok(ProcessingKind::Lz4)
}

#[track_caller]
fn oversized_output() -> Error {
    errno!(EOPNOTSUPP, "erofs pcluster output exceeds 12 MiB")
}

#[track_caller]
fn corrupt_index() -> Error {
    errno!(EUCLEAN, "corrupt erofs compressed index or input range")
}
