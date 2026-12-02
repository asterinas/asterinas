// SPDX-License-Identifier: MPL-2.0

//! Decoded EROFS inode metadata and data layouts.
//!
//! [`InodeDesc`] is the read-only, Rust-typed representation used by
//! [`ErofsInode`](super::ErofsInode).
//! It contains file attributes and timestamps, xattr locations, and an
//! [`InodeDataLayout`] describing plain, inline, compressed, device, or no-data inodes.
//!
//! # Loading and data access
//!
//! Loading proceeds through four representations:
//!
//! ```text
//! RawInode → DecodedInode → InodeDesc → ErofsInode
//! ```
//!
//! [`RawInode`] holds a compact or extended on-disk record.
//! [`DecodedInode`] represents compact and extended inodes with a common set of fields.
//! [`InodeDesc`] holds the validated attributes, xattr locations, and data layout.
//! [`ErofsInode`](super::ErofsInode) owns the description and its file-data page cache.
//!
//! [`InodeDesc::load_cached()`] loads the description through [`MetadataCache`].
//! The filesystem creates the runtime inode from that description.
//!
//! [`InodeDesc::map_flat_page()`] maps plain and inline pages; compressed layouts provide
//! index parameters to the compressed mapper.
//!
//! Reference: <https://erofs.docs.kernel.org/en/latest/ondisk/core_ondisk.html#inodes>

#![short_vis_path::add(erofs)]

use core::time::Duration;

use device_id::DeviceId;
use ostd::mm::VmWriter;

use super::{
    super::{
        meta::MetadataCache,
        ondisk::{
            compression::{
                self, CompactPackFormat, CompressionIndexFormat, RawCompressionMapHeader,
            },
            inode::{self as raw, RawDataLayout, RawInode},
            super_block,
        },
        super_block::SuperBlock,
    },
    xattr::Xattrs,
};
use crate::{
    fs::{
        file::{InodeMode, InodeType},
        vfs::inode::Metadata,
    },
    prelude::{Pod, Result, errno},
    process::{Gid, Uid},
};

/// An EROFS inode's attributes, timestamp, data layout, and extended attributes.
#[derive(Debug)]
pub(in erofs) struct InodeDesc {
    /// Decoded file type.
    inode_type: InodeType,
    /// Permission bits from the inode's mode field.
    mode: InodeMode,
    /// Owner user ID.
    uid: Uid,
    /// Owner group ID.
    gid: Gid,
    /// Logical file size in bytes.
    size_bytes: usize,
    /// Number of hard links.
    nlink: u32,
    /// Timestamp inherited from the superblock or stored in an extended inode.
    time: Duration,
    /// Decoded data location or special-inode device identity.
    data_layout: InodeDataLayout,
    /// Local xattr location and lazily initialized shared indices.
    xattrs: Xattrs,
}

