// SPDX-License-Identifier: MPL-2.0

#![expect(dead_code)]
#![expect(unused_variables)]

use core::{cmp::Ordering, time::Duration};

pub(super) use align_ext::AlignExt;
use aster_block::{
    BLOCK_SIZE, SECTOR_SIZE,
    bio::{BioCompleteFn, BioDirection, BioSegment, BioStatus},
    id::{Bid, BlockId},
};
use io_util::batch::IoBatch;
use ostd::mm::{VmIo, io::util::HasVmReaderWriter};

use super::{
    constants::*,
    dentry::{
        Checksum, DENTRY_SIZE, ExfatDentry, ExfatDentrySet, ExfatFileDentry, ExfatName,
        RawExfatDentry,
    },
    fat::{ClusterAllocator, ClusterID, ExfatChainPosition, FatChainFlags},
    fs::{EXFAT_ROOT_INO, ExfatMountOptions},
    utils::{DosTimestamp, make_hash_index},
};
use crate::{
    fs::{
        exfat::{
            bitmap::ExfatBitmap, dentry::ExfatDentryIterator, fat::ExfatChain, fs::ExfatFs,
            upcase_table::ExfatUpcaseTable,
        },
        file::{InodeMode, InodeType, StatusFlags, SyncMode, mkmod},
        utils::DirentVisitor,
        vfs::{
            file_system::FileSystem,
            inode::{Extension, FileOps, Inode, Metadata, MknodType, RenameMode, SymbolicLink},
            path::Dentry,
        },
    },
    prelude::*,
    process::{Gid, Uid},
    vm::page_cache::{BlockAsPageCacheBackend, ErrorRecord, PageCache, Readahead, VmoHandle},
};

/// Inode number
pub(crate) type Ino = u64;

bitflags! {
    #[derive(Clone, Copy, Debug)]
    pub(crate) struct FatAttr: u16 {
        /// This inode is read only.
        const READONLY  = 0x0001;
        /// This inode is hidden. This attribute is not supported in our implementation.
        const HIDDEN    = 0x0002;
        /// This inode belongs to the OS. This attribute is not supported in our implementation.
        const SYSTEM    = 0x0004;
        /// This inode represents a volume. This attribute is not supported in our implementation.
        const VOLUME    = 0x0008;
        /// This inode represents a directory.
        const DIRECTORY = 0x0010;
        /// This file has been touched since the last DOS backup was performed on it. This attribute is not supported in our implementation.
        const ARCHIVE   = 0x0020;
    }
}

impl FatAttr {
    /// Convert attribute bits and a mask to the UNIX mode.
    fn make_mode(&self, mount_option: ExfatMountOptions, mode: InodeMode) -> InodeMode {
        let mut ret = mode;
        if self.contains(FatAttr::READONLY) && !self.contains(FatAttr::DIRECTORY) {
            ret.remove(mkmod!(a+w));
        }
        if self.contains(FatAttr::DIRECTORY) {
            ret.remove(InodeMode::from_bits_truncate(mount_option.fs_dmask));
        } else {
            ret.remove(InodeMode::from_bits_truncate(mount_option.fs_fmask));
        }
        ret
    }
}

#[derive(Debug)]
pub(crate) struct ExfatInode {
    inner: RwMutex<ExfatInodeInner>,
    local_error_record: Arc<ErrorRecord>,
    fs_error_record: Arc<ErrorRecord>,
    extension: Extension,
}

#[derive(Debug)]
struct ExfatInodeInner {
    /// Inode number.
    ino: Ino,

    /// Dentry set position in its parent directory.
    dentry_set_position: ExfatChainPosition,
    /// Dentry set size in bytes.
    dentry_set_size: usize,
    /// The entry number of the dentry.
    dentry_entry: u32,
    /// Inode type, File or Dir.
    inode_type: InodeType,

    attr: FatAttr,

    /// Start position on disk, this is undefined if the allocated size is 0.
    start_chain: ExfatChain,

    /// Valid size of the file.
    size: usize,
    /// Allocated size, for directory, size is always equal to size_allocated.
    size_allocated: usize,

    /// Access time, updated after reading.
    atime: DosTimestamp,
    /// Modification time, updated only on write.
    mtime: DosTimestamp,
    /// Metadata change time.
    ctime: DosTimestamp,
    /// Creation time.
    crtime: DosTimestamp,

    /// Number of sub inodes.
    num_sub_inodes: u32,
    /// Number of sub inodes that are directories.
    num_sub_dirs: u32,

    /// ExFAT uses UTF-16 encoding, rust use utf-8 for string processing.
    name: ExfatName,

    /// Flag for whether the inode is deleted.
    is_deleted: bool,

    /// The hash of its parent inode.
    parent_hash: usize,

    /// A pointer to exFAT fs.
    fs: Weak<ExfatFs>,

    /// Important: To enlarge the page_cache, we need to update the page_cache size before we update the size of inode, to avoid extra data read.
    /// To shrink the page_cache, we need to update the page_cache size after we update the size of inode, to avoid extra data write.
    page_cache: PageCache,
}

impl BlockAsPageCacheBackend for ExfatInode {
    fn local_error_record(&self) -> Option<&Arc<ErrorRecord>> {
        Some(&self.local_error_record)
    }

    fn fs_error_record(&self) -> &Arc<ErrorRecord> {
        &self.fs_error_record
    }

    fn submit_read_bio(
        &self,
        idx: usize,
        bio_segment: BioSegment,
        complete_fn: BioCompleteFn,
        io_batch: &mut IoBatch,
    ) -> Result<()> {
        let inner = self.inner.read();
        if inner.size_allocated <= idx * PAGE_SIZE {
            return Err(errno!(EINVAL, "invalid read size"));
        } else if inner.size <= idx * PAGE_SIZE {
            drop(inner);
            (complete_fn)(BioStatus::Zeros);
            return Ok(());
        }
        let fs = inner.fs();
        let sector_id = inner.get_sector_id(idx * PAGE_SIZE / fs.sector_size())?;
        fs.block_device().read_blocks_async(
            BlockId::from_offset(sector_id * inner.fs().sector_size()),
            vec![bio_segment],
            Some(complete_fn),
            io_batch,
        )?;
        Ok(())
    }

    fn submit_write_bio(
        &self,
        idx: usize,
        bio_segment: BioSegment,
        complete_fn: BioCompleteFn,
        io_batch: &mut IoBatch,
    ) -> Result<()> {
        let inner = self.inner.read();
        if inner.size_allocated <= idx * PAGE_SIZE {
            return Err(errno!(EINVAL, "invalid write size"));
        }
        let fs = inner.fs();
        let sector_id = inner.get_sector_id(idx * PAGE_SIZE / fs.sector_size())?;
        fs.block_device().write_blocks_async(
            BlockId::from_offset(sector_id * inner.fs().sector_size()),
            vec![bio_segment],
            Some(complete_fn),
            io_batch,
        )?;
        Ok(())
    }
}

impl ExfatInodeInner {
    /// The hash_value to index inode. This should be unique in the whole fs.
    /// Currently use dentry set physical position as hash value except for root(0).
    fn hash_index(&self) -> usize {
        if self.ino == EXFAT_ROOT_INO {
            return ROOT_INODE_HASH;
        }

        make_hash_index(
            self.dentry_set_position.0.cluster_id(),
            self.dentry_set_position.1 as u32,
        )
    }

    fn get_parent_inode(&self) -> Option<Arc<ExfatInode>> {
        //FIXME: What if parent inode is evicted? How can I find it?
        self.fs().find_opened_inode(self.parent_hash)
    }

    /// Get physical sector id from logical sector id for this Inode.
    fn get_sector_id(&self, sector_id: usize) -> Result<usize> {
        let chain_offset = self
            .start_chain
            .walk_to_cluster_at_offset(sector_id * self.fs().sector_size())?;

        let sect_per_cluster = self.fs().super_block().sect_per_cluster as usize;
        let cluster_id = sector_id / sect_per_cluster;
        let cluster = self.get_physical_cluster((sector_id / sect_per_cluster) as ClusterID)?;

        let sec_offset = sector_id % (self.fs().super_block().sect_per_cluster as usize);
        Ok(self.fs().cluster_to_off(cluster) / self.fs().sector_size() + sec_offset)
    }

    /// Get the physical cluster id from the logical cluster id in the inode.
    fn get_physical_cluster(&self, logical: ClusterID) -> Result<ClusterID> {
        let chain = self.start_chain.walk(logical)?;
        Ok(chain.cluster_id())
    }

    /// The number of clusters allocated.
    fn num_clusters(&self) -> u32 {
        self.start_chain.num_clusters()
    }

