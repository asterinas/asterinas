// SPDX-License-Identifier: MPL-2.0

//! Reading an inode record out of the inode table.
//!
//! [`format::inode`](super::super::super::format::inode) decodes the fixed-width bodies; this
//! module follows the metadata stream from the position its caller resolved, reads the
//! 16-byte header, and then the body the header's type word selects.
//! Reading a record is also where an inode is first checked against the mount: its id
//! indexes must fit the loaded id table, and its mode must not restate the type word.

#![short_vis_path::add(squashfs)]

use aster_block::SECTOR_SIZE;

use super::{
    super::{
        super::format::{
            inode::{
                DeviceInode, DirInode, InodeHeader, InodeKind, IpcInode, LDeviceInode, LDirInode,
                LIpcInode, LRegInode, NO_FRAGMENT_MARKER, NO_XATTR_INDEX, RegInode, SymlinkInode,
            },
            metadata_ref::MetadataRef,
            superblock::{ImageOffset, SuperBlock},
        },
        ReadContext,
        metadata::MetadataReader,
    },
    dir::{self, DirCursor, DirWalkMode, OWN_ENTRIES_OFFSET},
    fragment::FragmentTable,
};
use crate::{prelude::*, vm::page_cache::PageCache};

/// `S_IFMT`, the mode word's file-type mask: the type word already states the type, so
/// these bits must be zero.
const S_IFMT: u16 = 0o170_000;

/// The shift that turns a byte count down to whole sectors.
pub(in squashfs) const SECTOR_SHIFT: u32 = SECTOR_SIZE.trailing_zeros();

/// A decoded inode record: the header and the body its type word selects.
///
/// The variable-length parts the body points at, such as a block list or a symlink target,
/// are not read here; the record keeps only the positions where they start.
#[derive(Clone)]
pub(in squashfs) struct InodeRecord {
    header: InodeHeader,
    body: InodeBody,
}

impl InodeRecord {
    /// Reads the header and the body that its type word selects, without reading any
    /// variable-length part.
    ///
    /// The type word must name a known kind and the inode number must be non-zero; the mode
    /// must not restate the type, and both id indexes must fit the id table.
    /// An extended file must not state a negative size, and a symlink target must fit one page.
    /// Each failure names the field it rejects; a truncated header or body fails at the read.
    pub(in squashfs) fn read(
        reader: &mut MetadataReader<'_>,
        super_block: &SuperBlock,
    ) -> Result<Self> {
        let header: InodeHeader = reader.read_val()?;

        let kind = InodeKind::from_inode_type(header.inode_type())
            .ok_or_else(|| errno!(EINVAL, "the inode type is unknown"))?;
        if header.inode_number() == 0 {
            return Err(errno!(EINVAL, "the inode number is zero"));
        }
        if header.mode() & S_IFMT != 0 {
            return Err(errno!(EIO, "the mode restates the inode type"));
        }
        if header.uid_index() >= super_block.no_ids() || header.gid_index() >= super_block.no_ids()
        {
            return Err(errno!(EINVAL, "an id index is past the id table's count"));
        }

        let body = match kind {
            InodeKind::File => {
                let reg_inode: RegInode = reader.read_val()?;
                InodeBody::File(FileBody {
                    data_block_start: reg_inode.data_block_start(),
                    file_size: u64::from(reg_inode.file_size()),
                    block_list_position: reader.position(),
                    fragment_index: reg_inode.fragment_index(),
                    fragment_in_block_offset: reg_inode.fragment_in_block_offset(),
                    sparse: 0,
                    nlink: 1,
                    xattr_index: None,
                })
            }
            InodeKind::Dir => {
                let inode = reader.read_val()?;
                InodeBody::Dir(DirBody::Basic { inode })
            }
            InodeKind::ExtendedFile => {
                let lreg_inode: LRegInode = reader.read_val()?;
                // The image states the length unsigned; the high bit states a negative one.
                if lreg_inode.file_size() > i64::MAX as u64 {
                    return Err(errno!(EINVAL, "the file size is negative"));
                }
                InodeBody::File(FileBody {
                    data_block_start: lreg_inode.data_block_start(),
                    file_size: lreg_inode.file_size(),
                    block_list_position: reader.position(),
                    fragment_index: lreg_inode.fragment_index(),
                    fragment_in_block_offset: lreg_inode.fragment_in_block_offset(),
                    sparse: lreg_inode.sparse(),
                    nlink: lreg_inode.nlink(),
                    xattr_index: Some(lreg_inode.xattr_index())
                        .filter(|index| *index != NO_XATTR_INDEX),
                })
            }
            InodeKind::ExtendedDir => {
                let inode = reader.read_val()?;
                InodeBody::Dir(DirBody::Extended {
                    inode,
                    index_position: reader.position(),
                })
            }
            InodeKind::Symlink | InodeKind::ExtendedSymlink => {
                let inode: SymlinkInode = reader.read_val()?;
                if inode.symlink_size() as usize > PAGE_SIZE {
                    return Err(errno!(EINVAL, "the symlink target is longer than a page"));
                }
                let target_position = reader.position();
                if kind == InodeKind::ExtendedSymlink {
                    InodeBody::ExtendedSymlink {
                        inode,
                        target_position,
                    }
                } else {
                    InodeBody::Symlink {
                        inode,
                        target_position,
                    }
                }
            }
            InodeKind::BlockDevice | InodeKind::CharDevice => {
                let inode = reader.read_val()?;
                InodeBody::Device { inode }
            }
            InodeKind::ExtendedBlockDevice | InodeKind::ExtendedCharDevice => {
                let inode = reader.read_val()?;
                InodeBody::ExtendedDevice { inode }
            }
            InodeKind::Fifo | InodeKind::Socket => {
                let inode = reader.read_val()?;
                InodeBody::Ipc { inode }
            }
            InodeKind::ExtendedFifo | InodeKind::ExtendedSocket => {
                let inode = reader.read_val()?;
                InodeBody::ExtendedIpc { inode }
            }
        };

        Ok(Self { header, body })
    }

