// SPDX-License-Identifier: MPL-2.0

//! Directory operations for EXT2/EXT4 inodes.
//!
//! Directory state is stored as ext2 directory entries inside ordinary inode
//! data blocks. This module preserves the VFS-visible directory semantics for
//! lookup, creation, hard links, rename, removal, and iteration while keeping
//! directory entries and link counts consistent.

#![short_vis_path::add(ext4)]

mod dir_entry;

use self::dir_entry::{DOT_BYTE, DOT_DOT_BYTE, DirEntryFileType, DirEntryHeader, LockedDirBlock};
use super::{
    FileFlags, FilePerm, Inode, InodeInner, MAX_LINK_COUNT, NewInodeType,
    block_mapping::MappingChange,
};
use crate::fs::{
    ext4::{
        journal::{MetadataUpdate, UpdateKind},
        prelude::*,
        utils,
    },
    vfs::inode::MknodType,
};

impl Inode {
    /// Looks up a directory entry by name and returns the referenced inode.
    pub(in ext4) fn lookup(&self, name: &str) -> Result<Arc<Inode>> {
        let ino = {
            let inner = self.inner.read();
            inner.find_entry_info(name)?.ino
        };
        let fs = self.fs()?;
        fs.read_inode(ino)
    }

    /// Iterates directory entries starting at `offset` and feeds them to `visitor`.
    pub(in ext4) fn readdir_at(
        &self,
        offset: usize,
        visitor: &mut dyn DirentVisitor,
    ) -> Result<usize> {
        let result = self.visit_dir_entries(offset, visitor);
        self.set_atime(utils::now());
        result
    }

    /// Removes an empty sub-directory.
    pub(in ext4) fn rmdir(&self, name: &str, child: &Inode) -> Result<()> {
        let fs = self.fs()?;
        let mut update = fs.begin_update(UpdateKind::Unlink)?;
        let lock_targets = [self, child];

        // The `DirDentry.children` lock in the VFS layer keeps the parent
        // directory entry stable during this operation, so we only need to
        // lock all related inodes in order, without rechecking the lookup
        // result.
        let mut guards = MultiInodeInnerGuards::lock(&lock_targets);
        let child_inner = guards.inner_mut(child.ino());
        if child_inner.inode_type() != InodeType::Dir {
            return Err(errno!(ENOTDIR));
        }
        if !child_inner.empty_dir(child.ino()) {
            return Err(errno!(ENOTEMPTY));
        }

        child_inner.set_ctime(utils::now());
        child_inner.dec_link_count(2);

        if child_inner.link_count() == 0 {
            child_inner.write_back_inode_desc(&fs, child.ino())?;
            let _ = fs.remove_inode(child.ino());
        }

        let parent_inner = guards.inner_mut(self.ino());

        let entry_info = parent_inner.find_entry_info(name)?;
        debug_assert_eq!(entry_info.ino, child.ino);

        parent_inner.delete_entry(&mut update, &entry_info)?;
        parent_inner.dec_link_count(1);
        parent_inner.set_mtime_ctime(utils::now());

        guards.finish(update)
    }

    /// Creates a regular file, directory, or socket under this directory.
    pub(in ext4) fn create(
        &self,
        name: &str,
        type_: InodeType,
        perm: FilePerm,
    ) -> Result<Arc<Inode>> {
        let kind = match type_ {
            InodeType::File => NewInodeType::File,
            InodeType::Dir => NewInodeType::Dir,
            InodeType::Socket => NewInodeType::Socket,
            _ => return Err(errno!(EINVAL)),
        };

        self.create_initialized_child(name, kind, perm, |child, update| {
            if type_ == InodeType::Dir {
                let child_ino = child.ino();
                let mut child_inner = child.inner.write();
                child_inner.make_empty(update, child_ino, self.ino)?;
            }
            Ok(())
        })
    }

