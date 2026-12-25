// SPDX-License-Identifier: MPL-2.0

//! Regular-file data I/O for EXT2/EXT4 inodes: buffered reads/writes and fallocate.
//!
//! This module contains the regular-file behavior exposed through the VFS
//! layer: page-cache I/O, direct I/O, size changes, and block preallocation.
//! File size, page-cache state, and block mappings must stay coherent
//! across those entry points.

#![short_vis_path::add(ext4)]

use core::{cmp::Ordering, mem::DropGuard};

use ostd::{mm::io::util::HasVmReaderWriter, task::Task};

use super::{
    super::Ext4,
    FileFlags, Inode, InodeInner,
    block_mapping::{AllocationMode, MappingChange, TruncateProgress},
    io_range::Backing,
};
use crate::{
    fs::{
        ext4::{
            journal::{MetadataUpdate, UpdateKind},
            prelude::*,
            utils,
        },
        vfs::inode::FallocMode,
    },
    vm::{
        page_cache::{CachePage, CachePageExt, Readahead},
        perms::VmPerms,
        vmar::PageFaultInfo,
    },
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

        let read_len = self.read_with_fault_retry(offset, writer, readahead)?;
        if read_len > 0 {
            self.set_atime(utils::now());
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
        let _guard = self.data_lock.write();
        if fs.journal.get().is_some() {
            return self.write_journaled(&fs, offset, reader, AllocationMode::Initialized);
        }
        let mut update = fs.begin_update(UpdateKind::BufferedWrite)?;
        self.inner.write().write_at(&mut update, offset, reader)?;
        Ok(write_len)
    }

    /// Copies from potentially faulting user pages before joining the journal.
    /// A staging window bounds memory, while each handle covers as many mapping
    /// changes as its remaining credits permit. Only published bytes advance
    /// the caller's reader, including on a later allocation or copy failure.
    fn write_journaled(
        &self,
        fs: &Ext4,
        offset: usize,
        reader: &mut VmReader,
        mode: AllocationMode,
    ) -> Result<usize> {
        let len = reader.remain();
        let end = offset
            .checked_add(len)
            .ok_or_else(|| errno!(EINVAL, "write range overflow"))?;
        self.inner.read().ensure_size_within_limit(fs, end)?;
        // Kernel buffers are already resident. Let large kernel writes use the
        // full I/O window without a second copy through the staging buffer.
        let mut buffer = ostd::mm::is_in_user_space(reader.cursor().addr(), len)
            .then(|| vec![0u8; len.min(WRITE_WINDOW_BYTES)]);
        let mut written = 0;
        while reader.has_remain() {
            let mut fault = None;
            let mut src = if let Some(buffer) = &mut buffer {
                let mut copied = match reader
                    .clone()
                    .read_fallible(&mut VmWriter::from(buffer.as_mut_slice()))
                {
                    Ok(n) => n,
                    Err((err, n)) => {
                        fault = Some(err);
                        n
                    }
                };
                if mode == AllocationMode::Unwritten {
                    copied = copied.align_down(BLOCK_SIZE);
                }
                VmReader::from(&buffer[..copied]).to_fallible()
            } else {
                let mut src = reader.clone();
                src.limit(DIRECT_WRITE_WINDOW_BLOCKS as usize * BLOCK_SIZE);
                src
            };
            while src.has_remain() {
                let before = src.remain();
                let result = self.write_batch(fs, offset + written, &mut src, mode);
                let n = before - src.remain();
                written += n;
                reader.skip(n);
                if let Err(err) = result {
                    return if written > 0 { Ok(written) } else { Err(err) };
                }
                debug_assert_ne!(n, 0);
            }
            if let Some(err) = fault {
                return if written > 0 {
                    Ok(written)
                } else {
                    Err(err.into())
                };
            }
        }
        Ok(written)
    }

    /// Writes a prefix of a resident buffer. Every completed run is retained
    /// if allocating the next one fails. New mappings beyond the accepted EOF
    /// are cleaned up under separate handles with the inode on the orphan list.
    fn write_batch(
        &self,
        fs: &Ext4,
        offset: usize,
        src: &mut VmReader,
        mode: AllocationMode,
    ) -> Result<()> {
        let end = offset + src.remain();
        let stop = Iblock::try_from(end.div_ceil(BLOCK_SIZE)).map_err(|_| errno!(EFBIG))?;
        let kind = match mode {
            AllocationMode::Initialized => UpdateKind::BufferedWrite,
            AllocationMode::Unwritten => UpdateKind::DirectWrite,
        };
        let mut update = fs.begin_update(kind)?;
        let mut inner = self.inner.write();
        let old_size = inner.file_size();
        let mapping = inner.block_manager()?.clone();
        let mut pos = offset;
        let mut cache_end = old_size;
        let mut allocated_end = old_size;
        let mut changed = false;
        let result = (|| -> Result<()> {
            while pos < end {
                if pos != offset && update.mapping_credits() < mode.run_credits() {
                    break;
                }
                let start = (pos / BLOCK_SIZE) as Iblock;
                let (next, change) = mapping.allocate_run(&mut update, start..stop, mode)?;
                let run_end = end.min(next as usize * BLOCK_SIZE);
                if change == MappingChange::Changed {
                    changed = true;
                    allocated_end = allocated_end.max(run_end);
                }
                if run_end > cache_end {
                    inner.resize_page_cache(run_end, cache_end)?;
                    cache_end = run_end;
                }
                let mut run = src.clone();
                run.skip(pos - offset).limit(run_end - pos);
                match mode {
                    AllocationMode::Initialized => {
                        // The source is resident, so a cache read failure can
                        // only interrupt the copy between completed pages.
                        let result = inner.page_cache().write(pos, &mut run);
                        pos = run_end - run.remain();
                        result?;
                    }
                    AllocationMode::Unwritten => {
                        inner.write_direct_run(&mut update, pos, &mut run)?;
                        pos = run_end;
                    }
                }
            }
            Ok(())
        })();

        let size = if pos > offset {
            old_size.max(pos)
        } else {
            old_size
        };
        if cache_end > size {
            inner
                .resize_page_cache(size, cache_end)
                .inspect_err(|_| update.abort_journal())?;
        }
        if pos > offset {
            // Until both the data and the old partial block are ready, a
            // failed batch must leave the previous batch's EOF visible.
            let inner = DropGuard::new(&mut *inner, |inner| inner.discard_cached_growth(size));
            if mode == AllocationMode::Initialized && (changed || size > old_size) {
                inner.flush_data_before_commit(&update, offset..pos)?;
            }
            inner.flush_tail_before_commit(&update, old_size, offset)?;
            let inner = DropGuard::dismiss(inner);
            if size > old_size {
                inner.set_file_size(size);
            }
            inner.set_mtime_ctime(utils::now());
        }

        let cleanup = allocated_end > size;
        inner.stage_with_cleanup(&mut update, self.ino, cleanup)?;
        drop(inner);
        update.finish()?;
        src.skip(pos - offset);
        if cleanup {
            self.truncate_batches(fs, size)?;
        }
        result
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
        let read_len = {
            let _guard = self.data_lock.read();
            self.read_direct_blocks(&fs, offset, &mut writer.clone_exclusive())?
        };
        writer.skip(read_len);
        if read_len > 0 {
            self.set_atime(utils::now());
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
        let _guard = self.data_lock.write();
        if fs.journal.get().is_some() {
            return self.write_journaled(&fs, offset, reader, AllocationMode::Unwritten);
        }
        let mut update = fs.begin_update(UpdateKind::DirectWrite)?;
        self.inner
            .write()
            .write_direct_at(&mut update, offset, reader)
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
        let _guard = self.data_lock.write();
        if fs.journal.get().is_none() {
            let mut update = fs.begin_update(UpdateKind::Attribute)?;
            let mut inner = self.inner.write();
            inner.check_resize()?;
            match new_size.cmp(&inner.file_size()) {
                Ordering::Less => {
                    inner.shrink(&mut update, new_size)?;
                }
                Ordering::Greater => {
                    inner.expand(&update, new_size)?;
                    inner.set_mtime_ctime(utils::now());
                }
                Ordering::Equal => {}
            }
            return Ok(());
        }

        let inner = self.inner.read();
        inner.check_resize()?;
        let old_size = inner.file_size();
        drop(inner);
        if new_size == old_size {
            return Ok(());
        }
        if new_size < old_size {
            return self.truncate_batches(&fs, new_size);
        }
        let mut update = fs.begin_update(UpdateKind::Attribute)?;
        let mut inner = self.inner.write();
        inner.expand(&update, new_size)?;
        inner.set_mtime_ctime(utils::now());
        inner.stage(&mut update, self.ino)?;
        drop(inner);
        update.finish()
    }

    /// Resumes a linked orphan before the mount becomes visible to users.
    pub(in ext4) fn resume_truncate(&self, fs: &Ext4) -> Result<()> {
        let mut inner = self.inner.write();
        inner.truncating = true;
        let size = inner.file_size();
        drop(inner);
        self.truncate_batches(fs, size)
    }

    /// Removes mappings beyond the target, including those left by a crash.
    /// The caller excludes file growth across journal waits. Rebuild the path
    /// from the current tree after every batch, even at an unchanged EOF.
    pub(super) fn truncate_batches(&self, fs: &Ext4, new_size: usize) -> Result<()> {
        loop {
            let mut update = fs.begin_update_with(|| UpdateKind::Truncate {
                nr_allocated_blocks: self.inner.read().nr_allocated_blocks(),
            })?;
            let mut inner = self.inner.write();
            let old_size = inner.file_size();
            let progress = inner.shrink(&mut update, new_size).inspect_err(|_| {
                // After an earlier committed batch a failed continuation
                // must not allow growth to expose the old suffix again.
                if inner.truncating {
                    update.abort_journal();
                }
            })?;
            inner.flush_tail_before_commit(&update, new_size, old_size)?;
            inner.stage_with_cleanup(&mut update, self.ino, progress == TruncateProgress::More)?;
            drop(inner);
            update.finish()?;
            if progress == TruncateProgress::Complete {
                return Ok(());
            }
        }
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
        let _guard = self.data_lock.write();
        if fs.journal.get().is_some() {
            // Only regular files can be recovered as linked orphans.
            if self.type_ != InodeType::File {
                return Err(errno!(
                    EOPNOTSUPP,
                    "cannot preallocate a journaled directory"
                ));
            }
            self.inner.read().check_fallocate(&fs, mode, end)?;
            return self.preallocate_batches(&fs, mode, offset..end);
        }
        let mut update = fs.begin_update(UpdateKind::Preallocate)?;
        let mut inner = self.inner.write();
        inner.check_fallocate(&fs, mode, end)?;
        let old_size = inner.file_size();
        let result = inner
            .allocate_range_blocks(&mut update, offset, end)
            .and_then(|_| {
                if matches!(mode, FallocMode::Allocate) && end > old_size {
                    inner.expand(&update, end)?;
                }
                Ok(())
            });
        if result.is_err() {
            inner.rollback_fallocate(&mut update, old_size);
        } else {
            inner.set_mtime_ctime(utils::now());
        }
        result
    }

    /// Allocates indirect blocks without publishing an enlarged size until the
    /// last batch. A crash or a failed allocation trims any temporary suffix.
    fn preallocate_batches(&self, fs: &Ext4, mode: FallocMode, range: Range<usize>) -> Result<()> {
        let end = Iblock::try_from(range.end.div_ceil(BLOCK_SIZE)).map_err(|_| errno!(EFBIG))?;
        let mut pos = (range.start / BLOCK_SIZE) as Iblock;
        let old_size = self.file_size();
        let mut beyond_eof = false;
        let allocation = AllocationMode::Initialized;
        while pos < end {
            let mut update = fs.begin_update(UpdateKind::Preallocate)?;
            let mut inner = self.inner.write();
            let result = (|| -> Result<()> {
                let mapping = inner.block_manager()?;
                loop {
                    let (next, change) = mapping.allocate_run(&mut update, pos..end, allocation)?;
                    beyond_eof |= change == MappingChange::Changed
                        && next as usize > old_size.div_ceil(BLOCK_SIZE);
                    pos = next;
                    if pos == end || update.mapping_credits() < allocation.run_credits() {
                        break;
                    }
                }
                if pos == end {
                    if matches!(mode, FallocMode::Allocate) {
                        inner.expand(&update, range.end)?;
                    }
                    inner.set_mtime_ctime(utils::now());
                }
                Ok(())
            })();
            let cleanup = beyond_eof && (pos != end || result.is_err());
            inner.stage_with_cleanup(&mut update, self.ino, cleanup)?;
            drop(inner);
            update.finish()?;
            if let Err(err) = result {
                if cleanup {
                    self.truncate_batches(fs, old_size)?;
                }
                return Err(err);
            }
        }
        Ok(())
    }

    /// Initializes the backing block before dirtying a journaled file page.
    ///
    /// Pass an unlocked page. A detached page is skipped because the fault
    /// handler retries the lookup on success.
    pub(in ext4) fn prepare_shared_write(&self, page: &CachePage) -> Result<()> {
        let fs = self.fs()?;
        let idx = page.metadata().index();
        let iblock = Iblock::try_from(idx).map_err(|_| errno!(EFAULT))?;
        loop {
            let inner = self.inner.read();
            if idx >= inner.file_size().div_ceil(BLOCK_SIZE) {
                return Err(errno!(EFAULT, "write fault beyond end of file"));
            }
            if inner
                .block_manager()?
                .lookup_readable_block(iblock)?
                .is_some()
            {
                let page = page.lock_guard();
                if !page.is_attached() {
                    return Ok(());
                }
                let state = page.state();
                if state.is_uninit() || state.is_managed_dirty() {
                    return Err(errno!(EBUSY, "page cannot be dirtied by a shared mapping"));
                }
                page.set_dirty();
                return Ok(());
            }
            drop(inner);

            // Journal admission can sleep. Recheck the page and EOF under the
            // inode write lock. Allocation rechecks the mapping itself.
            let mut update = fs.begin_update(UpdateKind::BufferedWrite)?;
            let mut inner = self.inner.write();
            if !page.lock_guard().is_attached() {
                return Ok(());
            }
            if idx >= inner.file_size().div_ceil(BLOCK_SIZE) {
                return Err(errno!(EFAULT, "write fault beyond end of file"));
            }
            let allocation = inner.block_manager()?.allocate_range_blocks(
                &mut update,
                idx,
                idx + 1,
                AllocationMode::Initialized,
            );
            match allocation {
                Ok(MappingChange::Changed) => inner.stage(&mut update, self.ino)?,
                Ok(MappingChange::Unchanged) => {}
                Err(err) => {
                    drop(inner);
                    return update.finish_failed_allocation(err);
                }
            }
            drop(inner);
            update.finish()?;
            // Revalidate the mapping before dirtying the page.
        }
    }

    /// Resolves faults on the destination buffer outside the inode read lock.
    ///
    /// A shared write fault can require this same inode's write lock. After
    /// resolving it, recheck EOF and resume at the first uncopied byte.
    fn read_with_fault_retry(
        &self,
        offset: usize,
        writer: &mut VmWriter,
        readahead: Option<&Readahead>,
    ) -> Result<usize> {
        let task = Task::current();
        let local = task
            .as_ref()
            .and_then(|task| task.as_thread_local())
            .filter(|local| !local.is_page_fault_disabled());

        let mut dst = writer.clone_exclusive();
        let start = dst.cursor().addr();
        let read_fn = |dst: &mut VmWriter| -> Result<()> {
            let inner = self.inner.read();
            let pos = offset + (dst.cursor().addr() - start);
            dst.limit(inner.file_size().saturating_sub(pos));
            if dst.has_avail() {
                inner.page_cache().read_buffered(pos, dst, readahead)?;
            }
            Ok(())
        };
        let result = if let Some(local) = local {
            loop {
                if let Some(result) = local.with_page_fault_disabled(|| read_fn(&mut dst)) {
                    break result;
                }

                // The source page is resident during the copy, so only the destination
                // can fault. The writer stops at the first uncopied byte.
                let fault = PageFaultInfo::new(dst.cursor().addr(), VmPerms::WRITE);
                if CurrentUserSpace::new(local)
                    .vmar()
                    .handle_page_fault(&fault)
                    .is_err()
                {
                    break Err(errno!(EFAULT, "cannot write to the read buffer"));
                }
            }
        } else {
            read_fn(&mut dst)
        };

        let copied = dst.cursor().addr() - start;
        if copied == 0 {
            result?;
        }
        writer.skip(copied);
        Ok(copied)
    }

    /// Reads file data directly from data blocks into `writer`.
    ///
    /// The caller holds `data_lock` across windows. Release `inner` and the
    /// mapping lock before copying a window into a potentially mapped file.
    fn read_direct_blocks(&self, fs: &Ext4, offset: usize, writer: &mut VmWriter) -> Result<usize> {
        enum ReadRun {
            Data(BioSegment),
            Zeros(usize),
        }
        // Bound DMA staging to one BIO budget, even for fragmented mappings.
        let mut pos = offset;
        let mut end = offset.saturating_add(writer.avail());
        while pos < end {
            let inner = self.inner.read();
            end = end.min(inner.file_size());
            if pos >= end {
                break;
            }
            let window_end =
                end.min(pos.saturating_add(DIRECT_READ_WINDOW_BLOCKS as usize * BLOCK_SIZE));
            let current = Iblock::try_from(pos / BLOCK_SIZE)
                .map_err(|_| errno!(EINVAL, "logical block number overflow"))?;
            let stop = Iblock::try_from(window_end.div_ceil(BLOCK_SIZE))
                .map_err(|_| errno!(EINVAL, "logical block number overflow"))?;
            inner.page_cache().flush_range(pos..window_end)?;
            let mut ranges = inner.block_manager()?.iter_io_ranges(current..stop)?;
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
            drop(ranges);
            drop(inner);
            writer.limit(end - pos);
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
            pos = window_end;
        }
        Ok(pos - offset)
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
    pub(super) fn prepare_write(
        &mut self,
        update: &mut MetadataUpdate<'_>,
        offset: usize,
        end: usize,
    ) -> Result<MappingChange> {
        let old_size = self.file_size();
        if end > old_size {
            self.ensure_size_within_limit(update.fs, end)?;
            self.resize_page_cache(end, old_size)?;
        }

        self.allocate_range_blocks(update, offset, end)
    }

    /// Attempts to restore the old EOF after a failed write, logging cleanup errors.
    pub(super) fn rollback_write(
        &mut self,
        update: &mut MetadataUpdate<'_>,
        old_size: usize,
        end: usize,
    ) {
        if end <= old_size {
            return;
        }
        if let Err(err) = self.resize_page_cache(old_size, end) {
            // Keep the backing blocks while the cache may still expose them.
            error!(
                "write_at: cleanup page cache resize failed: old_size={}, err={:?}",
                old_size, err
            );
            return;
        }

        if let Ok(block_manager) = self.block_manager()
            && let Err(err) = block_manager.truncate_to_byte_len(update, old_size)
        {
            error!("write_at: cleanup block truncate failed: {:?}", err);
        }
    }

    /// Waits for dirty data in the file byte `range` before the journal can
    /// commit metadata that exposes it. A write error aborts the journal.
    /// Without a journal this is a no-op.
    pub(super) fn flush_data_before_commit(
        &self,
        update: &MetadataUpdate<'_>,
        range: Range<usize>,
    ) -> Result<()> {
        if let Some(mount) = update.fs.journal.get()
            && !range.is_empty()
        {
            self.page_cache()
                .flush_range(range)
                .inspect_err(|_| mount.abort())?;
        }
        Ok(())
    }

    /// Writes file data at `offset` through the inode page cache.
    fn write_at(
        &mut self,
        update: &mut MetadataUpdate<'_>,
        offset: usize,
        reader: &mut VmReader,
    ) -> Result<MappingChange> {
        let write_len = reader.remain();
        let end = offset
            .checked_add(write_len)
            .ok_or_else(|| errno!(EINVAL, "write range overflow"))?;
        let old_size = self.file_size();

        let mut guard = DropGuard::new((self, update), |(inner, update)| {
            inner.rollback_write(update, old_size, end)
        });
        let (this, update) = &mut *guard;
        let change = this.prepare_write(update, offset, end)?;
        this.page_cache().write(offset, reader)?;

        let (this, _) = DropGuard::dismiss(guard);
        this.set_mtime_ctime(utils::now());
        if end > old_size {
            this.set_file_size(end);
        }
        Ok(change)
    }

    /// Writes file data directly after invalidating overlapping cached pages.
    fn write_direct_at(
        &mut self,
        update: &mut MetadataUpdate<'_>,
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

        let mut guard = DropGuard::new((self, update), |(inner, update)| {
            inner.rollback_write(update, old_size, end)
        });
        let (this, update) = &mut *guard;
        if end > old_size {
            this.ensure_size_within_limit(update.fs, end)?;
            this.resize_page_cache(end, old_size)?;
        }
        this.block_manager()?.allocate_range_blocks(
            update,
            offset / BLOCK_SIZE,
            end / BLOCK_SIZE,
            AllocationMode::Unwritten,
        )?;

        this.write_direct_run(update, offset, reader)?;
        let (this, _) = DropGuard::dismiss(guard);
        this.set_mtime_ctime(utils::now());
        if end > this.file_size() {
            this.set_file_size(end);
        }
        Ok(write_len)
    }

    /// Drains direct I/O and evicts stale cache pages before another
    /// mapping change or a rollback can release any of these blocks.
    fn write_direct_run(
        &mut self,
        update: &mut MetadataUpdate<'_>,
        offset: usize,
        reader: &mut VmReader,
    ) -> Result<()> {
        let end = offset + reader.remain();
        let discard_start_bytes = offset.min(self.file_size());
        let discard_end_bytes = end.min(self.file_size());
        if discard_start_bytes < discard_end_bytes {
            self.page_cache()
                .invalidate_range(discard_start_bytes..discard_end_bytes)?;
        }

        let write_result = self.write_direct_blocks(update, offset, reader);

        // Evict pages that may have been brought in by concurrent readahead.
        // Even a failed write may have overwritten some blocks. Evict before
        // rollback so shrinking the cache cannot dirty a stale partial page.
        let evict_result = self.page_cache().evict_range(discard_start_bytes..end);
        write_result?;
        evict_result
    }

    /// Writes file data directly to already-allocated data blocks.
    /// Converts encountered unwritten mappings only after all data writes succeed.
    /// Both individual BIO buffers and each outstanding batch have a bounded
    /// page budget, independent of extent length and the caller's write size.
    fn write_direct_blocks(
        &mut self,
        update: &mut MetadataUpdate<'_>,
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
                        update
                            .fs
                            .write_blocks_async(bid, segment, None, &mut io_batch)?;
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
            mapping.mark_direct_written(update, iblock_start as usize, iblock_end as usize)?;
        }
        Ok(())
    }

    /// Flushes a zeroed partial block before committing a file size change.
    /// Only bytes in `start..end` up to the next block boundary are relevant.
    fn flush_tail_before_commit(
        &self,
        update: &MetadataUpdate<'_>,
        start: usize,
        end: usize,
    ) -> Result<()> {
        if !is_block_aligned(start) && start < end {
            self.flush_data_before_commit(update, start..end.min(start.align_up(BLOCK_SIZE)))?;
        }
        Ok(())
    }

    /// Attempts mapping cleanup after failed preallocation, logging cleanup errors.
    fn rollback_fallocate(&mut self, update: &mut MetadataUpdate<'_>, old_size: usize) {
        if let Ok(block_manager) = self.block_manager()
            && let Err(err) = block_manager.truncate_to_byte_len(update, old_size)
        {
            error!("fallocate: cleanup block truncate failed: {:?}", err);
        }
    }

    fn check_resize(&self) -> Result<()> {
        if self.is_fast_symlink() && self.file_size() != 0 {
            return Err(errno!(EINVAL));
        }
        if self
            .desc
            .flags
            .intersects(FileFlags::APPEND_ONLY | FileFlags::IMMUTABLE)
        {
            return Err(errno!(EPERM));
        }
        Ok(())
    }

    fn check_fallocate(&self, fs: &Ext4, mode: FallocMode, end: usize) -> Result<()> {
        if self.uses_extents() {
            return Err(errno!(
                EOPNOTSUPP,
                "fallocate is not supported for extent-based inodes"
            ));
        }
        if end > self.file_size() {
            self.ensure_size_within_limit(fs, end)?;
        }
        if !matches!(mode, FallocMode::Allocate | FallocMode::AllocateKeepSize) {
            return Err(errno!(
                EOPNOTSUPP,
                "fallocate with the specified flags is not supported"
            ));
        }
        Ok(())
    }

    fn shrink(
        &mut self,
        update: &mut MetadataUpdate<'_>,
        new_size: usize,
    ) -> Result<TruncateProgress> {
        let old_size = self.desc.size as usize;

        let mapping = self.block_manager()?.clone();
        // Read and validate the candidate before cache resize can discard data.
        // Keep the inode write lock, but release the mapping lock so page-cache
        // tail zeroing can resolve the still-published mappings.
        let prepared = mapping.prepare_truncate(update, new_size, self.inode_type())?;
        if old_size != new_size {
            self.resize_page_cache(new_size, old_size)?;
        }
        let cleanup_result = prepared.commit();
        // Mapping acceptance is not undone by a deferred-release error. Keep
        // inode size, page-cache bounds and timestamps consistent before
        // reporting that cleanup still needs filesystem retry.
        if old_size != new_size {
            self.set_file_size(new_size);
            self.set_mtime_ctime(utils::now());
        }
        cleanup_result.inspect_err(|_| update.abort_journal())
    }

    fn expand(&mut self, update: &MetadataUpdate<'_>, new_size: usize) -> Result<()> {
        let old_size = self.file_size();

        if new_size <= old_size {
            return Ok(());
        }
        self.ensure_size_within_limit(update.fs, new_size)?;
        self.resize_page_cache(new_size, old_size)?;
        self.flush_tail_before_commit(update, old_size, new_size)
            .inspect_err(|_| self.discard_cached_growth(new_size))?;
        self.set_file_size(new_size);
        Ok(())
    }

    fn discard_cached_growth(&mut self, cache_end: usize) {
        let size = self.file_size();
        if cache_end > size
            && let Err(err) = self.resize_page_cache(size, cache_end)
        {
            error!("failed to discard cached data beyond EOF: {:?}", err);
        }
    }

    /// Allocates any missing data blocks covering the requested file byte range.
    fn allocate_range_blocks(
        &mut self,
        update: &mut MetadataUpdate<'_>,
        offset: usize,
        end: usize,
    ) -> Result<MappingChange> {
        let start_block = offset / BLOCK_SIZE;
        let end_block = end.div_ceil(BLOCK_SIZE);
        self.block_manager()?.allocate_range_blocks(
            update,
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

// Limit faultable input staging independently of transaction credits.
const WRITE_WINDOW_BYTES: usize = 32 * PAGE_SIZE;

// Use the 256-vector BIO limit to size the temporary DMA buffer for each
// direct I/O request. Count one page per vector for a conservative bound,
// since a vector can span multiple pages.
//
// Reference: <https://elixir.bootlin.com/linux/v7.0/source/include/linux/bio.h#L13>
const DIRECT_BIO_MAX_PAGES: usize = 256;
const DIRECT_BIO_BLOCKS: u32 = (DIRECT_BIO_MAX_PAGES * PAGE_SIZE / BLOCK_SIZE) as u32;
// A fragmented read can submit several BIOs. Limit their combined DMA
// buffers to one full BIO until the window is copied to the caller.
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
        // If the second window fails, the partial third window must remain untouched.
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
            .allocate_range_blocks(
                &mut f.fs.unjournaled_update(),
                0,
                blocks,
                AllocationMode::Unwritten,
            )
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
                .allocate_range_blocks(
                    &mut f.fs.unjournaled_update(),
                    i,
                    i + 1,
                    AllocationMode::Unwritten,
                )
                .unwrap();
            blocker_mapping
                .allocate_range_blocks(
                    &mut f.fs.unjournaled_update(),
                    i,
                    i + 1,
                    AllocationMode::Unwritten,
                )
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
        blocker_mapping
            .truncate_to_byte_len(&mut f.fs.unjournaled_update(), 0)
            .unwrap();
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
        // Exercise failures on both sides of the first read window boundary.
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
            .allocate_range_blocks(
                &mut f.fs.unjournaled_update(),
                1,
                3,
                AllocationMode::Unwritten,
            )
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
        // Drop both the decoded node and the physical page before injecting
        // an I/O error on the next tree traversal.
        f.evict_metadata(node_bid);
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
                assert!(group.is_allocated_data_range(bid..bid + 1).unwrap());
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
        assert!(
            group
                .is_allocated_data_range(data_bids[0]..data_bids[0] + 1)
                .unwrap()
        );
        assert!(
            !group
                .is_allocated_data_range(data_bids[1]..data_bids[1] + 1)
                .unwrap()
        );
        for &bid in data_bids[2..].iter().chain(core::iter::once(&node_bid)) {
            assert!(group.is_allocated_data_range(bid..bid + 1).unwrap());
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
            assert!(group.is_allocated_data_range(bid..bid + 1).unwrap());
        }
        assert!(
            group
                .is_allocated_data_range(data_bids[0]..data_bids[0] + 1)
                .unwrap()
        );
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