    pub(in squashfs) fn header(&self) -> &InodeHeader {
        &self.header
    }

    pub(in squashfs) fn body(&self) -> &InodeBody {
        &self.body
    }

    pub(in squashfs) fn file(&self) -> &FileBody {
        match &self.body {
            InodeBody::File(file) => file,
            _ => panic!("file() called on a {:?} inode", self.kind()),
        }
    }

    /// Returns the directory body of a directory inode.
    pub(in squashfs) fn dir(&self) -> &DirBody {
        match &self.body {
            InodeBody::Dir(dir) => dir,
            _ => panic!("dir() called on a {:?} inode", self.kind()),
        }
    }

    /// Reads the symbolic link's target bytes from the image.
    pub(in squashfs) fn symlink_target(&self, context: ReadContext<'_>) -> Result<Vec<u8>> {
        let (inode, target_position) = self.symlink();
        let mut reader = MetadataReader::new(context, target_position);
        let mut target = vec![0u8; inode.symlink_size() as usize];
        reader.read_exact(&mut target)?;

        Ok(target)
    }

    /// Returns the inode's xattr index, or `None` when the inode states none.
    ///
    /// A stated `NO_XATTR_INDEX` is the image's no-attribute marker and becomes `None`.
    /// A basic body states no index; an extended body states one in its fixed part,
    /// except an extended symbolic link, whose index follows the target bytes and so
    /// is read after skipping the target length.
    pub(in squashfs) fn xattr_index(&self, context: ReadContext<'_>) -> Result<Option<u32>> {
        let index = match &self.body {
            InodeBody::File(file) => file.xattr_index(),
            InodeBody::Dir(dir) => dir.xattr_index(),
            InodeBody::Symlink { .. } | InodeBody::Device { .. } | InodeBody::Ipc { .. } => None,
            InodeBody::ExtendedDevice { inode } => Some(inode.xattr_index()),
            InodeBody::ExtendedIpc { inode } => Some(inode.xattr_index()),
            InodeBody::ExtendedSymlink {
                inode,
                target_position,
            } => {
                let mut reader = MetadataReader::new(context, *target_position);
                reader.skip(inode.symlink_size() as usize)?;
                let mut index_bytes = [0u8; size_of::<u32>()];
                reader.read_exact(&mut index_bytes)?;
                Some(u32::from_le_bytes(index_bytes))
            }
        };

        Ok(index.filter(|index| *index != NO_XATTR_INDEX))
    }

    pub(in squashfs) fn kind(&self) -> InodeKind {
        InodeKind::from_inode_type(self.header.inode_type())
            .expect("the type word was checked when the record was read")
    }

    pub(in squashfs) fn inode_number(&self) -> u64 {
        u64::from(self.header.inode_number())
    }

    /// Returns a symbolic link's body and the position of its first target byte.
    fn symlink(&self) -> (&SymlinkInode, MetadataRef) {
        match &self.body {
            InodeBody::Symlink {
                inode,
                target_position,
            }
            | InodeBody::ExtendedSymlink {
                inode,
                target_position,
            } => (inode, *target_position),
            _ => panic!("symlink() called on a {:?} inode", self.kind()),
        }
    }
}