    fn nr_sectors_allocated(&self) -> usize {
        (self.num_clusters() as usize)
            .checked_mul(self.fs().cluster_size() / SECTOR_SIZE)
            .expect("exfat allocated size overflow")
    }

    fn is_sync(&self) -> bool {
        false
    }

    fn fs(&self) -> Arc<ExfatFs> {
        self.fs.upgrade().unwrap()
    }

    /// Only valid for directory, check if the dir is empty.
    fn is_empty_dir(&self) -> Result<bool> {
        if !self.inode_type.is_directory() {
            return Err(errno!(ENOTDIR));
        }
        Ok(self.num_sub_inodes == 0)
    }

    fn make_mode(&self) -> InodeMode {
        self.attr
            .make_mode(self.fs().mount_option(), InodeMode::all())
    }

    fn count_num_sub_inode_and_dir(&self, fs_guard: &MutexGuard<()>) -> Result<(usize, usize)> {
        if !self.start_chain.is_current_cluster_valid() {
            return Ok((0, 0));
        }

        let iterator = ExfatDentryIterator::new(&self.page_cache, 0, Some(self.size))?;
        let mut sub_inodes = 0;
        let mut sub_dirs = 0;
        for dentry_result in iterator {
            let dentry = dentry_result?;
            if let ExfatDentry::File(file) = dentry {
                sub_inodes += 1;
                if FatAttr::from_bits_truncate(file.attribute).contains(FatAttr::DIRECTORY) {
                    sub_dirs += 1;
                }
            }
        }
        Ok((sub_inodes, sub_dirs))
    }

    /// Resize current inode to new_size.
    /// The `size_allocated` field in inode can be enlarged, while the `size` field will not.
    fn resize(&mut self, new_size: usize, fs_guard: &MutexGuard<()>) -> Result<()> {
        let fs = self.fs();
        let cluster_size = fs.cluster_size();

        let num_clusters = self.num_clusters();
        let new_num_clusters = (new_size.align_up(cluster_size) / cluster_size) as u32;

        let sync = self.is_sync();

        match new_num_clusters.cmp(&num_clusters) {
            Ordering::Greater => {
                // New clusters should be allocated.
                self.start_chain
                    .extend_clusters(new_num_clusters - num_clusters, sync)?;
            }
            Ordering::Less => {
                // Some exist clusters should be truncated.
                self.start_chain
                    .remove_clusters_from_tail(num_clusters - new_num_clusters, sync)?;
                if new_size < self.size {
                    // Valid data is truncated.
                    self.size = new_size;
                }
            }
            _ => {}
        };
        self.size_allocated = new_size;

        Ok(())
    }

    /// Update inode information back to the disk to sync this inode.
    /// Should lock the file system before calling this function.
    fn write_inode(&self, sync: bool, fs_guard: &MutexGuard<()>) -> Result<()> {
        // Root dir should not be updated.
        if self.ino == EXFAT_ROOT_INO {
            return Ok(());
        }

        // If the inode or its parent is already unlinked, there is no need for updating it.
        if self.is_deleted || !self.dentry_set_position.0.is_current_cluster_valid() {
            return Ok(());
        }

        let parent = self.get_parent_inode().unwrap_or_else(|| unimplemented!());
        let parent_inner = parent.inner.read();

        // Need to read the latest dentry set from parent inode.

        let mut dentry_set = ExfatDentrySet::read_from(
            &parent_inner.page_cache,
            self.dentry_entry as usize * DENTRY_SIZE,
        )?;

        let mut file_dentry = dentry_set.get_file_dentry();
        let mut stream_dentry = dentry_set.get_stream_dentry();

        file_dentry.attribute = self.attr.bits();

        file_dentry.create_utc_offset = self.crtime.utc_offset;
        file_dentry.create_date = self.crtime.date;
        file_dentry.create_time = self.crtime.time;
        file_dentry.create_time_cs = self.crtime.increment_10ms;

        file_dentry.modify_utc_offset = self.mtime.utc_offset;
        file_dentry.modify_date = self.mtime.date;
        file_dentry.modify_time = self.mtime.time;
        file_dentry.modify_time_cs = self.mtime.increment_10ms;

        file_dentry.access_utc_offset = self.atime.utc_offset;
        file_dentry.access_date = self.atime.date;
        file_dentry.access_time = self.atime.time;

        stream_dentry.valid_size = self.size as u64;
        stream_dentry.size = self.size_allocated as u64;
        stream_dentry.start_cluster = self.start_chain.cluster_id();
        stream_dentry.flags = self.start_chain.flags().bits();

        dentry_set.set_file_dentry(&file_dentry);
        dentry_set.set_stream_dentry(&stream_dentry);
        dentry_set.update_checksum();

        //Update the page cache of parent inode.
        let start_off = self.dentry_entry as usize * DENTRY_SIZE;
        let bytes = dentry_set.to_le_bytes();

        parent_inner.page_cache.write_bytes(start_off, &bytes)?;
        if sync {
            parent_inner
                .page_cache
                .flush_range(start_off..start_off + bytes.len())?;
        }

        Ok(())
    }

    /// Read all sub-inodes from the given position(offset) in this directory.
    /// The number of inodes to read is given by dir_cnt.
    /// Return (the new offset after read, the number of sub-inodes read).
    fn visit_sub_inodes(
        &self,
        offset: usize,
        dir_cnt: usize,
        visitor: &mut dyn DirentVisitor,
        fs_guard: &MutexGuard<()>,
    ) -> Result<(usize, usize)> {
        if !self.inode_type.is_directory() {
            return Err(errno!(ENOTDIR));
        }
        if dir_cnt == 0 {
            return Ok((offset, 0));
        }

        let fs = self.fs();
        let cluster_size = fs.cluster_size();

        let mut iter = ExfatDentryIterator::new(&self.page_cache, offset, None)?;

        let mut dir_read = 0;
        let mut current_off = offset;

        // We need to skip empty or deleted dentry.
        while dir_read < dir_cnt {
            let dentry_result = iter.next();

            if dentry_result.is_none() {
                return Err(errno!(ENOENT, "inode data not available"));
            }

            let dentry = dentry_result.unwrap()?;

            if let ExfatDentry::File(file) = dentry {
                if let Ok(dentry_set_size) =
                    self.visit_sub_inode(&file, &mut iter, current_off, visitor, fs_guard)
                {
                    current_off += dentry_set_size;
                    dir_read += 1;
                } else {
                    return Ok((current_off, dir_read));
                }
            } else {
                current_off += DENTRY_SIZE;
            }
        }

        Ok((current_off, dir_read))
    }

    /// Visit a sub-inode at offset. Return the dentry-set size of the sub-inode.
    /// Dirent visitor will extract information from the inode.
    fn visit_sub_inode(
        &self,
        file_dentry: &ExfatFileDentry,
        iter: &mut ExfatDentryIterator,
        offset: usize,
        visitor: &mut dyn DirentVisitor,
        fs_guard: &MutexGuard<()>,
    ) -> Result<usize> {
        if !self.inode_type.is_directory() {
            return Err(errno!(ENOTDIR));
        }
        let fs = self.fs();
        let cluster_size = fs.cluster_size();

        let dentry_position = self.start_chain.walk_to_cluster_at_offset(offset)?;

        if let Some(child_inode) = fs.find_opened_inode(make_hash_index(
            dentry_position.0.cluster_id(),
            dentry_position.1 as u32,
        )) {
            // Inode already exists.
            let child_inner = child_inode.inner.read();

            for i in 0..(child_inner.dentry_set_size / DENTRY_SIZE - 1) {
                let dentry_result = iter.next();
                if dentry_result.is_none() {
                    return Err(errno!(ENOENT, "inode data not available"));
                }
                dentry_result.unwrap()?;
            }
            visitor.visit(
                &child_inner.name.to_string(),
                child_inner.ino,
                child_inner.inode_type,
                offset,
            )?;

            Ok(child_inner.dentry_set_size)
        } else {
            // Otherwise, create a new node and insert it to hash map.
            let ino = fs.alloc_inode_number();
            let child_inode = ExfatInode::read_from_iterator(
                fs.clone(),
                offset / DENTRY_SIZE,
                dentry_position,
                file_dentry,
                iter,
                self.hash_index(),
                fs_guard,
            )?;
            let _ = fs.insert_inode(child_inode.clone());
            let child_inner = child_inode.inner.read();

            visitor.visit(
                &child_inner.name.to_string(),
                ino,
                child_inner.inode_type,
                offset,
            )?;
            Ok(child_inner.dentry_set_size)
        }
    }

