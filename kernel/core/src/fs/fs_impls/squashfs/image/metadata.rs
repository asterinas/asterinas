// SPDX-License-Identifier: MPL-2.0

//! The metadata stream: its cache of decompressed blocks and the reads across them.
//!
//! # The block cache
//!
//! A metadata block is a 2-byte length word plus a payload that decompresses to at most
//! [`METADATA_BLOCK_SIZE`] bytes, addressed by the image position it starts at.
//! The image is read-only, so a decoded block never changes; the cache holds at most eight
//! of them once a burst of concurrent fills has been trimmed back.
//!
//! [`MetadataCache`] wraps [`SingleFlightClockCache`], sharing its single-flight fill
//! coordination, failure retry, and CLOCK reclamation semantics.
//!
//! # The reader
//!
//! A reader starts at one [`MetadataRef`] and keeps the ref it advanced to; a block that
//! runs out continues at the next stored block, with no padding in between.
//! Only this file fetches a block from the cache, so every table reads one through
//! [`MetadataReader`].

#![short_vis_path::add(squashfs)]

use alloc::{sync::Arc, vec::Vec};

use super::{
    super::format::{
        DirectReadRecord,
        block::{METADATA_BLOCK_SIZE, MetadataBlockHeader},
        metadata_ref::MetadataRef,
        superblock::ImageOffset,
    },
    Image, ReadContext,
    clock_cache::SingleFlightClockCache,
    decompress::Decompressor,
};
use crate::prelude::*;

/// The mount's bounded cache of decompressed metadata blocks.
pub(in squashfs) struct MetadataCache {
    cache: SingleFlightClockCache<ImageOffset, MetadataBlock>,
}

impl MetadataCache {
    /// The cache's bound, counted in entries rather than bytes.
    ///
    /// Eight entries of at most [`METADATA_BLOCK_SIZE`] bytes each hold at most 64 KiB, and an
    /// entry is always one whole metadata block.
    const CACHED_BLOCK_LIMIT: usize = 8;

    /// The maximum decoded metadata bytes held across the cache's blocks.
    pub(in squashfs) const CAPACITY_BYTES: usize = Self::CACHED_BLOCK_LIMIT * METADATA_BLOCK_SIZE;

    pub(in squashfs) fn new() -> Self {
        Self {
            cache: SingleFlightClockCache::new(Self::CACHED_BLOCK_LIMIT),
        }
    }

    /// Returns the block at `block_position`, sharing one fill with concurrent callers of the key.
    fn fetch(
        &self,
        image: &Image,
        block_position: ImageOffset,
        decompressor: &Decompressor,
    ) -> Result<Arc<MetadataBlock>> {
        self.cache.get_or_fill(block_position, || {
            MetadataBlock::load(image, block_position, decompressor)
        })
    }
}

/// A reader over a metadata stream: it starts at one ref and keeps the ref it advanced to.
pub(in squashfs) struct MetadataReader<'a> {
    context: ReadContext<'a>,
    position: MetadataRef,
}

impl<'a> MetadataReader<'a> {
    pub(in squashfs) fn new(context: ReadContext<'a>, position: MetadataRef) -> Self {
        Self { context, position }
    }

    pub(super) fn position(&self) -> MetadataRef {
        self.position
    }

    pub(super) fn read_exact(&mut self, out: &mut [u8]) -> Result<()> {
        let mut written = 0;
        self.advance(out.len(), |chunk| {
            out[written..written + chunk.len()].copy_from_slice(chunk);
            written += chunk.len();
        })
    }

    /// Reads a directly readable wire record from the metadata stream and advances the reader.
    ///
    /// The `DirectReadRecord` bound admits only little-endian records with no extra format
    /// invariants; validated records such as `SuperBlock`, `FragmentEntry`, and
    /// `XattrIdTableHeader` must still go through their `decode` constructors.
    pub(super) fn read_val<T: DirectReadRecord>(&mut self) -> Result<T> {
        let mut val = T::new_zeroed();
        self.read_exact(val.as_mut_bytes())?;
        Ok(val)
    }

    /// Skips `len` bytes across metadata blocks without copying their payloads.
    pub(super) fn skip(&mut self, len: usize) -> Result<()> {
        self.advance(len, |_| {})
    }