impl InodeDesc {
    /// Loads the inode record, attributes, and data layout through the metadata cache.
    pub(in erofs) fn load_cached(
        cache: &MetadataCache,
        super_block: &SuperBlock,
        nid: u64,
    ) -> Result<Self> {
        const MODE_TYPE_MASK: u16 = 0o170000;
        const MODE_PERMISSION_MASK: u16 = 0o7777;

        let offset_bytes = inode_offset_bytes(super_block, nid)?;
        let record = cache.read_raw_inode(offset_bytes)?;
        let decoded = DecodedInode::from_raw(&record, super_block);

        // Reserved format bits 5-15 must be zero.
        if decoded.format & raw::FORMAT_RESERVED_MASK != 0 {
            ostd::error!(
                "erofs inode format {:#06x} has reserved bits set",
                decoded.format
            );
            return Err(errno!(EOPNOTSUPP));
        }

        // Bits 1-3 select the on-disk data layout.
        let layout_bits = (decoded.format & raw::DATA_LAYOUT_MASK) >> raw::DATA_LAYOUT_SHIFT;
        let Some(layout) = RawDataLayout::from_bits(layout_bits) else {
            ostd::error!("erofs inode data layout {} is not supported", layout_bits);
            return Err(errno!(EOPNOTSUPP));
        };

        // On-disk inodes must specify a file type; there is no default type.
        let type_bits = decoded.mode & MODE_TYPE_MASK;
        let inode_type = match InodeType::try_from(type_bits) {
            Ok(inode_type) if inode_type != InodeType::Unknown => inode_type,
            _ => {
                ostd::error!("erofs inode has invalid type bits {:#o}", type_bits);
                return Err(errno!(EUCLEAN));
            }
        };

        // Compression is supported only for regular files.
        if matches!(
            layout,
            RawDataLayout::CompressedFull | RawDataLayout::CompressedCompact
        ) && inode_type != InodeType::File
        {
            ostd::error!(
                "erofs compressed inode has unsupported type {:?}",
                inode_type
            );
            return Err(errno!(EOPNOTSUPP));
        }

        // File sizes must fit the signed 64-bit VFS ABI.
        if decoded.size_bytes > i64::MAX as u64 {
            ostd::error!(
                "erofs inode {} size {} exceeds the signed file-size ABI",
                nid,
                decoded.size_bytes,
            );
            return Err(errno!(EUCLEAN));
        }

        let size_bytes = decoded.size_bytes as usize;
        let mode = InodeMode::from_bits_truncate(decoded.mode & MODE_PERMISSION_MASK);

        let xattr_start_bytes = offset_bytes + decoded.record_size_bytes;
        let xattrs = Xattrs::new(xattr_start_bytes, decoded.xattr_icount);

        let metadata_end_bytes = xattr_start_bytes
            .checked_add(xattrs.local_size_bytes())
            .ok_or_else(|| errno!(EUCLEAN))?;
        let data_layout = InodeDataLayout::load(
            cache,
            super_block,
            inode_type,
            layout,
            size_bytes,
            decoded.union_value,
            metadata_end_bytes,
        )?;

        let time = checked_stored_time(decoded.seconds, decoded.nanoseconds)?;

        Ok(Self {
            inode_type,
            mode,
            uid: decoded.uid,
            gid: decoded.gid,
            size_bytes,
            nlink: decoded.nlink,
            time,
            data_layout,
            xattrs,
        })
    }

    /// Returns the decoded inode type.
    pub(in erofs) const fn inode_type(&self) -> InodeType {
        self.inode_type
    }

    /// Returns the logical file size in bytes.
    pub(in erofs) const fn size_bytes(&self) -> usize {
        self.size_bytes
    }

    pub(in erofs) const fn mode(&self) -> InodeMode {
        self.mode
    }

    pub(in erofs) const fn uid(&self) -> Uid {
        self.uid
    }

    pub(in erofs) const fn gid(&self) -> Gid {
        self.gid
    }

    pub(in erofs) const fn time(&self) -> Duration {
        self.time
    }

    pub(super) const fn data_layout(&self) -> InodeDataLayout {
        self.data_layout
    }

    pub(in erofs) const fn compressed_layout(&self) -> Option<&CompressedLayout> {
        match &self.data_layout {
            InodeDataLayout::Compressed(layout) => Some(layout),
            _ => None,
        }
    }

    pub(in erofs) const fn xattrs(&self) -> &Xattrs {
        &self.xattrs
    }

    /// Projects this description into VFS metadata.
    pub(in erofs) fn to_vfs_metadata(
        &self,
        ino: u64,
        super_block: &SuperBlock,
        device_id: DeviceId,
    ) -> Metadata {
        let nr_sectors_allocated = match self.data_layout {
            InodeDataLayout::Compressed(layout) => {
                layout.compressed_blocks as usize
                    * (super_block.block_size_bytes() / aster_block::SECTOR_SIZE)
            }
            _ => {
                self.size_bytes
                    .next_multiple_of(super_block.block_size_bytes())
                    / aster_block::SECTOR_SIZE
            }
        };
        let self_dev_id = match self.data_layout {
            InodeDataLayout::Device(id) => Some(id),
            _ => None,
        };
        Metadata {
            ino,
            size: self.size_bytes,
            optimal_block_size: super_block.block_size_bytes(),
            nr_sectors_allocated,
            last_access_at: self.time,
            last_modify_at: self.time,
            last_meta_change_at: self.time,
            type_: self.inode_type,
            mode: self.mode,
            nr_hard_links: self.nlink as usize,
            uid: self.uid,
            gid: self.gid,
            container_dev_id: device_id,
            self_dev_id,
            birth_at: None,
        }
    }