    /// Look up a target with "name", cur inode represent a dir.
    /// Return (target inode, dentries start offset, dentry set size).
    /// No inode should hold the write lock.
    fn lookup_by_name(
        &self,
        target_name: &str,
        case_sensitive: bool,
        fs_guard: &MutexGuard<()>,
    ) -> Result<Arc<ExfatInode>> {
        let fs = self.fs();

        let target_upcase = if !case_sensitive {
            fs.upcase_table().lock().str_to_upcase(target_name)?
        } else {
            target_name.to_string()
        };

        // FIXME: This isn't expected by the compiler.
        #[expect(non_local_definitions)]
        impl DirentVisitor for Vec<(String, usize)> {
            fn visit(
                &mut self,
                name: &str,
                ino: u64,
                type_: InodeType,
                offset: usize,
            ) -> Result<()> {
                self.push((name.into(), offset));
                Ok(())
            }
        }

        let mut name_and_offsets: Vec<(String, usize)> = vec![];
        self.visit_sub_inodes(
            0,
            self.num_sub_inodes as usize,
            &mut name_and_offsets,
            fs_guard,
        )?;

        for (name, offset) in name_and_offsets {
            let name_upcase = if !case_sensitive {
                fs.upcase_table().lock().str_to_upcase(&name)?
            } else {
                name
            };

            if name_upcase.eq(&target_upcase) {
                let chain_off = self.start_chain.walk_to_cluster_at_offset(offset)?;
                let hash = make_hash_index(chain_off.0.cluster_id(), chain_off.1 as u32);
                let inode = fs.find_opened_inode(hash).unwrap();

                return Ok(inode.clone());
            }
        }
        Err(errno!(ENOENT))
    }

    fn delete_associated_secondary_clusters(
        &mut self,
        dentry: &ExfatDentry,
        fs_guard: &MutexGuard<()>,
    ) -> Result<()> {
        let fs = self.fs();
        let cluster_size = fs.cluster_size();
        match dentry {
            ExfatDentry::VendorAlloc(inner) => {
                if !fs.is_valid_cluster(inner.start_cluster) {
                    return Ok(());
                }
                let num_to_free = (inner.size as usize / cluster_size) as u32;
                ExfatChain::new(
                    self.fs.clone(),
                    inner.start_cluster,
                    Some(num_to_free),
                    FatChainFlags::ALLOC_POSSIBLE,
                )?
                .remove_clusters_from_tail(num_to_free, self.is_sync())?;
            }
            ExfatDentry::GenericSecondary(inner) => {
                if !fs.is_valid_cluster(inner.start_cluster) {
                    return Ok(());
                }
                let num_to_free = (inner.size as usize / cluster_size) as u32;
                ExfatChain::new(
                    self.fs.clone(),
                    inner.start_cluster,
                    Some(num_to_free),
                    FatChainFlags::ALLOC_POSSIBLE,
                )?
                .remove_clusters_from_tail(num_to_free, self.is_sync())?;
            }
            _ => {}
        };
        Ok(())
    }

    fn free_all_clusters(&mut self, fs_guard: &MutexGuard<()>) -> Result<()> {
        let num_clusters = self.num_clusters();
        self.start_chain
            .remove_clusters_from_tail(num_clusters, self.is_sync())
    }

    fn sync_metadata(&self, fs_guard: &MutexGuard<()>) -> Result<()> {
        self.fs().bitmap().lock().sync()?;
        self.write_inode(true, fs_guard)?;
        Ok(())
    }

    fn sync_data(&self, fs_guard: &MutexGuard<()>) -> Result<()> {
        self.page_cache.flush_range(0..self.size)?;
        Ok(())
    }

    fn sync_all(&self, fs_guard: &MutexGuard<()>) -> Result<()> {
        self.sync_metadata(fs_guard)?;
        self.sync_data(fs_guard)?;
        Ok(())
    }

    /// Update the metadata for current directory after a delete.
    /// Set is_dir if the deleted file is a directory.
    fn update_metadata_for_delete(&mut self, is_dir: bool) {
        self.num_sub_inodes -= 1;
        if is_dir {
            self.num_sub_dirs -= 1;
        }
    }

    fn update_atime(&mut self) -> Result<()> {
        self.atime = DosTimestamp::now()?;
        Ok(())
    }

    fn update_atime_mtime_and_ctime(&mut self) -> Result<()> {
        let now = DosTimestamp::now()?;
        self.atime = now;
        self.mtime = now;
        self.ctime = now;
        Ok(())
    }
}

impl ExfatInode {
    fn read_at(
        &self,
        offset: usize,
        writer: &mut VmWriter,
        readahead: Option<&Readahead>,
    ) -> Result<usize> {
        let inner = self.inner.upread();
        if inner.inode_type.is_directory() {
            return Err(errno!(EISDIR));
        }
        let (read_off, read_len) = {
            let file_size = inner.size;
            let start = file_size.min(offset);
            let end = file_size.min(offset + writer.avail());
            (start, end - start)
        };
        inner
            .page_cache
            .read_buffered_with_len(read_off, writer, read_len, readahead)?;

        inner.upgrade().update_atime()?;
        Ok(read_len)
    }

    // The offset and the length of buffer must be multiples of the block size.
    fn read_direct_at(&self, offset: usize, writer: &mut VmWriter) -> Result<usize> {
        let inner = self.inner.upread();
        if inner.inode_type.is_directory() {
            return Err(errno!(EISDIR));
        }
        if !is_block_aligned(offset) || !is_block_aligned(writer.avail()) {
            return Err(errno!(EINVAL, "not block-aligned"));
        }

        let sector_size = inner.fs().sector_size();

        let (read_off, read_len) = {
            let file_size = inner.size;
            let start = file_size.min(offset).align_down(sector_size);
            let end = file_size
                .min(offset + writer.avail())
                .align_down(sector_size);
            (start, end - start)
        };

        inner
            .page_cache
            .flush_range(read_off..read_off + read_len)?;

        let bio_segment = BioSegment::alloc(1, BioDirection::FromDevice);

        let start_pos = inner.start_chain.walk_to_cluster_at_offset(read_off)?;
        let cluster_size = inner.fs().cluster_size();
        let mut cur_cluster = start_pos.0.clone();
        let mut cur_offset = start_pos.1;
        for _ in Bid::from_offset(read_off)..Bid::from_offset(read_off + read_len) {
            let physical_bid =
                Bid::from_offset(cur_cluster.cluster_id() as usize * cluster_size + cur_offset);
            inner
                .fs()
                .block_device()
                .read_blocks(physical_bid, vec![bio_segment.clone()])?;
            bio_segment.reader().unwrap().read_fallible(writer)?;

            cur_offset += BLOCK_SIZE;
            if cur_offset >= cluster_size {
                cur_cluster = cur_cluster.walk(1)?;
                cur_offset %= BLOCK_SIZE;
            }
        }

        inner.upgrade().update_atime()?;
        Ok(read_len)
    }

    fn write_at(&self, offset: usize, reader: &mut VmReader) -> Result<usize> {
        let write_len = reader.remain();
        // We need to obtain the fs lock to resize the file.
        let new_size = {
            let mut inner = self.inner.write();
            if inner.inode_type.is_directory() {
                return Err(errno!(EISDIR));
            }

            if write_len == 0 {
                return Ok(0);
            }

            let file_size = inner.size;
            let file_allocated_size = inner.size_allocated;
            let new_size = offset + write_len;
            let fs = inner.fs();
            let fs_guard = fs.lock();
            if new_size > file_size {
                if new_size > file_allocated_size {
                    inner.resize(new_size, &fs_guard)?;
                }
                inner.page_cache.resize(new_size, file_size)?;
            }
            new_size.max(file_size)
        };

        // Locks released here, so that file write can be parallelized.
        let inner = self.inner.upread();
        inner.page_cache.write(offset, reader)?;

        // Update timestamps and size.
        {
            let mut inner = inner.upgrade();

            inner.update_atime_mtime_and_ctime()?;
            inner.size = new_size;
        }

        let inner = self.inner.read();

        // Write data back.
        if inner.is_sync() {
            let fs = inner.fs();
            let fs_guard = fs.lock();
            inner.sync_all(&fs_guard)?;
        }

        Ok(write_len)
    }