    /// Reads a span that lies inside one metadata block.
    ///
    /// A span that starts at or past the decoded bytes, or runs past their end, is `EIO`.
    pub(super) fn read_at(
        context: ReadContext<'_>,
        reference: MetadataRef,
        out: &mut [u8],
    ) -> Result<()> {
        let block = context.metadata_cache().fetch(
            context.image(),
            reference.block_position(),
            context.decompressor(),
        )?;
        let offset = reference.in_block_offset();
        let decoded = block.decoded_bytes();
        if offset >= decoded.len() || out.len() > decoded.len() - offset {
            return Err(errno!(EIO, "the metadata span is past its block"));
        }

        out.copy_from_slice(&decoded[offset..offset + out.len()]);
        Ok(())
    }

    /// Returns whether the bytes a reference names can be read.
    ///
    /// A fetch that fails is `false` rather than an error, since a directory index that
    /// points nowhere only declines to serve the seek.
    pub(super) fn contains(context: ReadContext<'_>, reference: MetadataRef) -> bool {
        context
            .metadata_cache()
            .fetch(
                context.image(),
                reference.block_position(),
                context.decompressor(),
            )
            .is_ok_and(|block| block.contains_offset(reference.in_block_offset()))
    }

    /// Advances the reader by `remaining` bytes, passing each block's slice to `on_chunk_fn`.
    fn advance(&mut self, mut remaining: usize, mut on_chunk_fn: impl FnMut(&[u8])) -> Result<()> {
        // A block that runs out continues at the next stored block; there is no padding.
        while remaining > 0 {
            let block = self.context.metadata_cache().fetch(
                self.context.image(),
                self.position.block_position(),
                self.context.decompressor(),
            )?;
            let offset = self.position.in_block_offset();
            if !block.contains_offset(offset) {
                return Err(errno!(EIO, "the metadata offset is past its block"));
            }

            let decoded = block.decoded_bytes();
            let take = (decoded.len() - offset).min(remaining);
            on_chunk_fn(&decoded[offset..offset + take]);
            remaining -= take;

            self.position = if offset + take == decoded.len() {
                MetadataRef::new(block.next_block_position(), 0)
                    .expect("a metadata block starts at offset zero")
            } else {
                MetadataRef::new(block.block_position(), offset + take)
                    .expect("an offset below the decoded length is below the metadata block size")
            };
        }

        Ok(())
    }
}

struct MetadataBlock {
    block_position: ImageOffset,
    decoded_bytes: Vec<u8>,
    /// The image position where the next metadata block starts.
    ///
    /// The stored length is not part of the decoded block, so this position cannot be
    /// recovered after decompression and is recorded instead.
    next_block_position: ImageOffset,
}

impl MetadataBlock {
    /// Reads and decodes the metadata block at `block_position`.
    ///
    /// The constructor receives neither the cache nor a read context,
    /// so a fill cannot reenter metadata reads or the VFS while it reads and decompresses.
    fn load(
        image: &Image,
        block_position: ImageOffset,
        decompressor: &Decompressor,
    ) -> Result<MetadataBlock> {
        let mut header_bytes = [0u8; MetadataBlockHeader::SIZE];
        image.read_exact_at(block_position, &mut header_bytes)?;
        let header = MetadataBlockHeader::decode(&header_bytes)
            .ok_or_else(|| errno!(EIO, "the metadata block header is invalid"))?;

        // The payload follows the 2-byte header with no padding in between.
        let payload_position = block_position + MetadataBlockHeader::SIZE as u64;
        let mut stored = vec![0u8; header.stored_len()];
        image.read_exact_at(payload_position, &mut stored)?;

        let decoded_bytes = if header.is_uncompressed() {
            stored
        } else {
            let mut decoded = vec![0u8; METADATA_BLOCK_SIZE];
            let len = decompressor.decompress(&stored, &mut decoded)?;
            decoded.truncate(len);
            decoded
        };

        // Both reads above succeeded, so this sum stays within the image's stored bytes.
        let next_block_position = payload_position + header.stored_len() as u64;

        Ok(MetadataBlock {
            block_position,
            decoded_bytes,
            next_block_position,
        })
    }

    fn block_position(&self) -> ImageOffset {
        self.block_position
    }

    fn decoded_bytes(&self) -> &[u8] {
        &self.decoded_bytes
    }

    fn contains_offset(&self, in_block_offset: usize) -> bool {
        in_block_offset < self.decoded_bytes.len()
    }

    /// Returns the image position where the next metadata block starts.
    fn next_block_position(&self) -> ImageOffset {
        self.next_block_position
    }
}
