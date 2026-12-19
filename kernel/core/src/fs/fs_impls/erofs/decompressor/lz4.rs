// SPDX-License-Identifier: MPL-2.0

//! EROFS leading padding and LZ4 block decoding.
//!
//! Reference: <https://github.com/gregkh/linux/blob/v7.3.8/fs/erofs/decompressor.c>

#![short_vis_path::add(erofs)]

use io_util::IoError;

/// Borrows the LZ4 payload after the leading zero padding in an EROFS pcluster.
///
/// Empty and all-zero inputs have no payload and return `IoError::Failed`.
pub(in erofs) fn prepare_input(input: &[u8]) -> Result<&[u8], IoError> {
    let payload_start_bytes = input
        .iter()
        .position(|byte| *byte != 0)
        .ok_or(IoError::Failed)?;
    Ok(&input[payload_start_bytes..])
}

/// Decodes one LZ4 block into the buffer for its uncompressed extent.
///
/// The decoded length must equal `output.len()`.
/// Invalid input or a length mismatch returns `IoError::Failed`.
pub(in erofs) fn decompress(input: &[u8], output: &mut [u8]) -> Result<(), IoError> {
    let decoded_len_bytes =
        lz4_flex::block::decompress_into(input, output).map_err(|_| IoError::Failed)?;
    if decoded_len_bytes != output.len() {
        return Err(IoError::Failed);
    }
    Ok(())
}
