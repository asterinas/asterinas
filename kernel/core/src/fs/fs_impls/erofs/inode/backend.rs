// SPDX-License-Identifier: MPL-2.0

//! Page-cache backend for EROFS inode data.
//!
//! [`ErofsInode`] implements [`PageCacheBackend`] for its file-data
//! [`PageCache`](crate::vm::page_cache::PageCache).
//! Its read methods receive one file page or a [`PageRun`]
//! and select the corresponding flat or compressed data in the EROFS image.
//!
//! # Read paths
//!
//! A flat layout maps a file page to a data block or inline metadata.
//! Data blocks are read through
//! [`RawPageBackend`](super::super::block_backend::RawPageBackend).
//! Inline data is copied from [`MetadataCache`], and the remainder of the page is zero-filled.
//!
//! A compressed layout splits each file page at extent boundaries.
//! Fragments that use the same pcluster are grouped into one processing round
//! so they share the pcluster input and its decompression or copy operation.
//! The resulting jobs run in the calling thread or on worker threads.
//! Each file page completes after all of its data and zero-fill fragments finish.
//!
//! Reference: <https://github.com/gregkh/linux/blob/v7.3.8/fs/erofs/super.c>
//! Reference: <https://github.com/gregkh/linux/blob/v7.3.8/fs/erofs/zdata.c>

use io_util::batch::IoBatch;
use ostd::mm::{self, io::util::HasVmReaderWriter};

use super::{
    super::{
        compressed::{
            PclusterOutputGroup, PclusterOutputGroups, PreparedPclusterBatch,
            mapping::PclusterMapping,
            output::{OutputPageTask, PclusterOutputPageRange, ZeroFillPageRange},
        },
        fs::{Erofs, SyncDecompressPolicy},
        meta::MetadataCache,
    },
    ErofsInode,
    desc::{InodeDataLayout, PageMapping},
};
use crate::{
    prelude::{Arc, Result, Vec, errno},
    vm::page_cache::{LockedCachePage, PageCacheBackend, PageRun},
};

impl PageCacheBackend for ErofsInode {
    fn read_page_async(
        &self,
        idx: usize,
        locked_page: LockedCachePage,
        io_batch: &mut IoBatch,
    ) -> Result<()> {
        let fs = self.file_system()?;
        let layout = self.inode_desc().data_layout();
        if matches!(layout, InodeDataLayout::Compressed(_)) {
            return self.read_compressed_page(&fs, idx, locked_page, io_batch);
        }
        let mapping = self.inode_desc().map_flat_page(idx)?;
        self.read_flat_page(mapping, locked_page, fs.metadata_cache(), io_batch)
    }

    fn read_pages_async(&self, pages: PageRun<'_>, io_batch: &mut IoBatch) -> Result<()> {
        let run_len_bytes = pages.len() * mm::PAGE_SIZE;
        let start_idx = pages.start_idx();
        let mut pages = pages
            .enumerate()
            .map(|(offset, page)| (start_idx + offset, page));
        let result = (|| {
            let fs = self.file_system()?;
            let layout = self.inode_desc().data_layout();
            if matches!(layout, InodeDataLayout::Compressed(_)) {
                return self.read_compressed_pages(&fs, &mut pages, io_batch, run_len_bytes);
            }
            for (idx, page) in pages.by_ref() {
                let mapping = self.inode_desc().map_flat_page(idx)?;
                self.read_flat_page(mapping, page, fs.metadata_cache(), io_batch)?;
            }
            Ok(())
        })();
        if result.is_err() {
            pages.for_each(drop);
        }
        result
    }

    fn write_page_async(
        &self,
        _idx: usize,
        _locked_page: LockedCachePage,
        _io_batch: &mut IoBatch,
    ) -> Result<()> {
        Err(errno!(EROFS))
    }
}

