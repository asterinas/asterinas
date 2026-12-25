// SPDX-License-Identifier: MPL-2.0

//! Directory records shared by EXT2 and EXT4.
//!
//! Each record contains an eight-byte header followed by its name and padding:
//!
//! ```text
//! | inode: 4 B | rec_len: 2 B | name_len: 1 B | type: 1 B | name | padding |
//! ```
//!
//! `rec_len` includes padding, is a multiple of four, and cannot cross a block
//! boundary. The last record fills the remaining block space. An inode number
//! of zero marks a free slot that can be skipped or reused.
//! [`LockedDirBlock`] bounds access to a single block and validates records when
//! iterating; entry names borrow the iterator's reusable buffer.

use ostd::{
    const_assert,
    mm::io::{Infallible, util::HasVmReaderWriter},
};

use crate::{
    fs::{
        ext4::{Ext4, journal::MetadataUpdate, prelude::*},
        utils::NAME_MAX,
    },
    vm::page_cache::LockedCachePage,
};

pub(super) const DOT_BYTE: &[u8] = b".";
pub(super) const DOT_DOT_BYTE: &[u8] = b"..";

/// A parsed EXT directory entry.
///
/// The `name` slice borrows from the iterator's reusable name buffer.
#[derive(Clone, Debug)]
pub(super) struct DirEntry<'a> {
    pub(super) header: DirEntryHeader,
    pub(super) name: &'a [u8],
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, TryFromInt)]
pub(super) enum DirEntryFileType {
    Unknown = 0,
    File = 1,
    Dir = 2,
    CharDevice = 3,
    BlockDevice = 4,
    NamedPipe = 5,
    Socket = 6,
    SymLink = 7,
}

impl From<DirEntryFileType> for InodeType {
    fn from(file_type: DirEntryFileType) -> Self {
        match file_type {
            DirEntryFileType::Unknown => Self::Unknown,
            DirEntryFileType::File => Self::File,
            DirEntryFileType::Dir => Self::Dir,
            DirEntryFileType::CharDevice => Self::CharDevice,
            DirEntryFileType::BlockDevice => Self::BlockDevice,
            DirEntryFileType::NamedPipe => Self::NamedPipe,
            DirEntryFileType::Socket => Self::Socket,
            DirEntryFileType::SymLink => Self::SymLink,
        }
    }
}

impl From<InodeType> for DirEntryFileType {
    fn from(type_: InodeType) -> Self {
        match type_ {
            InodeType::File => Self::File,
            InodeType::Dir => Self::Dir,
            InodeType::CharDevice => Self::CharDevice,
            InodeType::BlockDevice => Self::BlockDevice,
            InodeType::NamedPipe => Self::NamedPipe,
            InodeType::Socket => Self::Socket,
            InodeType::SymLink => Self::SymLink,
            _ => Self::Unknown,
        }
    }
}

/// On-disk directory entry header.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(super) struct DirEntryHeader {
    pub(super) ino: u32,
    pub(super) rec_len: u16,
    pub(super) name_len: u8,
    pub(super) file_type: u8,
}

const_assert!(size_of::<DirEntryHeader>() == 8);

impl DirEntryHeader {
    const REC_LEN_OFFSET: usize = core::mem::offset_of!(DirEntryHeader, rec_len);
    const FILE_TYPE_OFFSET: usize = core::mem::offset_of!(DirEntryHeader, file_type);
    const ALIGN_MASK: usize = 3;

    /// Returns the minimal record length for a given name length.
    pub(super) const fn min_rec_len(name_len: usize) -> u16 {
        ((name_len + size_of::<Self>()).next_multiple_of(4)) as u16
    }
}

/// A directory block held under its page lock.
///
/// JBD2 needs a metadata page indexed by its physical block number.
/// Without a journal, the inode's page cache reports writeback errors
/// to each open directory handle.
pub(super) struct LockedDirBlock {
    page: LockedCachePage,
    /// Number of valid bytes in the block.
    limit: usize,
}

impl LockedDirBlock {
    const HEADER_LEN: usize = size_of::<DirEntryHeader>();

    /// Locks an existing directory block.
    pub(super) fn lock(inner: &super::InodeInner, idx: usize) -> Result<Self> {
        let (fs, bid) = Self::resolve_block(inner, idx)?;
        let page = if fs.super_block().has_journal() {
            fs.lock_metadata_page(bid)?
        } else {
            inner.page_cache().lock_page(idx)?
        };
        Ok(Self {
            page,
            limit: (inner.file_size() - idx * BLOCK_SIZE).min(BLOCK_SIZE),
        })
    }

