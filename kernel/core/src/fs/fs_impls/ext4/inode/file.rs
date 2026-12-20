// SPDX-License-Identifier: MPL-2.0

//! Regular-file data I/O for EXT2/EXT4 inodes: buffered reads/writes and fallocate.
//!
//! This module contains the regular-file behavior exposed through the VFS
//! layer: page-cache I/O, direct I/O, size changes, and block preallocation.
//! File size, page-cache state, and block mappings must stay coherent
//! across those entry points.

#![short_vis_path::add(ext4)]

use core::mem::DropGuard;

use ostd::mm::io::util::HasVmReaderWriter;

use super::{
    super::Ext4, FileFlags, Inode, InodeInner, block_mapping::AllocationMode, io_range::Backing,
};
use crate::{
    fs::{
        ext4::{prelude::*, utils},
        utils::InodeTimes,
        vfs::inode::FallocMode,
    },
    vm::page_cache::Readahead,
};

impl Inode {
    /// Reads file data at `offset` through the page cache.
    pub(in ext4) fn read_at(
        &self,
        offset: usize,
        writer: &mut VmWriter,
        readahead: Option<&Readahead>,
    ) -> Result<usize> {
        if self.type_ == InodeType::Dir {
            return Err(errno!(EISDIR));
        }

        if writer.avail() == 0 {
            return Ok(0);
        }

        let read_len = self.inner.read().read_at(offset, writer, readahead)?;
        if read_len > 0 {
            self.times.set_atime(utils::now());
        }
        Ok(read_len)
    }

    /// Writes file data at `offset` through the page cache.
    pub(in ext4) fn write_at(&self, offset: usize, reader: &mut VmReader) -> Result<usize> {
        if self.type_ == InodeType::Dir {
            return Err(errno!(EISDIR));
        }

        let write_len = reader.remain();
        if write_len == 0 {
            return Ok(0);
        }

        let fs = self.fs()?;
        let mut inner = self.inner.write();
        let written = inner.write_at(&fs, offset, reader)?;
        self.times.set_mtime_ctime(utils::now());
        Ok(written)
    }

    /// Direct-I/O read path.
    pub(in ext4) fn read_direct_at(&self, offset: usize, writer: &mut VmWriter) -> Result<usize> {
        if self.type_ == InodeType::Dir {
            return Err(errno!(EISDIR));
        }

        let read_len = writer.avail();
        if !is_block_aligned(offset) || !is_block_aligned(read_len) {
            // TODO: Implement a fallback mechanism.
            return Err(errno!(EINVAL, "not block-aligned"));
        }
        if read_len == 0 {
            return Ok(0);
        }

        let fs = self.fs()?;
        let read_len = self.inner.read().read_direct_at(&fs, offset, writer)?;
        if read_len > 0 {
            self.times.set_atime(utils::now());
        }
        Ok(read_len)
    }

    /// Direct-I/O write path with pre-allocation and rollback.
    pub(in ext4) fn write_direct_at(&self, offset: usize, reader: &mut VmReader) -> Result<usize> {
        if self.type_ == InodeType::Dir {
            return Err(errno!(EISDIR));
        }

        let write_len = reader.remain();
        if write_len == 0 {
            return Ok(0);
        }

        if !is_block_aligned(offset) || !is_block_aligned(write_len) {
            // TODO: Implement a fallback mechanism.
            return Err(errno!(EINVAL, "not block-aligned"));
        }

        let fs = self.fs()?;
        let mut inner = self.inner.write();
        let written = inner.write_direct_at(&fs, offset, reader)?;
        self.times.set_mtime_ctime(utils::now());
        Ok(written)
    }

    /// Truncates or extends the file to `new_size` bytes.
    pub(in ext4) fn resize(&self, new_size: usize) -> Result<()> {
        if self.type_ == InodeType::Dir {
            return Err(errno!(EISDIR));
        }
        if self.type_ != InodeType::File && self.type_ != InodeType::SymLink {
            return Err(errno!(EINVAL));
        }

        let fs = self.fs()?;
        let mut inner = self.inner.write();
        if inner.is_fast_symlink() && inner.file_size() != 0 {
            return Err(errno!(EINVAL));
        }
        if inner
            .desc
            .flags
            .intersects(FileFlags::APPEND_ONLY | FileFlags::IMMUTABLE)
        {
            return Err(errno!(EPERM));
        }

        let old_size = inner.file_size();
        if new_size == old_size {
            return Ok(());
        }

        if new_size < old_size {
            inner.shrink(&fs, new_size, &self.times)?;
        } else {
            inner.expand(&fs, new_size)?;
        }
        self.times.set_mtime_ctime(utils::now());
        Ok(())
    }

    /// Implements EXT2/EXT4 block preallocation.
    pub(in ext4) fn fallocate(&self, mode: FallocMode, offset: usize, len: usize) -> Result<()> {
        if len == 0 {
            return Ok(());
        }
        let end = offset
            .checked_add(len)
            .ok_or_else(|| errno!(EINVAL, "fallocate range overflow"))?;
        let fs = self.fs()?;
        let inner = self.inner.write();
        if inner.uses_extents() {
            return Err(errno!(
                EOPNOTSUPP,
                "fallocate is not supported for extent-based inodes"
            ));
        }
        let old_size = inner.file_size();
        if end > old_size {
            inner.ensure_size_within_limit(&fs, end)?;
        }

        let mut inner = DropGuard::new(inner, |mut inner| inner.rollback_fallocate(old_size));
        match mode {
            FallocMode::Allocate => {
                inner.allocate_range_blocks(offset, end)?;
                if end > old_size {
                    inner.expand(&fs, end)?;
                }
            }
            FallocMode::AllocateKeepSize => {
                inner.allocate_range_blocks(offset, end)?;
            }
            _ => {
                let _ = DropGuard::dismiss(inner);
                return Err(errno!(
                    EOPNOTSUPP,
                    "fallocate with the specified flags is not supported"
                ));
            }
        }

        let _ = DropGuard::dismiss(inner);
        self.times.set_mtime_ctime(utils::now());
        Ok(())
    }
}

