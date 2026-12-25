// SPDX-License-Identifier: MPL-2.0

//! On-disk layout and checksums of the supported JBD2 v2 journal format.
//!
//! All integers are big-endian.
//!
//! Reference: <https://elixir.bootlin.com/linux/v6.12/source/include/linux/jbd2.h#L185-L277>

use core::mem::offset_of;

use aster_block::id::Bid;
use bitflags::bitflags;
use int_to_c_enum::TryFromInt;
use ostd::mm::{FrameAllocOptions, UFrame, VmIo, VmWriter, io::util::HasVmReaderWriter};
use zerocopy::byteorder::big_endian::U32 as Be32;

use super::BLOCK_SIZE;
use crate::prelude::{Result, errno};

/// The journal geometry and recovery boundary read from disk.
pub(super) struct Superblock {
    /// First usable slot in the log ring.
    pub(super) first: u32,
    /// Exclusive upper bound on log slots.
    pub(super) end: u32,

    /// The first slot to recover, or zero for a clean journal.
    pub(super) start: u32,
    /// The first sequence to replay, or the predecessor of the next sequence when clean.
    pub(super) sequence: u32,
    /// The saved write position, usable only when the log is empty.
    pub(super) head_hint: u32,

    pub(super) has_64bit: bool,
    pub(super) seed: u32,
    pub(super) uuid: [u8; UUID_SIZE],

    // Keep the original superblock image so updating the boundary preserves all other bytes.
    image: UFrame,
}

impl Superblock {
    // The 1024-block minimum includes the superblock, which is outside the log ring.
    // Reference: <https://man7.org/linux/man-pages/man8/mke2fs.8.html>
    const MIN_LOG_SLOTS: u32 = 1024 - 1;

    /// Enables checksums on an empty v2 journal that lacks them.
    ///
    /// The caller must validate the full header before persisting it.
    pub(super) fn prepare_features(image: &UFrame) -> bool {
        let raw: RawSuperblock = image.read_val(0).unwrap();
        let Some(features) = IncompatFeatures::from_bits(raw.feature_incompat.get()) else {
            return false;
        };
        if raw.start.get() != 0 || features.contains(IncompatFeatures::CSUM_V3) {
            return false;
        }

        // Linux can clear CSUM_V3 on a clean unmount and leave both
        // CRC32C fields behind. Later mounts can leave the checksum stale.
        // Only the feature bit makes that checksum authoritative.
        match raw.checksum_type {
            0 if raw.checksum.get() == 0 => {}
            RawSuperblock::CRC32C_TYPE => {}
            _ => return false,
        }

        write_u32(
            image,
            offset_of!(RawSuperblock, feature_incompat),
            (features | IncompatFeatures::REQUIRED).bits(),
        );
        image
            .write_val(
                offset_of!(RawSuperblock, checksum_type),
                &RawSuperblock::CRC32C_TYPE,
            )
            .unwrap();
        RawSuperblock::set_checksum(image);

        true
    }

    pub(super) fn parse(image: UFrame, capacity: u32) -> Result<Self> {
        let raw: RawSuperblock = image.read_val(0).unwrap();
        if raw.header.magic.get() != MAGIC {
            return Err(errno!(EUCLEAN, "invalid journal superblock magic"));
        }
        let features = raw.check_format()?;

        verify_checksum(
            !0,
            &image,
            RawSuperblock::CHECKSUM_OFFSET,
            RawSuperblock::DISK_SIZE,
        )?;

        let first = raw.first.get();
        let end = raw.max_len.get();
        let start = raw.start.get();
        let ring = first..end;
        if raw.errno.get() != 0
            || first == 0
            || end > capacity
            || end.saturating_sub(first) < Self::MIN_LOG_SLOTS
            || (start != 0 && !ring.contains(&start))
        {
            return Err(errno!(EUCLEAN, "invalid journal superblock"));
        }

        // The saved write position is only reliable when the log is empty.
        // Fall back to the first slot if the hint lies outside the ring.
        let head = raw.head.get();
        let head_hint = if start == 0 && ring.contains(&head) {
            head
        } else {
            first
        };

        Ok(Self {
            first,
            end,
            start,
            sequence: raw.sequence.get(),
            head_hint,
            has_64bit: features.contains(IncompatFeatures::BIT64),
            seed: crc32c(!0, &raw.uuid),
            uuid: raw.uuid,
            image,
        })
    }

    pub(super) fn image(&self) -> &UFrame {
        &self.image
    }

    /// Returns the checksum seed for payloads in the given transaction.
    pub(super) fn payload_seed(&self, sequence: u32) -> u32 {
        crc32c(self.seed, &sequence.to_be_bytes())
    }

    /// Advances by at most one lap without overflowing the on-disk slot number.
    pub(super) fn advance_by(&self, slot: u32, slots: usize) -> u32 {
        debug_assert!((self.first..self.end).contains(&slot));
        debug_assert!(slots <= (self.end - self.first) as usize);

        let slots = slots as u32;
        let until_wrap = self.end - slot;
        if slots >= until_wrap {
            self.first + (slots - until_wrap)
        } else {
            slot + slots
        }
    }

