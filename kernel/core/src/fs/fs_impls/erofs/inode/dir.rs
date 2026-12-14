// SPDX-License-Identifier: MPL-2.0

//! Directory lookup and iteration for EROFS inodes.
//!
//! EROFS stores sorted directory entries inside ordinary inode data blocks (see
//! [`dir_entry`] for the on-disk block layout). This module reads entries and names
//! on demand from the inode's [`PageCache`] through [`DirBlock`] using a reusable
//! stack buffer:
//! - [`ErofsInode::lookup()`]: two-level binary search (across block first names,
//!   then within the candidate block).
//! - [`ErofsInode::readdir_at()`]: resumable iteration keyed by directory byte
//!   offset (`block_offset + entry_idx * DIR_ENTRY_SIZE`, advancing to `block_end`
//!   after a block's final entry).
//!
//! Reference: <https://elixir.bootlin.com/linux/v7.3.8/source/fs/erofs/namei.c>
//! Reference: <https://elixir.bootlin.com/linux/v7.3.8/source/fs/erofs/dir.c>

#![short_vis_path::add(erofs)]

use core::cmp::Ordering;

use ostd::mm::VmWriter;

use super::{
    super::ondisk::{
        dir_entry::{self, DirEntryType, RawDirEntry},
        super_block,
    },
    ErofsInode,
};
use crate::{
    fs::{
        file::InodeType,
        utils::{self, DirentVisitor},
    },
    prelude::{Arc, FromZeros, IntoBytes, Result, errno},
    vm::page_cache::PageCache,
};

const BLOCK_SIZE: usize = super_block::SUPPORTED_BLOCK_SIZE;

// The last name may have a terminating NUL immediately after NAME_MAX bytes.
type NameBuf = [u8; utils::NAME_MAX + 1];

impl ErofsInode {
    /// Visits directory entries starting at byte `offset` and returns how many bytes
    /// the directory cursor advanced.
    ///
    /// If an error occurs after at least one entry has been visited, returns the
    /// progress up to the last visited entry instead of the error.
    pub(in erofs) fn readdir_at(
        &self,
        offset: usize,
        visitor: &mut dyn DirentVisitor,
    ) -> Result<usize> {
        if self.inode_desc().inode_type() != InodeType::Dir {
            return Err(errno!(ENOTDIR));
        }

        let mut next_offset = None;
        let visit_result = self.visit_dir_entries(offset, visitor, &mut next_offset);
        if let Some(next_offset) = next_offset {
            return Ok(next_offset - offset);
        }
        visit_result?;
        Ok(0)
    }

    /// Looks up a name and loads its target inode from the directory entry.
    pub(in erofs) fn lookup(&self, name: &str) -> Result<Arc<Self>> {
        if self.inode_desc().inode_type() != InodeType::Dir {
            return Err(errno!(ENOTDIR));
        }

        let name_bytes = name.as_bytes();
        let block_count = self.inode_desc().size().div_ceil(BLOCK_SIZE);
        let mut name_buf = NameBuf::new_zeroed();
        let (mut low, mut high) = (0, block_count);
        let mut candidate_block = None;
        while low < high {
            let mid = low + (high - low) / 2;
            let dir_block = self.open_dir_block(mid)?;
            let first_name = dir_block.read_name(
                dir_block.first_entry,
                dir_block.next_entry(0)?,
                &mut name_buf,
            )?;
            match first_name.cmp(name_bytes) {
                Ordering::Equal => {
                    return self
                        .file_system()?
                        .lookup_inode(dir_block.first_entry.nid());
                }
                Ordering::Less => {
                    low = mid + 1;
                    candidate_block = Some(dir_block);
                }
                Ordering::Greater => high = mid,
            }
        }

        let block = candidate_block.ok_or_else(|| errno!(ENOENT))?;
        let nid = block
            .find_by_name(name_bytes, &mut name_buf)?
            .ok_or_else(|| errno!(ENOENT))?;
        self.file_system()?.lookup_inode(nid)
    }

    /// Visits entries from `offset`, recording the next offset after each successful visit.
    fn visit_dir_entries(
        &self,
        offset: usize,
        visitor: &mut dyn DirentVisitor,
        next_offset: &mut Option<usize>,
    ) -> Result<()> {
        let dir_size = self.inode_desc().size();
        let mut pos = offset;
        let mut name_buf = NameBuf::new_zeroed();
        while pos < dir_size {
            let block = self.open_dir_block(pos / BLOCK_SIZE)?;
            let start_entry_idx = (pos - block.offset).div_ceil(dir_entry::DIR_ENTRY_SIZE);
            block.visit_entries(start_entry_idx, &mut name_buf, visitor, next_offset)?;
            pos = block.offset + block.len;
        }
        Ok(())
    }

    /// Opens the directory block at `block_idx`, bounded by the directory's logical end.
    fn open_dir_block(&self, block_idx: usize) -> Result<DirBlock<'_>> {
        let cache = self.data_cache().ok_or_else(|| errno!(EIO))?;
        let offset = block_idx * BLOCK_SIZE;
        let len = (self.inode_desc().size() - offset).min(BLOCK_SIZE);
        DirBlock::new(cache, offset, len)
    }
}

/// A directory block backed by the inode's page cache, decoded on demand.
struct DirBlock<'a> {
    /// Inode data page cache containing this directory block.
    cache: &'a PageCache,
    /// Byte offset of this block within the directory inode.
    offset: usize,
    /// Valid byte length of this block (may be shorter than `BLOCK_SIZE` at EOF).
    len: usize,
    /// First entry of this block, cached on open to derive `entry_count` and avoid re-reading.
    first_entry: RawDirEntry,
}