impl InodeInner {
    /// Prepares the inode for a write spanning `[offset, end)`.
    ///
    /// Expands the page cache when needed and makes the requested range writable.
    ///
    /// # Rollback
    ///
    /// On failure the caller **must** invoke `rollback_write` with the
    /// original file size and `end` to attempt cleanup beyond the old EOF.
    /// Existing-range allocations may remain. The caller must hold the inode
    /// write lock for the entire prepare-write-commit sequence.
    pub(super) fn prepare_write(&mut self, fs: &Ext4, offset: usize, end: usize) -> Result<()> {
        let old_size = self.file_size();
        if end > old_size {
            self.ensure_size_within_limit(fs, end)?;
            self.resize_page_cache(end, old_size)?;
        }

        self.allocate_range_blocks(offset, end)?;
        Ok(())
    }

    /// Attempts to restore the old EOF after a failed write, logging cleanup errors.
    pub(super) fn rollback_write(&mut self, old_size: usize, end: usize) {
        if end <= old_size {
            return;
        }
        if let Err(err) = self.resize_page_cache(old_size, end) {
            error!(
                "write_at: cleanup page cache resize failed: old_size={}, err={:?}",
                old_size, err
            );
        }

        if let Ok(block_manager) = self.block_manager()
            && let Err(err) = block_manager.truncate_to_byte_len(old_size)
        {
            error!("write_at: cleanup block truncate failed: {:?}", err);
        }
    }

    /// Attempts mapping cleanup after failed preallocation, logging cleanup errors.
    fn rollback_fallocate(&mut self, old_size: usize) {
        if let Ok(block_manager) = self.block_manager()
            && let Err(err) = block_manager.truncate_to_byte_len(old_size)
        {
            error!("fallocate: cleanup block truncate failed: {:?}", err);
        }
    }

    /// Reads file data at `offset` through the inode page cache.
    fn read_at(
        &self,
        offset: usize,
        writer: &mut VmWriter,
        readahead: Option<&Readahead>,
    ) -> Result<usize> {
        if writer.avail() == 0 {
            return Ok(0);
        }

        let file_size = self.file_size();
        if offset >= file_size {
            return Ok(0);
        }

        let read_len = writer.avail().min(file_size - offset);
        self.page_cache()
            .read_buffered_with_len(offset, writer, read_len, readahead)?;
        Ok(read_len)
    }

    /// Writes file data at `offset` through the inode page cache.
    fn write_at(&mut self, fs: &Ext4, offset: usize, reader: &mut VmReader) -> Result<usize> {
        let write_len = reader.remain();
        if write_len == 0 {
            return Ok(0);
        }

        let end = offset
            .checked_add(write_len)
            .ok_or_else(|| errno!(EINVAL, "write range overflow"))?;
        let old_size = self.file_size();

        let mut this = DropGuard::new(self, |this| this.rollback_write(old_size, end));
        this.prepare_write(fs, offset, end)?;
        this.page_cache().write(offset, reader)?;

        let this = DropGuard::dismiss(this);
        if end > old_size {
            this.set_file_size(end);
        }
        Ok(write_len)
    }

    /// Reads file data directly after flushing overlapping cached pages.
    fn read_direct_at(&self, fs: &Ext4, offset: usize, writer: &mut VmWriter) -> Result<usize> {
        let file_size = self.file_size();
        if offset >= file_size || writer.avail() == 0 {
            return Ok(0);
        }

        let read_len = writer.avail().min(file_size - offset);
        let end = offset + read_len;

        self.page_cache().flush_range(offset..end)?;
        let mut limited_writer = writer.clone_exclusive();
        limited_writer.limit(read_len);
        self.read_direct_blocks(fs, offset, end, &mut limited_writer)?;
        writer.skip(read_len);
        Ok(read_len)
    }

    /// Writes file data directly after invalidating overlapping cached pages.
    fn write_direct_at(
        &mut self,
        fs: &Ext4,
        offset: usize,
        reader: &mut VmReader,
    ) -> Result<usize> {
        let write_len = reader.remain();
        if write_len == 0 {
            return Ok(0);
        }

        let end = offset
            .checked_add(write_len)
            .ok_or_else(|| errno!(EINVAL, "write range overflow"))?;
        let old_size = self.file_size();

        let mut this = DropGuard::new(self, |this| this.rollback_write(old_size, end));
        if end > old_size {
            this.ensure_size_within_limit(fs, end)?;
            this.resize_page_cache(end, old_size)?;
        }
        this.block_manager()?.allocate_range_blocks(
            offset / BLOCK_SIZE,
            end / BLOCK_SIZE,
            AllocationMode::Unwritten,
        )?;

        let discard_start_bytes = offset.min(old_size);
        let discard_end_bytes = end.min(old_size);
        if discard_start_bytes < discard_end_bytes {
            this.page_cache()
                .invalidate_range(discard_start_bytes..discard_end_bytes)?;
        }

        let write_result = this.write_direct_blocks(fs, offset, reader);

        // Evict pages that may have been brought in by concurrent readahead.
        // Even a failed write may have overwritten some blocks. Evict before
        // rollback so shrinking the cache cannot dirty a stale partial page.
        let evict_result = this.page_cache().evict_range(discard_start_bytes..end);
        write_result?;

        let this = DropGuard::dismiss(this);
        evict_result?;

        if end > this.file_size() {
            this.set_file_size(end);
        }
        Ok(write_len)
    }