    /// Locks a zero-filled page for a new directory block, possibly before EOF is updated.
    pub(super) fn lock_new(inner: &super::InodeInner, idx: usize) -> Result<Self> {
        let (fs, bid) = Self::resolve_block(inner, idx)?;
        let page = if fs.super_block().has_journal() {
            fs.lock_new_metadata_page(bid)?
        } else {
            inner.page_cache().lock_new_page(idx)?
        };
        Ok(Self {
            page,
            limit: BLOCK_SIZE,
        })
    }

    /// Edits directory records as part of `update`. The caller must keep
    /// the directory's inode locked so the block mapping stays stable.
    pub(super) fn edit(
        self,
        update: &mut MetadataUpdate<'_>,
        edit_fn: impl FnOnce(&Self) -> Result<()>,
    ) -> Result<()> {
        update.edit(&self.page, |_| edit_fn(&self))?
    }

    /// Clears a whole block when reusing a deleted entry that spans the block.
    pub(super) fn clear(&self) {
        debug_assert_eq!(self.limit, BLOCK_SIZE);
        self.page.writer().fill_zeros(BLOCK_SIZE);
    }

    /// Iterates over the directory entries while holding the page lock.
    pub(super) fn iter_entries(&self) -> DirEntryIter<'_> {
        let mut reader = self.page.reader();
        reader.limit(self.limit);
        DirEntryIter::new(reader)
    }

    /// Copies one block for a visitor that can fault or reenter the filesystem.
    pub(super) fn snapshot<'a>(&self, buf: &'a mut [u8]) -> Result<DirEntryIter<'a>> {
        self.page.read_bytes(0, &mut buf[..self.limit])?;
        Ok(DirEntryIter::new(VmReader::from(&buf[..self.limit])))
    }

    /// Writes a complete directory entry (header + name) at `entry_offset`.
    pub(super) fn write_entry(
        &self,
        entry_offset: usize,
        header: DirEntryHeader,
        name: &[u8],
    ) -> Result<()> {
        debug_assert_eq!(header.name_len as usize, name.len());
        debug_assert!(entry_offset + header.rec_len as usize <= self.limit);

        self.page.write_val(entry_offset, &header)?;
        if !name.is_empty() {
            self.page
                .write_bytes(entry_offset + Self::HEADER_LEN, name)?;
        }
        Ok(())
    }

    /// Deletes an entry and merges its `rec_len` into the predecessor if one exists.
    pub(super) fn delete_entry(&self, entry_offset: usize, entry_rec_len: usize) -> Result<()> {
        let entry_end_offset = entry_offset + entry_rec_len;
        if entry_rec_len == 0 || entry_end_offset > self.limit {
            return Err(errno!(EIO, "invalid dir entry rec_len for delete"));
        }

        // Walk from block-aligned start to find the predecessor entry.
        let mut current_entry_offset = 0;
        let mut prev_offset = None;

        while current_entry_offset < entry_offset {
            let header: DirEntryHeader = self
                .page
                .read_val(current_entry_offset)
                .map_err(|_| errno!(EIO, "dir entry header out of bounds"))?;
            let rec_len = header.rec_len as usize;
            if rec_len == 0 {
                return Err(errno!(EIO, "zero rec_len in dir entry chain"));
            }
            let next_entry_offset = current_entry_offset + rec_len;
            if next_entry_offset > self.limit {
                return Err(errno!(EIO, "dir entry chain exceeds block limit"));
            }
            prev_offset = Some(current_entry_offset);
            current_entry_offset = next_entry_offset;
        }

        if current_entry_offset != entry_offset {
            return Err(errno!(EIO, "dir entry chain offset mismatch"));
        }

        if let Some(prev_entry_offset) = prev_offset {
            let merged_rec_len = (entry_end_offset - prev_entry_offset) as u16;
            self.set_rec_len(prev_entry_offset, merged_rec_len)?;
        }

        self.set_inode(entry_offset, 0)?;
        Ok(())
    }

    /// Overwrites the inode number field at an entry offset.
    pub(super) fn set_inode(&self, entry_offset: usize, ino: Ext4Ino) -> Result<()> {
        self.page.write_val(entry_offset, &ino.to_le())?;
        Ok(())
    }

    /// Overwrites the `rec_len` field at an entry offset.
    pub(super) fn set_rec_len(&self, entry_offset: usize, rec_len: u16) -> Result<()> {
        let rec_len_offset = entry_offset + DirEntryHeader::REC_LEN_OFFSET;
        self.page.write_val(rec_len_offset, &rec_len.to_le())?;
        Ok(())
    }

    /// Overwrites the file type byte at an entry offset.
    pub(super) fn set_file_type(
        &self,
        entry_offset: usize,
        file_type: DirEntryFileType,
    ) -> Result<()> {
        let file_type_offset = entry_offset + DirEntryHeader::FILE_TYPE_OFFSET;
        self.page.write_val(file_type_offset, &(file_type as u8))?;
        Ok(())
    }

    /// Validates the mapping even when using the inode's page cache, which
    /// would otherwise read a hole or an unwritten extent as zeros.
    fn resolve_block(inner: &super::InodeInner, idx: usize) -> Result<(Arc<Ext4>, Ext4Bid)> {
        let mapping = inner.block_manager()?;
        let bid = mapping
            .lookup_readable_block(idx as Iblock)?
            .ok_or_else(|| errno!(EUCLEAN, "hole in directory"))?;
        Ok((mapping.fs()?, bid))
    }
}