    /// Creates a device node or named pipe with its initial inode contents.
    pub(in ext4) fn mknod(
        &self,
        name: &str,
        type_: MknodType,
        perm: FilePerm,
    ) -> Result<Arc<Inode>> {
        // The extended on-disk encoding has 12 major and 20 minor bits.
        let kind = match type_ {
            MknodType::CharDevice(id) => NewInodeType::CharDevice(id.try_into()?),
            MknodType::BlockDevice(id) => NewInodeType::BlockDevice(id.try_into()?),
            MknodType::NamedPipe => NewInodeType::NamedPipe,
        };
        self.create_initialized_child(name, kind, perm, |_, _| Ok(()))
    }

    /// Adds a hard link in this directory to an existing non-directory inode.
    pub(in ext4) fn link(&self, old: &Inode, name: &str) -> Result<()> {
        let fs = self.fs()?;
        let mut update = fs.begin_update(UpdateKind::Directory)?;
        let dir_entry_file_type = DirEntryFileType::from(old.type_);
        let lock_targets = [self, old];
        let mut guards = MultiInodeInnerGuards::lock(&lock_targets);

        let old_link_count = guards.inner(old.ino()).link_count();
        if old_link_count == 0 {
            return Err(errno!(ENOENT, "the inode has no links"));
        }
        if old_link_count >= MAX_LINK_COUNT {
            return Err(errno!(EOVERFLOW));
        }

        let dir_inner = guards.inner_mut(self.ino());
        let slot = match dir_inner.prepare_dir_slot(&mut update, name.len()) {
            Ok(slot) => slot,
            Err(err) => {
                drop(guards);
                return update.finish_failed_allocation(err);
            }
        };
        dir_inner.add_entry(&mut update, &slot, name, old.ino, dir_entry_file_type)?;
        dir_inner.set_mtime_ctime(utils::now());

        let old_inner = guards.inner_mut(old.ino());
        old_inner.set_ctime(utils::now());
        old_inner.inc_link_count(1);
        guards.finish(update)
    }

    /// Removes a non-directory entry from this directory.
    pub(in ext4) fn unlink(&self, name: &str, child: &Inode) -> Result<()> {
        let fs = self.fs()?;
        let mut update = fs.begin_update(UpdateKind::Unlink)?;

        // The `DirDentry.children` lock in the VFS layer keeps the parent
        // directory entry stable during this operation, so we only need to
        // lock all related inodes in order, without rechecking the lookup
        // result.
        let lock_targets = [self, child];
        let mut guards = MultiInodeInnerGuards::lock(&lock_targets);

        let child_inner = guards.inner_mut(child.ino());
        if child_inner.inode_type() == InodeType::Dir {
            return Err(errno!(EISDIR));
        }

        let parent_inner = guards.inner_mut(self.ino());

        let entry_info = parent_inner.find_entry_info(name)?;
        debug_assert_eq!(entry_info.ino, child.ino);

        parent_inner.delete_entry(&mut update, &entry_info)?;
        parent_inner.set_mtime_ctime(utils::now());

        // Update timestamps before dropping the target link count.
        let child_inner = guards.inner_mut(child.ino());
        child_inner.set_ctime(utils::now());
        child_inner.dec_link_count(1);
        if child_inner.link_count() == 0 {
            child_inner.write_back_inode_desc(&fs, child.ino())?;
            let _ = fs.remove_inode(child.ino());
        }
        guards.finish(update)
    }

    /// Renames or moves an entry from this directory to directory referred by `new_dir_inode`.
    pub(in ext4) fn rename(
        &self,
        old_name: &str,
        old_inode: &Inode,
        new_dir_inode: &Inode,
        new_name: &str,
        replaced_inode: Option<&Inode>,
    ) -> Result<()> {
        // The `DirDentry.children` lock in the VFS layer keeps the parent
        // directory entry stable during this operation, so we only need to
        // lock all related inodes in order, without rechecking the lookup
        // result.
        let fs = self.fs()?;
        let mut update = fs.begin_update(UpdateKind::Directory)?;
        let lock_targets = [
            self as &Inode,
            new_dir_inode,
            old_inode,
            replaced_inode.unwrap_or(old_inode),
        ];
        let mut guards = MultiInodeInnerGuards::lock(&lock_targets);

        self.validate_rename_invariants(&guards, old_inode, replaced_inode)?;

        // Prepare the destination before changing either directory. Once
        // we start editing entries, a failure can leave a partial rename.
        let target = guards.inner_mut(new_dir_inode.ino);
        let file_type = DirEntryFileType::from(old_inode.type_);
        if replaced_inode.is_some() {
            target.overwrite_entry(&mut update, new_name, old_inode.ino, file_type)?;
        } else {
            let slot = match target.prepare_dir_slot(&mut update, new_name.len()) {
                Ok(slot) => slot,
                Err(err) => {
                    drop(guards);
                    return update.finish_failed_allocation(err);
                }
            };
            target.add_entry(&mut update, &slot, new_name, old_inode.ino, file_type)?;
        }

        self.finish_rename(
            &mut guards,
            &mut update,
            new_dir_inode,
            old_name,
            old_inode,
            replaced_inode,
        )?;

        guards.finish(update)
    }

