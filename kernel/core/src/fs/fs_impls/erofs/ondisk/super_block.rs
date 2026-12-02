// SPDX-License-Identifier: MPL-2.0

//! Raw EROFS superblock layout and format constants.
//!
//! The superblock starts at absolute byte offset 1024.
//! Its 128-byte core record is followed by `sb_extslots` 16-byte extension slots.
//! The core record and all extension slots must fit in the first filesystem block.
//!
//! ```text
//! 0                       1024                1152
//! ┌───────────────────────┬────────────────────┬──────────────────────┬───────────────────────────┐
//! │ unused / boot data    │ core record        │ extension slots      │ compression configuration │
//! │                       │ 128 bytes          │ 16 bytes per slot    │ optional, variable length │
//! └───────────────────────┴────────────────────┴──────────────────────┴───────────────────────────┘
//! ```
//!
//! [`RawSuperBlock`] mirrors the 128-byte core record.
//! Fields are interpreted as little-endian values.
//! When [`FeatureInCompatSet::COMPR_CFGS`] is set, the compression field is
//! an algorithm bitmap, and per-algorithm configuration records follow the core
//! record and extension slots.
//! Without this flag, the field stores the legacy maximum LZ4 match distance in bytes.
//! This reader does not use the maximum match distance stored in either form.
//!
//! # Feature flags
//!
//! Support annotations describe the current implementation.
//!
//! ## Compatible features
//!
//! These flags belong to [`FeatureCompatSet`].
//! Superblock validation accepts and preserves unknown compatible bits.
//! Known features are handled as described below.
//!
//! ### Core metadata
//!
//! - `SB_CHKSUM` (supported): Stores a CRC32C checksum in the superblock's
//!   `checksum` field; mounting verifies it before accepting the image.
//! - `MTIME` (supported): Extended inode timestamps record modification time
//!   rather than change time.
//!
//! ### Xattrs
//!
//! - `XATTR_FILTER` (accepted without the Bloom-filter optimization): Stores an
//!   inverted Bloom filter for the inode's xattr names.
//!   The reader ignores the filter,
//!   indexes xattr entries while loading the inode,
//!   and searches that index.
//! - `METABOX` (unsupported): Stores the shared xattr area
//!   in the metabox inode's decoded data instead of the area at `xattr_blkaddr`.
//!   The flag itself does not reject the superblock;
//!   loading an inode with shared xattr indices fails.
//! - `PLAIN_XATTR_PFX` (unsupported): Stores the long xattr prefix table in a
//!   standalone region instead of metabox or packed inode data.
//!   Actual use requires the unsupported [`FeatureInCompatSet::XATTR_PREFIXES`] feature.
//! - `ISHARE_XATTRS` (unsupported): Marks file-content fingerprint xattrs for
//!   identifying files with identical contents across images.
//!   The superblock's prefix index selects the attribute name from the long-name
//!   prefix table; values have the form `sha256:<hex-digest>`.
//!   Ordinary shared xattrs let inodes reuse an on-disk name/value entry within
//!   one image; they do not require this feature.
//!   This feature also requires [`FeatureInCompatSet::XATTR_PREFIXES`],
//!   which this reader rejects during mounting.
//!
//! ## Incompatible features
//!
//! These flags belong to [`FeatureInCompatSet`].
//! Unsupported incompatible features are rejected during mounting.
//!
//! ### Compression
//!
//! - `ZERO_PADDING` (supported): Places leading zeros before a compressed payload
//!   in its physical cluster.
//!   The first nonzero byte locates the payload and
//!   determines the exact compressed input range.
//! - `COMPR_CFGS` (supported for LZ4): Declares compression algorithms in a bitmap
//!   and adds per-algorithm configuration records after the superblock.
//!   LZ4 records carry the maximum match distance and physical-cluster size.
//!   `BIG_PCLUSTER` is its historical alias.
//! - `ZTAILPACKING` (supported): Stores a compressed file's final physical
//!   cluster inline after its inode metadata instead of in a separate block.
//!
//! ### Data storage and addressing
//!
//! - `CHUNKED_FILE` (unsupported): Replaces a contiguous block range with
//!   fixed-size chunks and per-chunk locations in inode metadata.
//! - `DEVICE_TABLE` (unsupported): Adds an external-device table so inode data
//!   can reference devices other than the primary image.
//!   `COMPR_HEAD2` is its historical alias.
//! - `FRAGMENTS` (unsupported): Stores file tails or whole files in a special
//!   packed inode located by a fragment reference.
//!   `DEDUPE` is its historical alias.
//! - `ADDR_48BIT` (unsupported): Enables the 48-bit layout extension,
//!   including 48-bit block addresses and encoded extent records.
//!   With 4 KiB blocks, the address space grows from 16 TiB to 1 EiB.
//!   Images can enable this extension even when all block addresses fit in 32 bits.
//!
//! ### Xattrs
//!
//! - `XATTR_PREFIXES` (unsupported): Adds a long-prefix table so xattr entries
//!   store only the suffix after shared prefixes such as `trusted.overlay.`.
//!
//! ### Metabox metadata
//!
//! - `METABOX` (unsupported): Declares a hidden metabox inode for compressed
//!   inode and xattr metadata.
//!   This differs from [`FeatureCompatSet::METABOX`],
//!   which changes only the shared xattr area's location.
//!
//! Reference: <https://github.com/gregkh/linux/blob/v7.3.8/fs/erofs/decompressor.c>
//! Reference: <https://erofs.docs.kernel.org/en/latest/ondisk/core_ondisk.html>
//! Reference: <https://erofs.docs.kernel.org/en/latest/ondisk/xattrs.html>