    /// Maps a logical page in an uncompressed inode to a data block or the inline
    /// tail after the inode and xattrs.
    ///
    /// Pages beyond the end of the file return `PageMapping::Eof`.
    pub(super) fn map_flat_page(&self, page_idx: usize) -> Result<PageMapping> {
        let start_bytes = match self.data_layout {
            InodeDataLayout::Plain { start_bytes }
            | InodeDataLayout::Inline { start_bytes, .. } => start_bytes,
            _ => return Err(errno!(EINVAL)),
        };
        if page_idx
            >= self
                .size_bytes
                .div_ceil(super_block::SUPPORTED_BLOCK_SIZE_BYTES)
        {
            return Ok(PageMapping::Eof);
        }
        if let InodeDataLayout::Inline {
            tail_start_bytes, ..
        } = self.data_layout
            && page_idx == (self.size_bytes - 1) / super_block::SUPPORTED_BLOCK_SIZE_BYTES
        {
            return Ok(PageMapping::Inline {
                start_bytes: tail_start_bytes,
                len_bytes: (self.size_bytes - 1) % super_block::SUPPORTED_BLOCK_SIZE_BYTES + 1,
            });
        }
        let page_start_bytes = page_idx * super_block::SUPPORTED_BLOCK_SIZE_BYTES;
        Ok(PageMapping::Block {
            device_start_bytes: start_bytes + page_start_bytes,
            file_valid_bytes: super_block::SUPPORTED_BLOCK_SIZE_BYTES
                .min(self.size_bytes - page_start_bytes),
        })
    }
}

/// Fields decoded from either raw inode format.
struct DecodedInode {
    /// Byte size of the compact or extended record.
    record_size_bytes: usize,
    /// Host-endian inode format bits.
    format: u16,
    /// Host-endian file type and permission bits.
    mode: u16,
    /// Decoded owner user ID.
    uid: Uid,
    /// Decoded owner group ID.
    gid: Gid,
    /// Logical file size in bytes before conversion to the VFS size type.
    size_bytes: u64,
    /// Number of hard links.
    nlink: u32,
    /// Encoded size of the inode-local xattr region.
    xattr_icount: u16,
    /// Block address, compressed block count, or device number.
    union_value: u32,
    /// Whole seconds in the selected inode timestamp.
    seconds: u64,
    /// Nanoseconds in the selected inode timestamp.
    nanoseconds: u32,
}

impl DecodedInode {
    fn from_raw(record: &RawInode, super_block: &SuperBlock) -> Self {
        match record {
            RawInode::Compact(raw) => Self {
                record_size_bytes: raw::COMPACT_INODE_SIZE_BYTES,
                format: u16::from_le(raw.format),
                mode: u16::from_le(raw.mode),
                uid: Uid::new(u32::from(u16::from_le(raw.uid))),
                gid: Gid::new(u32::from(u16::from_le(raw.gid))),
                size_bytes: u64::from(u32::from_le(raw.size_bytes)),
                nlink: u32::from(u16::from_le(raw.nlink)),
                xattr_icount: u16::from_le(raw.xattr_icount),
                union_value: u32::from_le(raw.union_value),
                seconds: super_block.epoch_seconds(),
                nanoseconds: super_block.fixed_nsec(),
            },
            RawInode::Extended(raw) => Self {
                record_size_bytes: raw::EXTENDED_INODE_SIZE_BYTES,
                format: u16::from_le(raw.format),
                mode: u16::from_le(raw.mode),
                uid: Uid::new(u32::from_le(raw.uid)),
                gid: Gid::new(u32::from_le(raw.gid)),
                size_bytes: u64::from_le(raw.size_bytes),
                nlink: u32::from_le(raw.nlink),
                xattr_icount: u16::from_le(raw.xattr_icount),
                union_value: u32::from_le(raw.union_value),
                seconds: u64::from_le(raw.time_seconds),
                nanoseconds: u32::from_le(raw.time_nsec),
            },
        }
    }
}

/// File data locations or a special inode's device identity.
#[derive(Clone, Copy, Debug)]
pub(super) enum InodeDataLayout {
    Plain {
        /// Absolute image byte offset of the first data block.
        start_bytes: usize,
    },
    Inline {
        /// Absolute image byte offset of the first non-inline data block.
        start_bytes: usize,
        /// Absolute image byte offset of the tail following the inode and local xattrs.
        tail_start_bytes: usize,
    },
    /// Compression parameters and index locations.
    Compressed(CompressedLayout),
    /// Device identity encoded by a character or block-device inode.
    Device(DeviceId),
    /// No data blocks, used by named pipes and sockets.
    NoData,
}