    /// Creates a child inode, initializes it, and publishes its directory entry.
    pub(super) fn create_initialized_child(
        &self,
        name: &str,
        kind: NewInodeType,
        perm: FilePerm,
        init_child_fn: impl FnOnce(&Inode, &mut MetadataUpdate<'_>) -> Result<()>,
    ) -> Result<Arc<Inode>> {
        let type_ = kind.inode_type();
        let dir_entry_file_type = DirEntryFileType::from(type_);

        // The VFS dentry layer has already validated that `name` is absent.
        let fs = self.fs()?;
        let mut update = fs.begin_update(UpdateKind::Directory)?;
        let mut parent_inner = self.inner.write();
        let slot = parent_inner.find_dir_slot(name.len())?;

        // The new inode is not yet visible in the inode cache until
        // `insert_inode` below. This is safe because the VFS dentry
        // layer holds an `upread` guard on the children set, preventing
        // concurrent `create` / `lookup_via_fs` on this directory.
        // So the concurrent `lookup_via_fs` won't create a new `Arc<Inode>`
        // from `InodeDesc` and then insert it into inode cache.
        let child = update.create_inode(self.ino, kind, perm)?;
        let child_ino = child.ino();
        // Do not grow the parent before the child has been initialized.
        let result = init_child_fn(&child, &mut update).and_then(|_| match slot {
            Some(slot) => Ok(slot),
            None => parent_inner.grow_dir_block(&mut update),
        });
        let slot = match result {
            Ok(slot) => slot,
            Err(err) => {
                // A partially initialized child can own blocks. Make it a
                // recoverable orphan before Drop starts the reclaim handle.
                drop(parent_inner);
                let mut inner = child.inner.write();
                inner.set_link_count(0);
                inner.stage(&mut update, child_ino)?;
                drop(inner);
                update.finish()?;
                return Err(err);
            }
        };
        if let Err(err) =
            parent_inner.add_entry(&mut update, &slot, name, child_ino, dir_entry_file_type)
        {
            // A failed dirent edit cannot be published. Leave the journal
            // update unfinished and let the non-journaled path reclaim normally.
            child.inner.write().set_link_count(0);
            drop(parent_inner);
            drop(update);
            return Err(err);
        }

        // Link the child dir's `..` to parent dir.
        if type_ == InodeType::Dir {
            parent_inner.inc_link_count(1);
        }
        parent_inner.set_mtime_ctime(utils::now());
        child.inner.write().stage(&mut update, child_ino)?;
        parent_inner.stage(&mut update, self.ino)?;
        fs.insert_inode(child.clone());
        drop(parent_inner);
        update.finish()?;
        Ok(child)
    }

    fn visit_dir_entries(&self, offset: usize, visitor: &mut dyn DirentVisitor) -> Result<usize> {
        if self.type_ != InodeType::Dir {
            return Err(errno!(ENOTDIR));
        }
        let size = self.file_size();
        let min_rec_len = DirEntryHeader::min_rec_len(1) as usize;
        if size < min_rec_len || offset > size - min_rec_len {
            return Ok(0);
        }

        let start_block = offset / BLOCK_SIZE;
        let mut current_offset = offset;
        let mut buf = vec![0u8; BLOCK_SIZE];

        let total_blocks = size.div_ceil(BLOCK_SIZE);
        for block_idx in start_block..total_blocks {
            let block_offset = block_idx * BLOCK_SIZE;
            // A visitor may copy to a shared mapping. Release both the inode
            // and directory page locks before calling it.
            let mut entry_iter = {
                let inner = self.inner.read();
                if block_offset >= inner.file_size() {
                    break;
                }
                LockedDirBlock::lock(&inner, block_idx)?.snapshot(&mut buf)?
            };
            while let Some((entry_offset_in_block, entry)) = entry_iter.next_entry()? {
                let entry_offset = block_offset + entry_offset_in_block;
                let rec_len = entry.header.rec_len as usize;
                let next_offset = entry_offset + rec_len;

                if next_offset <= current_offset {
                    continue;
                }
                if entry_offset < current_offset {
                    current_offset = next_offset;
                    continue;
                }

                let ino = entry.header.ino;
                if ino != 0 {
                    let name = core::str::from_utf8(entry.name)
                        .map_err(|_| errno!(EIO, "invalid dir entry name"))?;
                    let dir_entry_file_type = DirEntryFileType::try_from(entry.header.file_type)
                        .unwrap_or(DirEntryFileType::Unknown);
                    let inode_type = InodeType::from(dir_entry_file_type);
                    if visitor
                        .visit(name, ino as u64, inode_type, next_offset)
                        .is_err()
                    {
                        return Ok(current_offset - offset);
                    }
                }

                current_offset = next_offset;
            }
        }

        Ok(current_offset - offset)
    }

    fn validate_rename_invariants(
        &self,
        guards: &MultiInodeInnerGuards,
        old_inode: &Inode,
        replaced_inode: Option<&Inode>,
    ) -> Result<()> {
        // A mismatched `..` indicates corruption. Check it before changing
        // either parent directory.
        if old_inode.type_ == InodeType::Dir {
            let old_inner = guards.inner(old_inode.ino());
            let parent_ino = old_inner.find_entry_info("..")?.ino;
            if parent_ino != self.ino {
                return Err(errno!(EIO, "dotdot entry inconsistent with source dir"));
            }
        }

        // Validate overwrite constraints.
        if let Some(replaced) = replaced_inode {
            let replaced_is_dir = replaced.type_ == InodeType::Dir;
            let old_is_dir = old_inode.type_ == InodeType::Dir;
            if old_is_dir && !replaced_is_dir {
                return Err(errno!(ENOTDIR));
            }
            if !old_is_dir && replaced_is_dir {
                return Err(errno!(EISDIR));
            }
            if replaced_is_dir {
                let replaced_inner = guards.inner(replaced.ino());
                if !replaced_inner.empty_dir(replaced.ino()) {
                    return Err(errno!(ENOTEMPTY));
                }
            }
        }

        Ok(())
    }

    /// Removes the source entry and updates the affected inodes after
    /// installing the destination entry.
    fn finish_rename(
        &self,
        guards: &mut MultiInodeInnerGuards,
        update: &mut MetadataUpdate<'_>,
        new_dir_inode: &Inode,
        old_name: &str,
        old_inode: &Inode,
        replaced_inode: Option<&Inode>,
    ) -> Result<()> {
        let old_is_dir = old_inode.type_ == InodeType::Dir;
        let has_replaced = replaced_inode.is_some();
        let is_same_dir = self.ino == new_dir_inode.ino;
        let fs = update.fs;

        if !is_same_dir {
            let new_dir_inner = guards.inner_mut(new_dir_inode.ino);
            if old_is_dir && !has_replaced {
                new_dir_inner.inc_link_count(1);
            }
            new_dir_inner.set_mtime_ctime(utils::now());
        }

        // Inserting the destination in the same directory may have split
        // the source entry, so look it up again before deleting it.
        let source_inner = guards.inner_mut(self.ino);
        let old_info = source_inner.find_entry_info(old_name)?;
        source_inner.delete_entry(update, &old_info)?;
        if old_is_dir && (!is_same_dir || has_replaced) {
            source_inner.dec_link_count(1);
        }
        source_inner.set_mtime_ctime(utils::now());

        // Update the replaced inode's link count.
        if let Some(replaced) = replaced_inode {
            let replaced_inner = guards.inner_mut(replaced.ino());
            replaced_inner.set_ctime(utils::now());
            if old_is_dir {
                replaced_inner.dec_link_count(1);
            }
            replaced_inner.dec_link_count(1);

            if replaced_inner.link_count() == 0 {
                replaced_inner.write_back_inode_desc(fs, replaced.ino())?;
                let _ = fs.remove_inode(replaced.ino());
            }
        }

        // Update the moved inode's metadata.
        let old_inner = guards.inner_mut(old_inode.ino());
        if old_is_dir && !is_same_dir {
            let dotdot_entry_info = old_inner.find_entry_info("..")?;
            old_inner.set_entry_target(
                update,
                &dotdot_entry_info,
                new_dir_inode.ino,
                DirEntryFileType::Dir,
            )?;
            old_inner.remove_flags(FileFlags::INDEX_DIR);
            old_inner.set_mtime_ctime(utils::now());
        } else {
            old_inner.set_ctime(utils::now());
        }

        Ok(())
    }
}

/// Information about a candidate directory entry slot.
#[derive(Clone, Copy, Debug)]
struct DirSlotInfo {
    /// Byte offset within the directory (block_idx * BLOCK_SIZE + offset_in_block).
    dir_offset: usize,
    /// Current `rec_len` of the candidate slot.
    slot_rec_len: usize,
    /// Minimal occupied length of the existing entry head (0 if slot is free).
    used_rec_len: usize,
    /// Whether to initialize a fresh page for this block.
    /// A deleted entry, even one spanning the whole block, reuses the existing page.
    needs_block_init: bool,
}

/// Located directory entry returned by `find_entry_info`.
#[derive(Clone, Copy, Debug)]
struct DirEntryInfo {
    /// Inode number of the located entry.
    ino: Ext4Ino,
    /// Byte offset of the entry within the directory.
    dir_offset: usize,
    /// `rec_len` of the entry.
    entry_rec_len: usize,
}

impl InodeInner {
    /// Initializes an empty directory with `.` and `..` entries.
    fn make_empty(
        &mut self,
        update: &mut MetadataUpdate<'_>,
        ino: Ext4Ino,
        parent_ino: Ext4Ino,
    ) -> Result<()> {
        // Allocate one block for the directory.
        self.prepare_write(update, 0, BLOCK_SIZE)?;
        let result = (|| {
            let block = LockedDirBlock::lock_new(self, 0)?;

            block.edit(update, |block| {
                // Write the `.` entry.
                let dot_header = DirEntryHeader {
                    ino: ino.to_le(),
                    rec_len: DirEntryHeader::min_rec_len(DOT_BYTE.len()).to_le(),
                    name_len: DOT_BYTE.len() as u8,
                    file_type: DirEntryFileType::Dir as u8,
                };
                block.write_entry(0, dot_header, DOT_BYTE)?;

                // Write the `..` entry.
                let dot_len = DirEntryHeader::min_rec_len(DOT_BYTE.len()) as usize;
                let dot_dot_header = DirEntryHeader {
                    ino: parent_ino.to_le(),
                    rec_len: ((BLOCK_SIZE - dot_len) as u16).to_le(),
                    name_len: DOT_DOT_BYTE.len() as u8,
                    file_type: DirEntryFileType::Dir as u8,
                };
                block.write_entry(dot_len, dot_dot_header, DOT_DOT_BYTE)
            })
        })();
        if let Err(err) = result {
            self.rollback_write(update, 0, BLOCK_SIZE);
            return Err(err);
        }
        self.set_file_size(BLOCK_SIZE);

        Ok(())
    }