/// An iterator over records in a locked directory block or its snapshot.
pub(super) struct DirEntryIter<'a> {
    block: VmReader<'a, Infallible>,
    /// Offset of the next entry in this block.
    cursor: usize,
    /// Reusable buffer for the current entry's name bytes.
    name_buf: [u8; NAME_MAX],
}

impl<'a> DirEntryIter<'a> {
    /// Reads the next entry and advances the iterator.
    ///
    /// Returns `(offset_within_block, DirEntry)` when an entry is found.
    /// The offset is relative to the start of the directory block.
    /// Deleted entries are returned with an empty `name`.
    ///
    /// The returned `name` borrows from the iterator's reusable buffer.
    pub(super) fn next_entry(&mut self) -> Result<Option<(usize, DirEntry<'_>)>> {
        let Some((entry_offset, header)) = self.next_entry_header()? else {
            return Ok(None);
        };

        let name = if header.ino != 0 {
            let name_len = header.name_len as usize;
            let name_offset = entry_offset + Self::HEADER_LEN;
            self.block
                .clone()
                .skip(name_offset)
                .read(&mut VmWriter::from(&mut self.name_buf[..name_len]));
            &self.name_buf[..name_len]
        } else {
            &[]
        };

        Ok(Some((entry_offset, DirEntry { header, name })))
    }

    /// Reads the next entry header and advances the iterator.
    ///
    /// Returns `(offset_within_block, DirEntryHeader)` when an entry is found.
    /// The offset is relative to the start of the directory block.
    pub(super) fn next_entry_header(&mut self) -> Result<Option<(usize, DirEntryHeader)>> {
        let end = self.block.remain();
        if self.cursor >= end {
            return Ok(None);
        }

        let header = self.read_header(self.cursor)?;
        let rec_len = header.rec_len as usize;
        let entry_offset = self.cursor;
        self.cursor += rec_len;

        Ok(Some((entry_offset, header)))
    }

    fn new(block: VmReader<'a, Infallible>) -> Self {
        Self {
            block,
            cursor: 0,
            name_buf: [0u8; NAME_MAX],
        }
    }

    /// Reads and validates a directory entry at a block-relative offset.
    fn read_header(&self, offset: usize) -> Result<DirEntryHeader> {
        let header: DirEntryHeader = self
            .block
            .clone()
            .skip(offset)
            .read_val()
            .map_err(|_| errno!(EIO, "failed to read dir entry header"))?;

        let end = self.block.remain();
        let rec_len = header.rec_len as usize;
        if (rec_len & DirEntryHeader::ALIGN_MASK) != 0 {
            return Err(errno!(
                EIO,
                "invalid dir entry: rec_len is not 4-byte aligned"
            ));
        }
        let name_len = header.name_len as usize;
        if name_len > NAME_MAX {
            return Err(errno!(EIO, "invalid dir entry: name_len exceeds NAME_MAX"));
        }
        if header.ino != 0 && name_len == 0 {
            return Err(errno!(EIO, "invalid dir entry: name_len is zero"));
        }
        if rec_len < DirEntryHeader::min_rec_len(name_len) as usize {
            return Err(errno!(
                EIO,
                "invalid dir entry: rec_len is smaller than required by name_len"
            ));
        }
        if offset + rec_len > end {
            return Err(errno!(
                EIO,
                "invalid dir entry: entry extends beyond block limit"
            ));
        }
        Ok(header)
    }

    const HEADER_LEN: usize = size_of::<DirEntryHeader>();
}

#[cfg(ktest)]
mod test {
    use ostd::prelude::*;

    use super::*;
    use crate::fs::ext4::test_utils::assert_errno;

    fn lock_block(page_cache: &PageCache) -> LockedDirBlock {
        LockedDirBlock {
            page: page_cache.lock_page(0).unwrap(),
            limit: BLOCK_SIZE,
        }
    }