    /// Updates the recovery boundary and returns its checksummed disk image.
    pub(super) fn set_boundary(&mut self, sequence: u32, start: u32, head: u32) -> &UFrame {
        self.sequence = sequence;
        self.start = start;
        self.head_hint = head;

        let image = self.image();
        write_u32(image, offset_of!(RawSuperblock, sequence), sequence);
        write_u32(image, offset_of!(RawSuperblock, start), start);
        write_u32(image, offset_of!(RawSuperblock, head), head);
        RawSuperblock::set_checksum(image);

        image
    }
}

/// The on-disk journal superblock up to and including its checksum.
///
/// The trailing user UUIDs participate in the checksum but need no decoding.
#[repr(C)]
#[derive(Clone, Copy, Pod)]
struct RawSuperblock {
    header: RawHeader,
    block_size: Be32,
    max_len: Be32,
    first: Be32,

    sequence: Be32,
    start: Be32,
    errno: Be32,

    feature_compat: Be32,
    feature_incompat: Be32,
    feature_ro_compat: Be32,

    uuid: [u8; UUID_SIZE],
    nr_users: Be32,
    dynamic_super: Be32,
    max_transaction: Be32,
    max_trans_data: Be32,

    checksum_type: u8,
    padding: [u8; 3],
    num_fc_blocks: Be32,
    head: Be32,
    reserved: [Be32; 40],
    checksum: Be32,
}

impl RawSuperblock {
    const DISK_SIZE: usize = 1024;
    const CHECKSUM_OFFSET: usize = offset_of!(Self, checksum);
    const CRC32C_TYPE: u8 = 4;

    fn check_format(&self) -> Result<IncompatFeatures> {
        let features = IncompatFeatures::from_bits(self.feature_incompat.get())
            .ok_or_else(|| errno!(EOPNOTSUPP, "unknown journal features"))?;

        if self.header.block_type.get() != BlockType::SuperblockV2 as u32
            || self.block_size.get() != BLOCK_SIZE as u32
            || self.feature_compat.get() != 0
            || !features.contains(IncompatFeatures::REQUIRED)
            || self.feature_ro_compat.get() != 0
            || self.checksum_type != Self::CRC32C_TYPE
        {
            return Err(errno!(EOPNOTSUPP, "unsupported journal format"));
        }

        // We support one filesystem per journal with default transaction limits.
        if self.nr_users.get() != 1
            || self.dynamic_super.get() != 0
            || self.max_transaction.get() != 0
            || self.max_trans_data.get() != 0
        {
            return Err(errno!(EOPNOTSUPP, "unsupported journal configuration"));
        }

        Ok(features)
    }

    fn set_checksum(image: &UFrame) {
        set_checksum(!0, image, Self::CHECKSUM_OFFSET, Self::DISK_SIZE);
    }
}

bitflags! {
    struct IncompatFeatures: u32 {
        const REVOKE   = 0x01;
        const BIT64    = 0x02;
        const CSUM_V3  = 0x10;
        const REQUIRED = Self::REVOKE.bits() | Self::CSUM_V3.bits();
    }
}

/// A checksum-v3 descriptor tag for one payload block.
pub(super) struct Tag {
    pub(super) home_bid: Bid,
    pub(super) flags: TagFlags,
    pub(super) checksum: u32,
}

impl Tag {
    pub(super) const SIZE: usize = size_of::<RawTag>();

    pub(super) fn read(bytes: &UFrame, offset: usize, superblock: &Superblock) -> Result<Self> {
        let raw: RawTag = bytes.read_val(offset).unwrap();

        let flags = TagFlags::from_bits(raw.flags.get())
            .ok_or_else(|| errno!(EOPNOTSUPP, "unknown journal tag flags"))?;
        if offset == HEADER_SIZE && flags.contains(TagFlags::SAME_UUID) {
            return Err(errno!(EOPNOTSUPP, "first journal tag omits the UUID"));
        }

        // V3 always reserves the high word, even on a 32-bit journal.
        let low = u64::from(raw.block_nr.get());
        let high = if superblock.has_64bit {
            u64::from(raw.block_nr_high.get())
        } else {
            0
        };

        Ok(Self {
            home_bid: Bid::new((high << 32) | low),
            flags,
            checksum: raw.checksum.get(),
        })
    }

    pub(super) fn write(&self, bytes: &UFrame, offset: usize) {
        let block = self.home_bid.to_raw();
        let raw = RawTag {
            block_nr: Be32::new(block as u32),
            flags: Be32::new(self.flags.bits()),
            block_nr_high: Be32::new((block >> 32) as u32),
            checksum: Be32::new(self.checksum),
        };
        bytes.write_val(offset, &raw).unwrap();
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod)]
struct RawTag {
    block_nr: Be32,
    flags: Be32,
    block_nr_high: Be32,
    checksum: Be32,
}