    fn write_direct_at(&self, offset: usize, reader: &mut VmReader) -> Result<usize> {
        let write_len = reader.remain();
        let inner = self.inner.upread();
        if inner.inode_type.is_directory() {
            return Err(errno!(EISDIR));
        }
        if write_len == 0 {
            return Ok(0);
        }
        if !is_block_aligned(offset) || !is_block_aligned(write_len) {
            return Err(errno!(EINVAL, "not block-aligned"));
        }

        let file_size = inner.size;
        let file_allocated_size = inner.size_allocated;
        let end_offset = offset + write_len;

        let start = offset.min(file_size);
        let end = end_offset.min(file_size);

        inner.page_cache.invalidate_range(start..end)?;

        // TODO: If some pages in the write range have been mapped, we need to fallback to
        // writing with the page cache.

        // FIXME: There may be some concurrent write operations to the page cache happening
        // in parallel here, which could lead to a race condition. However, due to the current
        // design limitations of exfat, it is not possible to acquire the inner write lock in
        // advance, because the page cache flush operation needs to acquire the backend lock,
        // and the backend here is the inode itself.

        let mut inner = inner.upgrade();

        if end_offset > file_size {
            let fs = inner.fs();
            let fs_guard = fs.lock();
            if end_offset > file_allocated_size {
                inner.resize(end_offset, &fs_guard)?;
            }
            inner.page_cache.resize(end_offset, file_size)?;
        }
        let new_size = file_size.max(end_offset);

        let inner = inner.downgrade();

        let bio_segment = BioSegment::alloc(1, BioDirection::ToDevice);
        let start_pos = inner.start_chain.walk_to_cluster_at_offset(offset)?;
        let cluster_size = inner.fs().cluster_size();
        let mut cur_cluster = start_pos.0.clone();
        let mut cur_offset = start_pos.1;
        for _ in Bid::from_offset(offset)..Bid::from_offset(end_offset) {
            bio_segment.writer().unwrap().write_fallible(reader)?;
            let physical_bid =
                Bid::from_offset(cur_cluster.cluster_id() as usize * cluster_size + cur_offset);
            let fs = inner.fs();
            fs.block_device()
                .write_blocks(physical_bid, vec![bio_segment.clone()])?;

            cur_offset += BLOCK_SIZE;
            if cur_offset >= cluster_size {
                cur_cluster = cur_cluster.walk(1)?;
                cur_offset %= BLOCK_SIZE;
            }
        }

        {
            let mut inner = inner.upgrade();
            inner.update_atime_mtime_and_ctime()?;
            inner.size = new_size;

            // Evict pages that may have been brought in by concurrent readahead.
            // Downgrade the lock to avoid deadlock with readahead, which may hold page locks
            // while acquiring an inode read lock in `submit_read_bio()`.
            let inner = inner.downgrade();
            inner.page_cache.evict_range(start..end_offset)?;
        }

        let inner = self.inner.read();
        // Sync this inode since size has changed.
        if inner.is_sync() {
            let fs = inner.fs();
            let fs_guard = fs.lock();
            inner.sync_metadata(&fs_guard)?;
        }

        Ok(write_len)
    }

    // TODO: Should be called when inode is evicted from fs.
    pub(super) fn reclaim_space(&self) -> Result<()> {
        let inner = self.inner.write();
        let fs = inner.fs();
        let fs_guard = fs.lock();
        let mut inner = self.inner.write();
        let old_size = inner.size;
        inner.page_cache.resize(0, old_size)?;
        inner.resize(0, &fs_guard)?;
        Ok(())
    }

    pub(super) fn hash_index(&self) -> usize {
        self.inner.read().hash_index()
    }

    pub(super) fn is_deleted(&self) -> bool {
        self.inner.read().is_deleted
    }

    pub(super) fn build_root_inode(
        fs_weak: Weak<ExfatFs>,
        root_chain: ExfatChain,
    ) -> Result<Arc<ExfatInode>> {
        let fs = fs_weak.upgrade().unwrap();
        let sb = fs.super_block();

        let root_cluster = sb.root_dir;

        let dentry_set_size = 0;

        let attr = FatAttr::DIRECTORY;

        let inode_type = InodeType::Dir;

        let timestamp = DosTimestamp::now()?;

        let size = root_chain.num_clusters() as usize * sb.cluster_size as usize;

        let name = ExfatName::new();
        let inode = Arc::new_cyclic(|weak_self| ExfatInode {
            inner: RwMutex::new(ExfatInodeInner {
                ino: EXFAT_ROOT_INO,
                dentry_set_position: ExfatChainPosition::default(),
                dentry_set_size: 0,
                dentry_entry: 0,
                inode_type,
                attr,
                start_chain: root_chain,
                size,
                size_allocated: size,
                atime: timestamp,
                mtime: timestamp,
                ctime: timestamp,
                crtime: timestamp,
                num_sub_inodes: 0,
                num_sub_dirs: 0,
                name,
                is_deleted: false,
                parent_hash: 0,
                fs: fs_weak,
                page_cache: PageCache::new_with_backend(size, weak_self.clone() as _).unwrap(),
            }),
            local_error_record: Arc::new(ErrorRecord::default()),
            fs_error_record: fs.fs_error_record().clone(),
            extension: Extension::new(),
        });

        let inner = inode.inner.upread();
        let fs = inner.fs();
        let fs_guard = fs.lock();

        let num_sub_inode_dir: (usize, usize) = inner.count_num_sub_inode_and_dir(&fs_guard)?;

        let mut inode_inner = inner.upgrade();

        inode_inner.num_sub_inodes = num_sub_inode_dir.0 as u32;
        inode_inner.num_sub_dirs = num_sub_inode_dir.1 as u32;

        Ok(inode.clone())
    }

    fn build_from_dentry_set(
        fs: Arc<ExfatFs>,
        dentry_set: &ExfatDentrySet,
        dentry_set_position: ExfatChainPosition,
        dentry_entry: u32,
        parent_hash: usize,
        fs_guard: &MutexGuard<()>,
    ) -> Result<Arc<ExfatInode>> {
        const EXFAT_MINIMUM_DENTRY: usize = 3;

        let ino = fs.alloc_inode_number();

        if dentry_set.len() < EXFAT_MINIMUM_DENTRY {
            return Err(errno!(EINVAL, "invalid dentry length"));
        }

        let dentry_set_size = dentry_set.len() * DENTRY_SIZE;

        let fs_weak = Arc::downgrade(&fs);

        let file = dentry_set.get_file_dentry();
        let attr = FatAttr::from_bits_truncate(file.attribute);

        let inode_type = if attr.contains(FatAttr::DIRECTORY) {
            InodeType::Dir
        } else {
            InodeType::File
        };

        let crtime = DosTimestamp::new(
            file.create_time,
            file.create_date,
            file.create_time_cs,
            file.create_utc_offset,
        )?;
        let mtime = DosTimestamp::new(
            file.modify_time,
            file.modify_date,
            file.modify_time_cs,
            file.modify_utc_offset,
        )?;
        let atime = DosTimestamp::new(
            file.access_time,
            file.access_date,
            0,
            file.access_utc_offset,
        )?;

        let stream = dentry_set.get_stream_dentry();
        let size = stream.valid_size as usize;
        let size_allocated = stream.size as usize;

        if attr.contains(FatAttr::DIRECTORY) && size != size_allocated {
            return Err(errno!(
                EINVAL,
                "allocated_size and valid_size can only be different for files!"
            ));
        }

        let chain_flag = FatChainFlags::from_bits_truncate(stream.flags);
        let start_cluster = stream.start_cluster;
        let num_clusters = size_allocated.align_up(fs.cluster_size()) / fs.cluster_size();

        let start_chain = ExfatChain::new(
            fs_weak.clone(),
            start_cluster,
            Some(num_clusters as u32),
            chain_flag,
        )?;

        let name = dentry_set.get_name(fs.upcase_table())?;
        let inode = Arc::new_cyclic(|weak_self| ExfatInode {
            inner: RwMutex::new(ExfatInodeInner {
                ino,
                dentry_set_position,
                dentry_set_size,
                dentry_entry,
                inode_type,
                attr,
                start_chain,
                size,
                size_allocated,
                atime,
                mtime,
                ctime: mtime,
                crtime,
                num_sub_inodes: 0,
                num_sub_dirs: 0,
                name,
                is_deleted: false,
                parent_hash,
                fs: fs_weak,
                page_cache: PageCache::new_with_backend(size, weak_self.clone() as _).unwrap(),
            }),
            local_error_record: Arc::new(ErrorRecord::default()),
            fs_error_record: fs.fs_error_record().clone(),
            extension: Extension::new(),
        });

        if matches!(inode_type, InodeType::Dir) {
            let inner = inode.inner.upread();
            let num_sub_inode_dir: (usize, usize) = inner.count_num_sub_inode_and_dir(fs_guard)?;

            let mut inode_inner = inner.upgrade();

            inode_inner.num_sub_inodes = num_sub_inode_dir.0 as u32;
            inode_inner.num_sub_dirs = num_sub_inode_dir.1 as u32;
        }

        Ok(inode)
    }

