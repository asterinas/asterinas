// SPDX-License-Identifier: MPL-2.0

//! The superblock every reader of a mount takes its numbers from.
//!
//! The superblock is the only record a mount reads before it trusts anything else:
//! magic, version, block size and its logarithm, the position and length of every
//! table, and the reference to the root inode, counted from the inode table.
//! [`SuperBlock`] is both that record and the geometry reading it produces, so a value
//! of the type is a record every later reader may rely on without re-checking.

#![short_vis_path::add(squashfs)]

use ostd::{const_assert, mm::PAGE_SIZE};
use zerocopy::byteorder::little_endian::{U16, U32, U64};

use super::{block::METADATA_BLOCK_SIZE, inode::InodeRef};
use crate::prelude::FromBytes;

/// An absolute byte position in the image.
pub(in squashfs) type ImageOffset = u64;

/// The table start an image records when it has no such table.
pub(in squashfs) const NO_TABLE_START: ImageOffset = ImageOffset::MAX;

/// The 96-byte superblock record of a Squashfs 4.0 image.
///
/// The fields are laid out in the order and at the widths of the format's
/// `struct squashfs_super_block`, so `size_of::<SuperBlock>()` is the record's
/// width and the type can be read straight out of the image bytes.
/// The `mkfs_time` word exists only to tile that layout and is not read; `flags` is read
/// only to recognize an LZ4 image's compression options.
///
/// # Invariants
///
/// A value returned by [`SuperBlock::decode`] has passed the magic, version, and
/// block-size checks, the table-order checks, and the check that the root inode's
/// offset does not exceed the metadata block size.
/// A value built by `Pod::from_bytes` has not; the type cannot tell the two apart, so
/// readers must only obtain one through `decode`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct SuperBlock {
    magic: U32,
    inodes: U32,
    mkfs_time: U32,
    block_size: U32,
    fragments: U32,
    compression: U16,
    block_log: U16,
    flags: U16,
    no_ids: U16,
    major: U16,
    minor: U16,
    root_inode: InodeRef,
    stored_bytes: U64,
    id_table_start: U64,
    xattr_id_table_start: U64,
    inode_table_start: U64,
    directory_table_start: U64,
    fragment_table_start: U64,
    lookup_table_start: U64,
}

const_assert!(size_of::<SuperBlock>() == 96);

impl SuperBlock {
    /// The magic word every Squashfs 4.0 image starts with.
    pub(in squashfs) const MAGIC: u32 = 0x7371_7368;

    /// The largest block log the format allows.
    const BLOCK_LOG_MAX: u16 = 20;

    /// The largest block size, one mebibyte.
    const BLOCK_SIZE_MAX: u32 = 1 << Self::BLOCK_LOG_MAX;

    /// The major version this driver reads.
    const VERSION_MAJOR: u16 = 4;

    /// The minor version this driver reads.
    const VERSION_MINOR: u16 = 0;

    /// The high bit a stored length must leave clear.
    const STORED_BYTES_HIGH_BIT: u64 = 1 << 63;

    /// Decodes the superblock from exactly `size_of::<Self>()` bytes.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        let record = Self::read_from_bytes(bytes).ok()?;
        if record.magic.get() != Self::MAGIC
            || record.major.get() != Self::VERSION_MAJOR
            || record.minor.get() != Self::VERSION_MINOR
        {
            return None;
        }

        if record.block_size.get() > Self::BLOCK_SIZE_MAX {
            return None;
        }
        // Bound the log before shifting: `1 << block_log` is evaluated below, and a log
        // the format does not allow must not reach that shift.
        if record.block_log.get() > Self::BLOCK_LOG_MAX {
            return None;
        }
        if record.block_size.get() != 1 << record.block_log.get() {
            return None;
        }
        if record.block_size.get() < PAGE_SIZE as u32 {
            return None;
        }

        if record.no_ids.get() == 0 {
            return None;
        }

        if record.stored_bytes.get() & Self::STORED_BYTES_HIGH_BIT != 0 {
            return None;
        }

        if usize::from(record.root_inode.in_block_offset()) > METADATA_BLOCK_SIZE {
            return None;
        }