    /// Overwrites an existing directory entry's inode and file type in place.
    fn overwrite_entry(
        &mut self,
        update: &mut MetadataUpdate<'_>,
        name: &str,
        new_ino: Ext4Ino,
        new_file_type: DirEntryFileType,
    ) -> Result<()> {
        let entry_info = self.find_entry_info(name)?;
        self.set_entry_target(update, &entry_info, new_ino, new_file_type)
    }

    /// Finds space for an entry before any directory records are modified.
    fn prepare_dir_slot(
        &mut self,
        update: &mut MetadataUpdate<'_>,
        name_len: usize,
    ) -> Result<DirSlotInfo> {
        match self.find_dir_slot(name_len)? {
            Some(slot) => Ok(slot),
            None => self.grow_dir_block(update),
        }
    }

    /// Checks whether this directory contains only `.` and `..` as live entries.
    fn empty_dir(&self, self_ino: Ext4Ino) -> bool {
        if self.inode_type() != InodeType::Dir {
            return false;
        }

        let file_size = self.file_size();
        let data_blocks = file_size.div_ceil(BLOCK_SIZE);

        for block_idx in 0..data_blocks {
            let Ok(block) = LockedDirBlock::lock(self, block_idx) else {
                return false;
            };
            let mut entry_iter = block.iter_entries();

            loop {
                let entry = match entry_iter.next_entry() {
                    Ok(Some((_, entry))) => entry,
                    Ok(None) => break,
                    Err(_) => return false,
                };

                if entry.header.ino == 0 {
                    continue;
                }

                let name = entry.name;
                if name == DOT_BYTE {
                    if entry.header.ino != self_ino {
                        return false;
                    }
                    continue;
                }
                if name == DOT_DOT_BYTE {
                    continue;
                }
                return false;
            }
        }

        true
    }

