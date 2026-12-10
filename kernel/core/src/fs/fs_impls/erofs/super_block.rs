// SPDX-License-Identifier: MPL-2.0

//! EROFS superblock loading, mount validation, and runtime state.
//!
//! The superblock is the filesystem-wide metadata record that describes an
//! EROFS image.
//! Its 128-byte core record starts at byte 1024 on the device.
//! Mounting reads the checksum coverage `[1024, 4096)`, validates the raw
//! record and checksum, and reads the supported compression configuration.
//!
//! # Types
//!
//! - [`RawSuperBlock`] in [`ondisk::super_block`](super::ondisk::super_block)
//!   describes the unvalidated on-disk core record.
//! - [`SuperBlock`] is the validated runtime representation used after mount.
//!
//! # Mount validation
//!
//! [`SuperBlock::load()`] checks the constraints currently supported by Asterinas:
//! - The image uses the version-one EROFS magic.
//! - Filesystem blocks are 4 KiB and directory blocks use the default size.
//! - Only understood incompatible features are present, and extension slots
//!   stay within the first 4 KiB block.
//! - The superblock checksum is valid when the image declares one.
//! - Explicit compression configurations select LZ4 and limit each pcluster's
//!   on-disk input to one 4 KiB filesystem block.
//!   The decoded contents can span multiple file-cache pages.
//!
//! Loading a compressed inode also requires leading-zero-padded input.
//! This requirement applies to legacy images without an explicit compression configuration too.
//!
//! # Runtime state
//!
//! [`SuperBlock`] retains the validated fields used for inode parsing,
//! metadata and xattr locations, VFS statistics, compact-inode timestamps,
//! and feature queries.
//! The block and inode counts are used for filesystem statistics.
//! Mount validation accepts zero for both counts.

use aster_block::BlockDevice;
use ostd::mm::VmIo;

use super::ondisk::{
    checksum,
    super_block::{self as raw_super_block, FeatureCompatSet, FeatureInCompatSet, RawSuperBlock},
};
use crate::prelude::{Error, Pod, Result, errno};

/// Validated, Rust-typed in-memory representation of the EROFS superblock.
#[derive(Debug)]
pub(super) struct SuperBlock {
    /// NID of the root directory inode.
    root_nid: u16,
    /// Base block address used to locate inode metadata by NID.
    metadata_blkaddr: u32,
    /// Base block address used to locate shared xattrs by ID.
    xattr_blkaddr: u32,
    /// Filesystem block size in bytes.
    block_size_bytes: usize,
    /// Block count reported by the image for filesystem statistics.
    blocks_count: u32,
    /// Inode count reported by the image for filesystem statistics.
    inodes_count: u64,
    /// Seconds component of the timestamp shared by compact inodes.
    epoch_seconds: u64,
    /// Nanosecond component of the timestamp shared by compact inodes.
    fixed_nsec: u32,
    /// Compatible features declared by the image.
    feature_compat: FeatureCompatSet,
    /// Incompatible features declared by the image and supported by this reader.
    feature_incompat: FeatureInCompatSet,
}

impl SuperBlock {
    /// Reads and validates the superblock during mounting.
    pub(super) fn load(device: &dyn BlockDevice) -> Result<Self> {
        let mut coverage = [0; raw_super_block::SUPER_BLOCK_CHECKSUM_COVERAGE_SIZE_BYTES];
        device.read_bytes(raw_super_block::SUPER_BLOCK_OFFSET_BYTES, &mut coverage)?;

        let raw =
            RawSuperBlock::from_bytes(&coverage[..raw_super_block::SUPER_BLOCK_BASE_SIZE_BYTES]);
        let super_block = Self::try_from(&raw)?;
        checksum::verify_superblock_checksum(&coverage, &raw)?;
        let device_capacity_bytes = device
            .metadata()
            .nr_sectors
            .checked_mul(aster_block::SECTOR_SIZE)
            .ok_or_else(|| errno!(EOVERFLOW, "erofs block device capacity overflows bytes"))?;
        raw.validate_compression_config(device, &coverage, device_capacity_bytes)?;
        Ok(super_block)
    }