    /// The caller of the function should give a unique ino to assign to the inode.
    pub(super) fn read_from_iterator(
        fs: Arc<ExfatFs>,
        dentry_entry: usize,
        chain_pos: ExfatChainPosition,
        file_dentry: &ExfatFileDentry,
        iter: &mut ExfatDentryIterator,
        parent_hash: usize,
        fs_guard: &MutexGuard<()>,
    ) -> Result<Arc<Self>> {
        let dentry_set = ExfatDentrySet::read_from_iterator(file_dentry, iter)?;
        Self::build_from_dentry_set(
            fs,
            &dentry_set,
            chain_pos,
            dentry_entry as u32,
            parent_hash,
            fs_guard,
        )
    }

    pub(super) fn read_bitmap(&self) -> Result<ExfatBitmap> {
        let inner = self.inner.read();
        let dentry_iterator = ExfatDentryIterator::new(&inner.page_cache, 0, None)?;

        for dentry_result in dentry_iterator {
            let dentry = dentry_result?;
            if let ExfatDentry::Bitmap(bitmap_dentry) = dentry {
                // If the last bit is 0, it is a valid bitmap.
                if (bitmap_dentry.flags & 0x1) == 0 {
                    return ExfatBitmap::load_bitmap_from_dentry(inner.fs.clone(), &bitmap_dentry);
                }
            }
        }

        Err(errno!(EINVAL, "bitmap not found"))
    }

    pub(super) fn read_upcase_table(&self) -> Result<ExfatUpcaseTable> {
        let inner = self.inner.read();
        let dentry_iterator = ExfatDentryIterator::new(&inner.page_cache, 0, None)?;

        for dentry_result in dentry_iterator {
            let dentry = dentry_result?;
            if let ExfatDentry::Upcase(upcase_dentry) = dentry {
                return ExfatUpcaseTable::load_table_from_dentry(inner.fs.clone(), &upcase_dentry);
            }
        }

        Err(errno!(EINVAL, "upcase table not found"))
    }

    /// Find empty dentry. If not found, expand the cluster chain.
    fn find_empty_dentries(&self, num_dentries: usize, fs_guard: &MutexGuard<()>) -> Result<usize> {
        let inner = self.inner.upread();

        let dentry_iterator = ExfatDentryIterator::new(&inner.page_cache, 0, Some(inner.size))?;

        let mut contiguous_unused = 0;
        let mut entry_id = 0;

        for dentry_result in dentry_iterator {
            let dentry = dentry_result?;
            match dentry {
                ExfatDentry::UnUsed | ExfatDentry::Deleted(_) => {
                    contiguous_unused += 1;
                }
                _ => {
                    contiguous_unused = 0;
                }
            }
            if contiguous_unused >= num_dentries {
                return Ok(entry_id - (num_dentries - 1));
            }
            entry_id += 1;
        }

        // Empty entries not found, allocate new cluster.

        if inner.size >= EXFAT_MAX_DENTRIES as usize * DENTRY_SIZE {
            return Err(errno!(ENOSPC));
        }
        let fs = inner.fs();
        let cluster_size = fs.cluster_size();
        let cluster_to_be_allocated =
            (num_dentries * DENTRY_SIZE).align_up(cluster_size) / cluster_size;

        let is_sync = inner.is_sync();
        let old_size_allocated = inner.size_allocated;
        let new_size_allocated = old_size_allocated + cluster_size * cluster_to_be_allocated;
        {
            let mut inner = inner.upgrade();
            inner
                .start_chain
                .extend_clusters(cluster_to_be_allocated as u32, is_sync)?;

            inner.size_allocated = new_size_allocated;
            inner.size = new_size_allocated;

            inner
                .page_cache
                .resize(new_size_allocated, old_size_allocated)?;
        }
        let inner = self.inner.read();

        // We need to write unused dentries (i.e. 0) to page cache.
        inner
            .page_cache
            .fill_zeros(old_size_allocated..new_size_allocated)?;

        Ok(entry_id)
    }

    /// Add new dentries. Create a new file or folder.
    fn add_entry(
        &self,
        name: &str,
        inode_type: InodeType,
        mode: InodeMode,
        fs_guard: &MutexGuard<()>,
    ) -> Result<Arc<ExfatInode>> {
        let fs = self.inner.read().fs();

        // TODO: remove trailing periods of pathname.
        // Do not allow creation of files with names ending with period(s).

        let name_dentries = name.len().div_ceil(EXFAT_FILE_NAME_LEN);
        let num_dentries = name_dentries + 2; // FILE Entry + Stream Entry + Name Entry

        // We update the size of inode before writing page_cache, but it is fine since we've cleaned the page_cache.
        let entry = self.find_empty_dentries(num_dentries, fs_guard)? as u32;

        let dentry_set = ExfatDentrySet::from(fs.clone(), name, inode_type, mode)?;

        let start_off = entry as usize * DENTRY_SIZE;
        let end_off = (entry as usize + num_dentries) * DENTRY_SIZE;

        let inner = self.inner.upread();
        inner
            .page_cache
            .write_bytes(start_off, &dentry_set.to_le_bytes())?;

        let mut inner = inner.upgrade();

        inner.num_sub_inodes += 1;
        if inode_type.is_directory() {
            inner.num_sub_dirs += 1;
        }

        let pos = inner.start_chain.walk_to_cluster_at_offset(start_off)?;

        let new_inode = ExfatInode::build_from_dentry_set(
            fs.clone(),
            &dentry_set,
            pos,
            entry,
            inner.hash_index(),
            fs_guard,
        )?;

        if inode_type.is_directory() && !fs.mount_option().zero_size_dir {
            // TODO: We need to resize the directory so that it contains at least 1 cluster if zero_size_dir is not enabled.
            // new_inode.resize(new_size)
        }
        Ok(new_inode)
    }

    // Delete dentry set for current directory.
    fn delete_dentry_set(
        &self,
        offset: usize,
        len: usize,
        fs_guard: &MutexGuard<()>,
    ) -> Result<()> {
        let fs = self.inner.read().fs();
        let mut buf = vec![0; len];

        self.inner.read().page_cache.read_bytes(offset, &mut buf)?;

        let num_dentry = len / DENTRY_SIZE;

        let cluster_size = fs.cluster_size();
        for i in 0..num_dentry {
            let buf_offset = DENTRY_SIZE * i;
            // Delete cluster chain if needed.
            let dentry = ExfatDentry::try_from(RawExfatDentry::from_bytes(
                &buf[buf_offset..buf_offset + DENTRY_SIZE],
            ))?;
            self.inner
                .write()
                .delete_associated_secondary_clusters(&dentry, fs_guard)?;
            // Mark this dentry as deleted.
            buf[buf_offset] &= 0x7F;
        }

        self.inner.read().page_cache.write_bytes(offset, &buf)?;

        // FIXME: We must make sure that there are no spare tailing clusters in a directory.
        Ok(())
    }

    /// Copies dentry placement from the given inode.
    /// There will be no deadlock since this function is only used in rename and the arg "inode".
    /// is a temporary inode which is only accessible to current thread.
    fn copy_dentry_position_from(&self, inode: Arc<ExfatInode>) {
        let mut self_inner = self.inner.write();
        let other_inner = inode.inner.read();

        self_inner.dentry_set_position = other_inner.dentry_set_position.clone();
        self_inner.dentry_set_size = other_inner.dentry_set_size;
        self_inner.dentry_entry = other_inner.dentry_entry;
        self_inner.ctime = other_inner.ctime;
        self_inner.name = other_inner.name.clone();
        self_inner.is_deleted = other_inner.is_deleted;
        self_inner.parent_hash = other_inner.parent_hash;
    }

    fn update_subdir_parent_hash(&self, fs_guard: &MutexGuard<()>) -> Result<()> {
        let inner = self.inner.read();
        if !inner.inode_type.is_directory() {
            return Ok(());
        }
        let new_parent_hash = self.hash_index();
        let sub_dir = inner.num_sub_inodes;
        let mut child_offsets: Vec<usize> = vec![];
        // FIXME: This isn't expected by the compiler.
        #[expect(non_local_definitions)]
        impl DirentVisitor for Vec<usize> {
            fn visit(
                &mut self,
                name: &str,
                ino: u64,
                type_: InodeType,
                offset: usize,
            ) -> Result<()> {
                self.push(offset);
                Ok(())
            }
        }
        inner.visit_sub_inodes(0, sub_dir as usize, &mut child_offsets, fs_guard)?;

        let start_chain = inner.start_chain.clone();
        for offset in child_offsets {
            let child_dentry_pos = start_chain.walk_to_cluster_at_offset(offset)?;
            let child_hash =
                make_hash_index(child_dentry_pos.0.cluster_id(), child_dentry_pos.1 as u32);
            let child_inode = inner.fs().find_opened_inode(child_hash).unwrap();
            child_inode.inner.write().parent_hash = new_parent_hash;
        }
        Ok(())
    }