impl InodeDataLayout {
    /// Constructs the data layout from the decoded inode type and raw union value.
    fn load(
        cache: &MetadataCache,
        super_block: &SuperBlock,
        inode_type: InodeType,
        layout: RawDataLayout,
        size_bytes: usize,
        union_value: u32,
        metadata_end_bytes: usize,
    ) -> Result<Self> {
        let data_layout = match inode_type {
            InodeType::File | InodeType::Dir | InodeType::SymLink => match layout {
                RawDataLayout::FlatPlain => {
                    // For a nonempty file, u32::MAX marks a whole-file hole:
                    // no data blocks are allocated.
                    if size_bytes != 0 && union_value == u32::MAX {
                        return Err(errno!(
                            EOPNOTSUPP,
                            "erofs plain whole-file holes are not supported"
                        ));
                    }
                    Self::Plain {
                        start_bytes: union_value as usize * super_block::SUPPORTED_BLOCK_SIZE_BYTES,
                    }
                }
                RawDataLayout::FlatInline => {
                    let tail_offset_bytes =
                        metadata_end_bytes % super_block::SUPPORTED_BLOCK_SIZE_BYTES;
                    let tail_size_bytes = if size_bytes == 0 {
                        0
                    } else {
                        (size_bytes - 1) % super_block::SUPPORTED_BLOCK_SIZE_BYTES + 1
                    };
                    if tail_offset_bytes + tail_size_bytes > super_block::SUPPORTED_BLOCK_SIZE_BYTES
                    {
                        return Err(errno!(
                            EUCLEAN,
                            "erofs inline tail crosses a metadata block"
                        ));
                    }
                    Self::Inline {
                        start_bytes: union_value as usize * super_block::SUPPORTED_BLOCK_SIZE_BYTES,
                        tail_start_bytes: metadata_end_bytes,
                    }
                }
                RawDataLayout::CompressedFull | RawDataLayout::CompressedCompact => {
                    // Check that compressed data has the leading zero padding required by the decoder.
                    if !super_block.has_zero_padding() {
                        return Err(errno!(
                            EOPNOTSUPP,
                            "erofs compression without zero padding is not supported",
                        ));
                    }
                    let index_format = if layout == RawDataLayout::CompressedFull {
                        CompressionIndexFormat::Full
                    } else {
                        CompressionIndexFormat::Compact
                    };
                    Self::Compressed(CompressedLayout::load(
                        cache,
                        metadata_end_bytes,
                        index_format,
                        union_value,
                    )?)
                }
            },
            InodeType::CharDevice | InodeType::BlockDevice => {
                // Character and block device inodes store an encoded device ID in the inode union.
                let device_id = DeviceId::from_encoded_u64(u64::from(union_value))
                    .expect("a 32-bit encoded device ID must be representable");
                Self::Device(device_id)
            }
            InodeType::NamedPipe | InodeType::Socket => Self::NoData,
            InodeType::Unknown => unreachable!(),
        };
        Ok(data_layout)
    }
}

/// A file page's data location.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PageMapping {
    /// File bytes stored in a data block in the image.
    Block {
        /// Absolute image byte offset of the data block.
        device_start_bytes: usize,
        /// Number of file bytes stored in this page.
        file_valid_bytes: usize,
    },
    /// File bytes stored after the inode and its local xattrs.
    Inline {
        /// Absolute image byte offset of the inline tail.
        start_bytes: usize,
        /// Number of file bytes stored in the inline tail.
        len_bytes: usize,
    },
    /// The requested page lies beyond the logical end of the file.
    Eof,
}

/// Compression parameters used to locate and decode an inode's indexes.
#[derive(Clone, Copy, Debug)]
pub(in erofs) struct CompressedLayout {
    /// Total compressed block count stored in the inode's union field.
    compressed_blocks: u32,
    /// Absolute image byte offset of the logical-cluster index table.
    indexes_start_bytes: usize,
    /// Physical representation of the logical-cluster indexes.
    index_format: CompressionIndexFormat,
    /// Compression algorithms for `LclusterType::Head1` and `LclusterType::Head2`.
    algorithm_types: [u8; 2],
    /// Entry packing used by compact indexes.
    compact_pack_format: CompactPackFormat,
    /// Byte size of the inline pcluster, or zero if absent.
    inline_size_bytes: usize,
}

impl CompressedLayout {
    pub(in erofs) const fn indexes_start_bytes(&self) -> usize {
        self.indexes_start_bytes
    }