        if record.inode_table_start.get() >= record.directory_table_start.get() {
            return None;
        }

        // Every later table starts after the directory data; the fragment table counts
        // only when the image states fragments.
        let mut next_table = record.stored_bytes.get();
        if record.fragments.get() != 0 {
            next_table = next_table.min(record.fragment_table_start.get());
        }
        next_table = next_table
            .min(record.lookup_table_start.get())
            .min(record.id_table_start.get())
            .min(record.xattr_id_table_start.get());
        if record.directory_table_start.get() > next_table {
            return None;
        }

        Some(record)
    }

    pub(in squashfs) fn inodes(&self) -> u32 {
        self.inodes.get()
    }

    pub(in squashfs) fn block_size(&self) -> usize {
        self.block_size.get() as usize
    }

    pub(in squashfs) fn stored_bytes(&self) -> u64 {
        self.stored_bytes.get()
    }

    pub(in squashfs) fn inode_table_start(&self) -> ImageOffset {
        self.inode_table_start.get()
    }

    pub(in squashfs) fn directory_table_start(&self) -> ImageOffset {
        self.directory_table_start.get()
    }

    pub(in squashfs) fn fragment_table_start(&self) -> ImageOffset {
        self.fragment_table_start.get()
    }

    pub(in squashfs) fn id_table_start(&self) -> ImageOffset {
        self.id_table_start.get()
    }

    pub(in squashfs) fn xattr_id_table_start(&self) -> ImageOffset {
        self.xattr_id_table_start.get()
    }

    pub(in squashfs) fn lookup_table_start(&self) -> ImageOffset {
        self.lookup_table_start.get()
    }

    pub(in squashfs) fn fragments(&self) -> u32 {
        self.fragments.get()
    }

    pub(in squashfs) fn no_ids(&self) -> u16 {
        self.no_ids.get()
    }

    pub(in squashfs) fn compression_id(&self) -> u16 {
        self.compression.get()
    }

    /// Returns the superblock flags word; bit 10 marks a compression-options block.
    pub(in squashfs) fn flags(&self) -> u16 {
        self.flags.get()
    }

    pub(in squashfs) fn root_inode(&self) -> InodeRef {
        self.root_inode
    }
}

#[cfg(ktest)]
mod tests {
    use core::mem::offset_of;

    use ostd::prelude::ktest;

    use super::*;

    // The offsets below are the format's own numbers, stated apart from the struct's
    // layout: the fixture writes them, and these prove the record reads them back there.
    const_assert!(offset_of!(SuperBlock, magic) == 0x00);
    const_assert!(offset_of!(SuperBlock, inodes) == 0x04);
    const_assert!(offset_of!(SuperBlock, mkfs_time) == 0x08);
    const_assert!(offset_of!(SuperBlock, block_size) == 0x0c);
    const_assert!(offset_of!(SuperBlock, fragments) == 0x10);
    const_assert!(offset_of!(SuperBlock, compression) == 0x14);
    const_assert!(offset_of!(SuperBlock, block_log) == 0x16);
    const_assert!(offset_of!(SuperBlock, flags) == 0x18);
    const_assert!(offset_of!(SuperBlock, no_ids) == 0x1a);
    const_assert!(offset_of!(SuperBlock, major) == 0x1c);
    const_assert!(offset_of!(SuperBlock, minor) == 0x1e);
    const_assert!(offset_of!(SuperBlock, root_inode) == 0x20);
    const_assert!(offset_of!(SuperBlock, stored_bytes) == 0x28);
    const_assert!(offset_of!(SuperBlock, id_table_start) == 0x30);
    const_assert!(offset_of!(SuperBlock, xattr_id_table_start) == 0x38);
    const_assert!(offset_of!(SuperBlock, inode_table_start) == 0x40);
    const_assert!(offset_of!(SuperBlock, directory_table_start) == 0x48);
    const_assert!(offset_of!(SuperBlock, fragment_table_start) == 0x50);
    const_assert!(offset_of!(SuperBlock, lookup_table_start) == 0x58);

