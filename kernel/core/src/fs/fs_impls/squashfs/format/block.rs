// SPDX-License-Identifier: MPL-2.0

//! The length-and-compression word in front of every stored block.
//!
//! Metadata blocks and file data blocks share one framing: a length word whose bit
//! just above the stored length says whether the payload is stored compressed, and
//! whose low bits are the stored length.
//! Metadata blocks use a 16-bit word capped at a fixed decoded size; a file's block
//! list and a fragment entry use a 32-bit word capped per block.
//! Both widths decode through [`PackedSizeWord`], instanced as the aliases below; the
//! payload belongs to the layer that fetches it.

#![short_vis_path::add(squashfs)]

/// The decoded size of one metadata block, which the format caps at 8192 bytes.
pub(in squashfs) const METADATA_BLOCK_SIZE: usize = 8192;

/// A decoded length-and-compression word of one stored-block framing.
///
/// The low `LEN_BITS` bits are the stored byte count, bit `LEN_BITS` marks the bytes
/// uncompressed, and the bits above it are reserved and must be zero.
/// A decoded value's stored length lies in `MIN_LEN..=MAX_LEN`.
/// This is a decoded view, not a byte image of itself: `Self::SIZE` is the wire word's
/// width, not `size_of::<Self>()`.
#[derive(Clone, Copy, Debug)]
pub(in squashfs) struct PackedSizeWord<
    const WIRE_BYTES: usize,
    const LEN_BITS: u32,
    const MIN_LEN: usize,
    const MAX_LEN: usize,
> {
    /// The stored byte count.
    stored_len: usize,
    /// Whether the bytes are stored uncompressed.
    is_uncompressed: bool,
}

impl<const WIRE_BYTES: usize, const LEN_BITS: u32, const MIN_LEN: usize, const MAX_LEN: usize>
    PackedSizeWord<WIRE_BYTES, LEN_BITS, MIN_LEN, MAX_LEN>
{
    /// The width of the wire word in bytes.
    pub(in squashfs) const SIZE: usize = WIRE_BYTES;

    /// The mask that selects the stored-length bits.
    const STORED_LEN_MASK: u32 = (1 << LEN_BITS) - 1;

    /// The bit just above the length that marks the bytes uncompressed.
    const UNCOMPRESSED_BIT: u32 = 1 << LEN_BITS;

    /// Decodes a word from exactly `Self::SIZE` little-endian bytes.
    pub(in squashfs) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        let mut buf = [0u8; 4];
        buf[..WIRE_BYTES].copy_from_slice(bytes);
        Self::decode_word(u32::from_le_bytes(buf))
    }

    /// Splits a wire word into stored length and compression flag, rejecting reserved
    /// bits above the flag and stored lengths outside `MIN_LEN..=MAX_LEN`.
    pub(super) fn decode_word(word: u32) -> Option<Self> {
        const {
            assert!(WIRE_BYTES == 2 || WIRE_BYTES == 4);
            assert!(LEN_BITS > 0 && LEN_BITS < (WIRE_BYTES as u32) * 8);
        }
        if word & !(Self::UNCOMPRESSED_BIT | Self::STORED_LEN_MASK) != 0 {
            return None;
        }
        let stored_len = (word & Self::STORED_LEN_MASK) as usize;
        if !(MIN_LEN..=MAX_LEN).contains(&stored_len) {
            return None;
        }
        Some(Self {
            stored_len,
            is_uncompressed: word & Self::UNCOMPRESSED_BIT != 0,
        })
    }

    /// Returns the stored byte count.
    pub(in squashfs) fn stored_len(&self) -> usize {
        self.stored_len
    }

    /// Returns whether the bytes are stored uncompressed.
    pub(in squashfs) fn is_uncompressed(&self) -> bool {
        self.is_uncompressed
    }
}

/// The 16-bit header word of a metadata block.
///
/// A decoded header's stored length lies in `1..=METADATA_BLOCK_SIZE`; the format's
/// zero, which stands for an uncompressed full block, decodes to `None`.
pub(in squashfs) type MetadataBlockHeader = PackedSizeWord<2, 15, 1, METADATA_BLOCK_SIZE>;

/// One block list entry, decoded from the four-byte size word.
///
/// A zero stored length is a valid entry: it names a sparse block or a zero-length
/// stored block, which the reader tells apart by the compression flag.
pub(in squashfs) type BlockListEntry = PackedSizeWord<4, 24, 0, { (1 << 24) - 1 }>;

/// The 32-bit size word of a fragment entry, whose stored length is non-zero.
pub(super) type FragmentSizeWord = PackedSizeWord<4, 24, 1, { (1 << 24) - 1 }>;