    pub(in erofs) const fn index_format(&self) -> CompressionIndexFormat {
        self.index_format
    }

    pub(in erofs) const fn algorithm_types(&self) -> [u8; 2] {
        self.algorithm_types
    }

    pub(in erofs) const fn compact_pack_format(&self) -> CompactPackFormat {
        self.compact_pack_format
    }

    pub(in erofs) const fn inline_size_bytes(&self) -> usize {
        self.inline_size_bytes
    }

    /// Loads an inode's compression parameters and index table location.
    fn load(
        cache: &MetadataCache,
        metadata_end_bytes: usize,
        index_format: CompressionIndexFormat,
        compressed_blocks: u32,
    ) -> Result<Self> {
        let header_start_bytes = metadata_end_bytes
            .next_multiple_of(compression::COMPRESSION_MAP_HEADER_ALIGNMENT_BYTES);
        let mut bytes = [0; size_of::<RawCompressionMapHeader>()];
        cache.read(
            header_start_bytes,
            &mut VmWriter::from(&mut bytes[..]).to_fallible(),
        )?;
        let header = RawCompressionMapHeader::from_bytes(&bytes);

        let advise = u16::from_le(header.advise);
        let has_unsupported_advise_bits =
            advise & !(compression::ADVISE_COMPACTED_2B | compression::ADVISE_INLINE_PCLUSTER) != 0;
        let is_fragment_inode = header.cluster_bits & compression::CLUSTER_FRAGMENT_INODE_FLAG != 0;
        // Big pclusters, interlacing, and fragments require additional decoding paths.
        if has_unsupported_advise_bits || is_fragment_inode {
            return Err(errno!(
                EOPNOTSUPP,
                "erofs compression features are not supported"
            ));
        }

        if header.cluster_bits & compression::LOGICAL_CLUSTER_BITS_MASK != 0 {
            return Err(errno!(
                EOPNOTSUPP,
                "erofs logical cluster size is not supported"
            ));
        }

        let has_inline_pcluster = advise & compression::ADVISE_INLINE_PCLUSTER != 0;
        let inline_size_bytes = if has_inline_pcluster {
            usize::from(u16::from_le(header.inline_size_bytes))
        } else {
            0
        };
        if has_inline_pcluster && inline_size_bytes == 0 {
            return Err(errno!(EUCLEAN, "erofs inline pcluster has zero length"));
        }

        let indexes_start_bytes = header_start_bytes
            + match index_format {
                CompressionIndexFormat::Full => compression::FULL_INDEX_HEADER_SIZE_BYTES,
                CompressionIndexFormat::Compact => compression::COMPACT_INDEX_HEADER_SIZE_BYTES,
            };
        let algorithm_types = header.algorithm_types();
        let compact_pack_format = if advise & compression::ADVISE_COMPACTED_2B != 0 {
            CompactPackFormat::CompactedTwoByte
        } else {
            CompactPackFormat::FourByteOnly
        };

        Ok(Self {
            compressed_blocks,
            indexes_start_bytes,
            index_format,
            algorithm_types,
            compact_pack_format,
            inline_size_bytes,
        })
    }
}

/// Returns the absolute image byte offset of an inode.
fn inode_offset_bytes(super_block: &SuperBlock, nid: u64) -> Result<usize> {
    let base = super_block.metadata_blkaddr() as usize * super_block.block_size_bytes();
    (nid as usize)
        .checked_mul(raw::COMPACT_INODE_SIZE_BYTES)
        .and_then(|offset_bytes| base.checked_add(offset_bytes))
        .ok_or(errno!(EUCLEAN))
}

/// Builds the VFS timestamp from compact superblock time or extended inode time.
fn checked_stored_time(seconds: u64, nanoseconds: u32) -> Result<Duration> {
    const NANOSECONDS_PER_SECOND: u32 = 1_000_000_000;

    if nanoseconds >= NANOSECONDS_PER_SECOND {
        ostd::error!(
            "erofs inode timestamp has invalid nanoseconds {}",
            nanoseconds
        );
        return Err(errno!(EUCLEAN));
    }
    // The VFS exposes seconds through the signed time ABI.
    if seconds > i64::MAX as u64 {
        ostd::error!(
            "erofs inode timestamp seconds {} exceed the signed time ABI",
            seconds,
        );
        return Err(errno!(EOVERFLOW));
    }
    Ok(Duration::new(seconds, nanoseconds))
}
