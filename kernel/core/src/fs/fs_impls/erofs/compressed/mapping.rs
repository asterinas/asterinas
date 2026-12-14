// SPDX-License-Identifier: MPL-2.0

//! Mapping compressed file offsets to data extents and holes.
//!
//! [`CompressedExtent::map()`] decodes an inode's full or compact
//! logical-cluster index (see [`compression`]). A [`PclusterMapping`] describes
//! a data extent's file range, block or inline input, shared [`PclusterKey`],
//! and [`ProcessingKind`]. A hole has only a logical file range.
//!
//! Reference: <https://erofs.docs.kernel.org/en/latest/ondisk/compression.html>

#![short_vis_path::add(erofs)]

use core::ops::Range;

use super::super::{
    decompressor::Algorithm,
    inode::desc::{CompressedLayout, InodeDesc},
    meta::MetadataCache,
    ondisk::{
        compression::{
            self, CompactIndexLayout, CompactPackFormat, CompressionIndexFormat, LclusterType,
            RawFullIndexEntry,
        },
        super_block,
    },
};
use crate::prelude::{Error, Result, errno};

const BLOCK_SIZE: usize = super_block::SUPPORTED_BLOCK_SIZE;
// LZ4 decoding needs a buffer large enough for the entire extent.
/// Maximum output size per pcluster supported by this reader.
const MAX_PCLUSTER_OUTPUT_SIZE: usize = 12 * 1024 * 1024;

/// A logical extent in a compressed file, bounded by the next head or EOF.
#[derive(Debug)]
pub(in erofs) enum CompressedExtent {
    Mapped(PclusterMapping),
    Hole(Range<usize>),
}

impl CompressedExtent {
    /// Finds the data extent or hole covering `file_offset`.
    pub(in erofs) fn map(
        desc: &InodeDesc,
        cache: &MetadataCache,
        file_offset: usize,
    ) -> Result<Self> {
        let layout = desc.compressed_layout().ok_or_else(|| errno!(EINVAL))?;
        let file_size = desc.size();
        if file_offset >= file_size {
            return Err(errno!(EINVAL));
        }

        // The deltas in `LclusterEntry::Nonhead` lead to the surrounding extent heads.
        let (head_lcluster_idx, head_entry) =
            find_extent_head(cache, layout, file_size, file_offset)?;
        let extent_end = find_extent_end(cache, layout, file_size, head_lcluster_idx)?;
        if extent_end > file_size || file_offset >= extent_end {
            return Err(corrupt_index());
        }
        let extent_offset =
            head_lcluster_idx * compression::LCLUSTER_SIZE + head_entry.cluster_offset;

        // An inline tail takes precedence over the head's block mapping.
        let inline_size = layout.inline_size();
        let is_inline_input = inline_size != 0 && extent_end == file_size;
        let (input_offset, input_len) = if is_inline_input {
            let input_offset = inline_input_offset(layout, file_size);
            if inline_size > BLOCK_SIZE - input_offset % BLOCK_SIZE {
                return Err(corrupt_index());
            }
            (input_offset, inline_size)
        } else if let Some(block_addr) = head_entry.block_addr {
            (block_addr * BLOCK_SIZE, compression::PCLUSTER_SIZE)
        } else {
            return Ok(Self::Hole(extent_offset..extent_end));
        };

        let extent_len = extent_end - extent_offset;
        if extent_len > MAX_PCLUSTER_OUTPUT_SIZE {
            return Err(errno!(EOPNOTSUPP, "erofs pcluster output exceeds 12 MiB"));
        }
        let kind = ProcessingKind::from_head(
            head_entry.kind,
            layout.algorithm_types(),
            extent_len,
            input_len,
        )?;
        Ok(Self::Mapped(PclusterMapping {
            extent_offset,
            extent_len,
            input_offset,
            input_len,
            is_inline_input,
            kind,
        }))
    }

    pub(in erofs) fn file_range(&self) -> Range<usize> {
        match self {
            Self::Mapped(mapping) => mapping.file_range(),
            Self::Hole(range) => range.clone(),
        }
    }
}

/// A file extent and the image bytes used to produce its contents.
#[derive(Clone, Copy, Debug)]
pub(in erofs) struct PclusterMapping {
    /// Logical byte offset in the file where this extent starts.
    extent_offset: usize,
    /// Decoded length of this extent in bytes, clipped at EOF.
    extent_len: usize,
    /// Absolute byte offset in the filesystem image.
    input_offset: usize,
    /// Size of the on-disk data, including any LZ4 padding.
    input_len: usize,
    /// Whether the input follows the inode's index table in metadata.
    is_inline_input: bool,
    /// How this extent's input is copied or decoded into file data.
    kind: ProcessingKind,
}