    /// Finds a reusable slot for a directory entry name of `name_len` bytes.
    ///
    /// Returns `None` if existing directory blocks have no reusable space. The
    /// returned slot may be a deleted entry or the spare tail of a live entry.
    fn find_dir_slot(&self, name_len: usize) -> Result<Option<DirSlotInfo>> {
        if self.inode_type() != InodeType::Dir {
            return Err(errno!(ENOTDIR));
        }

        let new_rec_len = DirEntryHeader::min_rec_len(name_len) as usize;
        debug_assert!(new_rec_len <= BLOCK_SIZE);

        let file_size = self.file_size();
        let data_blocks = file_size.div_ceil(BLOCK_SIZE);

        for block_idx in 0..data_blocks {
            let block_offset = block_idx * BLOCK_SIZE;
            let block = LockedDirBlock::lock(self, block_idx)?;
            let mut entry_iter = block.iter_entries();

            while let Some((entry_offset, header)) = entry_iter.next_entry_header()? {
                let ino = header.ino;
                let rec_len = header.rec_len as usize;

                let used_rec_len = if ino == 0 {
                    0
                } else {
                    DirEntryHeader::min_rec_len(header.name_len as usize) as usize
                };

                // Free entry can be reused, occupied entry can be split.
                if (ino == 0 && rec_len >= new_rec_len)
                    || (ino != 0 && rec_len >= used_rec_len + new_rec_len)
                {
                    return Ok(Some(DirSlotInfo {
                        dir_offset: block_offset + entry_offset,
                        slot_rec_len: rec_len,
                        used_rec_len,
                        needs_block_init: false,
                    }));
                }
            }
        }

        Ok(None)
    }