bitflags! {
    #[derive(Clone, Copy, Debug)]
    pub(super) struct TagFlags: u32 {
        const ESCAPE    = 0x01;
        const SAME_UUID = 0x02;
        const LAST_TAG  = 0x08;
    }
}

#[repr(u32)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, TryFromInt)]
pub(super) enum BlockType {
    Descriptor = 1,
    Commit = 2,
    SuperblockV2 = 4,
    Revoke = 5,
}

#[repr(C)]
#[derive(Clone, Copy, Pod)]
struct RawHeader {
    magic: Be32,
    block_type: Be32,
    sequence: Be32,
}

/// Returns the record type if the header belongs to the expected transaction.
pub(super) fn record_type(record: &UFrame, sequence: u32) -> Result<Option<BlockType>> {
    let header: RawHeader = record.read_val(0).unwrap();
    if header.magic.get() != MAGIC || header.sequence.get() != sequence {
        return Ok(None);
    }

    let kind = BlockType::try_from(header.block_type.get())
        .map_err(|_| errno!(EOPNOTSUPP, "unknown journal block type"))?;
    Ok(Some(kind))
}

/// Creates a zeroed log record with the common JBD2 header.
pub(super) fn new_record(kind: BlockType, sequence: u32) -> Result<UFrame> {
    let record: UFrame = FrameAllocOptions::new().alloc_frame()?.into();
    let header = RawHeader {
        magic: Be32::new(MAGIC),
        block_type: Be32::new(kind as u32),
        sequence: Be32::new(sequence),
    };
    record.write_val(0, &header).unwrap();

    Ok(record)
}

// Callers validate variable-length records before accessing a field.
pub(super) fn read_u32(frame: &UFrame, offset: usize) -> u32 {
    frame.read_val::<Be32>(offset).unwrap().get()
}

pub(super) fn write_u32(frame: &UFrame, offset: usize, value: u32) {
    frame.write_val(offset, &Be32::new(value)).unwrap();
}

pub(super) fn set_checksum(seed: u32, frame: &UFrame, field: usize, len: usize) {
    write_u32(frame, field, checksum(seed, frame, field, len));
}

pub(super) fn verify_checksum(seed: u32, frame: &UFrame, field: usize, len: usize) -> Result<()> {
    if read_u32(frame, field) != checksum(seed, frame, field, len) {
        return Err(errno!(EUCLEAN, "journal checksum mismatch"));
    }
    Ok(())
}

fn checksum(seed: u32, frame: &UFrame, field: usize, len: usize) -> u32 {
    let prefix = frame_crc32c(seed, frame, 0, field);
    let zeroed = crc32c(prefix, &[0; 4]);
    frame_crc32c(zeroed, frame, field + 4, len - field - 4)
}

// Read through OSTD's safe memory API with bounded kernel stack usage.
pub(super) fn frame_crc32c(mut seed: u32, frame: &UFrame, offset: usize, len: usize) -> u32 {
    let mut reader = frame.reader();
    reader.skip(offset).limit(len);

    let mut chunk = [0u8; 128];
    while reader.has_remain() {
        let count = reader.read(&mut VmWriter::from(&mut chunk[..]));
        seed = crc32c(seed, &chunk[..count]);
    }

    seed
}

/// Updates the running CRC32C state without applying a final XOR.
fn crc32c(mut state: u32, bytes: &[u8]) -> u32 {
    for &byte in bytes {
        let index = (state as u8) ^ byte;
        state = (state >> 8) ^ CRC32C_TABLE[usize::from(index)];
    }

    state
}

static CRC32C_TABLE: [u32; 256] = {
    // Reflected Castagnoli polynomial.
    const POLYNOMIAL: u32 = 0x82f6_3b78;

    let mut table = [0; 256];
    let mut index = 0;
    while index < table.len() {
        let mut remainder = index as u32;
        let mut bit = 0;
        while bit < 8 {
            let polynomial = if remainder & 1 != 0 { POLYNOMIAL } else { 0 };
            remainder = (remainder >> 1) ^ polynomial;
            bit += 1;
        }

        table[index] = remainder;
        index += 1;
    }

    table
};

pub(super) const MAGIC: u32 = 0xc03b_3998;
const UUID_SIZE: usize = 16;
pub(super) const HEADER_SIZE: usize = size_of::<RawHeader>();
pub(super) const REVOKE_HEADER_SIZE: usize = HEADER_SIZE + size_of::<u32>();
pub(super) const TAIL_CHECKSUM_OFFSET: usize = BLOCK_SIZE - size_of::<u32>();
pub(super) const COMMIT_CHECKSUM_OFFSET: usize = 16;

// The writer includes the journal UUID after the first tag in each descriptor.
pub(super) const MAX_DESCRIPTOR_TAGS: usize =
    (TAIL_CHECKSUM_OFFSET - HEADER_SIZE - UUID_SIZE) / Tag::SIZE;