    /// Returns the filesystem root NID.
    pub(super) const fn root_nid(&self) -> u16 {
        self.root_nid
    }

    /// Returns the base block address used to locate inode metadata by NID.
    pub(super) const fn metadata_blkaddr(&self) -> u32 {
        self.metadata_blkaddr
    }

    /// Returns the base block address used to locate shared xattrs by ID.
    pub(super) const fn xattr_blkaddr(&self) -> u32 {
        self.xattr_blkaddr
    }

    /// Returns whether compressed data uses leading zero padding.
    pub(super) const fn has_zero_padding(&self) -> bool {
        self.feature_incompat
            .contains(FeatureInCompatSet::ZERO_PADDING)
    }

    /// Returns whether the image uses shared metabox xattrs.
    pub(super) const fn has_metabox_xattrs(&self) -> bool {
        self.feature_compat.contains(FeatureCompatSet::METABOX)
    }

    /// Returns the filesystem block size in bytes.
    pub(super) const fn block_size_bytes(&self) -> usize {
        self.block_size_bytes
    }

    /// Returns the block count reported by the image.
    pub(super) const fn blocks_count(&self) -> u32 {
        self.blocks_count
    }

    /// Returns the inode count reported by the image.
    pub(super) const fn inodes_count(&self) -> u64 {
        self.inodes_count
    }

    /// Returns the seconds used for compact-inode timestamps.
    pub(super) const fn epoch_seconds(&self) -> u64 {
        self.epoch_seconds
    }

    /// Returns the nanoseconds used for compact-inode timestamps.
    pub(super) const fn fixed_nsec(&self) -> u32 {
        self.fixed_nsec
    }
}

impl TryFrom<&RawSuperBlock> for SuperBlock {
    type Error = Error;

    fn try_from(raw: &RawSuperBlock) -> Result<Self> {
        let magic = u32::from_le(raw.magic);
        if magic != raw_super_block::EROFS_SUPER_MAGIC_V1 {
            return Err(errno!(EINVAL, "erofs superblock magic is invalid"));
        }

        // The current metadata and data paths use 4 KiB filesystem blocks.
        let block_size_bits = raw.blkszbits;
        if block_size_bits != raw_super_block::SUPPORTED_BLOCK_SIZE_BITS {
            return Err(errno!(
                EOPNOTSUPP,
                "erofs filesystem block size is not supported",
            ));
        }

        let feature_incompat = raw.feature_incompat();
        let unsupported_features =
            feature_incompat.bits() & !raw_super_block::SUPPORTED_INCOMPAT_FEATURES.bits();
        if unsupported_features != 0 {
            ostd::error!(
                "erofs superblock has unsupported incompatible features {:#010x}",
                unsupported_features,
            );
            return Err(errno!(EOPNOTSUPP));
        }

        // The current directory reader supports the default block size only.
        if raw.dirblkbits != 0 {
            return Err(errno!(
                EOPNOTSUPP,
                "erofs directory block size is not supported",
            ));
        }

        // The core superblock and its extension slots must fit in the first filesystem block.
        let superblock_size_bytes = raw.superblock_size_bytes();
        if raw_super_block::SUPER_BLOCK_OFFSET_BYTES + superblock_size_bytes
            > raw_super_block::SUPPORTED_BLOCK_SIZE_BYTES
        {
            ostd::error!(
                "erofs superblock extension slot count {} exceeds its block",
                raw.sb_extslots,
            );
            return Err(errno!(EUCLEAN));
        }

        let block_size_bytes = 1usize << raw.blkszbits;
        let feature_compat = raw.feature_compat();
        Ok(Self {
            root_nid: u16::from_le(raw.rootnid_2b),
            metadata_blkaddr: u32::from_le(raw.meta_blkaddr),
            xattr_blkaddr: u32::from_le(raw.xattr_blkaddr),
            block_size_bytes,
            blocks_count: u32::from_le(raw.blocks),
            inodes_count: u64::from_le(raw.inos),
            epoch_seconds: u64::from_le(raw.epoch),
            fixed_nsec: u32::from_le(raw.fixed_nsec),
            feature_compat,
            feature_incompat,
        })
    }
}