#![short_vis_path::add(erofs)]

use core::mem::offset_of;

use aster_block::BlockDevice;
use ostd::{const_assert, mm::VmIo};

use crate::prelude::{Pod, Result, bitflags, errno};

pub(in erofs) const SUPER_BLOCK_OFFSET_BYTES: usize = 1024;
pub(in erofs) const SUPER_BLOCK_BASE_SIZE_BYTES: usize = 128;
pub(in erofs) const EROFS_SUPER_MAGIC_V1: u32 = 0xE0F5_E1E2;

bitflags! {
    /// Compatible feature set.
    #[derive(Clone, Copy, Debug)]
    pub(in super::super) struct FeatureCompatSet: u32 {
        /// Superblock CRC32C checksum is present.
        const SB_CHKSUM       = 0x0000_0001;
        /// Per-inode timestamps record modification time.
        const MTIME           = 0x0000_0002;
        /// Per-inode xattr Bloom filters are present.
        const XATTR_FILTER    = 0x0000_0004;
        /// Shared xattrs are stored in the metabox inode.
        const METABOX         = 0x0000_0008;
        /// The long xattr prefix table is stored in a standalone region.
        const PLAIN_XATTR_PFX = 0x0000_0010;
        /// File-content fingerprint xattrs are declared.
        const ISHARE_XATTRS   = 0x0000_0020;
        /// Retains unnamed on-disk compatible feature bits in bitwise operations.
        const _               = !0;
    }
}

bitflags! {
    /// Incompatible feature set.
    #[derive(Clone, Copy, Debug)]
    pub(in super::super) struct FeatureInCompatSet: u32 {
        /// Compressed pclusters contain leading zero padding.
        const ZERO_PADDING   = 0x0001;
        /// Explicit compression configurations are present.
        const COMPR_CFGS     = 0x0002;
        /// Legacy alias for the compression-configuration bit.
        const BIG_PCLUSTER   = 0x0002;
        /// Chunk-based files may be present.
        const CHUNKED_FILE   = 0x0004;
        /// An external device table is present.
        const DEVICE_TABLE   = 0x0008;
        /// Legacy alias for the device-table bit.
        const COMPR_HEAD2    = 0x0008;
        /// Inline compressed pclusters may be present.
        const ZTAILPACKING   = 0x0010;
        /// Packed fragments may be present.
        const FRAGMENTS      = 0x0020;
        /// Legacy alias for the fragments bit.
        const DEDUPE         = 0x0020;
        /// A long xattr prefix table is present.
        const XATTR_PREFIXES = 0x0040;
        /// The 48-bit layout extension, including encoded extents, is enabled.
        const ADDR_48BIT     = 0x0080;
        /// A metabox inode is present.
        const METABOX        = 0x0100;
        /// Retains unnamed on-disk incompatible feature bits in bitwise operations.
        const _              = !0;
    }
}

pub(in erofs) const SUPPORTED_BLOCK_SIZE_BITS: u8 = 12;
pub(in erofs) const SUPPORTED_BLOCK_SIZE_BYTES: usize = 1 << SUPPORTED_BLOCK_SIZE_BITS;
pub(in erofs) const SUPPORTED_INCOMPAT_FEATURES: FeatureInCompatSet =
    FeatureInCompatSet::ZERO_PADDING
        .union(FeatureInCompatSet::COMPR_CFGS)
        .union(FeatureInCompatSet::ZTAILPACKING);
/// Size in bytes of the superblock checksum range `[1024, 4096)`.
pub(in erofs) const SUPER_BLOCK_CHECKSUM_COVERAGE_SIZE_BYTES: usize =
    SUPPORTED_BLOCK_SIZE_BYTES - SUPER_BLOCK_OFFSET_BYTES;

