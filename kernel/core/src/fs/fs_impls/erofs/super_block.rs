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
//! - Explicit compression configurations select supported LZ4 parameters with at
//!   most one block per physical cluster.
//! - Loading a compressed inode requires leading-zero-padded input, including for
//!   legacy images without an explicit compression configuration.
//!
//! # Runtime state
//!
//! [`SuperBlock`] retains the validated fields used for inode parsing,
//! metadata and xattr locations, VFS statistics, compact-inode timestamps,
//! and feature queries.

use aster_block::BlockDevice;
use ostd::mm::VmIo;

use super::ondisk::{
    checksum,
    super_block::{
        self as raw_super_block, FeatureCompatSet, FeatureInCompatSet, RawLz4Config, RawSuperBlock,
    },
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
    /// Total number of blocks.
    blocks_count: u32,
    /// Total number of inodes.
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
        validate_compression_config(device, &coverage, &raw, device_capacity_bytes)?;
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

    /// Returns the total number of blocks.
    pub(super) const fn blocks_count(&self) -> u32 {
        self.blocks_count
    }

    /// Returns the total number of inodes.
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

        // Incompatible extensions must be understood before interpreting their fields.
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

/// Loads and validates the compression configuration declared by the superblock.
fn validate_compression_config(
    device: &dyn BlockDevice,
    coverage: &[u8; raw_super_block::SUPER_BLOCK_CHECKSUM_COVERAGE_SIZE_BYTES],
    raw: &RawSuperBlock,
    device_capacity_bytes: usize,
) -> Result<()> {
    let features_incompat = raw.feature_incompat();
    let compression_union = u16::from_le(raw.compression_union);

    // No incompatible feature bits and a zero union select either no compression
    // or legacy LZ4 with the default maximum match distance. These formats have
    // no per-algorithm configuration records to read.
    //
    // Explicit configurations instead use `COMPR_CFGS`, an algorithm bitmap in the
    // union, and configuration records after the superblock; they are handled below.
    if features_incompat.is_empty() && compression_union == 0 {
        return Ok(());
    }

    // Zero padding inserts leading zero bytes before a compressed payload so the
    // decoder can locate its start. Compressed inodes without it are rejected
    // when they are loaded.
    if !features_incompat.contains(FeatureInCompatSet::ZERO_PADDING) {
        return Err(errno!(
            EOPNOTSUPP,
            "erofs compression without zero padding is not supported",
        ));
    }

    // Legacy LZ4 images have no per-algorithm configuration records.
    if !features_incompat.contains(FeatureInCompatSet::COMPR_CFGS) {
        return Ok(());
    }

    // Explicit compression configuration currently supports only LZ4.
    if compression_union != raw_super_block::COMPRESSION_ALGORITHM_LZ4_MASK {
        ostd::error!(
            "erofs compression algorithm mask {:#06x} is not supported",
            compression_union,
        );
        return Err(errno!(EOPNOTSUPP));
    }

    let lz4_config = read_lz4_config(device, coverage, raw, device_capacity_bytes)?;
    let max_pcluster_blocks = u16::from_le(lz4_config.max_pcluster_blocks);
    // Zero selects the one-block default; big pclusters are not supported.
    if max_pcluster_blocks > 1 {
        ostd::error!(
            "erofs maximum pcluster size {} blocks is not supported",
            max_pcluster_blocks,
        );
        return Err(errno!(EOPNOTSUPP));
    }
    Ok(())
}

/// Reads the variable-length LZ4 configuration following the superblock.
fn read_lz4_config(
    device: &dyn BlockDevice,
    coverage: &[u8; raw_super_block::SUPER_BLOCK_CHECKSUM_COVERAGE_SIZE_BYTES],
    raw: &RawSuperBlock,
    device_capacity_bytes: usize,
) -> Result<RawLz4Config> {
    let config_start_bytes =
        raw_super_block::SUPER_BLOCK_OFFSET_BYTES + raw.superblock_size_bytes();
    let config_end_bytes = config_start_bytes
        .checked_add(size_of::<u16>() + size_of::<RawLz4Config>())
        .ok_or_else(|| errno!(EUCLEAN, "erofs compression config range overflows"))?;
    if config_end_bytes > device_capacity_bytes {
        return Err(errno!(
            EUCLEAN,
            "erofs compression config exceeds the backing device"
        ));
    }

    // Read the length field of the configuration payload.
    let mut length_field = [0; size_of::<u16>()];
    read_compression_config_bytes(device, coverage, config_start_bytes, &mut length_field)?;

    // Parse the byte length of the configuration payload.
    let config_len_bytes = match u16::from_le_bytes(length_field) {
        0 => usize::from(u16::MAX) + 1,
        length => usize::from(length),
    };
    let mut config_bytes = [0; size_of::<RawLz4Config>()];
    if config_len_bytes < config_bytes.len() {
        ostd::error!(
            "erofs compression config length {} is shorter than {}",
            config_len_bytes,
            config_bytes.len(),
        );
        return Err(errno!(EUCLEAN));
    }

    let body_start_bytes = config_start_bytes + length_field.len();
    // Read the actual LZ4 configuration payload.
    read_compression_config_bytes(device, coverage, body_start_bytes, &mut config_bytes)?;
    Ok(RawLz4Config::from_bytes(&config_bytes))
}

/// Reads configuration bytes into `output`, copying bytes already present in
/// `coverage` and reading the remainder from `device`.
fn read_compression_config_bytes(
    device: &dyn BlockDevice,
    coverage: &[u8; raw_super_block::SUPER_BLOCK_CHECKSUM_COVERAGE_SIZE_BYTES],
    start_bytes: usize,
    output: &mut [u8],
) -> Result<()> {
    let cached_len = if start_bytes < raw_super_block::SUPPORTED_BLOCK_SIZE_BYTES {
        let cached = &coverage[start_bytes - raw_super_block::SUPER_BLOCK_OFFSET_BYTES..];
        let cached_len = cached.len().min(output.len());
        output[..cached_len].copy_from_slice(&cached[..cached_len]);
        cached_len
    } else {
        0
    };
    // Read any bytes beyond the coverage buffer from the device.
    if cached_len < output.len() {
        device.read_bytes(start_bytes + cached_len, &mut output[cached_len..])?;
    }
    Ok(())
}