    /// Reads file data directly from data blocks into `writer`.
    fn read_direct_blocks(
        &self,
        fs: &Ext4,
        offset: usize,
        end: usize,
        writer: &mut VmWriter,
    ) -> Result<()> {
        let iblock_start = Iblock::try_from(offset / BLOCK_SIZE)
            .map_err(|_| errno!(EINVAL, "logical block number overflow"))?;
        let iblock_end = Iblock::try_from(end.div_ceil(BLOCK_SIZE))
            .map_err(|_| errno!(EINVAL, "logical block number overflow"))?;
        enum ReadRun {
            Data(BioSegment),
            Zeros(usize),
        }
        // Bound DMA staging to one BIO budget, even for fragmented mappings.
        let mut current = iblock_start;
        while current < iblock_end {
            let stop = current
                .saturating_add(DIRECT_READ_WINDOW_BLOCKS)
                .min(iblock_end);
            let mut ranges = self.block_manager()?.iter_io_ranges(current..stop)?;
            let mut batch = IoBatch::new();
            let mut plan = Vec::new();
            // Copy data only after the complete plan has been submitted and
            // every queued request has finished successfully.
            utils::submit_and_wait(&mut batch, |batch| {
                while let Some(range) = ranges.next()? {
                    match range.backing {
                        Backing::Written { physical_start } => {
                            let mut bid = physical_start;
                            let physical_end = physical_start + range.logical.len() as u32;
                            while bid < physical_end {
                                let blocks = (physical_end - bid).min(DIRECT_BIO_BLOCKS) as usize;
                                let segment = BioSegment::alloc(blocks, BioDirection::FromDevice);
                                fs.read_blocks_async(bid, segment.clone(), None, batch)?;
                                plan.push(ReadRun::Data(segment));
                                bid += blocks as u32;
                            }
                        }
                        Backing::Hole | Backing::Unwritten { .. } => {
                            plan.push(ReadRun::Zeros(range.logical.len() * BLOCK_SIZE));
                        }
                    }
                }
                Ok(())
            })?;
            for run in plan {
                match run {
                    ReadRun::Data(segment) => {
                        segment.reader()?.read_fallible(writer)?;
                    }
                    ReadRun::Zeros(bytes) => {
                        writer.fill_zeros(bytes.min(writer.avail()))?;
                    }
                }
            }
            current = stop;
        }
        Ok(())
    }

    /// Writes file data directly to already-allocated data blocks.
    /// Converts encountered unwritten mappings only after all data writes succeed.
    /// Both individual BIO buffers and each outstanding batch have a bounded
    /// page budget, independent of extent length and the caller's write size.
    fn write_direct_blocks(
        &mut self,
        fs: &Ext4,
        offset: usize,
        reader: &mut VmReader,
    ) -> Result<()> {
        let write_len = reader.remain();
        debug_assert_eq!(write_len % BLOCK_SIZE, 0);
        // `end` is already checked in `InodeInner::write_direct_at`.
        let end = offset + write_len;
        let iblock_start = Iblock::try_from(offset / BLOCK_SIZE)
            .map_err(|_| errno!(EINVAL, "logical block number overflow"))?;
        let iblock_end = Iblock::try_from(end.div_ceil(BLOCK_SIZE))
            .map_err(|_| errno!(EINVAL, "logical block number overflow"))?;
        let iblock_range = iblock_start..iblock_end;
        let mapping = self.block_manager()?;
        let mut range_iter = mapping.iter_io_ranges(iblock_range)?;

        let mut io_batch = PendingDirectWrites::new();
        let mut pending_blocks = 0;
        let mut has_unwritten = false;
        while let Some(range) = range_iter.next()? {
            has_unwritten |= matches!(range.backing, Backing::Unwritten { .. });
            match range.backing {
                Backing::Written { physical_start } | Backing::Unwritten { physical_start } => {
                    let mut bid = physical_start;
                    let physical_end = physical_start + range.logical.len() as u32;
                    while bid < physical_end {
                        let blocks = (physical_end - bid)
                            .min(DIRECT_BIO_BLOCKS)
                            .min(DIRECT_WRITE_WINDOW_BLOCKS - pending_blocks);
                        let segment = BioSegment::alloc(blocks as usize, BioDirection::ToDevice);
                        segment.writer()?.write_fallible(reader)?;
                        fs.write_blocks_async(bid, segment, None, &mut io_batch)?;
                        bid += blocks;
                        pending_blocks += blocks;
                        if pending_blocks == DIRECT_WRITE_WINDOW_BLOCKS {
                            io_batch.finish()?;
                            io_batch = PendingDirectWrites::new();
                            pending_blocks = 0;
                        }
                    }
                }
                Backing::Hole => {
                    // `allocate_range_blocks` must provide backing for this range.
                    // New extents remain unwritten until `mark_direct_written`
                    // publishes them after successful data I/O.
                    return Err(errno!(EIO, "unexpected hole in direct write path"));
                }
            }
        }

        io_batch.finish()?;
        // Conversion needs the mapping write lock after all data I/O succeeds.
        drop(range_iter);
        if has_unwritten {
            mapping.mark_direct_written(iblock_start as usize, iblock_end as usize)?;
        }
        Ok(())
    }

