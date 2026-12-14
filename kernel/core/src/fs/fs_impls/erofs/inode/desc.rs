// SPDX-License-Identifier: MPL-2.0

//! Decoded EROFS inode metadata and data layouts.
//!
//! [`InodeDesc`] is the validated, immutable inode descriptor loaded from an
//! on-disk [`RawInode`] via [`InodeDesc::load_cached()`]. It stores file
//! attributes, timestamp, [`Xattrs`], and the decoded [`InodeDataLayout`].
//!
//! - [`InodeDesc::to_vfs_metadata()`] projects attributes into VFS [`Metadata`].
//! - [`InodeDesc::map_flat_page()`] maps a flat file page to a data block or inline tail.
//! - [`InodeCompressionMap`] supplies index-table parameters for compressed extents.
//!
//! Reference: <https://erofs.docs.kernel.org/en/latest/ondisk/core_ondisk.html#inodes>

#![short_vis_path::add(erofs)]

use core::time::Duration;

use device_id::DeviceId;
use ostd::{const_assert, mm};

use super::{
    super::{
        meta::MetadataCache,
        ondisk::{
            compression::{
                self, CompactPackFormat, CompressionIndexFormat, RawCompressionMapHeader,
            },
            inode::{self as raw_inode, RawDataLayout, RawInode},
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
    prelude::{Result, errno},
    process::{Gid, Uid},
};

const BLOCK_SIZE: usize = super_block::SUPPORTED_BLOCK_SIZE;
// Flat-page mapping assumes each page-cache page corresponds to one filesystem block.
const_assert!(BLOCK_SIZE == mm::PAGE_SIZE);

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
    size: usize,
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
        let inode_offset = inode_offset(super_block, nid)?;
        let raw_inode = cache.read_raw_inode(inode_offset)?;
        let decoded_inode = DecodedInode::from_raw(&raw_inode, super_block);

        // Unsupported or reserved format bits 4-15 must be zero.
        if decoded_inode.format & raw_inode::FORMAT_UNSUPPORTED_MASK != 0 {
            ostd::error!(
                "erofs inode format {:#06x} has unsupported or reserved bits set",
                decoded_inode.format
            );
            return Err(errno!(EOPNOTSUPP));
        }

        // Bits 1-3 select the on-disk data layout.
        let Some(layout) = RawDataLayout::from_format(decoded_inode.format) else {
            ostd::error!(
                "erofs inode format {:#06x} has unsupported data layout",
                decoded_inode.format
            );
            return Err(errno!(EOPNOTSUPP));
        };

        const MODE_TYPE_MASK: u16 = 0o170000;
        let type_bits = decoded_inode.mode & MODE_TYPE_MASK;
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
        if decoded_inode.size > i64::MAX as u64 {
            ostd::error!(
                "erofs inode {} size {} exceeds the signed file-size ABI",
                nid,
                decoded_inode.size,
            );
            return Err(errno!(EUCLEAN));
        }
        let time = checked_stored_time(decoded_inode.time_sec, decoded_inode.time_nsec)?;

        let size = decoded_inode.size as usize;
        let xattr_offset = inode_offset + decoded_inode.inode_size;
        let xattrs = Xattrs::new(xattr_offset, decoded_inode.xattr_icount);
        let metadata_end = xattr_offset + xattrs.local_size();
        let data_layout = InodeDataLayout::load(
            cache,
            super_block,
            inode_type,
            layout,
            size,
            decoded_inode.union_value,
            metadata_end,
        )?;

        const MODE_PERMISSION_MASK: u16 = 0o7777;
        let mode = InodeMode::from_bits_truncate(decoded_inode.mode & MODE_PERMISSION_MASK);

        Ok(Self {
            inode_type,
            mode,
            uid: decoded_inode.uid,
            gid: decoded_inode.gid,
            size,
            nlink: decoded_inode.nlink,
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
    pub(in erofs) const fn size(&self) -> usize {
        self.size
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

    /// Returns the target offset if the entire symlink fits in the last block
    /// read for the inode record.
    pub(super) fn fast_symlink_offset(&self) -> Option<usize> {
        let (InodeType::SymLink, InodeDataLayout::Inline { tail_offset, .. }) =
            (self.inode_type, self.data_layout)
        else {
            return None;
        };

        // Local xattrs may push even a short inline tail into a later block.
        let inode_end = tail_offset - self.xattrs.local_size();
        let block_end = inode_end.next_multiple_of(BLOCK_SIZE);
        let available_len = block_end.saturating_sub(tail_offset);
        (1..=available_len)
            .contains(&self.size)
            .then_some(tail_offset)
    }

    pub(in erofs) const fn compression_map(&self) -> Option<&InodeCompressionMap> {
        match &self.data_layout {
            InodeDataLayout::Compressed(map) => Some(map),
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
            InodeDataLayout::Compressed(map) => {
                map.compressed_block_count as usize
                    * (super_block.block_size() / aster_block::SECTOR_SIZE)
            }
            _ => self.size.next_multiple_of(super_block.block_size()) / aster_block::SECTOR_SIZE,
        };
        let self_dev_id = match self.data_layout {
            InodeDataLayout::Device(id) => Some(id),
            _ => None,
        };
        Metadata {
            ino,
            size: self.size,
            optimal_block_size: super_block.block_size(),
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

    /// Maps one flat file page to its data block or inline tail, rejecting pages past EOF.
    pub(super) fn map_flat_page(&self, page_idx: usize) -> Result<FlatPageMapping> {
        let (data_offset, inline_offset) = match self.data_layout {
            InodeDataLayout::Plain { data_offset } => (data_offset, None),
            InodeDataLayout::Inline {
                data_offset,
                tail_offset,
            } => (data_offset, Some(tail_offset)),
            _ => return Err(errno!(EINVAL)),
        };
        let file_page_count = self.size.div_ceil(mm::PAGE_SIZE);
        if page_idx >= file_page_count {
            return Err(errno!(EINVAL));
        }

        let page_offset = page_idx * mm::PAGE_SIZE;
        if page_idx == file_page_count - 1 {
            let len = self.size - page_offset;
            if let Some(offset) = inline_offset {
                // An inline tail belongs to metadata even when it fills a page.
                return Ok(FlatPageMapping::Inline { offset, len });
            }
            if len < mm::PAGE_SIZE {
                return Ok(FlatPageMapping::Block {
                    device_offset: data_offset + page_offset,
                    valid_len: len,
                });
            }
        }
        Ok(FlatPageMapping::Block {
            device_offset: data_offset + page_offset,
            valid_len: mm::PAGE_SIZE,
        })
    }
}

/// File data locations or a special inode's device identity.
#[derive(Clone, Copy, Debug)]
pub(super) enum InodeDataLayout {
    Plain {
        /// Absolute image byte offset of the first data block.
        data_offset: usize,
    },
    Inline {
        /// Absolute image byte offset of the first non-inline data block.
        data_offset: usize,
        /// Absolute image byte offset of the tail following the inode and local xattrs.
        tail_offset: usize,
    },
    /// Compression parameters and index locations.
    Compressed(InodeCompressionMap),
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
        size: usize,
        union_value: u32,
        metadata_end: usize,
    ) -> Result<Self> {
        match inode_type {
            InodeType::CharDevice | InodeType::BlockDevice => {
                // Character and block device inodes store an encoded device ID in the inode union.
                let device_id = DeviceId::from_encoded_u64(u64::from(union_value))
                    .expect("a 32-bit encoded device ID must be representable");
                return Ok(Self::Device(device_id));
            }
            InodeType::NamedPipe | InodeType::Socket => return Ok(Self::NoData),
            InodeType::Unknown => unreachable!(),
            InodeType::File | InodeType::Dir | InodeType::SymLink => {}
        }

        let compressed_layout = match layout {
            RawDataLayout::FlatPlain => {
                // For a nonempty file, u32::MAX marks a whole-file hole:
                // no data blocks are allocated.
                if size != 0 && union_value == u32::MAX {
                    return Err(errno!(
                        EOPNOTSUPP,
                        "erofs plain whole-file holes are not supported"
                    ));
                }
                return Ok(Self::Plain {
                    data_offset: union_value as usize * BLOCK_SIZE,
                });
            }
            RawDataLayout::FlatInline => {
                let tail_block_offset = metadata_end % BLOCK_SIZE;
                let tail_size = if size == 0 {
                    0
                } else {
                    (size - 1) % BLOCK_SIZE + 1
                };
                if tail_block_offset + tail_size > BLOCK_SIZE {
                    return Err(errno!(
                        EUCLEAN,
                        "erofs inline tail crosses a metadata block"
                    ));
                }
                return Ok(Self::Inline {
                    data_offset: union_value as usize * BLOCK_SIZE,
                    tail_offset: metadata_end,
                });
            }
            RawDataLayout::CompressedFull => CompressedLayout::Full,
            RawDataLayout::CompressedCompact => CompressedLayout::Compact,
        };

        // Check that compressed data has the leading zero padding required by the decoder.
        if !super_block.has_zero_padding() {
            return Err(errno!(
                EOPNOTSUPP,
                "erofs compression without zero padding is not supported",
            ));
        }
        Ok(Self::Compressed(InodeCompressionMap::load(
            cache,
            metadata_end,
            compressed_layout,
            union_value,
        )?))
    }
}

/// Compression parameters used to locate and decode an inode's indexes.
#[derive(Clone, Copy, Debug)]
pub(in erofs) struct InodeCompressionMap {
    /// Total compressed block count stored in the inode's union field.
    compressed_block_count: u32,
    /// Absolute image byte offset of the logical-cluster index table.
    indexes_offset: usize,
    /// Physical representation of the logical-cluster indexes.
    index_format: CompressionIndexFormat,
    /// Compression algorithms for `LclusterType::Head1` and `LclusterType::Head2`.
    algorithm_types: [u8; 2],
    /// Byte size of the inline pcluster, or zero if absent.
    inline_size: usize,
}

impl InodeCompressionMap {
    pub(in erofs) const fn indexes_offset(&self) -> usize {
        self.indexes_offset
    }

    pub(in erofs) const fn index_format(&self) -> CompressionIndexFormat {
        self.index_format
    }

    pub(in erofs) const fn algorithm_types(&self) -> [u8; 2] {
        self.algorithm_types
    }

    pub(in erofs) const fn inline_size(&self) -> usize {
        self.inline_size
    }

    /// Loads an inode's compression parameters and index table location.
    fn load(
        cache: &MetadataCache,
        metadata_end: usize,
        layout: CompressedLayout,
        compressed_block_count: u32,
    ) -> Result<Self> {
        let header_offset = metadata_end.next_multiple_of(compression::MAP_HEADER_ALIGN);
        let header = cache.read_val::<RawCompressionMapHeader>(header_offset)?;

        let advise = header.header_advise();
        let has_unsupported_advise_bits = advise
            & !(compression::HEADER_ADVISE_COMPACTED_2B
                | compression::HEADER_ADVISE_INLINE_PCLUSTER)
            != 0;
        // The excluded formats include big pclusters, interlaced data, and fragments.
        if has_unsupported_advise_bits || header.is_fragment_inode() {
            return Err(errno!(
                EOPNOTSUPP,
                "erofs compression features are not supported"
            ));
        }

        if header.logical_cluster_shift() != 0 {
            return Err(errno!(
                EOPNOTSUPP,
                "erofs logical cluster size is not supported"
            ));
        }

        let has_inline_pcluster = advise & compression::HEADER_ADVISE_INLINE_PCLUSTER != 0;
        let inline_size = if has_inline_pcluster {
            usize::from(header.inline_size())
        } else {
            0
        };
        if has_inline_pcluster && inline_size == 0 {
            return Err(errno!(EUCLEAN, "erofs inline pcluster has zero length"));
        }

        let (header_size, index_format) = match layout {
            CompressedLayout::Full => (
                compression::FULL_INDEX_HEADER_SIZE,
                CompressionIndexFormat::Full,
            ),
            CompressedLayout::Compact => {
                let pack_format = if advise & compression::HEADER_ADVISE_COMPACTED_2B != 0 {
                    CompactPackFormat::CompactedTwoByte
                } else {
                    CompactPackFormat::FourByteOnly
                };
                (
                    compression::COMPACT_INDEX_HEADER_SIZE,
                    CompressionIndexFormat::Compact(pack_format),
                )
            }
        };

        Ok(Self {
            compressed_block_count,
            indexes_offset: header_offset + header_size,
            index_format,
            algorithm_types: header.algorithm_types(),
            inline_size,
        })
    }
}

/// The index layout known before the compression map header is read.
enum CompressedLayout {
    Full,
    Compact,
}

/// A file page's data location.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum FlatPageMapping {
    /// File bytes stored in a data block in the image.
    Block {
        /// Absolute image byte offset of the data block.
        device_offset: usize,
        /// Number of file bytes stored in this page.
        valid_len: usize,
    },
    /// File bytes stored after the inode and its local xattrs.
    Inline {
        /// Absolute image byte offset of the inline tail.
        offset: usize,
        /// Number of file bytes stored in the inline tail.
        len: usize,
    },
}

/// Fields decoded from either raw inode format.
struct DecodedInode {
    /// Byte size of the compact or extended record.
    inode_size: usize,
    /// Host-endian inode format bits.
    format: u16,
    /// Host-endian file type and permission bits.
    mode: u16,
    /// Decoded owner user ID.
    uid: Uid,
    /// Decoded owner group ID.
    gid: Gid,
    /// Logical file size in bytes before conversion to the VFS size type.
    size: u64,
    /// Number of hard links.
    nlink: u32,
    /// Encoded size of the inode-local xattr region.
    xattr_icount: u16,
    /// Block address, compressed block count, or device number.
    union_value: u32,
    /// Whole seconds in the selected inode timestamp.
    time_sec: u64,
    /// Nanoseconds in the selected inode timestamp.
    time_nsec: u32,
}

impl DecodedInode {
    fn from_raw(record: &RawInode, super_block: &SuperBlock) -> Self {
        match record {
            RawInode::Compact(raw) => Self {
                inode_size: raw_inode::COMPACT_INODE_SIZE,
                format: raw.format(),
                mode: raw.mode(),
                uid: Uid::new(raw.uid()),
                gid: Gid::new(raw.gid()),
                size: raw.size(),
                nlink: raw.nlink(),
                xattr_icount: raw.xattr_icount(),
                union_value: raw.union_value(),
                time_sec: super_block.epoch_sec(),
                time_nsec: super_block.fixed_nsec(),
            },
            RawInode::Extended(raw) => Self {
                inode_size: raw_inode::EXTENDED_INODE_SIZE,
                format: raw.format(),
                mode: raw.mode(),
                uid: Uid::new(raw.uid()),
                gid: Gid::new(raw.gid()),
                size: raw.size(),
                nlink: raw.nlink(),
                xattr_icount: raw.xattr_icount(),
                union_value: raw.union_value(),
                time_sec: raw.time_sec(),
                time_nsec: raw.time_nsec(),
            },
        }
    }
}

/// Returns the absolute image byte offset of an inode.
fn inode_offset(super_block: &SuperBlock, nid: u64) -> Result<usize> {
    let meta_area_offset = super_block.metadata_blkaddr() as usize * super_block.block_size();
    (nid as usize)
        .checked_mul(raw_inode::COMPACT_INODE_SIZE)
        .and_then(|rel_offset| meta_area_offset.checked_add(rel_offset))
        .ok_or(errno!(EUCLEAN))
}

/// Builds the VFS timestamp from compact superblock time or extended inode time.
fn checked_stored_time(sec: u64, nsec: u32) -> Result<Duration> {
    const NANOSECONDS_PER_SECOND: u32 = 1_000_000_000;

    if nsec >= NANOSECONDS_PER_SECOND {
        ostd::error!("erofs inode timestamp has invalid nanoseconds {}", nsec);
        return Err(errno!(EUCLEAN));
    }
    // The VFS exposes seconds through the signed time ABI.
    if sec > i64::MAX as u64 {
        ostd::error!(
            "erofs inode timestamp seconds {} exceed the signed time ABI",
            sec,
        );
        return Err(errno!(EOVERFLOW));
    }
    Ok(Duration::new(sec, nsec))
}