    #[ktest]
    fn directory_entry_record_length_boundaries() {
        assert_eq!(DirEntryHeader::min_rec_len(0), 8);
        // 4-byte alignment: name_len 1..4 all round to 12.
        assert_eq!(DirEntryHeader::min_rec_len(1), 12);
        assert_eq!(DirEntryHeader::min_rec_len(2), 12);
        assert_eq!(DirEntryHeader::min_rec_len(3), 12);
        assert_eq!(DirEntryHeader::min_rec_len(4), 12);
        // name_len=5 crosses to next alignment bucket.
        assert_eq!(DirEntryHeader::min_rec_len(5), 16);
        // Maximum name length (255).
        assert_eq!(DirEntryHeader::min_rec_len(255), 264);
        // Verify alignment: result is always 4-byte aligned.
        for name_len in 0..=NAME_MAX {
            assert_eq!(DirEntryHeader::min_rec_len(name_len) % 4, 0);
        }
    }

    #[ktest]
    fn directory_iterator_rejects_zero_and_undersized_records() {
        let page_cache = PageCache::new_anon(BLOCK_SIZE).unwrap();
        let locked_block = lock_block(&page_cache);
        assert_errno!(locked_block.iter_entries().next_entry(), Errno::EIO);

        drop(locked_block);

        // Write a first entry with ino=2, rec_len=8, name_len=1, type=Dir, name='.'.
        // rec_len=8 is exactly the header size, which is too small for name_len=1
        // (`min_rec_len(1) == 12`), so validation should fail with EIO.
        let mut block = vec![0u8; BLOCK_SIZE];
        block[0..4].copy_from_slice(&2u32.to_le_bytes()); // ino
        block[4..6].copy_from_slice(&8u16.to_le_bytes()); // rec_len
        block[6] = 1; // name_len
        block[7] = 2; // file_type = Dir
        block[8] = b'.'; // name
        page_cache.write_bytes(0, &block).unwrap();

        let locked_block = lock_block(&page_cache);
        let mut iter = locked_block.iter_entries();
        assert_errno!(iter.next_entry(), Errno::EIO);
    }

    #[ktest]
    fn iter_valid_entries_ok() {
        let page_cache = PageCache::new_anon(BLOCK_SIZE).unwrap();
        let mut block = vec![0u8; BLOCK_SIZE];

        // Entry 1: ino=2, name=".", type=Dir, rec_len=12
        block[0..4].copy_from_slice(&2u32.to_le_bytes());
        block[4..6].copy_from_slice(&12u16.to_le_bytes());
        block[6] = 1; // name_len
        block[7] = DirEntryFileType::Dir as u8;
        block[8] = b'.';

        // Entry 2: ino=2, name="..", type=Dir, rec_len fills rest of block
        let rest = (BLOCK_SIZE - 12) as u16;
        block[12..16].copy_from_slice(&2u32.to_le_bytes());
        block[16..18].copy_from_slice(&rest.to_le_bytes());
        block[18] = 2; // name_len
        block[19] = DirEntryFileType::Dir as u8;
        block[20] = b'.';
        block[21] = b'.';

        page_cache.write_bytes(0, &block).unwrap();

        let locked_block = lock_block(&page_cache);
        let mut iter = locked_block.iter_entries();

        let (offset, entry) = iter.next_entry().unwrap().unwrap();
        assert_eq!(offset, 0);
        assert_eq!(entry.header.ino, 2);
        assert_eq!(entry.name, b".");
        assert_eq!(entry.header.file_type, DirEntryFileType::Dir as u8);

        let (offset, entry) = iter.next_entry().unwrap().unwrap();
        assert_eq!(offset, 12);
        assert_eq!(entry.header.ino, 2);
        assert_eq!(entry.name, b"..");

        assert!(iter.next_entry().unwrap().is_none());
    }

    #[ktest]
    fn iter_deleted_entry_yields_empty_name() {
        let page_cache = PageCache::new_anon(BLOCK_SIZE).unwrap();
        let mut block = vec![0u8; BLOCK_SIZE];

        // Deleted entry: ino=0, rec_len=BLOCK_SIZE (fills entire block)
        block[0..4].copy_from_slice(&0u32.to_le_bytes());
        block[4..6].copy_from_slice(&(BLOCK_SIZE as u16).to_le_bytes());
        block[6] = 0; // name_len
        block[7] = 0; // file_type

        page_cache.write_bytes(0, &block).unwrap();

        let locked_block = lock_block(&page_cache);
        let mut iter = locked_block.iter_entries();

        let (offset, entry) = iter.next_entry().unwrap().unwrap();
        assert_eq!(offset, 0);
        assert_eq!(entry.header.ino, 0);
        assert_eq!(entry.name, b"");

        assert!(iter.next_entry().unwrap().is_none());
    }
}
