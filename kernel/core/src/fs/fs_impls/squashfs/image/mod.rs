// SPDX-License-Identifier: MPL-2.0

//! Reading an image: its bytes, its metadata stream, and the records built on them.
//!
//! Everything that reads the image lives here; the layer holds no VFS state.
//!
//! This module is also where a mount starts.
//!
//! # Module map
//!
//! | Submodule | Responsibility |
//! |---|---|
//! | [`clock_cache`] | The bounded single-flight CLOCK cache shared inside `image` |
//! | [`data`] | The block lists, their cached blocks, and the index that shortens a walk |
//! | [`decompress`] | The mount's handle on decompression |
//! | [`metadata`] | The metadata stream, its block cache, and the reads across blocks |
//! | [`table`] | The five tables and the reader that walks each |

use aster_block::{BlockDevice, SECTOR_SIZE};
use ostd::mm::VmIo;

use super::format::superblock::{ImageOffset, SuperBlock};
use crate::prelude::*;

mod clock_cache;
mod data;
mod decompress;
mod metadata;
mod table;

pub(super) use self::{
    data::{
        block_list::{BlockListCursor, DataBlockDescriptor, DataBlockKind},
        data_cache::DataCache,
        meta_index::{BlockListStart, MetaIndex},
    },
    decompress::Decompressor,
    metadata::{MetadataCache, MetadataReader},
    table::{
        dir::{DOT_ENTRY_OFFSET, OWN_ENTRIES_OFFSET},
        fragment::FragmentTable,
        id::IdTable,
        inode_record::{DirBody, InodeBody, InodeRecord, SECTOR_SHIFT},
        xattr::{XattrGroupReader, XattrIdTable, XattrVisibility},
    },
};

/// An opened image: the device, plus the superblock whose stored length bounds every read.
///
/// A Squashfs image is a byte range of a block device, and its superblock names that
/// range's length.
/// Every later read is bounded by that number rather than by the device's size, because a
/// device may hold more than one image.
pub(super) struct Image {
    device: Arc<dyn BlockDevice>,
    super_block: SuperBlock,
}

impl Image {
    pub(super) fn open(device: Arc<dyn BlockDevice>) -> Result<Self> {
        // Read the record at position zero first; it states the bound every read obeys.
        let mut bytes = [0u8; size_of::<SuperBlock>()];
        device
            .read_bytes(0, &mut bytes)
            .map_err(|_| errno!(EIO, "the superblock could not be read"))?;

        let super_block = SuperBlock::decode(&bytes).ok_or_else(|| {
            errno!(
                EINVAL,
                "the image does not start with a Squashfs superblock"
            )
        })?;

        let capacity = device.metadata().nr_sectors.saturating_mul(SECTOR_SIZE);
        if super_block.stored_bytes() > capacity as u64 {
            return Err(errno!(
                EINVAL,
                "the image claims more bytes than the device holds"
            ));
        }

        Ok(Self {
            device,
            super_block,
        })
    }

    pub(super) fn super_block(&self) -> &SuperBlock {
        &self.super_block
    }

    fn read_exact_at(&self, position: ImageOffset, out: &mut [u8]) -> Result<()> {
        self.read_into(position, &mut VmWriter::from(out).to_fallible())
    }

    /// Reads `writer.avail()` bytes starting at `position` into `writer`.
    fn read_into(&self, position: ImageOffset, writer: &mut VmWriter<'_>) -> Result<()> {
        let offset = self.check_range(position, writer.avail())?;
        self.device
            .read(offset, writer)
            .map_err(|_| errno!(EIO, "the image could not be read"))?;

        Ok(())
    }

    /// Validates that `[position, position + len)` lies within the stored image bytes
    /// and returns `position` as a device byte offset.
    fn check_range(&self, position: ImageOffset, len: usize) -> Result<usize> {
        let end = position
            .checked_add(len as u64)
            .ok_or_else(|| errno!(EIO, "the image read overflows its position"))?;
        if end > self.super_block.stored_bytes() {
            return Err(errno!(EIO, "the image read runs past the stored bytes"));
        }

        Ok(usize::try_from(position).expect(
            "a position within stored_bytes fits usize because Image::open bounds it by device capacity",
        ))
    }
}

/// The mount's read path, borrowed for one call.
///
/// Bundling the opened image, metadata cache, decompressor, and data cache as one copyable
/// value keeps a reader's signature to the position it starts at and keeps the bundle out of
/// structures that outlive a call.
#[derive(Clone, Copy)]
pub(super) struct ReadContext<'a> {
    image: &'a Image,
    metadata_cache: &'a MetadataCache,
    decompressor: &'a Decompressor,
    data_cache: &'a DataCache,
}

impl<'a> ReadContext<'a> {
    /// Binds one mount's read path for the duration of a call.
    pub(super) fn new(
        image: &'a Image,
        metadata_cache: &'a MetadataCache,
        decompressor: &'a Decompressor,
        data_cache: &'a DataCache,
    ) -> Self {
        Self {
            image,
            metadata_cache,
            decompressor,
            data_cache,
        }
    }

    pub(super) fn image(&self) -> &'a Image {
        self.image
    }

    fn metadata_cache(&self) -> &'a MetadataCache {
        self.metadata_cache
    }

    fn decompressor(&self) -> &'a Decompressor {
        self.decompressor
    }

    fn data_cache(&self) -> &'a DataCache {
        self.data_cache
    }
}
