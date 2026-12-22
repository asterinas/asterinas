// SPDX-License-Identifier: MPL-2.0

//! The inode reference and the inode record bodies as the image states them.
//!
//! An inode is named by a 48-bit byte offset relative to the inode table plus a 16-bit
//! offset inside the decompressed metadata block that holds it; [`InodeRef`] is that
//! pair in the image's own shape, table-relative and unresolved.
//! A record starts with a 16-byte header whose type word selects one of the fixed-width
//! bodies decoded here.
//! Assembling a record out of the stream, and checking it against the mount, happens in
//! the readers built on these bytes.

#![short_vis_path::add(squashfs)]

use ostd::const_assert;
use zerocopy::byteorder::little_endian::{U16, U32, U64};

use super::{
    DirectReadRecord,
    metadata_ref::{MetadataRef, TableRef},
    superblock::ImageOffset,
};
use crate::prelude::TryFromInt;

/// The image's no-attribute marker in an inode's xattr index field.
pub(in squashfs) const NO_XATTR_INDEX: u32 = 0xffff_ffff;

/// The image's no-fragment marker in a file inode's fragment index field.
pub(in squashfs) const NO_FRAGMENT_MARKER: u32 = 0xffff_ffff;

/// The kinds a directory entry's type word names, in 1-based order.
const DIR_ENTRY_KINDS: [InodeKind; 7] = [
    InodeKind::Dir,
    InodeKind::File,
    InodeKind::Symlink,
    InodeKind::BlockDevice,
    InodeKind::CharDevice,
    InodeKind::Fifo,
    InodeKind::Socket,
];

/// The number of entry types the directory table defines; zero names an unknown type.
pub(in squashfs) const MAX_DIR_ENTRY_TYPE: u16 = DIR_ENTRY_KINDS.len() as u16;

/// The kind of object an inode describes.
///
/// The basic kinds (types 1 to 7) and the extended kinds (8 to 14) name the same
/// objects; they differ in the body that follows the header.
#[repr(u16)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, TryFromInt)]
pub(in squashfs) enum InodeKind {
    Dir = 1,
    File = 2,
    Symlink = 3,
    BlockDevice = 4,
    CharDevice = 5,
    Fifo = 6,
    Socket = 7,
    ExtendedDir = 8,
    ExtendedFile = 9,
    ExtendedSymlink = 10,
    ExtendedBlockDevice = 11,
    ExtendedCharDevice = 12,
    ExtendedFifo = 13,
    ExtendedSocket = 14,
}

impl InodeKind {
    /// Returns the kind an inode type word names, or `None` for a word the format does
    /// not define.
    pub(in squashfs) fn from_inode_type(word: u16) -> Option<Self> {
        Self::try_from(word).ok()
    }

    /// Returns the kind a directory entry's type word names, or `None` when the word is
    /// zero or above [`MAX_DIR_ENTRY_TYPE`].
    pub(in squashfs) fn from_dir_entry_type(word: u16) -> Option<Self> {
        let index = usize::from(word.checked_sub(1)?);
        DIR_ENTRY_KINDS.get(index).copied()
    }
}

/// An inode named by its table-relative offset and its offset in the metadata block.
///
/// The eight bytes are the shared reference's, so `size_of::<InodeRef>()` is the
/// record's width; the 48-bit bound on the table offset belongs to
/// [`TableRef::from_parts`].
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct InodeRef(TableRef);

impl InodeRef {
    /// Builds the reference from its two parts.
    pub(in squashfs) fn from_parts(inode_table_offset: u64, in_block_offset: u16) -> Option<Self> {
        TableRef::from_parts(inode_table_offset, in_block_offset).map(Self)
    }

    /// Returns the offset inside the inode table.
    pub(in squashfs) fn inode_table_offset(&self) -> u64 {
        self.0.table_offset()
    }

    /// Returns the offset inside the decoded metadata block.
    pub(in squashfs) fn in_block_offset(&self) -> u16 {
        self.0.in_block_offset()
    }

    /// Resolves the reference against the inode table's image position.
    pub(in squashfs) fn to_metadata_ref(
        self,
        inode_table_start: ImageOffset,
    ) -> Option<MetadataRef> {
        MetadataRef::from_relative(
            self.inode_table_offset(),
            self.in_block_offset(),
            inode_table_start,
        )
    }
}

/// The 16-byte header that opens every inode record.
///
/// The type word selects the body that follows.
/// The rest of the header is the same for every kind: permission bits, the id-table
/// indices of owner and group, the modification time, and the inode number.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct InodeHeader {
    /// The type word that selects the body.
    inode_type: U16,
    /// The permission bits.
    mode: U16,
    /// The index of the owning user in the id table.
    uid_index: U16,
    /// The index of the owning group in the id table.
    gid_index: U16,
    /// The modification time, in seconds since the epoch.
    mtime: U32,
    /// The inode number.
    inode_number: U32,
}

impl DirectReadRecord for InodeHeader {}