    /// Grows the directory by one data block.
    fn grow_dir_block(&mut self, update: &mut MetadataUpdate<'_>) -> Result<DirSlotInfo> {
        let old_size = self.file_size();
        if !old_size.is_multiple_of(BLOCK_SIZE) {
            return Err(errno!(EUCLEAN, "unaligned directory size"));
        }
        let new_size = old_size + BLOCK_SIZE;
        let change = match self.prepare_write(update, old_size, new_size) {
            Ok(change) => change,
            Err(err) => {
                // A single-block allocation cannot publish a partial range.
                // Only the earlier page cache growth needs to be undone.
                self.resize_page_cache(old_size, new_size)
                    .inspect_err(|_| update.abort_journal())?;
                return Err(err);
            }
        };
        self.set_file_size(new_size);

        Ok(DirSlotInfo {
            dir_offset: old_size,
            slot_rec_len: BLOCK_SIZE,
            used_rec_len: 0,
            needs_block_init: change == MappingChange::Changed,
        })
    }

    /// Writes a new entry into the selected slot through `PageCache`.
    fn add_entry(
        &self,
        update: &mut MetadataUpdate<'_>,
        slot: &DirSlotInfo,
        name: &str,
        ino: Ext4Ino,
        file_type: DirEntryFileType,
    ) -> Result<()> {
        debug_assert_ne!(ino, 0);

        let name_bytes = name.as_bytes();
        let entry_rec_len = DirEntryHeader::min_rec_len(name_bytes.len()) as usize;
        debug_assert!(entry_rec_len <= slot.slot_rec_len);

        let idx = slot.dir_offset / BLOCK_SIZE;
        let block = if slot.needs_block_init {
            LockedDirBlock::lock_new(self, idx)?
        } else {
            LockedDirBlock::lock(self, idx)?
        };
        block.edit(update, |block| {
            let offset = slot.dir_offset % BLOCK_SIZE;
            if slot.used_rec_len != 0 {
                debug_assert!(slot.used_rec_len < slot.slot_rec_len);
                // When splitting, update the predecessor's rec_len first.
                block.set_rec_len(offset, slot.used_rec_len as u16)?;
            } else if !slot.needs_block_init && slot.slot_rec_len == BLOCK_SIZE {
                // A deleted entry can span an existing, still journaled block.
                block.clear();
            }
            let entry_rec_len = slot.slot_rec_len - slot.used_rec_len;
            let header = DirEntryHeader {
                ino: ino.to_le(),
                rec_len: (entry_rec_len as u16).to_le(),
                name_len: name_bytes.len() as u8,
                file_type: file_type as u8,
            };
            block.write_entry(offset + slot.used_rec_len, header, name_bytes)
        })
    }

