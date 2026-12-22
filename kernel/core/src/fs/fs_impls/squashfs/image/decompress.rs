// SPDX-License-Identifier: MPL-2.0

//! The mount's decompression handle.
//!
//! A Squashfs image stores every block independently, so a reader needs one operation: a
//! mount-wide handle that turns a stored block into the bytes it was written from.
//! This mount decompresses gzip (id 1) and LZ4 (id 5) blocks: a gzip payload is a complete
//! zlib stream, an LZ4 payload is a bare LZ4 block, and an uncompressed block is copied by
//! its reader instead.
//! An LZ4 image carries its compression options after the superblock, so the handle
//! validates them while it is built.

#![short_vis_path::add(squashfs)]

use miniz_oxide::{
    DataFormat, MZFlush, MZStatus,
    inflate::stream::{InflateState, inflate},
};

use super::{
    super::format::{
        block::MetadataBlockHeader,
        superblock::{ImageOffset, SuperBlock},
    },
    Image,
};
use crate::prelude::*;

/// The compression id of the gzip codec.
const GZIP_COMPRESSION_ID: u16 = 1;

/// The compression id of the LZ4 codec.
const LZ4_COMPRESSION_ID: u16 = 5;

/// The superblock flag that marks a compression-options block.
const SQUASHFS_COMP_OPT: u16 = 1 << 10;

/// The only compression-options version the LZ4 codec accepts.
const LZ4_LEGACY: u32 = 1;

/// The fewest bytes a valid options block states: a version word and a flags word.
const LZ4_OPTIONS_MIN_LEN: usize = 8;

/// The mount's decompressor, whose variant proves the image's codec is decodable.
pub(in squashfs) enum Decompressor {
    /// The decompressor for gzip-compressed blocks.
    Gzip,
    /// The decompressor for bare-LZ4-compressed blocks.
    Lz4,
}

impl Decompressor {
    /// Creates the handle that decodes blocks stored with the image's compression id.
    ///
    /// Only gzip and LZ4 are supported, and an LZ4 image must carry valid version-1
    /// compression options; a constructed handle can therefore decode every stored block.
    pub(in squashfs) fn new(image: &Image) -> Result<Self> {
        match image.super_block().compression_id() {
            GZIP_COMPRESSION_ID => Ok(Self::Gzip),
            LZ4_COMPRESSION_ID => {
                Self::validate_lz4_options(image)?;
                Ok(Self::Lz4)
            }
            _ => Err(errno!(EINVAL, "the compression id is not supported")),
        }
    }

    /// Decompresses one stored block, returning the number of bytes written to `out`.
    pub(in squashfs) fn decompress(&self, stored: &[u8], out: &mut [u8]) -> Result<usize> {
        match self {
            Self::Gzip => {
                // Each call inflates independently: a Squashfs block carries its own zlib stream.
                let mut state = InflateState::new_boxed(DataFormat::Zlib);
                let mut input = stored;
                let mut written = 0;
                loop {
                    let result = inflate(&mut state, input, &mut out[written..], MZFlush::None);
                    input = &input[result.bytes_consumed..];
                    written += result.bytes_written;

                    match result.status {
                        Ok(MZStatus::StreamEnd) => return Ok(written),
                        Ok(MZStatus::Ok) => {}
                        // A Squashfs block carries no preset dictionary,
                        // so this is a corrupt block.
                        Ok(MZStatus::NeedDict) | Err(_) => {
                            return Err(errno!(EIO, "the stored block does not inflate"));
                        }
                    }
                    if result.bytes_consumed == 0 && result.bytes_written == 0 {
                        return Err(errno!(EIO, "the stored block ends before its stream does"));
                    }
                }
            }
            Self::Lz4 => lz4_flex::block::decompress_into(stored, out)
                .map_err(|_| errno!(EIO, "the stored block does not decompress")),
        }
    }

    /// Checks that the image carries the version-1 LZ4 options a mount needs.
    ///
    /// Rejecting a missing, truncated, compressed, or foreign-version options block here
    /// keeps the mount from succeeding on an image whose blocks it cannot decode.
    fn validate_lz4_options(image: &Image) -> Result<()> {
        if image.super_block().flags() & SQUASHFS_COMP_OPT == 0 {
            return Err(errno!(EINVAL, "the LZ4 image has no compression options"));
        }

        let options_start = size_of::<SuperBlock>() as ImageOffset;
        let mut header_bytes = [0u8; MetadataBlockHeader::SIZE];
        image.read_exact_at(options_start, &mut header_bytes)?;
        let header = MetadataBlockHeader::decode(&header_bytes)
            .ok_or_else(|| errno!(EINVAL, "the LZ4 compression options header is invalid"))?;
        if !header.is_uncompressed() {
            return Err(errno!(EINVAL, "the LZ4 compression options are compressed"));
        }

        let stored_len = header.stored_len();
        if stored_len < LZ4_OPTIONS_MIN_LEN {
            return Err(errno!(EINVAL, "the LZ4 compression options are truncated"));
        }

        let mut payload = vec![0u8; stored_len];
        image.read_exact_at(
            options_start + MetadataBlockHeader::SIZE as ImageOffset,
            &mut payload,
        )?;
        Self::parse_lz4_options(&payload)
    }

    /// Checks that an LZ4 options payload states the version-1 layout.
    ///
    /// The flags word is left uninterpreted: no read path depends on it, and the
    /// version is the only field that decides whether the blocks decode.
    fn parse_lz4_options(payload: &[u8]) -> Result<()> {
        if payload.len() < LZ4_OPTIONS_MIN_LEN {
            return Err(errno!(EINVAL, "the LZ4 compression options are truncated"));
        }

        let version = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
        if version != LZ4_LEGACY {
            return Err(errno!(
                EINVAL,
                "the LZ4 compression options version is not 1"
            ));
        }

        Ok(())
    }
}

#[cfg(ktest)]
mod tests {
    use ostd::prelude::ktest;

    use super::*;

    #[ktest]
    fn lz4_options_parse() {
        let error = Decompressor::parse_lz4_options(&[0u8; 8])
            .expect_err("version zero is not the legacy version");
        assert_eq!(error.error(), Errno::EINVAL);

        let mut version_two = [0u8; 8];
        version_two[..4].copy_from_slice(&2u32.to_le_bytes());
        let error = Decompressor::parse_lz4_options(&version_two)
            .expect_err("version two is not the legacy version");
        assert_eq!(error.error(), Errno::EINVAL);

        let mut version_one = [0u8; 8];
        version_one[..4].copy_from_slice(&1u32.to_le_bytes());
        Decompressor::parse_lz4_options(&version_one).expect("version one is supported");

        let error = Decompressor::parse_lz4_options(&[1u8, 0, 0, 0, 0, 0, 0])
            .expect_err("seven bytes cannot hold the options header");
        assert_eq!(error.error(), Errno::EINVAL);

        let mut trailing = [0u8; 9];
        trailing[..4].copy_from_slice(&1u32.to_le_bytes());
        Decompressor::parse_lz4_options(&trailing)
            .expect("the flags word and a trailing byte are accepted");
    }
}