impl InodeHeader {
    pub(in squashfs) fn inode_type(&self) -> u16 {
        self.inode_type.get()
    }

    pub(in squashfs) fn mode(&self) -> u16 {
        self.mode.get()
    }

    pub(in squashfs) fn uid_index(&self) -> u16 {
        self.uid_index.get()
    }

    pub(in squashfs) fn gid_index(&self) -> u16 {
        self.gid_index.get()
    }

    pub(in squashfs) fn mtime(&self) -> u32 {
        self.mtime.get()
    }

    pub(in squashfs) fn inode_number(&self) -> u32 {
        self.inode_number.get()
    }
}

const_assert!(size_of::<InodeHeader>() == 16);

/// The basic regular file's body.
///
/// Where the data blocks start, the fragment that holds the tail and the tail's offset
/// inside it, and the file's length.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct RegInode {
    /// The absolute image position of the first data block.
    data_block_start: U32,
    /// The fragment index, or `NO_FRAGMENT_MARKER` when no fragment holds the tail.
    fragment_index: U32,
    /// The tail's byte offset inside the fragment block.
    fragment_in_block_offset: U32,
    /// The file's length in bytes.
    file_size: U32,
}

impl DirectReadRecord for RegInode {}

impl RegInode {
    pub(in squashfs) fn data_block_start(&self) -> ImageOffset {
        u64::from(self.data_block_start.get())
    }

    pub(in squashfs) fn fragment_index(&self) -> u32 {
        self.fragment_index.get()
    }

    pub(in squashfs) fn fragment_in_block_offset(&self) -> u32 {
        self.fragment_in_block_offset.get()
    }

    pub(in squashfs) fn file_size(&self) -> u32 {
        self.file_size.get()
    }
}

const_assert!(size_of::<RegInode>() == 16);

/// The extended regular file's body, in the image's order.
///
/// The body is forty bytes: three 8-byte values, then four 4-byte values.
/// With the shared 16-byte header the whole fixed part is 56 bytes,
/// and the block list follows it with no padding.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct LRegInode {
    /// The first data block's absolute image position.
    data_block_start: U64,
    /// The file's length in bytes.
    file_size: U64,
    /// The number of sparse bytes the file states.
    sparse: U64,
    /// The hard link count the image states.
    nlink: U32,
    /// The fragment index, or `NO_FRAGMENT_MARKER` when the file has no fragment.
    fragment_index: U32,
    /// The tail's byte offset inside the fragment block.
    fragment_in_block_offset: U32,
    /// The xattr id, or `NO_XATTR_INDEX` when the inode has none.
    xattr_index: U32,
}

impl DirectReadRecord for LRegInode {}

impl LRegInode {
    pub(in squashfs) fn data_block_start(&self) -> ImageOffset {
        self.data_block_start.get()
    }

    pub(in squashfs) fn file_size(&self) -> u64 {
        self.file_size.get()
    }

    pub(in squashfs) fn sparse(&self) -> u64 {
        self.sparse.get()
    }

    pub(in squashfs) fn nlink(&self) -> u32 {
        self.nlink.get()
    }

    pub(in squashfs) fn fragment_index(&self) -> u32 {
        self.fragment_index.get()
    }

    pub(in squashfs) fn fragment_in_block_offset(&self) -> u32 {
        self.fragment_in_block_offset.get()
    }

    pub(in squashfs) fn xattr_index(&self) -> u32 {
        self.xattr_index.get()
    }
}

const_assert!(size_of::<LRegInode>() == 40);

/// The basic directory's body.
///
/// The stored size counts the directory data and the three bytes the format does not
/// store for `.` and `..`; the offset is relative to the directory table.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct DirInode {
    /// The table-relative offset of the directory's metadata block.
    directory_table_offset: U32,
    /// The hard link count the image states.
    nlink: U32,
    /// The directory data's byte count plus the three synthesized bytes.
    stored_size_plus_dot_entries: U16,
    /// The directory data's offset inside the first metadata block.
    in_block_offset: U16,
    /// The parent directory's inode number.
    parent_inode: U32,
}

impl DirectReadRecord for DirInode {}

impl DirInode {
    pub(in squashfs) fn directory_table_offset(&self) -> u32 {
        self.directory_table_offset.get()
    }

    pub(in squashfs) fn nlink(&self) -> u32 {
        self.nlink.get()
    }

    pub(in squashfs) fn stored_size_plus_dot_entries(&self) -> u16 {
        self.stored_size_plus_dot_entries.get()
    }

    pub(in squashfs) fn in_block_offset(&self) -> u16 {
        self.in_block_offset.get()
    }

    pub(in squashfs) fn parent_inode(&self) -> u32 {
        self.parent_inode.get()
    }
}

const_assert!(size_of::<DirInode>() == 16);