    /// Unlink a file or remove a directory.
    /// Need to delete dentry set and inode.
    /// Delete the file contents if delete_content is set.
    fn delete_inode(
        &self,
        inode: &ExfatInode,
        delete_contents: bool,
        fs_guard: &MutexGuard<()>,
    ) -> Result<()> {
        // Delete directory contents directly.
        let is_dir = inode.inner.read().inode_type.is_directory();
        if delete_contents {
            if is_dir {
                let mut inner = inode.inner.write();
                let old_size = inner.size;
                inner.page_cache.resize(0, old_size)?;
                inner.resize(0, fs_guard)?;
            }
            // Set the delete flag.
            inode.inner.write().is_deleted = true;
        }
        // Remove the inode.
        self.inner.read().fs().remove_inode(inode.hash_index());
        // Remove dentry set.
        let dentry_set_offset = inode.inner.read().dentry_entry as usize * DENTRY_SIZE;
        let dentry_set_len = inode.inner.read().dentry_set_size;
        self.delete_dentry_set(dentry_set_offset, dentry_set_len, fs_guard)?;
        self.inner.write().update_metadata_for_delete(is_dir);
        Ok(())
    }
}

struct EmptyVisitor;
impl DirentVisitor for EmptyVisitor {
    fn visit(&mut self, name: &str, ino: u64, type_: InodeType, offset: usize) -> Result<()> {
        Ok(())
    }
}
fn is_block_aligned(off: usize) -> bool {
    off.is_multiple_of(PAGE_SIZE)
}

fn check_corner_cases_for_rename(
    old_inode: &Arc<ExfatInode>,
    exist_inode: &Arc<ExfatInode>,
) -> Result<()> {
    // Check for two corner cases here.
    let old_inode_is_dir = old_inode.inner.read().inode_type.is_directory();
    // If old_inode represents a directory, the exist 'new_name' must represents a empty directory.
    if old_inode_is_dir && !exist_inode.inner.read().is_empty_dir()? {
        return Err(errno!(ENOTEMPTY));
    }
    // If old_inode represents a file, the exist 'new_name' must also represents a file.
    if !old_inode_is_dir && exist_inode.inner.read().inode_type.is_directory() {
        return Err(errno!(EISDIR));
    }
    Ok(())
}

impl FileOps for ExfatInode {
    fn read_at(
        &self,
        offset: usize,
        writer: &mut VmWriter,
        status_flags: StatusFlags,
    ) -> Result<usize> {
        if status_flags.contains(StatusFlags::O_DIRECT) {
            self.read_direct_at(offset, writer)
        } else {
            self.read_at(offset, writer, None)
        }
    }

    fn read_at_ahead(
        &self,
        offset: usize,
        writer: &mut VmWriter,
        status_flags: StatusFlags,
        readahead: &Readahead,
    ) -> Result<usize> {
        if status_flags.contains(StatusFlags::O_DIRECT) {
            self.read_direct_at(offset, writer)
        } else {
            self.read_at(offset, writer, Some(readahead))
        }
    }

    fn write_at(
        &self,
        offset: usize,
        reader: &mut VmReader,
        status_flags: StatusFlags,
    ) -> Result<usize> {
        if status_flags.contains(StatusFlags::O_DIRECT) {
            self.write_direct_at(offset, reader)
        } else {
            self.write_at(offset, reader)
        }
    }

    fn readdir_at(&self, dir_cnt: usize, visitor: &mut dyn DirentVisitor) -> Result<usize> {
        let inner = self.inner.upread();

        if dir_cnt >= (inner.num_sub_inodes + 2) as usize {
            return Ok(0);
        }

        let mut empty_visitor = EmptyVisitor;

        let dir_read = {
            let fs = inner.fs();
            let fs_guard = fs.lock();

            let mut dir_read = 0usize;

            if dir_cnt == 0
                && visitor
                    .visit(".", inner.ino, inner.inode_type, 0xFFFFFFFFFFFFFFFEusize)
                    .is_ok()
            {
                dir_read += 1;
            }

            if dir_cnt <= 1 {
                let parent_inode = inner.get_parent_inode().unwrap();
                let parent_inner = parent_inode.inner.read();
                let ino = parent_inner.ino;
                let type_ = parent_inner.inode_type;
                if visitor
                    .visit("..", ino, type_, 0xFFFFFFFFFFFFFFFFusize)
                    .is_ok()
                {
                    dir_read += 1;
                }
            }

            // Skip . and ..
            let dir_to_skip = dir_cnt.saturating_sub(2);

            // Skip previous directories.
            let (off, _) = inner.visit_sub_inodes(0, dir_to_skip, &mut empty_visitor, &fs_guard)?;
            let (_, read) = inner.visit_sub_inodes(
                off,
                inner.num_sub_inodes as usize - dir_to_skip,
                visitor,
                &fs_guard,
            )?;
            dir_read += read;
            dir_read
        };

        inner.upgrade().update_atime()?;

        Ok(dir_read)
    }
}

impl Inode for ExfatInode {
    fn ino(&self) -> u64 {
        self.inner.read().ino
    }

    fn size(&self) -> usize {
        self.inner.read().size
    }

    fn resize(&self, _self_dentry: &Dentry, new_size: usize) -> Result<()> {
        let inner = self.inner.upread();

        if inner.inode_type.is_directory() {
            return Err(errno!(EISDIR));
        }
        if !inner.inode_type.is_regular_file() {
            return Err(errno!(EINVAL));
        }

        let file_size = inner.size;
        let fs = inner.fs();
        let fs_guard = fs.lock();

        let mut inner = inner.upgrade();

        if new_size < file_size {
            inner.page_cache.resize(new_size, file_size)?;
        }
        inner.resize(new_size, &fs_guard)?;

        // Sync this inode since size has changed.
        if inner.is_sync() {
            inner.sync_metadata(&fs_guard)?;
        }

        Ok(())
    }

    fn metadata(&self) -> Result<Metadata> {
        let inner = self.inner.read();

        let blk_size = inner.fs().sector_size();

        let nlinks = if inner.inode_type.is_directory() {
            (inner.num_sub_dirs + 2) as usize
        } else {
            1
        };

        Ok(Metadata {
            ino: inner.ino,
            size: inner.size,
            optimal_block_size: blk_size,
            nr_sectors_allocated: inner.nr_sectors_allocated(),
            last_access_at: inner.atime.as_duration().unwrap_or_default(),
            last_modify_at: inner.mtime.as_duration().unwrap_or_default(),
            last_meta_change_at: inner.ctime.as_duration().unwrap_or_default(),
            type_: inner.inode_type,
            mode: inner.make_mode(),
            nr_hard_links: nlinks,
            uid: Uid::new(inner.fs().mount_option().fs_uid as u32),
            gid: Gid::new(inner.fs().mount_option().fs_gid as u32),
            container_dev_id: inner.fs().container_device_id(),
            self_dev_id: None,
            birth_at: Some(inner.crtime.as_duration().unwrap_or_default()),
        })
    }

    fn type_(&self) -> InodeType {
        self.inner.read().inode_type
    }

    fn mode(&self) -> Result<InodeMode> {
        Ok(self.inner.read().make_mode())
    }

    fn set_mode(&self, _self_dentry: &Dentry, mode: InodeMode) -> Result<()> {
        //Pass through
        Ok(())
    }

    fn atime(&self) -> Duration {
        self.inner.read().atime.as_duration().unwrap_or_default()
    }

    fn set_atime(&self, _self_dentry: &Dentry, time: Duration) {
        self.inner.write().atime = DosTimestamp::from_duration(time).unwrap_or_default();
    }

    fn mtime(&self) -> Duration {
        self.inner.read().mtime.as_duration().unwrap_or_default()
    }

    fn set_mtime(&self, _self_dentry: &Dentry, time: Duration) {
        self.inner.write().mtime = DosTimestamp::from_duration(time).unwrap_or_default();
    }

    fn ctime(&self) -> Duration {
        self.inner.read().ctime.as_duration().unwrap_or_default()
    }

    fn set_ctime(&self, _self_dentry: &Dentry, time: Duration) {
        self.inner.write().ctime = DosTimestamp::from_duration(time).unwrap_or_default();
    }

    fn owner(&self) -> Result<Uid> {
        Ok(Uid::new(
            self.inner.read().fs().mount_option().fs_uid as u32,
        ))
    }

    fn set_owner(&self, _self_dentry: &Dentry, uid: Uid) -> Result<()> {
        // Pass through.
        Ok(())
    }