    fn shrink(&mut self, fs: &Ext4, new_size: usize, times: &InodeTimes) -> Result<()> {
        let old_size = self.desc.size as usize;

        let mapping = self.block_manager()?.clone();
        // Read and validate the candidate before cache resize can discard data.
        // Keep the inode write lock, but release the mapping lock so page-cache
        // tail zeroing can resolve the still-published mappings.
        let prepared = mapping.prepare_truncate(fs, new_size)?;
        self.resize_page_cache(new_size, old_size)?;
        let cleanup_result = prepared.commit();
        // Mapping acceptance is not undone by a deferred-release error. Keep
        // inode size, page-cache bounds and timestamps consistent before
        // reporting that cleanup still needs filesystem retry.
        self.set_file_size(new_size);
        times.set_mtime_ctime(utils::now());
        cleanup_result
    }

    fn expand(&mut self, fs: &Ext4, new_size: usize) -> Result<()> {
        let old_size = self.file_size();

        if new_size <= old_size {
            return Ok(());
        }
        self.ensure_size_within_limit(fs, new_size)?;
        self.resize_page_cache(new_size, old_size)?;

        self.set_file_size(new_size);
        Ok(())
    }

    /// Allocates any missing data blocks covering the requested file byte range.
    fn allocate_range_blocks(&mut self, offset: usize, end: usize) -> Result<()> {
        let start_block = offset / BLOCK_SIZE;
        let end_block = end.div_ceil(BLOCK_SIZE);
        self.block_manager()?.allocate_range_blocks(
            start_block,
            end_block,
            AllocationMode::Initialized,
        )
    }

    /// Rejects growth beyond the supported inode size before mutating state.
    fn ensure_size_within_limit(&self, fs: &Ext4, new_size: usize) -> Result<()> {
        let max_size = match self.inode_type() {
            InodeType::File => fs.max_file_size(),
            _ => u32::MAX as usize,
        };
        if new_size > max_size {
            return Err(errno!(EFBIG, "inode size exceeds ext2 maximum"));
        }

        Ok(())
    }
}

fn is_block_aligned(offset: usize) -> bool {
    offset.is_multiple_of(BLOCK_SIZE)
}

// Linux BIO_MAX_VECS is 256. Use one page per vector as a conservative byte
// budget; Linux also supports multi-page vectors, so this is not its byte limit.
const DIRECT_BIO_MAX_PAGES: usize = 256;
const DIRECT_BIO_BLOCKS: u32 = (DIRECT_BIO_MAX_PAGES * PAGE_SIZE / BLOCK_SIZE) as u32;
// Unlike Linux's pinned user pages, reads use temporary DMA buffers. Bound
// their total size to one BIO budget before draining and copying each window.
const DIRECT_READ_WINDOW_BLOCKS: u32 = DIRECT_BIO_BLOCKS;
// Drain each window before allocating buffers for the next one, including
// fragmented mappings whose individual BIOs are smaller than the window.
const DIRECT_WRITE_WINDOW_BLOCKS: u32 = DIRECT_BIO_BLOCKS;

/// Drains submitted direct writes before rollback can release their blocks.
struct PendingDirectWrites {
    batch: IoBatch,
    drained: bool,
}

impl PendingDirectWrites {
    fn new() -> Self {
        Self {
            batch: IoBatch::new(),
            drained: false,
        }
    }

    fn finish(mut self) -> Result<()> {
        let result = self.batch.wait_all();
        self.drained = true;
        result.map_err(Into::into)
    }
}

impl Deref for PendingDirectWrites {
    type Target = IoBatch;

    fn deref(&self) -> &IoBatch {
        &self.batch
    }
}

impl DerefMut for PendingDirectWrites {
    fn deref_mut(&mut self) -> &mut IoBatch {
        &mut self.batch
    }
}

impl Drop for PendingDirectWrites {
    fn drop(&mut self) {
        if !self.drained {
            let _ = self.batch.wait_all();
        }
    }
}

#[cfg(ktest)]
mod test {
    use ostd::prelude::ktest;

    use super::{super::io_range::IoRange, *};
    use crate::{
        fs::ext4::test_utils::{ExtFixtureBuilder, assert_errno, create_file},
        time::clocks,
    };