/// An inode's decoded body, with the position where its variable-length part starts.
///
/// Regular files and directories hold their unified [`FileBody`] and [`DirBody`] representations
/// directly so per-layout logic is written once.
#[derive(Clone)]
pub(in squashfs) enum InodeBody {
    /// A regular file's body and where its block list starts.
    File(FileBody),
    /// A directory's body and optional index position.
    Dir(DirBody),
    /// A symbolic link's fixed body and where its target bytes begin.
    Symlink {
        inode: SymlinkInode,
        target_position: MetadataRef,
    },
    /// An extended symbolic link's fixed body, which is the same as a basic link's.
    ///
    /// The records differ in the header's type word and in the xattr index: a basic link
    /// states none, while an extended one states it after the target bytes.
    ExtendedSymlink {
        inode: SymlinkInode,
        target_position: MetadataRef,
    },
    /// A block or character device's body.
    Device { inode: DeviceInode },
    /// An extended block or character device's body.
    ExtendedDevice { inode: LDeviceInode },
    /// A FIFO or socket's body.
    Ipc { inode: IpcInode },
    /// An extended FIFO or socket's body.
    ExtendedIpc { inode: LIpcInode },
}

/// A regular file's decoded body, unified across basic and extended layouts.
#[derive(Clone, Copy)]
pub(in squashfs) struct FileBody {
    data_block_start: ImageOffset,
    file_size: u64,
    block_list_position: MetadataRef,
    fragment_index: u32,
    fragment_in_block_offset: u32,
    sparse: u64,
    nlink: u32,
    xattr_index: Option<u32>,
}

impl FileBody {
    /// Returns the file's length in bytes.
    pub(in squashfs) fn file_size(&self) -> u64 {
        self.file_size
    }

    /// Returns the number of blocks the block list holds.
    pub(in squashfs) fn data_block_count(&self, block_size: usize) -> usize {
        // A fragment holds the tail, so a fragmented file's count truncates rather than rounds up.
        let file_size = self.file_size as usize;
        if self.has_fragment() {
            file_size / block_size
        } else {
            file_size.div_ceil(block_size)
        }
    }

    /// Returns the expected decoded length of the last block.
    pub(in squashfs) fn last_block_expected_len(&self, block_size: usize) -> usize {
        // A fragmented file's last listed block is full, and so is an unfragmented one whose
        // non-zero length divides the block size.
        if self.has_fragment() {
            return block_size;
        }
        let file_size = self.file_size as usize;
        match file_size % block_size {
            0 if file_size != 0 => block_size,
            remainder => remainder,
        }
    }

    /// Returns the first data block's absolute image position.
    pub(in squashfs) fn data_block_start(&self) -> ImageOffset {
        self.data_block_start
    }

    /// Returns the position of the first block list entry.
    pub(in squashfs) fn block_list_position(&self) -> MetadataRef {
        self.block_list_position
    }

    /// Returns the fragment index, or the no-fragment marker.
    pub(in squashfs) fn fragment_index(&self) -> u32 {
        self.fragment_index
    }

    /// Checks the file's fragment index and size against the mount's fragment table.
    ///
    /// A file without a fragment passes unchanged; a file whose size is a block-size
    /// multiple cannot also carry a fragment, a fragment index at or past the table's
    /// count fails, and a fragment entry that cannot be read or decoded fails here too.
    pub(in squashfs) fn validate_fragment(
        &self,
        fragments: &FragmentTable,
        context: ReadContext<'_>,
    ) -> Result<()> {
        if !self.has_fragment() {
            return Ok(());
        }

        let block_size = context.image().super_block().block_size();
        if self.file_size().is_multiple_of(block_size as u64) {
            return Err(errno!(
                EINVAL,
                "a fragmented file's size is a block-size multiple"
            ));
        }

        if self.fragment_index() >= fragments.count() {
            return Err(errno!(
                EIO,
                "the fragment index is past the fragment table's count"
            ));
        }

        // Resolve the entry now, so an unreadable or undecodable entry fails at stat/open
        // rather than at the first tail read.
        fragments.lookup(self.fragment_index(), context)?;

        Ok(())
    }

    /// Returns the tail's byte offset inside the fragment block.
    pub(in squashfs) fn fragment_in_block_offset(&self) -> u32 {
        self.fragment_in_block_offset
    }

    /// Returns the hard link count; a basic file has exactly one.
    pub(in squashfs) fn nlink(&self) -> u32 {
        self.nlink
    }

    /// Returns the xattr index, or `None` when the file states none.
    pub(in squashfs) fn xattr_index(&self) -> Option<u32> {
        self.xattr_index
    }