    /// Locate a target entry by name for `delete`/`set_entry_target` operations.
    fn find_entry_info(&self, name: &str) -> Result<DirEntryInfo> {
        if self.inode_type() != InodeType::Dir {
            return Err(errno!(ENOTDIR));
        }

        let file_size = self.file_size();
        let name_bytes = name.as_bytes();

        for block_idx in 0..file_size.div_ceil(BLOCK_SIZE) {
            let block_offset = block_idx * BLOCK_SIZE;
            let block = LockedDirBlock::lock(self, block_idx)?;
            let mut entry_iter = block.iter_entries();
            while let Some((entry_offset, entry)) = entry_iter.next_entry()? {
                let ino = entry.header.ino;
                if ino == 0 || entry.name != name_bytes {
                    continue;
                }
                return Ok(DirEntryInfo {
                    ino,
                    dir_offset: block_offset + entry_offset,
                    entry_rec_len: entry.header.rec_len as usize,
                });
            }
        }

        Err(errno!(ENOENT))
    }

    /// Deletes a located entry by zeroing inode and merging `rec_len`.
    fn delete_entry(&self, update: &mut MetadataUpdate<'_>, target: &DirEntryInfo) -> Result<()> {
        let block_base = (target.dir_offset / BLOCK_SIZE) * BLOCK_SIZE;
        let block_idx = block_base / BLOCK_SIZE;
        let entry_offset = target.dir_offset - block_base;

        let block = LockedDirBlock::lock(self, block_idx)?;
        block.edit(update, |block| {
            block.delete_entry(entry_offset, target.entry_rec_len)
        })
    }

