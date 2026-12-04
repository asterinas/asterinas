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
//! The resulting jobs run in the foreground or on workers.
//! Each file page completes after all of its data and zero-fill fragments finish.

use core::ops::Range;

use hashbrown::HashMap;
use io_util::batch::IoBatch;
use ostd::mm::{self, io::util::HasVmReaderWriter};

use super::{
    super::{
        compressed::{
            PclusterJob, PclusterOutputGroup,
            mapping::{self, PclusterKey, PclusterMapping},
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

const MAX_SYNC_DECOMPRESS_BYTES: usize = 12 * 1024;

type PclusterOutputGroups = HashMap<PclusterKey, PclusterOutputGroup>;

/// Last extent mapping and fragment plans reused during page preparation.
struct PagePreparation {
    last_mapping: PclusterMapping,
    /// Page fragment plans: (pcluster key, source byte range in the decompressed
    /// or copied output, destination byte range within the file-cache page).
    /// The two ranges are half-open and have equal lengths.
    plans: Vec<(PclusterKey, Range<usize>, Range<usize>)>,
}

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
            // Release the pages that remain in the input iterator.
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
    /// Initializes an output page from a data block or inline metadata bytes.
    ///
    /// Data blocks are submitted for asynchronous reading.
    /// Inline bytes are
    /// copied from the metadata cache, zero-filled to the end of the page, and
    /// marked up to date before the page is unlocked in this call.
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

    /// Prepares reads and decompression for one locked file-cache page.
    ///
    /// Maps the page into output fragments, registers the page in `batch`, and
    /// attaches its fragments to their pclusters.
    /// Bytes past EOF are zero-filled.
    /// Selects foreground or worker execution using the policy and input cache state
    /// before input prefetch, then prepares the input reads and dispatches the jobs.
    fn read_compressed_page(
        &self,
        fs: &Erofs,
        idx: usize,
        page: LockedCachePage,
        batch: &mut IoBatch,
    ) -> Result<()> {
        let policy = fs.sync_decompress_policy();

        let mut groups = HashMap::new();
        let mut zero_range = None;
        let page_start_bytes = idx * mm::PAGE_SIZE;
        let first_mapping =
            mapping::map_extent(self.inode_desc(), fs.metadata_cache(), page_start_bytes)?;
        let page_task = {
            let mut preparation = PagePreparation {
                last_mapping: first_mapping.clone(),
                plans: Vec::new(),
            };
            self.prepare_compressed_page(
                fs,
                idx,
                page,
                &mut groups,
                &mut zero_range,
                &mut preparation,
            )?
        };

        // Keep the page task local until every pcluster group has been registered.
        let jobs = fs
            .pcluster_manager()
            .register_groups(groups.into_values().collect())?;
        batch.push(page_task);
        if let Some(zero_range) = zero_range {
            zero_range.zero_and_finish();
        }

        // Demand reads use the input cache state before prefetch to select the executor.
        let run_in_foreground = match policy {
            SyncDecompressPolicy::Auto | SyncDecompressPolicy::ForceOn => true,
            SyncDecompressPolicy::ForceOff => PclusterJob::all_required_inputs_ready(&jobs),
        };

        let prepared = PclusterJob::prepare_batch(jobs);
        if run_in_foreground {
            prepared.run_foreground();
        } else {
            prepared.post();
        }
        Ok(())
    }

    /// Prepares reads and decompression for a run of locked file-cache pages.
    ///
    /// Groups output fragments by pcluster, registers pages in `batch`, and
    /// zero-fills EOF tails and prepares pcluster input reads.
    /// Jobs run in the foreground when policy selects it or
    /// their required inputs are cached; otherwise they are posted to workers.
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
        let policy = fs.sync_decompress_policy();

        let mut page_tasks = Vec::new();
        let mut zero_range: Option<ZeroFillPageRange> = None;
        let mut groups = HashMap::new();
        let (first_idx, first_page) = pages.next().unwrap();
        let first_page_start_bytes = first_idx * mm::PAGE_SIZE;
        let first_mapping = mapping::map_extent(
            self.inode_desc(),
            fs.metadata_cache(),
            first_page_start_bytes,
        )?;
        {
            // Reuse the extent mapping and fragment-plan capacity across the page run.
            let mut preparation = PagePreparation {
                last_mapping: first_mapping.clone(),
                plans: Vec::new(),
            };
            for (idx, page) in core::iter::once((first_idx, first_page)).chain(pages) {
                let page_task = self.prepare_compressed_page(
                    fs,
                    idx,
                    page,
                    &mut groups,
                    &mut zero_range,
                    &mut preparation,
                )?;
                page_tasks.push(page_task);
            }
        }

        let jobs = fs
            .pcluster_manager()
            .register_groups(groups.into_values().collect())?;
        for page_task in page_tasks {
            batch.push(page_task);
        }
        if let Some(page_fragment) = zero_range {
            page_fragment.zero_and_finish();
        }
        let prepared = PclusterJob::prepare_batch(jobs);

        let run_in_foreground = if policy == SyncDecompressPolicy::ForceOn
            && run_len_bytes <= MAX_SYNC_DECOMPRESS_BYTES
        {
            true
        } else {
            prepared.all_required_inputs_ready()
        };
        if run_in_foreground {
            prepared.run_foreground();
        } else {
            prepared.post();
        }
        Ok(())
    }

    /// Builds the output fragments and completion task for one locked file-cache page.
    ///
    /// Splits the page's bytes up to EOF at extent boundaries.
    /// For each fragment, finds or creates its pcluster,
    /// records the source range in the pcluster output and the destination range within the page.
    /// `preparation` reuses the last extent mapping and the temporary fragment-plan buffer.
    ///
    /// Creates an `OutputPageTask` that owns the page and counts its data and
    /// zero-fill fragments.
    /// Adds data fragments to `groups` by pcluster key and
    /// stores any tail beyond EOF in `zero_range` for later zero-filling.
    /// The page read paths register the returned task in their I/O batch and
    /// attach the grouped fragments to their pclusters.
    fn prepare_compressed_page(
        &self,
        fs: &Erofs,
        idx: usize,
        page: LockedCachePage,
        groups: &mut PclusterOutputGroups,
        zero_range: &mut Option<ZeroFillPageRange>,
        preparation: &mut PagePreparation,
    ) -> Result<Arc<OutputPageTask>> {
        let file_size_bytes = self.inode_desc().size_bytes();
        let page_start_bytes = idx * mm::PAGE_SIZE;
        if page_start_bytes >= file_size_bytes {
            return Err(errno!(EINVAL));
        }
        let valid_len_bytes = mm::PAGE_SIZE.min(file_size_bytes - page_start_bytes);
        let page_valid_end_bytes = page_start_bytes + valid_len_bytes;

        // Split the page at extent boundaries and record both relative byte ranges.
        let PagePreparation {
            last_mapping,
            plans,
        } = preparation;
        let mut cursor_bytes = page_start_bytes;
        while cursor_bytes < page_valid_end_bytes {
            if !last_mapping.file_range_bytes().contains(&cursor_bytes) {
                *last_mapping =
                    mapping::map_extent(self.inode_desc(), fs.metadata_cache(), cursor_bytes)?;
            }
            let extent_range_bytes = last_mapping.file_range_bytes();
            let fragment_end_bytes = extent_range_bytes.end.min(page_valid_end_bytes);
            let source_range_bytes = cursor_bytes - extent_range_bytes.start
                ..fragment_end_bytes - extent_range_bytes.start;
            let page_range_bytes =
                cursor_bytes - page_start_bytes..fragment_end_bytes - page_start_bytes;
            let key = last_mapping.key();
            if let Some(group) = groups.get(&key) {
                group.validate_mapping(last_mapping)?;
            } else {
                let pcluster = fs
                    .pcluster_manager()
                    .prepare_object(last_mapping, fs.metadata_cache())?;
                groups.insert(key, PclusterOutputGroup::new(pcluster));
            }
            plans.push((key, source_range_bytes, page_range_bytes));
            cursor_bytes = fragment_end_bytes;
        }

        // Data and zero-fill fragments share one completion count for this page.
        let has_zero_tail = valid_len_bytes < mm::PAGE_SIZE;
        let page_task = OutputPageTask::new(page, plans.len() + usize::from(has_zero_tail));
        if has_zero_tail {
            *zero_range = Some(ZeroFillPageRange::new(
                page_task.clone(),
                valid_len_bytes..mm::PAGE_SIZE,
            ));
        }

        for (key, source_range_bytes, page_range_bytes) in plans.drain(..) {
            let page_fragment = PclusterOutputPageRange::new_data(
                page_task.clone(),
                source_range_bytes,
                page_range_bytes,
            );
            groups.get_mut(&key).unwrap().push(page_fragment);
        }
        Ok(page_task)
    }
}