impl<'a> DirBlock<'a> {
    fn new(cache: &'a PageCache, offset: usize, len: usize) -> Result<Self> {
        let first_entry = read_entry(cache, offset, len.min(dir_entry::DIR_ENTRY_SIZE))?;
        let first_name_offset = first_entry.name_offset();
        // A nonempty table followed by a name implies the first entry is complete.
        if first_name_offset == 0
            || !first_name_offset.is_multiple_of(dir_entry::DIR_ENTRY_SIZE)
            || first_name_offset >= len
        {
            return Err(errno!(EUCLEAN));
        }
        Ok(Self {
            cache,
            offset,
            len,
            first_entry,
        })
    }

    /// Visits entries starting at `start_idx`, updating `next_offset` after each accepted entry.
    fn visit_entries(
        &self,
        start_idx: usize,
        name_buf: &mut NameBuf,
        visitor: &mut dyn DirentVisitor,
        next_offset: &mut Option<usize>,
    ) -> Result<()> {
        let entry_count = self.entry_count();
        if start_idx >= entry_count {
            return Ok(());
        }

        let mut entry = self.entry_at(start_idx)?;
        for entry_idx in start_idx..entry_count {
            let next_entry = self.next_entry(entry_idx)?;
            let name = self.read_name(entry, next_entry, name_buf)?;
            let name = core::str::from_utf8(name)
                .map_err(|_| errno!(EOPNOTSUPP, "erofs directory name is not UTF-8"))?;

            let next_pos = if next_entry.is_some() {
                self.offset + (entry_idx + 1) * dir_entry::DIR_ENTRY_SIZE
            } else {
                self.offset + self.len
            };
            visitor.visit(
                name,
                entry.nid(),
                dir_entry_inode_type(entry.file_type()),
                next_pos,
            )?;
            *next_offset = Some(next_pos);

            if let Some(next_entry) = next_entry {
                entry = next_entry;
            }
        }
        Ok(())
    }

    /// Searches entries `1..entry_count` for `name` (entry 0 was already compared).
    fn find_by_name(&self, name: &[u8], name_buf: &mut NameBuf) -> Result<Option<u64>> {
        let (mut low, mut high) = (1, self.entry_count());
        while low < high {
            let mid = low + (high - low) / 2;
            let entry = self.entry_at(mid)?;
            let mid_name = self.read_name(entry, self.next_entry(mid)?, name_buf)?;
            match mid_name.cmp(name) {
                Ordering::Less => low = mid + 1,
                Ordering::Greater => high = mid,
                Ordering::Equal => return Ok(Some(entry.nid())),
            }
        }
        Ok(None)
    }

    fn next_entry(&self, entry_idx: usize) -> Result<Option<RawDirEntry>> {
        if entry_idx + 1 == self.entry_count() {
            return Ok(None);
        }
        self.entry_at(entry_idx + 1).map(Some)
    }

    fn entry_at(&self, entry_idx: usize) -> Result<RawDirEntry> {
        if entry_idx == 0 {
            return Ok(self.first_entry);
        }
        read_entry(
            self.cache,
            self.offset + entry_idx * dir_entry::DIR_ENTRY_SIZE,
            dir_entry::DIR_ENTRY_SIZE,
        )
    }

    fn entry_count(&self) -> usize {
        self.first_entry.name_offset() / dir_entry::DIR_ENTRY_SIZE
    }

    fn read_name<'buf>(
        &self,
        entry: RawDirEntry,
        next_entry: Option<RawDirEntry>,
        name_buf: &'buf mut NameBuf,
    ) -> Result<&'buf [u8]> {
        let start = entry.name_offset();
        let end = next_entry.map_or(self.len, RawDirEntry::name_offset);
        if start < self.first_entry.name_offset() || start >= end || end > self.len {
            return Err(errno!(EUCLEAN));
        }

        let raw_len = end - start;
        if next_entry.is_some() && raw_len > utils::NAME_MAX {
            return Err(errno!(EUCLEAN));
        }
        let read_len = raw_len.min(name_buf.len());
        read_dir_bytes(self.cache, self.offset + start, &mut name_buf[..read_len])?;
        let name = if next_entry.is_some() {
            &name_buf[..read_len]
        } else {
            let name_len = name_buf[..read_len]
                .iter()
                .position(|&byte| byte == 0)
                .unwrap_or(read_len);
            if name_len == 0 || name_len > utils::NAME_MAX {
                return Err(errno!(EUCLEAN));
            }
            &name_buf[..name_len]
        };

        if name.contains(&b'/') || name.contains(&0) {
            return Err(errno!(EUCLEAN));
        }
        Ok(name)
    }
}

fn read_entry(cache: &PageCache, offset: usize, len: usize) -> Result<RawDirEntry> {
    let mut entry = RawDirEntry::new_zeroed();
    read_dir_bytes(cache, offset, &mut entry.as_mut_bytes()[..len])?;
    Ok(entry)
}

fn read_dir_bytes(cache: &PageCache, offset: usize, dst: &mut [u8]) -> Result<()> {
    let len = dst.len();
    let mut writer = VmWriter::from(dst).to_fallible();
    cache.read_buffered_with_len(offset, &mut writer, len, None)?;
    Ok(())
}

fn dir_entry_inode_type(file_type: DirEntryType) -> InodeType {
    match file_type {
        DirEntryType::Unknown => InodeType::Unknown,
        DirEntryType::File => InodeType::File,
        DirEntryType::Dir => InodeType::Dir,
        DirEntryType::CharDevice => InodeType::CharDevice,
        DirEntryType::BlockDevice => InodeType::BlockDevice,
        DirEntryType::NamedPipe => InodeType::NamedPipe,
        DirEntryType::Socket => InodeType::Socket,
        DirEntryType::SymLink => InodeType::SymLink,
    }
}