    /// Updates a located directory entry's inode and file type.
    fn set_entry_target(
        &self,
        update: &mut MetadataUpdate<'_>,
        entry: &DirEntryInfo,
        new_ino: Ext4Ino,
        new_file_type: DirEntryFileType,
    ) -> Result<()> {
        let block_base = (entry.dir_offset / BLOCK_SIZE) * BLOCK_SIZE;
        let block_idx = block_base / BLOCK_SIZE;
        let entry_offset = entry.dir_offset - block_base;

        let block = LockedDirBlock::lock(self, block_idx)?;
        block.edit(update, |block| {
            block.set_inode(entry_offset, new_ino)?;
            block.set_file_type(entry_offset, new_file_type)
        })
    }
}

const MAX_MULTI_INODE_LOCKS: usize = 4;

struct MultiInodeInnerGuards<'a> {
    entries: [Option<(u32, RwMutexWriteGuard<'a, InodeInner>)>; MAX_MULTI_INODE_LOCKS],
    len: usize,
}

impl<'a> MultiInodeInnerGuards<'a> {
    /// Acquires `inner.write()` locks on deduplicated inodes in ascending ino order.
    fn lock(inodes: &[&'a Inode]) -> Self {
        let mut sorted_inodes: [Option<&'a Inode>; MAX_MULTI_INODE_LOCKS] =
            [None; MAX_MULTI_INODE_LOCKS];
        let count = inodes.len().min(MAX_MULTI_INODE_LOCKS);
        for (i, inode) in inodes.iter().take(count).enumerate() {
            sorted_inodes[i] = Some(*inode);
        }
        sorted_inodes[..count].sort_by_key(|opt| opt.unwrap().ino);

        let mut entries: [Option<(u32, RwMutexWriteGuard<'a, InodeInner>)>; MAX_MULTI_INODE_LOCKS] =
            [None, None, None, None];
        let mut len = 0;
        let mut prev_ino = None;
        for slot in sorted_inodes.iter().take(count).flatten() {
            if prev_ino == Some(slot.ino) {
                continue;
            }
            prev_ino = Some(slot.ino);
            entries[len] = Some((slot.ino, slot.inner.write()));
            len += 1;
        }
        Self { entries, len }
    }

    fn finish(mut self, mut update: MetadataUpdate<'_>) -> Result<()> {
        for (ino, inner) in self.entries[..self.len].iter_mut().flatten() {
            inner.stage(&mut update, *ino)?;
        }
        drop(self);
        update.finish()
    }

    fn inner(&self, ino: Ext4Ino) -> &InodeInner {
        let (_, guard) = self.entries[..self.len]
            .iter()
            .flatten()
            .find(|(entry_ino, _)| *entry_ino == ino)
            .expect("requested inode inner lock must be held");
        guard
    }

    fn inner_mut(&mut self, ino: Ext4Ino) -> &mut InodeInner {
        let (_, guard) = self.entries[..self.len]
            .iter_mut()
            .flatten()
            .find(|(entry_ino, _)| *entry_ino == ino)
            .expect("requested inode inner lock must be held");
        guard
    }
}

#[cfg(ktest)]
mod test {
    use ostd::prelude::ktest;

    use super::*;
    use crate::fs::ext4::{
        inode::test::read_raw_inode_from_disk,
        test_utils::{assert_errno, create_file, default_fixture},
    };

    #[ktest]
    fn unlink_retains_inode_slot_until_last_owner_drop() {
        let (f, root) = default_fixture();

        // User-visible open/unlink behavior is covered by ext/open_unlink.c.
        // Here retain the inode slot, raw fields, and cache error transitions.
        let old = create_file(&root, "old");
        let old_ino = old.ino();
        let payload = vec![0x6au8; BLOCK_SIZE];
        let mut payload_reader = VmReader::from(payload.as_slice()).to_fallible();
        old.write_direct_at(0, &mut payload_reader).unwrap();

        let free_blocks_before = f.fs.super_block().read_state().free_blocks_count();
        root.unlink("old", old.as_ref()).unwrap();
        assert_errno!(f.fs.read_inode(old_ino), Errno::ESTALE);
        assert!(f.fs.block_group(0).is_inode_allocated(old_ino).unwrap());

        f.fs.sync_all().unwrap();
        let raw_before_drop = read_raw_inode_from_disk(&f, old_ino);
        assert_eq!(raw_before_drop.link_count, 0);
        assert_eq!(raw_before_drop.dtime, 0);
        assert_ne!(raw_before_drop.sector_count, 0);

        drop(old);
        f.fs.sync_all().unwrap();
        assert_errno!(f.fs.read_inode(old_ino), Errno::ENOENT);
        assert!(!f.fs.block_group(0).is_inode_allocated(old_ino).unwrap());
        let raw_after_drop = read_raw_inode_from_disk(&f, old_ino);
        assert_eq!(raw_after_drop.link_count, 0);
        assert_eq!(raw_after_drop.sector_count, 0);
        assert_eq!(raw_after_drop.block[0], 0);
        assert_eq!(
            f.fs.super_block().read_state().free_blocks_count(),
            free_blocks_before + 1
        );
    }
}