impl PclusterMapping {
    pub(in erofs) fn file_range(&self) -> Range<usize> {
        self.extent_offset..self.extent_offset + self.extent_len
    }

    pub(super) const fn extent_len(&self) -> usize {
        self.extent_len
    }

    pub(super) const fn input_offset(&self) -> usize {
        self.input_offset
    }

    pub(super) const fn input_len(&self) -> usize {
        self.input_len
    }

    pub(super) const fn is_inline_input(&self) -> bool {
        self.is_inline_input
    }

    pub(super) const fn kind(&self) -> ProcessingKind {
        self.kind
    }

    pub(super) fn key(&self) -> PclusterKey {
        if self.is_inline_input {
            PclusterKey::Inline(self.input_offset as u64)
        } else {
            PclusterKey::Block((self.input_offset / BLOCK_SIZE) as u64)
        }
    }
}

/// An identifier for a pcluster's block-backed or inline input.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum PclusterKey {
    /// The physical block number in the EROFS device.
    Block(u64),
    /// The absolute byte offset of inline input within the device.
    Inline(u64),
}

/// The operation that produces file data from a pcluster's input.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ProcessingKind {
    /// Input decoded with the selected compression algorithm.
    Compressed(Algorithm),
    /// Uncompressed bytes described by compression indexes.
    Plain,
}

impl ProcessingKind {
    fn from_head(
        head_kind: LclusterType,
        algorithm_types: [u8; 2],
        output_len: usize,
        input_len: usize,
    ) -> Result<Self> {
        let algorithm_type = match head_kind {
            LclusterType::Plain => {
                if output_len > input_len {
                    return Err(corrupt_index());
                }
                return Ok(Self::Plain);
            }
            LclusterType::Head1 => algorithm_types[0],
            LclusterType::Head2 => algorithm_types[1],
            LclusterType::Nonhead => unreachable!(),
        };
        let algorithm = Algorithm::try_from(algorithm_type)
            .map_err(|_| errno!(EOPNOTSUPP, "erofs compression algorithm is not supported"))?;
        Ok(Self::Compressed(algorithm))
    }
}

/// A logical cluster index entry decoded from either on-disk format.
enum LclusterEntry {
    Head(HeadEntry),
    Nonhead(NonheadEntry),
}

/// A HEAD or PLAIN entry and the input location for its extent.
struct HeadEntry {
    // Literal data or the algorithm slot used to process the extent.
    kind: LclusterType,
    // Byte offset where the extent starts within its logical cluster.
    cluster_offset: usize,
    // A full-index hole has no backing block.
    block_addr: Option<usize>,
}

/// A NONHEAD entry and the distances to its surrounding extent heads.
struct NonheadEntry {
    backward_delta: usize,
    forward_delta: usize,
}

/// Finds the extent head containing `file_offset`.
///
/// An offset before a HEAD's cluster offset belongs to the preceding extent.
fn find_extent_head(
    cache: &MetadataCache,
    layout: &CompressedLayout,
    file_size: usize,
    file_offset: usize,
) -> Result<(usize, HeadEntry)> {
    let mut lcluster_idx = file_offset / compression::LCLUSTER_SIZE;
    let mut entry = read_index(cache, layout, file_size, lcluster_idx)?;
    // A HEAD has no backward delta. To find the preceding extent, step back
    // one logical cluster before following any NONHEAD entries.
    if let LclusterEntry::Head(head) = &entry
        && file_offset % compression::LCLUSTER_SIZE < head.cluster_offset
    {
        lcluster_idx = lcluster_idx.checked_sub(1).ok_or_else(corrupt_index)?;
        entry = read_index(cache, layout, file_size, lcluster_idx)?;
    }

    loop {
        match entry {
            LclusterEntry::Head(head) => return Ok((lcluster_idx, head)),
            LclusterEntry::Nonhead(nonhead) => {
                lcluster_idx = lcluster_idx
                    .checked_sub(nonhead.backward_delta)
                    .ok_or_else(corrupt_index)?;
                entry = read_index(cache, layout, file_size, lcluster_idx)?;
            }
        }
    }
}

/// Finds the extent's end at the next HEAD or EOF.
fn find_extent_end(
    cache: &MetadataCache,
    layout: &CompressedLayout,
    file_size: usize,
    head_lcluster_idx: usize,
) -> Result<usize> {
    let lcluster_count = file_size.div_ceil(compression::LCLUSTER_SIZE);
    let mut lcluster_idx = head_lcluster_idx + 1;
    while lcluster_idx < lcluster_count {
        match read_index(cache, layout, file_size, lcluster_idx)? {
            LclusterEntry::Head(head) => {
                return Ok(lcluster_idx * compression::LCLUSTER_SIZE + head.cluster_offset);
            }
            LclusterEntry::Nonhead(nonhead) => lcluster_idx += nonhead.forward_delta,
        }
    }
    Ok(file_size)
}