impl ErofsInode {
    /// Starts a read of a plain or inline file page.
    ///
    /// Data-block reads complete asynchronously; inline reads finish before this call returns.
    /// Bytes past EOF are zero-filled.
    fn read_flat_page(
        &self,
        mapping: PageMapping,
        locked_page: LockedCachePage,
        cache: &MetadataCache,
        batch: &mut IoBatch,
    ) -> Result<()> {
        match mapping {
            PageMapping::Block {
                device_start_bytes,
                file_valid_bytes,
            } => self.raw_backend.read_file_page_async(
                device_start_bytes,
                file_valid_bytes,
                locked_page,
                batch,
            ),
            PageMapping::Inline {
                start_bytes,
                len_bytes,
            } => {
                {
                    let mut writer = locked_page.writer();
                    writer.limit(len_bytes);
                    cache.read(start_bytes, &mut writer.to_fallible())?;
                }
                locked_page
                    .writer()
                    .skip(len_bytes)
                    .fill_zeros(mm::PAGE_SIZE - len_bytes);
                locked_page.set_up_to_date();
                Ok(())
            }
            PageMapping::Eof => Err(errno!(EINVAL)),
        }
    }

    /// Starts a read of one compressed file page.
    ///
    /// Bytes past EOF are zero-filled.
    fn read_compressed_page(
        &self,
        fs: &Erofs,
        page_idx: usize,
        locked_page: LockedCachePage,
        batch: &mut IoBatch,
    ) -> Result<()> {
        let policy = fs.sync_decompress_policy();

        let mut pcluster_output_groups = PclusterOutputGroups::new();
        let mut zero_fill_fragment = None;
        let page_file_start_bytes = page_idx * mm::PAGE_SIZE;
        let mut cached_extent_mapping = self
            .inode_desc()
            .map_compressed_extent(fs.metadata_cache(), page_file_start_bytes)?;
        let page_task = self.prepare_compressed_page(
            fs,
            page_idx,
            locked_page,
            &mut pcluster_output_groups,
            &mut zero_fill_fragment,
            &mut cached_extent_mapping,
        )?;

        // Failed registration must not leave the batch waiting on unscheduled fragments.
        let jobs = fs
            .pcluster_manager()
            .register_groups(pcluster_output_groups)?;
        batch.push(page_task);
        if let Some(zero_fill_fragment) = zero_fill_fragment {
            zero_fill_fragment.zero_and_finish();
        }

        let prepared = PreparedPclusterBatch::new(jobs);
        let inputs_ready = prepared.all_required_inputs_ready();
        let should_run_in_foreground = match policy {
            SyncDecompressPolicy::Auto | SyncDecompressPolicy::ForceOn => true,
            SyncDecompressPolicy::ForceOff => inputs_ready,
        };
        if !inputs_ready {
            prepared.prefetch_inputs();
        }

        if should_run_in_foreground {
            prepared.run_foreground();
        } else {
            prepared.post();
        }
        Ok(())
    }

    /// Starts reads for a run of compressed file pages.
    ///
    /// Bytes past EOF are zero-filled.
    fn read_compressed_pages<I>(
        &self,
        fs: &Erofs,
        mut pages: I,
        batch: &mut IoBatch,
        run_len_bytes: usize,
    ) -> Result<()>
    where
        I: Iterator<Item = (usize, LockedCachePage)>,
    {
        // Limit forced synchronous readahead work in the calling thread.
        // The limit matches the three-page default in Linux EROFS with 4 KiB pages.
        const MAX_SYNC_DECOMPRESS_BYTES: usize = 12 * 1024;

        let policy = fs.sync_decompress_policy();

        let mut pcluster_output_groups = PclusterOutputGroups::new();
        let mut zero_fill_fragment = None;
        let (first_page_idx, first_locked_page) = pages.next().unwrap();
        let first_page_file_start_bytes = first_page_idx * mm::PAGE_SIZE;
        let mut cached_extent_mapping = self
            .inode_desc()
            .map_compressed_extent(fs.metadata_cache(), first_page_file_start_bytes)?;
        let mut page_tasks = Vec::new();
        for (page_idx, locked_page) in
            core::iter::once((first_page_idx, first_locked_page)).chain(pages)
        {
            let page_task = self.prepare_compressed_page(
                fs,
                page_idx,
                locked_page,
                &mut pcluster_output_groups,
                &mut zero_fill_fragment,
                &mut cached_extent_mapping,
            )?;
            page_tasks.push(page_task);
        }

        let jobs = fs
            .pcluster_manager()
            .register_groups(pcluster_output_groups)?;
        for page_task in page_tasks {
            batch.push(page_task);
        }
        if let Some(zero_fill_fragment) = zero_fill_fragment {
            zero_fill_fragment.zero_and_finish();
        }
        let prepared = PreparedPclusterBatch::new(jobs);
        let inputs_ready = prepared.all_required_inputs_ready();
        let should_run_in_foreground = match policy {
            SyncDecompressPolicy::ForceOn => {
                run_len_bytes <= MAX_SYNC_DECOMPRESS_BYTES || inputs_ready
            }
            SyncDecompressPolicy::Auto | SyncDecompressPolicy::ForceOff => inputs_ready,
        };
        if !inputs_ready {
            prepared.prefetch_inputs();
        }
        if should_run_in_foreground {
            prepared.run_foreground();
        } else {
            prepared.post();
        }
        Ok(())
    }