    fn group(&self) -> Result<Gid> {
        Ok(Gid::new(
            self.inner.read().fs().mount_option().fs_gid as u32,
        ))
    }

    fn set_group(&self, _self_dentry: &Dentry, gid: Gid) -> Result<()> {
        // Pass through.
        Ok(())
    }

    fn fs(&self) -> Arc<dyn FileSystem> {
        self.inner.read().fs()
    }

    fn page_cache(&self) -> Option<VmoHandle> {
        Some(self.inner.read().page_cache.as_vmo().clone_handle())
    }

    fn create(
        &self,
        _self_dentry: &Dentry,
        name: &str,
        type_: InodeType,
        mode: InodeMode,
    ) -> Result<Arc<dyn Inode>> {
        let fs = self.inner.read().fs();
        let fs_guard = fs.lock();
        {
            let inner = self.inner.read();
            if !inner.inode_type.is_directory() {
                return Err(errno!(ENOTDIR));
            }

            if inner.lookup_by_name(name, false, &fs_guard).is_ok() {
                return Err(errno!(EEXIST));
            }
        }

        let result = self.add_entry(name, type_, mode, &fs_guard)?;
        let _ = fs.insert_inode(result.clone());

        self.inner.write().update_atime_mtime_and_ctime()?;

        let inner = self.inner.read();

        if inner.is_sync() {
            inner.sync_all(&fs_guard)?;
        }

        Ok(result)
    }

    fn create_symlink(
        &self,
        _self_dentry: &Dentry,
        _name: &str,
        _target: &str,
        _mode: InodeMode,
    ) -> Result<Arc<dyn Inode>> {
        Err(errno!(EINVAL, "unsupported operation"))
    }

    fn mknod(
        &self,
        _self_dentry: &Dentry,
        name: &str,
        mode: InodeMode,
        type_: MknodType,
    ) -> Result<Arc<dyn Inode>> {
        Err(errno!(EINVAL, "unsupported operation"))
    }

    fn link(&self, _self_dentry: &Dentry, _old_dentry: &Dentry, _name: &str) -> Result<()> {
        Err(errno!(EINVAL, "unsupported operation"))
    }

    fn unlink(&self, child_dentry: &Dentry) -> Result<()> {
        let fs = self.inner.read().fs();
        let fs_guard = fs.lock();

        let inode = child_dentry.inode().downcast_ref::<ExfatInode>().unwrap();

        // FIXME: we need to step by following line to avoid deadlock.
        if inode.type_() != InodeType::File {
            return Err(errno!(EISDIR));
        }
        self.delete_inode(inode, true, &fs_guard)?;
        self.inner.write().update_atime_mtime_and_ctime()?;

        let inner = self.inner.read();
        if inner.is_sync() {
            inner.sync_all(&fs_guard)?;
        }

        Ok(())
    }

    fn rmdir(&self, child_dentry: &Dentry) -> Result<()> {
        let fs = self.inner.read().fs();
        let fs_guard = fs.lock();

        let inode = child_dentry.inode().downcast_ref::<ExfatInode>().unwrap();

        if inode.inner.read().inode_type != InodeType::Dir {
            return Err(errno!(ENOTDIR));
        } else if !inode.inner.read().is_empty_dir()? {
            // Check if directory to be deleted is empty.
            return Err(errno!(ENOTEMPTY));
        }
        self.delete_inode(inode, true, &fs_guard)?;
        self.inner.write().update_atime_mtime_and_ctime()?;

        let inner = self.inner.read();
        // Sync this inode since size has changed.
        if inner.is_sync() {
            inner.sync_all(&fs_guard)?;
        }

        Ok(())
    }

    fn lookup(&self, name: &str) -> Result<Arc<dyn Inode>> {
        // FIXME: Readdir should be immutable instead of mutable, but there will be no performance issues due to the global fs lock.
        let inner = self.inner.upread();
        if !inner.inode_type.is_directory() {
            return Err(errno!(ENOTDIR));
        }

        let inode = {
            let fs = inner.fs();
            let fs_guard = fs.lock();
            inner.lookup_by_name(name, true, &fs_guard)?
        };

        inner.upgrade().update_atime()?;

        Ok(inode)
    }

    fn rename(
        &self,
        old_child_dentry: &Dentry,
        new_dir_dentry: &Dentry,
        new_name: &str,
        replaced_inode: Option<&Arc<dyn Inode>>,
        mode: RenameMode,
    ) -> Result<()> {
        if mode == RenameMode::Exchange {
            return Err(errno!(EINVAL, "RENAME_EXCHANGE is not supported on exfat"));
        }

        let new_dir_inode = Arc::downcast::<ExfatInode>(new_dir_dentry.inode().clone()).unwrap();
        let old_inode = Arc::downcast::<ExfatInode>(old_child_dentry.inode().clone()).unwrap();
        let old_name = old_child_dentry.name();

        let fs = self.inner.read().fs();
        let fs_guard = fs.lock();

        // FIXME: Case-only renames are not handled correctly by exFAT. Keep the existing
        // no-op behavior until the VFS dentry invalidation is applied.
        let up_old_name = fs.upcase_table().lock().str_to_upcase(&old_name)?;
        let up_new_name = fs.upcase_table().lock().str_to_upcase(new_name)?;
        if self.inner.read().ino == new_dir_inode.inner.read().ino && up_old_name.eq(&up_new_name) {
            return Ok(());
        }

        let replaced_inode = match replaced_inode {
            Some(inode) => Some(Arc::downcast::<ExfatInode>((*inode).clone()).unwrap()),
            None => {
                // FIXME: The dentry lookup may miss an existing entry whose name differs only in case,
                // so perform an additional case-insensitive lookup for the replacement.
                // The inode found by this fallback is not reported back to the VFS, so the positive
                // dentry for the old spelling may remain stale after the replacement.
                new_dir_inode
                    .inner
                    .read()
                    .lookup_by_name(new_name, false, &fs_guard)
                    .ok()
            }
        };

        // Check for the corner cases.
        if let Some(exist_inode) = replaced_inode.as_ref() {
            check_corner_cases_for_rename(&old_inode, exist_inode)?;
        }

        // All checks are done here. This is a valid rename and it needs to modify the metadata.
        // Create the new dentries first. `add_entry` may still reject the new name, and deleting
        // the old inode before that would leave the file system modified while the VFS keeps
        // caching the old name as an existing entry.
        let new_inode =
            new_dir_inode.add_entry(new_name, old_inode.type_(), old_inode.mode()?, &fs_guard)?;
        // Delete the old dentries.
        self.delete_inode(&old_inode, false, &fs_guard)?;
        // Update metadata.
        old_inode.copy_dentry_position_from(new_inode);
        // Update its children's parent_hash.
        old_inode.update_subdir_parent_hash(&fs_guard)?;
        // Insert back.
        let _ = fs.insert_inode(old_inode.clone());
        // Remove the exist 'new_name' file.
        if let Some(exist_inode) = replaced_inode {
            new_dir_inode.delete_inode(&exist_inode, true, &fs_guard)?;
        }
        // Update the times.
        self.inner.write().update_atime_mtime_and_ctime()?;
        new_dir_inode.inner.write().update_atime_mtime_and_ctime()?;
        // Sync
        if self.inner.read().is_sync() || new_dir_inode.inner.read().is_sync() {
            // TODO: what if fs crashed between syncing?
            old_inode.inner.read().sync_all(&fs_guard)?;
            new_dir_inode.inner.read().sync_all(&fs_guard)?;
            self.inner.read().sync_all(&fs_guard)?;
        }
        Ok(())
    }

    fn read_link(&self) -> Result<SymbolicLink> {
        Err(errno!(EINVAL, "unsupported operation"))
    }

    fn sync(&self, mode: SyncMode) -> Result<()> {
        let inner = self.inner.read();
        let fs = inner.fs();
        let fs_guard = fs.lock();
        match mode {
            SyncMode::Data => inner.sync_data(&fs_guard)?,
            SyncMode::Full => inner.sync_all(&fs_guard)?,
        }

        fs.block_device().sync()?;

        Ok(())
    }

    fn extension(&self) -> &Extension {
        &self.extension
    }
}

#[cfg(ktest)]
mod test {
    use alloc::vec;
    use core::fmt;

    use aster_block::{
        BlockDevice, BlockDeviceMeta,
        bio::{BioEnqueueError, BioType, SubmittedBio},
    };
    use device_id::{DeviceId, MajorId, MinorId};
    use ostd::{
        mm::{FrameAllocOptions, HasSize, Segment},
        prelude::ktest,
    };