/// The extended directory's body, in the image's order.
///
/// The body is twenty-four bytes: four 4-byte values, two 2-byte values, then
/// the 4-byte xattr id.
/// With the shared 16-byte header the whole fixed part is 40 bytes, and the index array
/// follows it with no padding.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct LDirInode {
    /// The hard link count the image states.
    nlink: U32,
    /// The directory data's byte count plus the three synthesized bytes.
    stored_size_plus_dot_entries: U32,
    /// The directory metadata block's table-relative offset.
    directory_table_offset: U32,
    /// The parent directory's inode number.
    parent_inode: U32,
    /// The number of index entries that follow the body.
    index_count: U16,
    /// The directory data's offset inside the first metadata block.
    in_block_offset: U16,
    /// The xattr id, or `NO_XATTR_INDEX` when the inode has none.
    xattr_index: U32,
}

impl DirectReadRecord for LDirInode {}

impl LDirInode {
    pub(in squashfs) fn nlink(&self) -> u32 {
        self.nlink.get()
    }

    pub(in squashfs) fn stored_size_plus_dot_entries(&self) -> u32 {
        self.stored_size_plus_dot_entries.get()
    }

    pub(in squashfs) fn directory_table_offset(&self) -> u32 {
        self.directory_table_offset.get()
    }

    pub(in squashfs) fn parent_inode(&self) -> u32 {
        self.parent_inode.get()
    }

    pub(in squashfs) fn index_count(&self) -> u16 {
        self.index_count.get()
    }

    pub(in squashfs) fn in_block_offset(&self) -> u16 {
        self.in_block_offset.get()
    }

    pub(in squashfs) fn xattr_index(&self) -> u32 {
        self.xattr_index.get()
    }
}

const_assert!(size_of::<LDirInode>() == 24);

/// The fixed part of a symbolic link's body, before its target bytes.
///
/// The fixed part is eight bytes: the hard link count and the target's length.
/// Those two values are shared by the basic link (type 3) and the extended link
/// (type 10); the extended form's xattr id follows the target bytes rather than
/// the fixed part, so the same record states both layouts.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct SymlinkInode {
    /// The hard link count the image states.
    nlink: U32,
    /// The target's length in bytes.
    symlink_size: U32,
}

impl DirectReadRecord for SymlinkInode {}

impl SymlinkInode {
    pub(in squashfs) fn nlink(&self) -> u32 {
        self.nlink.get()
    }

    pub(in squashfs) fn symlink_size(&self) -> u32 {
        self.symlink_size.get()
    }
}

const_assert!(size_of::<SymlinkInode>() == 8);

/// The fixed part of a block or character device's body.
///
/// The fixed part is eight bytes: the hard link count and the encoded device number.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct DeviceInode {
    /// The hard link count the image states.
    nlink: U32,
    /// The encoded device number.
    rdev: U32,
}

impl DirectReadRecord for DeviceInode {}

impl DeviceInode {
    pub(in squashfs) fn nlink(&self) -> u32 {
        self.nlink.get()
    }

    pub(in squashfs) fn rdev(&self) -> u32 {
        self.rdev.get()
    }
}

const_assert!(size_of::<DeviceInode>() == 8);

/// The fixed part of an extended block or character device's body.
///
/// The fixed part is twelve bytes: the device's two fields and the xattr id.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct LDeviceInode {
    /// The hard link count the image states.
    nlink: U32,
    /// The encoded device number.
    rdev: U32,
    /// The xattr id, or `NO_XATTR_INDEX` when the inode has none.
    xattr_index: U32,
}

impl DirectReadRecord for LDeviceInode {}

impl LDeviceInode {
    pub(in squashfs) fn nlink(&self) -> u32 {
        self.nlink.get()
    }

    pub(in squashfs) fn rdev(&self) -> u32 {
        self.rdev.get()
    }

    pub(in squashfs) fn xattr_index(&self) -> u32 {
        self.xattr_index.get()
    }
}

const_assert!(size_of::<LDeviceInode>() == 12);

/// The fixed part of a FIFO or socket's body.
///
/// The fixed part is four bytes: the hard link count.
/// Both kinds keep a zero device number, so the image states none.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct IpcInode {
    /// The hard link count the image states.
    nlink: U32,
}

impl DirectReadRecord for IpcInode {}

impl IpcInode {
    pub(in squashfs) fn nlink(&self) -> u32 {
        self.nlink.get()
    }
}

const_assert!(size_of::<IpcInode>() == 4);

/// The fixed part of an extended FIFO or socket's body.
///
/// The fixed part is eight bytes: the hard link count and the xattr id.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(in squashfs) struct LIpcInode {
    /// The hard link count the image states.
    nlink: U32,
    /// The xattr id, or `NO_XATTR_INDEX` when the inode has none.
    xattr_index: U32,
}

impl DirectReadRecord for LIpcInode {}

impl LIpcInode {
    pub(in squashfs) fn nlink(&self) -> u32 {
        self.nlink.get()
    }

    pub(in squashfs) fn xattr_index(&self) -> u32 {
        self.xattr_index.get()
    }
}

const_assert!(size_of::<LIpcInode>() == 8);