/// The 128-byte core superblock record stored at absolute byte offset 1024.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in erofs) struct RawSuperBlock {
    pub(in erofs) magic: u32,
    pub(in erofs) checksum: u32,
    feature_compat: u32,
    pub(in erofs) blkszbits: u8,
    pub(in erofs) sb_extslots: u8,
    pub(in erofs) rootnid_2b: u16,
    pub(in erofs) inos: u64,
    pub(in erofs) epoch: u64,
    pub(in erofs) fixed_nsec: u32,
    pub(in erofs) blocks: u32,
    pub(in erofs) meta_blkaddr: u32,
    pub(in erofs) xattr_blkaddr: u32,
    uuid: [u8; 16],
    volume_name: [u8; 16],
    feature_incompat: u32,
    /// An algorithm bitmap when `FeatureInCompatSet::COMPR_CFGS` is set;
    /// otherwise, the legacy maximum LZ4 match distance in bytes.
    compression_union: u16,
    /// Bytes ignored because their owning device-table fields are unsupported.
    dontcare_56: [u8; 4],
    /// Directory block-size shift relative to the filesystem block size;
    /// only zero is supported.
    pub(in erofs) dirblkbits: u8,
    /// Bytes ignored because long xattr prefixes are unsupported.
    dontcare_5b: [u8; 5],
    /// Packed-inode identifier ignored because fragment files are unsupported.
    dontcare_60: [u8; 8],
    /// Xattr name-filter metadata ignored by complete entry scans.
    xattr_filter_reserved: u8,
    /// Long-name prefix index for file-content fingerprint xattrs,
    /// ignored by this reader.
    dontcare_69: u8,
    /// Reserved bytes that the on-disk format requires to be zero.
    reserved_6a: [u8; 2],
    /// Bytes ignored because 48-bit block addresses are unsupported.
    dontcare_6c: [u8; 12],
    /// Reserved bytes that the on-disk format requires to be zero.
    reserved_78: [u8; 8],
}