/// Returns the image byte offset immediately following the inode's index table.
fn inline_input_offset(layout: &CompressedLayout, file_size: usize) -> usize {
    match layout.index_format() {
        CompressionIndexFormat::Full => {
            let lcluster_count = file_size.div_ceil(compression::LCLUSTER_SIZE);
            layout.indexes_offset() + lcluster_count * size_of::<RawFullIndexEntry>()
        }
        CompressionIndexFormat::Compact(pack_format) => {
            CompactIndexLayout::new(layout.indexes_offset(), file_size, pack_format).end_offset()
        }
    }
}

/// Decodes a full or compact entry into a common logical-cluster index.
///
/// A HEAD supplies the extent's offset within its logical cluster
/// and its input block location.
/// A NONHEAD supplies backward and forward traversal distances.
fn read_index(
    cache: &MetadataCache,
    layout: &CompressedLayout,
    file_size: usize,
    lcluster_idx: usize,
) -> Result<LclusterEntry> {
    let entry = match layout.index_format() {
        CompressionIndexFormat::Full => {
            read_full_index(cache, layout.indexes_offset(), lcluster_idx)?
        }
        CompressionIndexFormat::Compact(pack_format) => read_compact_index(
            cache,
            layout.indexes_offset(),
            pack_format,
            file_size,
            lcluster_idx,
        )?,
    };
    match &entry {
        LclusterEntry::Nonhead(nonhead)
            if nonhead.backward_delta == 0 || nonhead.forward_delta == 0 =>
        {
            Err(corrupt_index())
        }
        LclusterEntry::Head(head) if head.cluster_offset >= compression::LCLUSTER_SIZE => {
            Err(corrupt_index())
        }
        _ => Ok(entry),
    }
}

/// Reads a full index entry and resolves its HEAD or NONHEAD fields.
fn read_full_index(
    cache: &MetadataCache,
    indexes_offset: usize,
    lcluster_idx: usize,
) -> Result<LclusterEntry> {
    let entry_offset = indexes_offset + lcluster_idx * size_of::<RawFullIndexEntry>();
    let raw_entry = cache.read_val::<RawFullIndexEntry>(entry_offset)?;
    let advise = raw_entry.entry_advise();
    if advise & compression::PARTIAL_DECODED_DATA_REF_FLAG != 0 {
        return Err(errno!(EOPNOTSUPP));
    }

    let kind = LclusterType::from_bits(advise);
    if kind == LclusterType::Nonhead {
        let [backward_delta, forward_delta] = raw_entry.deltas();
        Ok(LclusterEntry::Nonhead(NonheadEntry {
            backward_delta: backward_delta as usize,
            forward_delta: forward_delta as usize,
        }))
    } else {
        Ok(LclusterEntry::Head(HeadEntry {
            kind,
            cluster_offset: usize::from(raw_entry.cluster_offset()),
            block_addr: (advise & compression::FULL_INDEX_HOLE_FLAG == 0)
                .then(|| raw_entry.block_addr() as usize),
        }))
    }
}

/// Reads a compact index entry and resolves its HEAD or NONHEAD fields.
fn read_compact_index(
    cache: &MetadataCache,
    indexes_offset: usize,
    pack_format: CompactPackFormat,
    file_size: usize,
    lcluster_idx: usize,
) -> Result<LclusterEntry> {
    let (pack_offset, slot_idx, mut pack) =
        CompactIndexLayout::new(indexes_offset, file_size, pack_format).locate(lcluster_idx);
    // Read all slots and the shared block base at the end of the pack.
    cache.read_bytes(pack_offset, pack.as_mut_bytes())?;

    let (kind, value) = pack.entry(slot_idx);
    if kind == LclusterType::Nonhead {
        let (backward_delta, forward_delta) = pack.nonhead_deltas(slot_idx, value);
        Ok(LclusterEntry::Nonhead(NonheadEntry {
            backward_delta,
            forward_delta,
        }))
    } else {
        Ok(LclusterEntry::Head(HeadEntry {
            kind,
            cluster_offset: value,
            block_addr: Some(pack.head_block_addr(slot_idx)),
        }))
    }
}

#[track_caller]
fn corrupt_index() -> Error {
    errno!(EUCLEAN, "corrupt erofs compressed index or input range")
}
