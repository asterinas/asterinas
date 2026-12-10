// SPDX-License-Identifier: MPL-2.0

//! Directory entry lookup and resumable iteration in EROFS directories.
//!
//! Lookup uses two binary searches: block first names select a candidate block,
//! then the candidate's entries are searched for the requested name.
//!
//! VFS [`Inode::lookup()`](crate::fs::vfs::inode::Inode::lookup) calls
//! [`ErofsInode::lookup()`], which selects the block, finds the entry, and loads its
//! target through [`Erofs::lookup_inode()`](super::super::fs::Erofs::lookup_inode).
//! VFS [`FileOps::readdir_at()`](crate::fs::vfs::inode::FileOps::readdir_at) calls
//! [`ErofsInode::readdir_at()`], which visits
//! entries in order and records the next byte offset for a later call to resume.
//! These paths read blocks through the inode data cache, parse them into
//! [`CheckedDirBlock`], and translate directory-entry types to VFS inode types.
//!
//! Reference: <https://github.com/gregkh/linux/blob/v7.3.8/fs/erofs/namei.c>
//! Reference: <https://github.com/gregkh/linux/blob/v7.3.8/fs/erofs/dir.c>

use ostd::mm::VmWriter;

use super::{
    super::ondisk::{
        dir_entry::{self, CheckedDirBlock, DirEntryType},
        super_block,
    },
    ErofsInode,
};
use crate::{
    fs::{file::InodeType, utils::DirentVisitor},
    prelude::{Arc, Result, errno, vec},
};

impl ErofsInode {
    /// Visits entries starting at `offset_bytes` and returns the number of
    /// directory bytes advanced.
    ///
    /// The visitor receives the resume offset after each entry, or the directory
    /// size after the final entry.
    ///
    /// If iteration fails after visiting any entries, returns the byte advance
    /// through the last successful visit.
    pub(in super::super) fn readdir_at(
        &self,
        offset_bytes: usize,
        visitor: &mut dyn DirentVisitor,
    ) -> Result<usize> {
        if self.inode_desc().inode_type() != InodeType::Dir {
            return Err(errno!(ENOTDIR));
        }
        let mut resume_offset_bytes = None;
        let visit_result = self.visit_dir_entries(offset_bytes, visitor, &mut resume_offset_bytes);
        if let Some(next_offset_bytes) = resume_offset_bytes {
            return Ok(next_offset_bytes - offset_bytes);
        }
        visit_result?;
        Ok(0)
    }

    /// Looks up a name and loads its target inode from the directory entry.
    pub(in super::super) fn lookup(&self, name: &str) -> Result<Arc<Self>> {
        if self.inode_desc().inode_type() != InodeType::Dir {
            return Err(errno!(ENOTDIR));
        }
        let name_bytes = name.as_bytes();
        let candidate_block = self.find_dir_block(name_bytes)?;
        let entry = candidate_block
            .as_ref()
            .and_then(|block| block.find_entry(name_bytes))
            .ok_or(errno!(ENOENT))?;
        let fs = self.file_system()?;
        fs.lookup_inode(entry.nid())
    }

    /// Finds the last block whose first name sorts at or before the lookup name.
    fn find_dir_block(&self, name: &[u8]) -> Result<Option<CheckedDirBlock>> {
        let block_count = self
            .inode_desc()
            .size_bytes()
            .div_ceil(super_block::SUPPORTED_BLOCK_SIZE_BYTES);
        let (mut lower_bound, mut upper_bound) = (0, block_count);
        let mut candidate_block = None;
        while lower_bound < upper_bound {
            let middle = lower_bound + (upper_bound - lower_bound) / 2;
            let dir_block = self.read_dir_block(middle)?;
            if dir_block.first_name() <= name {
                lower_bound = middle + 1;
                candidate_block = Some(dir_block);
            } else {
                upper_bound = middle;
            }
        }
        Ok(candidate_block)
    }

    /// Visits entries from `offset_bytes`, recording the next offset after each successful visit.
    fn visit_dir_entries(
        &self,
        offset_bytes: usize,
        visitor: &mut dyn DirentVisitor,
        resume_offset_bytes: &mut Option<usize>,
    ) -> Result<()> {
        let directory_size_bytes = self.inode_desc().size_bytes();
        let mut position_bytes = offset_bytes;
        while position_bytes < directory_size_bytes {
            let block_index = position_bytes / super_block::SUPPORTED_BLOCK_SIZE_BYTES;
            let block_start_bytes = block_index * super_block::SUPPORTED_BLOCK_SIZE_BYTES;
            let dir_block = self.read_dir_block(block_index)?;
            let block_end_bytes = block_start_bytes + dir_block.len_bytes();
            let entry_count = dir_block.entry_count();
            let within_block_bytes = position_bytes - block_start_bytes;
            let mut entry_index =
                within_block_bytes.div_ceil(dir_entry::DIRECTORY_ENTRY_SIZE_BYTES);
            // Offsets beyond the record table have no entry to visit; resume at the next block.
            if entry_index >= entry_count {
                position_bytes = block_end_bytes;
                continue;
            }
            while let Some(entry) = dir_block.entry(entry_index) {
                let next_index = entry_index + 1;
                // The last record resumes at the next block, or at directory EOF.
                let next_position_bytes = if next_index == entry_count {
                    block_end_bytes
                } else {
                    block_start_bytes + next_index * dir_entry::DIRECTORY_ENTRY_SIZE_BYTES
                };
                let name = core::str::from_utf8(entry.name())
                    .map_err(|_| errno!(EOPNOTSUPP, "erofs directory name is not UTF-8"))?;
                let inode_type = dir_entry_inode_type(entry.file_type());
                visitor.visit(name, entry.nid(), inode_type, next_position_bytes)?;
                *resume_offset_bytes = Some(next_position_bytes);
                position_bytes = next_position_bytes;
                entry_index = next_index;
            }
        }
        Ok(())
    }

    /// Reads and parses a directory block, ending the final block at the directory's logical size.
    fn read_dir_block(&self, block_index: usize) -> Result<CheckedDirBlock> {
        let start_bytes = block_index * super_block::SUPPORTED_BLOCK_SIZE_BYTES;
        let len_bytes = (self.inode_desc().size_bytes() - start_bytes)
            .min(super_block::SUPPORTED_BLOCK_SIZE_BYTES);
        let mut bytes = vec![0; len_bytes];
        {
            let mut writer = VmWriter::from(bytes.as_mut_slice()).to_fallible();
            self.data_cache
                .as_vmo()
                .read(start_bytes, &mut writer, None)?;
        }
        CheckedDirBlock::parse(bytes)
    }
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