    /// Prepares data fragments and an EOF tail for one locked file page.
    ///
    /// Returns the page's completion task. The calling thread registers
    /// `pcluster_output_groups` with their pclusters and adds the task to its I/O batch.
    /// Any EOF tail is returned through `zero_fill_fragment`
    /// for the calling thread to zero and complete.
    fn prepare_compressed_page(
        &self,
        fs: &Erofs,
        page_idx: usize,
        locked_page: LockedCachePage,
        pcluster_output_groups: &mut PclusterOutputGroups,
        zero_fill_fragment: &mut Option<ZeroFillPageRange>,
        cached_extent_mapping: &mut PclusterMapping,
    ) -> Result<Arc<OutputPageTask>> {
        let file_size_bytes = self.inode_desc().size_bytes();
        let page_file_start_bytes = page_idx * mm::PAGE_SIZE;
        if page_file_start_bytes >= file_size_bytes {
            return Err(errno!(EINVAL));
        }
        let page_valid_len_bytes = mm::PAGE_SIZE.min(file_size_bytes - page_file_start_bytes);
        let page_file_valid_end_bytes = page_file_start_bytes + page_valid_len_bytes;

        let page_task = OutputPageTask::new(locked_page);
        let mut data_fragment_count = 0;
        let mut file_cursor_bytes = page_file_start_bytes;
        while file_cursor_bytes < page_file_valid_end_bytes {
            if !cached_extent_mapping
                .file_range_bytes()
                .contains(&file_cursor_bytes)
            {
                *cached_extent_mapping = self
                    .inode_desc()
                    .map_compressed_extent(fs.metadata_cache(), file_cursor_bytes)?;
                if let Some(group) = pcluster_output_groups.get(&cached_extent_mapping.key()) {
                    group.validate_mapping(cached_extent_mapping)?;
                }
            }
            let extent_file_range_bytes = cached_extent_mapping.file_range_bytes();
            let fragment_file_end_bytes =
                extent_file_range_bytes.end.min(page_file_valid_end_bytes);
            let pcluster_output_range_bytes = file_cursor_bytes - extent_file_range_bytes.start
                ..fragment_file_end_bytes - extent_file_range_bytes.start;
            let page_range_bytes = file_cursor_bytes - page_file_start_bytes
                ..fragment_file_end_bytes - page_file_start_bytes;
            let pcluster_key = cached_extent_mapping.key();
            if !pcluster_output_groups.contains_key(&pcluster_key) {
                let pcluster = fs
                    .pcluster_manager()
                    .prepare_object(cached_extent_mapping, fs.metadata_cache())?;
                pcluster_output_groups.insert(pcluster_key, PclusterOutputGroup::new(pcluster));
            }
            let data_fragment = PclusterOutputPageRange::new_data(
                page_task.clone(),
                pcluster_output_range_bytes,
                page_range_bytes,
            );
            pcluster_output_groups
                .get_mut(&pcluster_key)
                .unwrap()
                .push(data_fragment);
            data_fragment_count += 1;
            file_cursor_bytes = fragment_file_end_bytes;
        }

        // Counting the EOF tail prevents the page from completing before it is zeroed.
        let needs_zero_fill = page_valid_len_bytes < mm::PAGE_SIZE;
        if needs_zero_fill {
            *zero_fill_fragment = Some(ZeroFillPageRange::new(
                page_task.clone(),
                page_valid_len_bytes..mm::PAGE_SIZE,
            ));
        }

        page_task.set_fragment_count(data_fragment_count + usize::from(needs_zero_fill));
        Ok(page_task)
    }
}