    /// Returns the number of sectors the file's data occupies.
    ///
    /// The arithmetic wraps, so a malformed sparse count above the file size cannot panic; the
    /// result is only a wrong figure.
    pub(in squashfs) fn nr_sectors_allocated(&self) -> usize {
        (self
            .file_size
            .wrapping_sub(self.sparse)
            .wrapping_add(SECTOR_SIZE as u64 - 1)
            >> SECTOR_SHIFT) as usize
    }

    /// Returns whether the file keeps its tail in a fragment block.
    fn has_fragment(&self) -> bool {
        self.fragment_index != NO_FRAGMENT_MARKER
    }
}

/// A directory's body, with the extra index position an extended directory states.
#[derive(Clone, Copy)]
pub(in squashfs) enum DirBody {
    /// A basic directory's body.
    Basic { inode: DirInode },
    /// An extended directory's body and where its index array starts.
    Extended {
        inode: LDirInode,
        index_position: MetadataRef,
    },
}

impl DirBody {
    /// Returns the parent directory's inode number.
    pub(in squashfs) fn parent_inode(&self) -> u32 {
        match self {
            Self::Basic { inode } => inode.parent_inode(),
            Self::Extended { inode, .. } => inode.parent_inode(),
        }
    }

    /// Returns the hard link count.
    pub(in squashfs) fn nlink(&self) -> u32 {
        match self {
            Self::Basic { inode } => inode.nlink(),
            Self::Extended { inode, .. } => inode.nlink(),
        }
    }

    /// Returns the number of directory index entries following the body; a basic directory has 0.
    pub(in squashfs) fn index_count(&self) -> u16 {
        match self {
            Self::Basic { .. } => 0,
            Self::Extended { inode, .. } => inode.index_count(),
        }
    }

    /// Returns the xattr index, or `None` when the directory states none.
    pub(in squashfs) fn xattr_index(&self) -> Option<u32> {
        match self {
            Self::Basic { .. } => None,
            Self::Extended { inode, .. } => {
                Some(inode.xattr_index()).filter(|index| *index != NO_XATTR_INDEX)
            }
        }
    }

    /// Returns a listing cursor over the directory's content starting at `start`.
    pub(in squashfs) fn readdir_cursor<'a>(
        &'a self,
        context: ReadContext<'a>,
        start: usize,
        cache: Option<&'a PageCache>,
    ) -> Result<DirCursor<'a>> {
        match self {
            Self::Basic { inode } => {
                debug_assert!(
                    cache.is_none(),
                    "basic directories never attach a page cache"
                );
                DirCursor::new(context, inode, start, DirWalkMode::Readdir)
            }
            Self::Extended {
                inode,
                index_position,
            } => DirCursor::new_indexed(
                context,
                inode,
                *index_position,
                start,
                DirWalkMode::Readdir,
                cache,
            ),
        }
    }

    /// Returns a lookup cursor positioned by the directory index for `name`.
    pub(in squashfs) fn lookup_cursor<'a>(
        &'a self,
        context: ReadContext<'a>,
        name: &str,
        cache: Option<&'a PageCache>,
    ) -> Result<DirCursor<'a>> {
        match self {
            Self::Basic { inode } => {
                debug_assert!(
                    cache.is_none(),
                    "basic directories never attach a page cache"
                );
                DirCursor::new(context, inode, OWN_ENTRIES_OFFSET, DirWalkMode::Lookup)
            }
            Self::Extended {
                inode,
                index_position,
            } => DirCursor::new_indexed_for_name(
                context,
                inode,
                *index_position,
                name.as_bytes(),
                cache,
            ),
        }
    }

    /// Returns the stored directory size plus the two synthesized entries, widened to `usize`.
    pub(in squashfs) fn stored_size_plus_dot_entries(&self) -> usize {
        let stored = match self {
            Self::Basic { inode } => u64::from(inode.stored_size_plus_dot_entries()),
            Self::Extended { inode, .. } => u64::from(inode.stored_size_plus_dot_entries()),
        };
        usize::try_from(stored).expect("a 32-bit directory size fits in usize")
    }

    /// Returns the directory's stored content length without `.` and `..`.
    pub(in squashfs) fn content_len(&self) -> usize {
        self.stored_size_plus_dot_entries()
            .saturating_sub(OWN_ENTRIES_OFFSET)
    }

    /// Reads `out.len()` decoded directory bytes starting at logical byte `offset`.
    pub(in squashfs) fn read_bytes_at(
        &self,
        context: ReadContext<'_>,
        offset: usize,
        out: &mut [u8],
    ) -> Result<()> {
        match self {
            Self::Basic { .. } => unreachable!("basic directories never attach a page cache"),
            Self::Extended {
                inode,
                index_position,
            } => dir::read_bytes_at(context, inode, *index_position, offset, out),
        }
    }
}