    #[ktest]
    fn direct_write_batch_drains_before_early_error_rollback() {
        use core::sync::atomic::{AtomicUsize, Ordering};

        use io_util::batch::IoCompletion;
        struct Completion(Arc<AtomicUsize>);
        impl IoCompletion for Completion {
            fn wait(&self) -> core::result::Result<(), io_util::IoError> {
                self.0.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
        }
        let completed = Arc::new(AtomicUsize::new(0));
        let operation = || -> Result<()> {
            let mut pending = PendingDirectWrites::new();
            pending.push(Arc::new(Completion(completed.clone())));
            Err(errno!(EIO))
        };
        assert!(operation().is_err());
        assert_eq!(completed.load(Ordering::Relaxed), 1);
    }

    #[ktest]
    fn direct_write_bounds_bios_and_stops_after_a_failed_window() {
        use crate::fs::ext4::fs::MountFlavor;

        clocks::init_for_ktest();
        let f = ExtFixtureBuilder::new(1, 2048)
            .with_mount_flavor(MountFlavor::Ext4)
            .with_blocks_per_group(2048)
            .with_free_blocks(1800, 1800)
            .with_free_inodes(1000, 1000)
            .with_group0_used_dirs(1)
            .build()
            .unwrap();
        // Linux BIO_MAX_VECS is 256; use one page per vector as our byte budget.
        const BIO_BLOCKS: usize = 256 * PAGE_SIZE / BLOCK_SIZE;
        let blocks = 2 * BIO_BLOCKS + 17;
        let mut payload = vec![0u8; blocks * BLOCK_SIZE];
        for (i, block) in payload.chunks_mut(BLOCK_SIZE).enumerate() {
            block.fill((i % 251) as u8);
        }
        let file = create_file(&f.root(), "bounded_direct");
        assert_eq!(
            file.write_direct_at(0, &mut VmReader::from(payload.as_slice()).to_fallible())
                .unwrap(),
            payload.len()
        );
        assert_eq!(f.disk.max_write_blocks(), BIO_BLOCKS);
        let mut read_back_data = vec![0u8; payload.len()];
        file.read_direct_at(
            0,
            &mut VmWriter::from(read_back_data.as_mut_slice()).to_fallible(),
        )
        .unwrap();
        assert_eq!(read_back_data, payload);

        let failed = create_file(&f.root(), "bounded_failure");
        let mapping = failed.inner.read().block_manager().unwrap().clone();
        let free = f.fs.super_block().read_state().free_blocks_count();
        mapping
            .allocate_range_blocks(0, blocks, AllocationMode::Unwritten)
            .unwrap();
        let physical = |logical: usize| {
            let mut ranges = mapping
                .iter_io_ranges(logical as Iblock..logical as Iblock + 1)
                .unwrap();
            let Some(IoRange {
                backing: Backing::Unwritten { physical_start },
                ..
            }) = ranges.next().unwrap()
            else {
                panic!("expected unwritten mapping")
            };
            physical_start as usize
        };
        let second = physical(BIO_BLOCKS);
        let third = physical(2 * BIO_BLOCKS);
        let writes = f.disk.block_writes(third);
        f.disk.fail_write_block(Some(second));
        let mut reader = VmReader::from(payload.as_slice()).to_fallible();
        assert_errno!(failed.write_direct_at(0, &mut reader), Errno::EIO);
        // The failed second window was drained before rollback; the third was
        // neither copied from the reader nor submitted to the device.
        assert_eq!(reader.remain(), 17 * BLOCK_SIZE);
        assert_eq!(f.disk.block_writes(third), writes);
        assert_eq!(failed.inner.read().file_size(), 0);
        assert_eq!(mapping.raw_block_ptrs().sector_count, 0);
        assert_eq!(f.fs.super_block().read_state().free_blocks_count(), free);
        f.disk.fail_write_block(None);
        failed
            .write_direct_at(0, &mut VmReader::from(payload.as_slice()).to_fallible())
            .unwrap();
        failed
            .read_direct_at(
                0,
                &mut VmWriter::from(read_back_data.as_mut_slice()).to_fallible(),
            )
            .unwrap();
        assert_eq!(read_back_data, payload);

        // Fragmentation must not bypass the total window budget by producing
        // many one-block BIOs, each individually below the BIO size limit.
        let fragmented = create_file(&f.root(), "fragmented_failure");
        let blocker = create_file(&f.root(), "fragmentation_blocker");
        let fragmented_mapping = fragmented.inner.read().block_manager().unwrap().clone();
        let blocker_mapping = blocker.inner.read().block_manager().unwrap().clone();
        let fragmented_blocks = BIO_BLOCKS + 17;
        for i in 0..fragmented_blocks {
            fragmented_mapping
                .allocate_range_blocks(i, i + 1, AllocationMode::Unwritten)
                .unwrap();
            blocker_mapping
                .allocate_range_blocks(i, i + 1, AllocationMode::Unwritten)
                .unwrap();
        }
        let block_at = |logical: usize| {
            let mut ranges = fragmented_mapping
                .iter_io_ranges(logical as Iblock..logical as Iblock + 1)
                .unwrap();
            let Some(IoRange {
                backing: Backing::Unwritten { physical_start },
                ..
            }) = ranges.next().unwrap()
            else {
                panic!("expected unwritten mapping")
            };
            physical_start as usize
        };
        let first = block_at(0);
        let last_in_window = block_at(BIO_BLOCKS - 1);
        let next_window = block_at(BIO_BLOCKS);
        let last_writes = f.disk.block_writes(last_in_window);
        let next_writes = f.disk.block_writes(next_window);
        f.disk.fail_write_block(Some(first));
        let mut reader = VmReader::from(&payload[..fragmented_blocks * BLOCK_SIZE]).to_fallible();
        assert_errno!(fragmented.write_direct_at(0, &mut reader), Errno::EIO);
        assert_eq!(reader.remain(), 17 * BLOCK_SIZE);
        assert_eq!(f.disk.block_writes(last_in_window), last_writes + 1);
        assert_eq!(f.disk.block_writes(next_window), next_writes);
        assert_eq!(fragmented_mapping.raw_block_ptrs().sector_count, 0);
        f.disk.fail_write_block(None);
        blocker_mapping.truncate_to_byte_len(0).unwrap();
        file.sync_all().unwrap();
        failed.sync_all().unwrap();
    }

    #[ktest]
    fn direct_read_fragmented_batch_preserves_order_and_drains_failure() {
        use crate::fs::ext4::fs::MountFlavor;
        clocks::init_for_ktest();
        let f = ExtFixtureBuilder::new(1, 2048)
            .with_mount_flavor(MountFlavor::Ext4)
            .with_free_blocks(64, 64)
            .with_free_inodes(1000, 1000)
            .with_group0_used_dirs(1)
            .build()
            .unwrap();
        let file = create_file(&f.root(), "read_batch");
        let payload = vec![0x5au8; BLOCK_SIZE];
        for offset in [0, 2 * BLOCK_SIZE] {
            file.write_direct_at(
                offset,
                &mut VmReader::from(payload.as_slice()).to_fallible(),
            )
            .unwrap();
        }
        let second = file
            .inner
            .read()
            .block_manager()
            .unwrap()
            .raw_block_ptrs()
            .block_ptrs[8] as usize;
        f.disk.fail_read_block(Some(second));
        let mut bytes = vec![0xa5u8; 3 * BLOCK_SIZE];
        assert!(
            file.read_direct_at(0, &mut VmWriter::from(bytes.as_mut_slice()).to_fallible())
                .is_err()
        );
        // A failed batch has drained its requests before exposing its output.
        assert!(bytes.iter().all(|b| *b == 0xa5));
        f.disk.fail_read_block(None);
        file.read_direct_at(0, &mut VmWriter::from(bytes.as_mut_slice()).to_fallible())
            .unwrap();
        assert_eq!(&bytes[..BLOCK_SIZE], &payload);
        assert!(bytes[BLOCK_SIZE..2 * BLOCK_SIZE].iter().all(|b| *b == 0));
        assert_eq!(&bytes[2 * BLOCK_SIZE..], &payload);
    }

    #[ktest]
    fn direct_read_large_windows_preserve_data_and_drain_failures() {
        use crate::fs::ext4::fs::MountFlavor;
        clocks::init_for_ktest();
        // Exercise one Linux-sized BIO budget and a partial following window.
        const WINDOW_BLOCKS: usize = 256;
        let blocks = WINDOW_BLOCKS + 17;
        let payload: Vec<u8> = (0..blocks * BLOCK_SIZE)
            .map(|offset| (offset / BLOCK_SIZE) as u8)
            .collect();
        for flavor in [MountFlavor::Ext2, MountFlavor::Ext4] {
            let f = ExtFixtureBuilder::new(1, 2048)
                .with_mount_flavor(flavor)
                .with_blocks_per_group(1024)
                .with_free_blocks(800, 800)
                .with_free_inodes(1000, 1000)
                .with_group0_used_dirs(1)
                .build()
                .unwrap();
            let file = create_file(&f.root(), "large_read");
            file.write_direct_at(0, &mut VmReader::from(payload.as_slice()).to_fallible())
                .unwrap();
            let mapping = file.inner.read().block_manager().unwrap().clone();
            let physical = |logical: usize| {
                let mut ranges = mapping
                    .iter_io_ranges(logical as Iblock..logical as Iblock + 1)
                    .unwrap();
                let range = ranges.next().unwrap().unwrap();
                let Backing::Written { physical_start } = range.backing else {
                    panic!("expected written mapping");
                };
                physical_start as usize
            };
            let next_window = physical(WINDOW_BLOCKS);
            let next_reads = f.disk.block_reads(next_window);
            let mut bytes = vec![0xa5; payload.len()];
            f.disk.fail_read_block(Some(physical(WINDOW_BLOCKS / 2)));
            assert_errno!(
                file.read_direct_at(0, &mut VmWriter::from(bytes.as_mut_slice()).to_fallible()),
                Errno::EIO
            );
            // A failed first window publishes nothing and never submits the next.
            assert!(bytes.iter().all(|byte| *byte == 0xa5));
            assert_eq!(f.disk.block_reads(next_window), next_reads);

            f.disk.fail_read_block(Some(next_window));
            assert_errno!(
                file.read_direct_at(0, &mut VmWriter::from(bytes.as_mut_slice()).to_fallible()),
                Errno::EIO
            );
            let boundary = WINDOW_BLOCKS * BLOCK_SIZE;
            assert_eq!(&bytes[..boundary], &payload[..boundary]);
            assert!(bytes[boundary..].iter().all(|byte| *byte == 0xa5));
            f.disk.fail_read_block(None);
            let len = file
                .read_direct_at(0, &mut VmWriter::from(bytes.as_mut_slice()).to_fallible())
                .unwrap();
            assert_eq!(len, payload.len());
            assert_eq!(bytes, payload);
        }
    }

    #[ktest]
    fn direct_write_failure_keeps_unwritten_zero_readable_until_success() {
        use crate::fs::ext4::fs::MountFlavor;
        clocks::init_for_ktest();
        let f = ExtFixtureBuilder::new(1, 2048)
            .with_mount_flavor(MountFlavor::Ext4)
            .with_free_blocks(64, 64)
            .with_free_inodes(1000, 1000)
            .with_group0_used_dirs(1)
            .build()
            .unwrap();
        let file = create_file(&f.root(), "unwritten_failure");
        file.resize(4 * BLOCK_SIZE).unwrap();
        let mapping = file.inner.read().block_manager().unwrap().clone();
        mapping
            .allocate_range_blocks(1, 3, AllocationMode::Unwritten)
            .unwrap();
        let bid = mapping.raw_block_ptrs().block_ptrs[5] as usize;
        let payload = vec![0x5au8; BLOCK_SIZE];
        f.disk.fail_write_block(Some(bid));
        assert!(
            file.write_direct_at(
                BLOCK_SIZE,
                &mut VmReader::from(payload.as_slice()).to_fallible()
            )
            .is_err()
        );
        f.disk.fail_write_block(None);
        let mut bytes = vec![0xa5u8; 2 * BLOCK_SIZE];
        file.read_direct_at(
            BLOCK_SIZE,
            &mut VmWriter::from(bytes.as_mut_slice()).to_fallible(),
        )
        .unwrap();
        assert!(bytes.iter().all(|b| *b == 0));
        let before = f.disk.block_writes(bid);
        file.write_direct_at(
            BLOCK_SIZE,
            &mut VmReader::from(payload.as_slice()).to_fallible(),
        )
        .unwrap();
        assert_eq!(f.disk.block_writes(bid), before + 1);
        file.read_direct_at(
            BLOCK_SIZE,
            &mut VmWriter::from(bytes.as_mut_slice()).to_fallible(),
        )
        .unwrap();
        assert_eq!(&bytes[..BLOCK_SIZE], &payload);
        assert!(bytes[BLOCK_SIZE..].iter().all(|b| *b == 0));
        file.sync_all().unwrap();
    }

    #[ktest]
    fn extent_truncate_failure_preserves_caller_state_and_reports_partial_cleanup() {
        use crate::fs::ext4::fs::MountFlavor;
        clocks::init_for_ktest();
        let f = ExtFixtureBuilder::new(1, 2048)
            .with_mount_flavor(MountFlavor::Ext4)
            .with_free_blocks(64, 64)
            .with_free_inodes(1000, 1000)
            .with_group0_used_dirs(1)
            .build()
            .unwrap();
        let file = create_file(&f.root(), "truncate_failure");
        let payload = vec![0x5au8; BLOCK_SIZE];
        // Five separated mappings require an external extent leaf.
        for block in [0, 2, 4, 6, 8] {
            file.write_direct_at(
                block * BLOCK_SIZE,
                &mut VmReader::from(payload.as_slice()).to_fallible(),
            )
            .unwrap();
        }
        file.sync_all().unwrap();
        let ino = file.ino;
        let raw = file.inner.read().raw_block_ptrs();
        let node_bid = raw.block_ptrs[4];
        let mut data_bids = Vec::new();
        for block in [0, 2, 4, 6, 8] {
            let mapping = file.inner.read().block_manager().unwrap().clone();
            let Some(IoRange {
                backing: Backing::Written { physical_start },
                ..
            }) = mapping
                .iter_io_ranges(block..block + 1)
                .unwrap()
                .next()
                .unwrap()
            else {
                panic!("expected initialized extent");
            };
            data_bids.push(physical_start);
        }
        let group = f.fs.block_group(0);
        drop(group.remove_inode(ino));
        drop(file);
        // Reload through the normal inode path so its node cache is cold.
        let file = f.fs.read_inode(ino).unwrap();
        let mapping = file.inner.read().block_manager().unwrap().clone();
        let free = f.fs.super_block().read_state().free_blocks_count();
        let old_size = 9 * BLOCK_SIZE;
        f.disk.fail_read_block(Some(node_bid as usize));
        for new_size in [BLOCK_SIZE, BLOCK_SIZE + 37] {
            assert_errno!(file.resize(new_size), Errno::EIO);
            assert_eq!(file.file_size(), old_size);
            assert_eq!(file.inner.read().page_cache().size(), old_size);
            assert_eq!(mapping.raw_block_ptrs().block_ptrs, raw.block_ptrs);
            assert_eq!(mapping.raw_block_ptrs().sector_count, raw.sector_count);
            assert!(!mapping.has_dirty_metadata());
            assert_eq!(f.fs.super_block().read_state().free_blocks_count(), free);
            for &bid in data_bids.iter().chain(core::iter::once(&node_bid)) {
                assert!(group.is_allocated_data_range(bid..bid + 1));
            }
            assert_eq!(f.fs.super_block().read_state().free_blocks_count(), free);
        }
        f.disk.fail_read_block(None);
        let mut bytes = vec![0u8; BLOCK_SIZE];
        assert_eq!(
            file.read_at(
                8 * BLOCK_SIZE,
                &mut VmWriter::from(bytes.as_mut_slice()).to_fallible(),
                None
            )
            .unwrap(),
            BLOCK_SIZE
        );
        assert_eq!(bytes, payload);
        // A boundary-page read can fail after the mapping candidate is ready.
        // Discarding that candidate must preserve even an unwritten-back tail.
        let dirty_tail = [0xc3u8; 64];
        let tail_writes = f.disk.block_writes(data_bids[4] as usize);
        file.write_at(
            8 * BLOCK_SIZE + 17,
            &mut VmReader::from(dirty_tail.as_slice()).to_fallible(),
        )
        .unwrap();
        f.disk.fail_read_block(Some(data_bids[0] as usize));
        assert_errno!(file.resize(37), Errno::EIO);
        assert_eq!(file.file_size(), old_size);
        assert_eq!(file.inner.read().page_cache().size(), old_size);
        assert_eq!(mapping.raw_block_ptrs().block_ptrs, raw.block_ptrs);
        assert_eq!(mapping.raw_block_ptrs().sector_count, raw.sector_count);
        assert!(!mapping.has_dirty_metadata());
        assert_eq!(f.fs.super_block().read_state().free_blocks_count(), free);
        assert_eq!(f.fs.super_block().read_state().free_blocks_count(), free);
        file.read_at(
            8 * BLOCK_SIZE,
            &mut VmWriter::from(bytes.as_mut_slice()).to_fallible(),
            None,
        )
        .unwrap();
        assert_eq!(&bytes[17..81], &dirty_tail);
        f.disk.fail_read_block(None);
        // Accept the new mapping, free one range, then fail the next release.
        // A checked counter overflow gives deterministic partial progress
        // without introducing a production fault-injection hook.
        f.fs.super_block()
            .write_state()
            .set_free_blocks_count(u32::MAX - 1);
        let new_size = 37;
        assert_errno!(file.resize(new_size), Errno::EIO);
        assert_eq!(file.file_size(), new_size);
        assert_eq!(file.inner.read().page_cache().size(), BLOCK_SIZE);
        assert_eq!(
            mapping.raw_block_ptrs().sector_count,
            (BLOCK_SIZE / SECTOR_SIZE) as u32
        );
        assert!(mapping.is_inode_dirty());
        assert!(file.inner.read().is_dirty());
        assert!(group.is_allocated_data_range(data_bids[0]..data_bids[0] + 1));
        assert!(!group.is_allocated_data_range(data_bids[1]..data_bids[1] + 1));
        for &bid in data_bids[2..].iter().chain(core::iter::once(&node_bid)) {
            assert!(group.is_allocated_data_range(bid..bid + 1));
        }
        assert_eq!(
            f.fs.super_block().read_state().free_blocks_count(),
            u32::MAX
        );
        let Some(IoRange {
            logical: hole,
            backing: Backing::Hole,
        }) = mapping.iter_io_ranges(2..9).unwrap().next().unwrap()
        else {
            panic!("retired blocks must no longer be mapped");
        };
        assert_eq!(hole, 2..9);
        assert_eq!(
            file.read_at(
                8 * BLOCK_SIZE,
                &mut VmWriter::from(bytes.as_mut_slice()).to_fallible(),
                None
            )
            .unwrap(),
            0
        );
        assert_eq!(
            file.read_at(
                0,
                &mut VmWriter::from(bytes.as_mut_slice()).to_fallible(),
                None
            )
            .unwrap(),
            new_size
        );
        assert_eq!(&bytes[..new_size], &payload[..new_size]);
        // Reconcile the injected global counter with the single completed free.
        f.fs.super_block()
            .write_state()
            .set_free_blocks_count(free + 1);
        // Failed releases are not queued for retry. Repeating the truncate
        // must not free blocks that have already been removed from the mapping.
        file.resize(new_size).unwrap();
        assert_eq!(
            f.fs.super_block().read_state().free_blocks_count(),
            free + 1
        );
        for &bid in data_bids[2..].iter().chain(core::iter::once(&node_bid)) {
            assert!(group.is_allocated_data_range(bid..bid + 1));
        }
        assert!(group.is_allocated_data_range(data_bids[0]..data_bids[0] + 1));
        file.sync_all().unwrap();
        let persisted = group.read_inode_desc((ino - 1) as u16).unwrap();
        assert_eq!(persisted.size, new_size as u64);
        assert_eq!(
            persisted.sector_count,
            mapping.raw_block_ptrs().sector_count
        );
        assert_eq!(persisted.block_ptrs, mapping.raw_block_ptrs().block_ptrs);
        assert!(!file.inner.read().is_dirty());
        group.sync_inode_table().unwrap();
        let disk_inode = super::super::test::read_raw_inode_from_disk(&f, ino);
        assert_eq!(disk_inode.size_lo, new_size as u32);
        assert_eq!(disk_inode.sector_count, persisted.sector_count);
        assert_eq!(disk_inode.block, persisted.block_ptrs);
        f.disk
            .segment()
            .read_bytes(Bid::new(u64::from(data_bids[0])).to_offset(), &mut bytes)
            .unwrap();
        assert_eq!(&bytes[..new_size], &payload[..new_size]);
        assert!(bytes[new_size..].iter().all(|byte| *byte == 0));
        assert_eq!(f.disk.block_writes(data_bids[4] as usize), tail_writes);
    }

    #[ktest]
    fn file_write_enospc_rollback() {
        clocks::init_for_ktest();

        let f = ExtFixtureBuilder::new(1, 256)
            .with_free_blocks(2, 2)
            .with_free_inodes(1000, 1000)
            .with_group0_used_dirs(1)
            .build()
            .unwrap();
        let root = f.root();
        let file = create_file(&root, "enospc");
        let base_data = vec![0x44u8; BLOCK_SIZE];

        let mut reader = VmReader::from(base_data.as_slice()).to_fallible();
        file.write_direct_at(0, &mut reader).unwrap();
        let free_before_fail = f.fs.super_block().read_state().free_blocks_count();
        assert_eq!(free_before_fail, 1);

        let fail_payload = vec![0x66u8; BLOCK_SIZE * 2];
        let mut fail_reader = VmReader::from(fail_payload.as_slice()).to_fallible();
        assert_errno!(
            file.write_direct_at(BLOCK_SIZE, &mut fail_reader),
            Errno::ENOSPC
        );

        assert_eq!(file.file_size(), BLOCK_SIZE);
        assert_eq!(
            f.fs.super_block().read_state().free_blocks_count(),
            free_before_fail
        );

        let mut readback = vec![0u8; BLOCK_SIZE];
        let mut writer = VmWriter::from(readback.as_mut_slice()).to_fallible();
        file.read_direct_at(0, &mut writer).unwrap();
        assert_eq!(readback, base_data);
    }
}