    /// Builds a superblock image with a chosen value per field at the offsets asserted above.
    ///
    /// The values are distinct within each width, so swapping two fields of the
    /// same width changes what a getter returns even though `size_of` does not
    /// change.
    /// The values also satisfy every check `decode` makes: block size 8192 with log 13,
    /// non-zero id count, clear high bit, inode table before the directory table, and a
    /// directory table before every other table start.
    fn superblock_image() -> [u8; 96] {
        let mut bytes = [0u8; 96];
        bytes[0x00..0x04].copy_from_slice(&SuperBlock::MAGIC.to_le_bytes());
        // inodes
        bytes[0x04..0x08].copy_from_slice(&0x0000_00a1u32.to_le_bytes());
        // mkfs_time
        bytes[0x08..0x0c].copy_from_slice(&0x0000_00b2u32.to_le_bytes());
        // block_size 8192
        bytes[0x0c..0x10].copy_from_slice(&0x0000_2000u32.to_le_bytes());
        // fragments
        bytes[0x10..0x14].copy_from_slice(&0x0000_00f3u32.to_le_bytes());
        // compression
        bytes[0x14..0x16].copy_from_slice(&0x0003u16.to_le_bytes());
        // block_log
        bytes[0x16..0x18].copy_from_slice(&13u16.to_le_bytes());
        // flags
        bytes[0x18..0x1a].copy_from_slice(&0x0000u16.to_le_bytes());
        // no_ids
        bytes[0x1a..0x1c].copy_from_slice(&0x0000_00c9u16.to_le_bytes());
        bytes[0x1c..0x1e].copy_from_slice(&SuperBlock::VERSION_MAJOR.to_le_bytes());
        bytes[0x1e..0x20].copy_from_slice(&SuperBlock::VERSION_MINOR.to_le_bytes());
        // root_inode: table offset 0x1234, in-block offset 7.
        bytes[0x20..0x28].copy_from_slice(&0x0000_0000_1234_0007u64.to_le_bytes());
        // stored_bytes
        bytes[0x28..0x30].copy_from_slice(&0x7fff_ffff_ffff_ffffu64.to_le_bytes());
        // id_table_start
        bytes[0x30..0x38].copy_from_slice(&0x0000_0000_0000_0e00u64.to_le_bytes());
        // xattr_id_table_start
        bytes[0x38..0x40].copy_from_slice(&0x0000_0000_0000_0d00u64.to_le_bytes());
        // inode_table_start
        bytes[0x40..0x48].copy_from_slice(&0x0000_0000_0000_0100u64.to_le_bytes());
        // directory_table_start
        bytes[0x48..0x50].copy_from_slice(&0x0000_0000_0000_0200u64.to_le_bytes());
        // fragment_table_start
        bytes[0x50..0x58].copy_from_slice(&0x0000_0000_0000_0f00u64.to_le_bytes());
        // lookup_table_start
        bytes[0x58..0x60].copy_from_slice(&0x0000_0000_0000_0c00u64.to_le_bytes());
        bytes
    }

    #[ktest]
    fn superblock_reads_back_every_field_it_exposes() {
        let super_block =
            SuperBlock::decode(&superblock_image()).expect("the image is a valid superblock");

        assert_eq!(super_block.inodes(), 0x0000_00a1);
        assert_eq!(super_block.block_size(), 8192);
        assert_eq!(super_block.fragments(), 0x0000_00f3);
        assert_eq!(super_block.compression_id(), 3);
        assert_eq!(super_block.no_ids(), 0x0000_00c9);
        assert_eq!(super_block.root_inode().inode_table_offset(), 0x1234);
        assert_eq!(super_block.root_inode().in_block_offset(), 7);
        assert_eq!(super_block.stored_bytes(), 0x7fff_ffff_ffff_ffff);
        assert_eq!(super_block.inode_table_start(), 0x0100);
        assert_eq!(super_block.directory_table_start(), 0x0200);
        assert_eq!(super_block.fragment_table_start(), 0x0f00);
        assert_eq!(super_block.id_table_start(), 0x0e00);
        assert_eq!(super_block.xattr_id_table_start(), 0x0d00);
        assert_eq!(super_block.lookup_table_start(), 0x0c00);
        assert_eq!(size_of::<SuperBlock>(), 96);
    }
}