    use super::*;
    use crate::fs::exfat::{
        dentry::{ExfatBitmapDentry, ExfatUpcaseDentry},
        super_block::{BOOTSEC_OLDBPB_LEN, ExfatBootSector},
        utils::calc_checksum_32,
    };

    const SECTOR_SIZE_BITS: u8 = 9;
    const SECTOR_PER_CLUSTER_BITS: u8 = 3;
    const CLUSTER_SIZE: usize = 1 << (SECTOR_SIZE_BITS + SECTOR_PER_CLUSTER_BITS);

    const FAT_OFFSET_SECTOR: u32 = 8;
    const FAT_LENGTH_SECTOR: u32 = 1;
    const DATA_OFFSET_SECTOR: u32 = 16;
    const CLUSTER_COUNT: u32 = 16;
    const ROOT_CLUSTER: u32 = 2;
    const BITMAP_CLUSTER: u32 = 3;
    const UPCASE_CLUSTER: u32 = 4;

    const DEVICE_SIZE: usize =
        DATA_OFFSET_SECTOR as usize * SECTOR_SIZE + CLUSTER_COUNT as usize * CLUSTER_SIZE;

    const DENTRY_TYPE_BITMAP: u8 = 0x81;
    const DENTRY_TYPE_UPCASE: u8 = 0x82;

    const BITMAP_SIZE: usize = 2;
    const UPCASE_SIZE: usize = 256;

    fn cluster_offset(cluster: u32) -> usize {
        (DATA_OFFSET_SECTOR as usize) * SECTOR_SIZE
            + (cluster as usize - EXFAT_RESERVED_CLUSTERS as usize) * CLUSTER_SIZE
    }

    struct MemoryDisk {
        segment: Segment<()>,
    }

    impl MemoryDisk {
        fn new(size: usize) -> Self {
            let npages = size.div_ceil(PAGE_SIZE);
            let segment = FrameAllocOptions::new()
                .zeroed(true)
                .alloc_segment(npages)
                .unwrap();
            Self { segment }
        }
    }

    impl Debug for MemoryDisk {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("MemoryDisk")
                .field("bytes", &self.segment.size())
                .finish()
        }
    }

    impl BlockDevice for MemoryDisk {
        fn enqueue(&self, bio: SubmittedBio) -> core::result::Result<(), BioEnqueueError> {
            if bio.type_() == BioType::Flush {
                bio.complete(BioStatus::Complete);
                return Ok(());
            }

            let mut cur_device_ofs = bio.sid_range().start.to_raw() as usize * SECTOR_SIZE;

            for seg in bio.segments() {
                let io_size = match bio.type_() {
                    BioType::Read => seg
                        .dma_slice()
                        .writer()
                        .unwrap()
                        .write(self.segment.reader().skip(cur_device_ofs)),
                    BioType::Write => self
                        .segment
                        .writer()
                        .skip(cur_device_ofs)
                        .write(&mut seg.dma_slice().reader().unwrap()),
                    _ => {
                        bio.complete(BioStatus::NotSupported);
                        return Ok(());
                    }
                };
                cur_device_ofs += io_size;
            }

            bio.complete(BioStatus::Complete);
            Ok(())
        }

        fn metadata(&self) -> BlockDeviceMeta {
            BlockDeviceMeta {
                max_nr_segments_per_bio: usize::MAX,
                nr_sectors: self.segment.size() / SECTOR_SIZE,
            }
        }

        fn name(&self) -> &str {
            "exfat-memory-disk"
        }

        fn id(&self) -> DeviceId {
            DeviceId::new(MajorId::new(1), MinorId::new(0))
        }
    }

    /// Writes a minimal but valid exFAT volume into `segment`.
    fn build_image(segment: &Segment<()>) {
        let boot_sector = ExfatBootSector {
            jmp_boot: [0xEB, 0x76, 0x90],
            fs_name: *b"EXFAT   ",
            must_be_zero: [0; BOOTSEC_OLDBPB_LEN],
            partition_offset: 0,
            vol_length: (DEVICE_SIZE / SECTOR_SIZE) as u64,
            fat_offset: FAT_OFFSET_SECTOR,
            fat_length: FAT_LENGTH_SECTOR,
            cluster_offset: DATA_OFFSET_SECTOR,
            cluster_count: CLUSTER_COUNT,
            root_cluster: ROOT_CLUSTER,
            vol_serial: 0,
            fs_revision: [1, 0],
            vol_flags: 0,
            sector_size_bits: SECTOR_SIZE_BITS,
            sector_per_cluster_bits: SECTOR_PER_CLUSTER_BITS,
            num_fats: 1,
            drv_sel: 0x80,
            percent_in_use: 0,
            reserved: [0; 7],
            boot_code: [0; 390],
            signature: BOOT_SIGNATURE,
        };
        segment.write_val(0, &boot_sector).unwrap();

        // The FAT marks the root directory, the bitmap and the upcase table as single clusters.
        let mut fat = vec![0u8; FAT_LENGTH_SECTOR as usize * SECTOR_SIZE];
        for (index, value) in [
            (0usize, 0xFFFF_FFF8u32),
            (1, 0xFFFF_FFFF),
            (ROOT_CLUSTER as usize, 0xFFFF_FFFF),
            (BITMAP_CLUSTER as usize, 0xFFFF_FFFF),
            (UPCASE_CLUSTER as usize, 0xFFFF_FFFF),
        ] {
            fat[index * 4..index * 4 + 4].copy_from_slice(&value.to_le_bytes());
        }
        segment
            .write_bytes(FAT_OFFSET_SECTOR as usize * SECTOR_SIZE, &fat)
            .unwrap();

        // Clusters 2, 3 and 4 are allocated, which are the first three bits of the bitmap.
        segment
            .write_bytes(cluster_offset(BITMAP_CLUSTER), &[0b0000_0111, 0x00])
            .unwrap();

        // An identity upcase table keeps case-insensitive comparisons unchanged.
        let mut upcase = vec![0u8; UPCASE_SIZE];
        for i in 0..UPCASE_SIZE / 2 {
            upcase[i * 2..i * 2 + 2].copy_from_slice(&(i as u16).to_le_bytes());
        }
        let upcase_checksum = calc_checksum_32(&upcase);
        segment
            .write_bytes(cluster_offset(UPCASE_CLUSTER), &upcase)
            .unwrap();

        let bitmap_dentry = ExfatBitmapDentry {
            dentry_type: DENTRY_TYPE_BITMAP,
            flags: 0,
            reserved: [0; 18],
            start_cluster: BITMAP_CLUSTER,
            size: BITMAP_SIZE as u64,
        };
        let upcase_dentry = ExfatUpcaseDentry {
            dentry_type: DENTRY_TYPE_UPCASE,
            reserved1: [0; 3],
            checksum: upcase_checksum,
            reserved2: [0; 12],
            start_cluster: UPCASE_CLUSTER,
            size: UPCASE_SIZE as u64,
        };
        let root_offset = cluster_offset(ROOT_CLUSTER);
        segment.write_val(root_offset, &bitmap_dentry).unwrap();
        segment
            .write_val(root_offset + DENTRY_SIZE, &upcase_dentry)
            .unwrap();
    }

    fn new_fs() -> (Arc<MemoryDisk>, Arc<ExfatFs>) {
        let disk = Arc::new(MemoryDisk::new(DEVICE_SIZE));
        build_image(&disk.segment);
        let fs = ExfatFs::open(disk.clone(), ExfatMountOptions::default()).unwrap();
        (disk, fs)
    }

    /// A rename whose new name is rejected must not remove the old entry.
    ///
    /// Deleting the old inode before adding the new entry leaves the file system modified while
    /// the VFS still caches the old name, so a second rename deletes the same inode twice and
    /// underflows `num_sub_inodes`.
    #[ktest]
    fn rejected_rename_keeps_the_old_entry() {
        let (_disk, fs) = new_fs();

        let root = Dentry::new_root(fs.root_inode());
        let dir = root.as_dir_dentry_or_err().unwrap();

        let root_inode = root.inode().clone();
        let mode = InodeMode::S_IRUSR | InodeMode::S_IWUSR;
        let child = dir
            .create_child("file_a", || {
                root_inode.create(&root, "file_a", InodeType::File, mode)
            })
            .unwrap();
        let old_inode = Arc::downcast::<ExfatInode>(child.inode().clone()).unwrap();

        // `*` is not a valid exFAT file name character.
        assert!(
            root_inode
                .rename(&child, &root, "bad*name", None, RenameMode::Replace)
                .is_err()
        );
        assert!(fs.find_opened_inode(old_inode.hash_index()).is_some());

        // The entry is still there, so renaming it again must succeed.
        root_inode
            .rename(&child, &root, "file_b", None, RenameMode::Replace)
            .unwrap();
    }
}
