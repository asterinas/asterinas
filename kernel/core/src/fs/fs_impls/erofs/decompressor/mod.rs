// SPDX-License-Identifier: MPL-2.0

//! Supported EROFS compression algorithms and decoder dispatch.

use io_util::IoError;

use crate::prelude::TryFromInt;

/// A supported EROFS compression algorithm.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, TryFromInt)]
pub(super) enum Algorithm {
    /// LZ4 block compression.
    Lz4 = 0,
}

impl Algorithm {
    /// Borrows the compressed payload from a pcluster's on-disk input.
    pub(super) fn prepare_input(self, input: &[u8]) -> Result<&[u8], IoError> {
        match self {
            Self::Lz4 => lz4::prepare_input(input),
        }
    }

    /// Decodes compressed input into the buffer for its uncompressed extent.
    ///
    /// The decoded length must equal `output.len()`.
    pub(super) fn decompress(self, input: &[u8], output: &mut [u8]) -> Result<(), IoError> {
        match self {
            Self::Lz4 => lz4::decompress(input, output),
        }
    }
}

mod lz4;