impl RawSuperBlock {
    /// Loads and validates the compression configuration declared by the superblock.
    pub(in erofs) fn validate_compression_config(
        &self,
        device: &dyn BlockDevice,
        coverage: &[u8; SUPER_BLOCK_CHECKSUM_COVERAGE_SIZE_BYTES],
        device_capacity_bytes: usize,
    ) -> Result<()> {
        const COMPRESSION_ALGORITHM_LZ4_MASK: u16 = 1 << 0;

        let features_incompat = self.feature_incompat();

        // Legacy LZ4 stores the maximum match distance in the superblock, without
        // a separate LZ4 configuration record. We decode each pcluster into a complete
        // output buffer, so earlier output remains available for matches and this
        // limit is unused. The decoder reads match offsets from the compressed data.
        if !features_incompat.contains(FeatureInCompatSet::COMPR_CFGS) {
            return Ok(());
        }

        let compression_union = u16::from_le(self.compression_union);
        if compression_union != COMPRESSION_ALGORITHM_LZ4_MASK {
            ostd::error!(
                "erofs compression algorithm mask {:#06x} is not supported",
                compression_union,
            );
            return Err(errno!(EOPNOTSUPP));
        }

        let lz4_config = self.read_lz4_config(device, coverage, device_capacity_bytes)?;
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

    /// Returns the superblock size in bytes, including its extension slots.
    pub(in erofs) fn superblock_size_bytes(&self) -> usize {
        const SUPER_BLOCK_EXTENSION_SLOT_SIZE_BYTES: usize = 16;

        SUPER_BLOCK_BASE_SIZE_BYTES
            + usize::from(self.sb_extslots) * SUPER_BLOCK_EXTENSION_SLOT_SIZE_BYTES
    }

    /// Returns the compatible features declared by the image.
    pub(in erofs) fn feature_compat(&self) -> FeatureCompatSet {
        FeatureCompatSet::from_bits_retain(u32::from_le(self.feature_compat))
    }

    /// Returns the incompatible features declared by the image.
    pub(in erofs) fn feature_incompat(&self) -> FeatureInCompatSet {
        FeatureInCompatSet::from_bits_retain(u32::from_le(self.feature_incompat))
    }

    /// Reads the LZ4 configuration parameters following the superblock.
    fn read_lz4_config(
        &self,
        device: &dyn BlockDevice,
        coverage: &[u8; SUPER_BLOCK_CHECKSUM_COVERAGE_SIZE_BYTES],
        device_capacity_bytes: usize,
    ) -> Result<RawLz4Config> {
        let config_start_bytes = SUPER_BLOCK_OFFSET_BYTES + self.superblock_size_bytes();
        let config_end_bytes = config_start_bytes
            .checked_add(size_of::<u16>() + size_of::<RawLz4Config>())
            .ok_or_else(|| errno!(EUCLEAN, "erofs compression config range overflows"))?;
        if config_end_bytes > device_capacity_bytes {
            return Err(errno!(
                EUCLEAN,
                "erofs compression config exceeds the backing device"
            ));
        }

        let mut length_field = [0; size_of::<u16>()];
        read_compression_config_bytes(device, coverage, config_start_bytes, &mut length_field)?;

        // A zero length encodes a 64 KiB configuration payload.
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
        read_compression_config_bytes(device, coverage, body_start_bytes, &mut config_bytes)?;
        Ok(RawLz4Config::from_bytes(&config_bytes))
    }
}

/// The fourteen-byte LZ4 configuration payload.
///
/// The preceding two-byte configuration length is outside this record.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
struct RawLz4Config {
    /// Maximum LZ4 match distance in bytes.
    max_distance_bytes: u16,
    /// Maximum physical-cluster size in filesystem blocks; zero selects one block.
    max_pcluster_blocks: u16,
    /// Reserved payload bytes.
    reserved: [u8; 10],
}

/// Reads configuration bytes into `output` from absolute device offset `start_bytes`.
fn read_compression_config_bytes(
    device: &dyn BlockDevice,
    coverage: &[u8; SUPER_BLOCK_CHECKSUM_COVERAGE_SIZE_BYTES],
    start_bytes: usize,
    output: &mut [u8],
) -> Result<()> {
    let cached_len = if start_bytes < SUPPORTED_BLOCK_SIZE_BYTES {
        let cached = &coverage[start_bytes - SUPER_BLOCK_OFFSET_BYTES..];
        let cached_len = cached.len().min(output.len());
        output[..cached_len].copy_from_slice(&cached[..cached_len]);
        cached_len
    } else {
        0
    };
    // Configuration records may extend beyond the first filesystem block.
    if cached_len < output.len() {
        device.read_bytes(start_bytes + cached_len, &mut output[cached_len..])?;
    }
    Ok(())
}

const_assert!(size_of::<RawSuperBlock>() == SUPER_BLOCK_BASE_SIZE_BYTES);
const_assert!(offset_of!(RawSuperBlock, magic) == 0x00);
const_assert!(offset_of!(RawSuperBlock, checksum) == 0x04);
const_assert!(offset_of!(RawSuperBlock, feature_compat) == 0x08);
const_assert!(offset_of!(RawSuperBlock, blkszbits) == 0x0c);
const_assert!(offset_of!(RawSuperBlock, sb_extslots) == 0x0d);
const_assert!(offset_of!(RawSuperBlock, rootnid_2b) == 0x0e);
const_assert!(offset_of!(RawSuperBlock, inos) == 0x10);
const_assert!(offset_of!(RawSuperBlock, epoch) == 0x18);
const_assert!(offset_of!(RawSuperBlock, fixed_nsec) == 0x20);
const_assert!(offset_of!(RawSuperBlock, blocks) == 0x24);
const_assert!(offset_of!(RawSuperBlock, meta_blkaddr) == 0x28);
const_assert!(offset_of!(RawSuperBlock, xattr_blkaddr) == 0x2c);
const_assert!(offset_of!(RawSuperBlock, uuid) == 0x30);
const_assert!(offset_of!(RawSuperBlock, volume_name) == 0x40);
const_assert!(offset_of!(RawSuperBlock, feature_incompat) == 0x50);
const_assert!(offset_of!(RawSuperBlock, compression_union) == 0x54);
const_assert!(offset_of!(RawSuperBlock, dontcare_56) == 0x56);
const_assert!(offset_of!(RawSuperBlock, dirblkbits) == 0x5a);
const_assert!(offset_of!(RawSuperBlock, dontcare_5b) == 0x5b);
const_assert!(offset_of!(RawSuperBlock, dontcare_60) == 0x60);
const_assert!(offset_of!(RawSuperBlock, xattr_filter_reserved) == 0x68);
const_assert!(offset_of!(RawSuperBlock, dontcare_69) == 0x69);
const_assert!(offset_of!(RawSuperBlock, reserved_6a) == 0x6a);
const_assert!(offset_of!(RawSuperBlock, dontcare_6c) == 0x6c);
const_assert!(offset_of!(RawSuperBlock, reserved_78) == 0x78);

/// Size in bytes of the on-disk LZ4 configuration payload.
const LZ4_CONFIG_SIZE_BYTES: usize = 14;
const_assert!(size_of::<RawLz4Config>() == LZ4_CONFIG_SIZE_BYTES);
const_assert!(offset_of!(RawLz4Config, max_distance_bytes) == 0);
const_assert!(offset_of!(RawLz4Config, max_pcluster_blocks) == 2);
const_assert!(offset_of!(RawLz4Config, reserved) == 4);
