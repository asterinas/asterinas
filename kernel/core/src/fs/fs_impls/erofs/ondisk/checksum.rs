// SPDX-License-Identifier: MPL-2.0

//! CRC32C verification of EROFS superblocks.
//!
//! With 4 KiB filesystem blocks, the checksum covers device bytes `[1024, 4096)`.
//! The checksum field is treated as zero during calculation.
//!
//! Reference: <https://github.com/gregkh/linux/blob/v7.3.8/fs/erofs/super.c>
//!
//! The software CRC32C algorithm follows erofs-utils.
//!
//! Reference: <https://github.com/erofs/erofs-utils/blob/v1.8.10/include/erofs/internal.h>

use core::mem::offset_of;

use super::super_block::{self, FeatureCompatSet, RawSuperBlock};
use crate::prelude::{Result, errno};

const CRC32C_POLYNOMIAL: u32 = 0x82f6_3b78;
const CRC32C_INITIAL_STATE: u32 = u32::MAX;
const CHECKSUM_OFFSET_BYTES: usize = offset_of!(RawSuperBlock, checksum);
const CHECKSUM_SIZE_BYTES: usize = size_of::<u32>();
const CHECKSUM_END_BYTES: usize = CHECKSUM_OFFSET_BYTES + CHECKSUM_SIZE_BYTES;

/// Verifies the checksum when `FeatureCompatSet::SB_CHKSUM` is set.
pub(in super::super) fn verify_superblock_checksum(
    coverage: &[u8; super_block::SUPER_BLOCK_CHECKSUM_COVERAGE_SIZE_BYTES],
    raw: &RawSuperBlock,
) -> Result<()> {
    if !raw.feature_compat().contains(FeatureCompatSet::SB_CHKSUM) {
        return Ok(());
    }

    // The checksum field is treated as zero while calculating the CRC32C.
    let crc = crc32c(CRC32C_INITIAL_STATE, &coverage[..CHECKSUM_OFFSET_BYTES]);
    let crc = crc32c(crc, &[0; CHECKSUM_SIZE_BYTES]);
    let crc = crc32c(crc, &coverage[CHECKSUM_END_BYTES..]);
    let recorded_checksum = u32::from_le(raw.checksum);
    if crc == recorded_checksum {
        Ok(())
    } else {
        ostd::error!(
            "erofs superblock checksum mismatch: recorded={:#010x}, computed={:#010x}",
            recorded_checksum,
            crc,
        );
        Err(errno!(EBADMSG))
    }
}

/// Updates an uncomplemented reflected CRC32C state with the supplied bytes.
fn crc32c(mut crc: u32, bytes: &[u8]) -> u32 {
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..u8::BITS {
            crc = if crc & 1 == 0 {
                crc >> 1
            } else {
                (crc >> 1) ^ CRC32C_POLYNOMIAL
            };
        }
    }
    crc
}
