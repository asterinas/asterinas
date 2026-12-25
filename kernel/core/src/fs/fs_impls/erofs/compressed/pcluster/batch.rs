// SPDX-License-Identifier: MPL-2.0

//! Batch scheduling and completion for pcluster reads.
//!
//! A [`PclusterBatch`] groups pclusters by input readiness
//! and prefetches contiguous ranges of pending input blocks.
//!
//! The calling thread processes ready inputs. [`DispatchMode`] determines
//! whether the calling thread or a worker processes the remaining inputs.
//!
//! Each group evicts selected input pages before completing its output fragments.

#![short_vis_path::add(erofs)]

use core::ops::Range;

use io_util::IoError;
use ostd::mm::{self, VmWriter, io::util::HasVmReaderWriter};
use smallvec::SmallVec;

use super::{
    Pcluster, PclusterBlockInputCache, PclusterManager, PclusterMapping, ProcessedFragments,
};
use crate::{
    prelude::{Arc, Vec, vec},
    thread::work_queue::{self, WorkPriority},
    vm::page_cache::CachePage,
};

/// Pclusters for a single read request on one inode.
#[derive(Default)]
pub(in erofs) struct PclusterBatch {
    /// Block-backed pclusters. A single output page can span two of them.
    block_pclusters: SmallVec<[Arc<Pcluster>; 2]>,
    /// The inline pcluster for the file's final extent, if present.
    inline_pcluster: Option<Arc<Pcluster>>,
}

impl PclusterBatch {
    pub(in erofs) fn new() -> Self {
        Self::default()
    }

    /// Queues a pcluster according to the registering extent's input source.
    pub(super) fn push(&mut self, mapping: &PclusterMapping, pcluster: Arc<Pcluster>) {
        if mapping.is_inline_input() {
            self.inline_pcluster = Some(pcluster);
        } else {
            self.block_pclusters.push(pcluster);
        }
    }

    /// Processes cached inputs in the calling thread and dispatches the remaining inputs.
    pub(in erofs) fn dispatch(mut self, mode: DispatchMode) {
        // Group contiguous input blocks for prefetching and reading.
        self.block_pclusters
            .sort_unstable_by_key(|pcluster| pcluster.mapping.input_offset());

        let Some(first) = self.first() else {
            return;
        };

        let manager = first.manager.upgrade().unwrap();
        let (bypass, pending) = self.partition_inputs(&manager);
        let max_page_count = pending.prefetch_inputs(&manager);
        match mode {
            DispatchMode::ForegroundIfReady => {
                if !pending.is_empty() {
                    work_queue::submit_work_func(
                        move || pending.run(max_page_count),
                        WorkPriority::Normal,
                    );
                }
                Self::run_bypass(bypass, &manager);
            }
            DispatchMode::Foreground => {
                Self::run_bypass(bypass, &manager);
                if !pending.is_empty() {
                    pending.run(max_page_count);
                }
            }
        }
    }

    fn partition_inputs(
        self,
        manager: &PclusterManager,
    ) -> (Vec<(Arc<Pcluster>, CachePage)>, Self) {
        let mut bypass = Vec::new();
        let mut pending = Self::new();

        for pcluster in self.block_pclusters {
            let offset = pcluster.mapping.input_offset();
            if let Some(input_page) = manager.block_input.get_ready_page(offset) {
                bypass.push((pcluster, input_page));
            } else {
                pending.block_pclusters.push(pcluster);
            }
        }

        if let Some(pcluster) = self.inline_pcluster {
            let mapping = &pcluster.mapping;
            let input_page = manager
                .fs
                .upgrade()
                .unwrap()
                .metadata_cache()
                .get_ready_page(mapping.input_offset(), mapping.input_len());
            if let Some(input_page) = input_page {
                bypass.push((pcluster, input_page));
            } else {
                pending.inline_pcluster = Some(pcluster);
            }
        }

        (bypass, pending)
    }

    /// Prefetches contiguous input blocks and returns the longest range in pages.
    fn prefetch_inputs(&self, manager: &PclusterManager) -> usize {
        let mut max_page_count = 0;
        for pclusters in self.block_input_ranges() {
            let offset = pclusters[0].mapping.input_offset();
            let end_offset = offset + pclusters.len() * mm::PAGE_SIZE;
            let _ = manager.block_input.cache().prefetch(offset..end_offset);
            max_page_count = max_page_count.max(pclusters.len());
        }
        max_page_count
    }

    /// Processes pclusters with cached inputs in the calling thread.
    fn run_bypass(bypass: Vec<(Arc<Pcluster>, CachePage)>, manager: &PclusterManager) {
        let Some((first, _)) = bypass.first() else {
            return;
        };

        // Block inputs occupy a full page and precede the optional inline input.
        let mut input_buf = vec![0; first.mapping.input_len()];
        let mut decode_buf = Vec::new();
        let mut processed_fragments = Vec::with_capacity(bypass.len());
        let mut eviction_ranges = Vec::new();

        for (pcluster, input_page) in bypass {
            let input_len = pcluster.mapping.input_len();
            let offset_in_page = pcluster.mapping.input_offset() % mm::PAGE_SIZE;
            VmWriter::from(&mut input_buf[..input_len])
                .write(input_page.reader().skip(offset_in_page));
            drop(input_page);
            processed_fragments.push(pcluster.process(
                Ok(&input_buf[..input_len]),
                &mut decode_buf,
                &mut eviction_ranges,
            ));
        }

        Self::finish_group(&manager.block_input, eviction_ranges, processed_fragments);
    }

    /// Reads the pending inputs and completes their output fragments as a group.
    fn run(&self, max_page_count: usize) {
        let first = self.first().unwrap();
        // The last mount may have disappeared while this batch was queued.
        let Some(manager) = first.manager.upgrade() else {
            for pcluster in self.block_pclusters.iter().chain(&self.inline_pcluster) {
                pcluster.fail_pending_fragments();
            }
            return;
        };

        let mut processed_fragments = Vec::with_capacity(self.len());
        let mut eviction_ranges = Vec::new();
        let mut input_buf = vec![0; max_page_count * mm::PAGE_SIZE];
        let mut read_results = Vec::with_capacity(max_page_count);
        let mut decode_buf = Vec::new();

        for pclusters in self.block_input_ranges() {
            Self::read_range(
                &manager.block_input,
                pclusters,
                &mut input_buf,
                &mut read_results,
            );

            // Keep fragment registration open until the entire range has been read.
            for (idx, pcluster) in pclusters.iter().enumerate() {
                let input = read_results[idx]
                    .map(|()| &input_buf[idx * mm::PAGE_SIZE..(idx + 1) * mm::PAGE_SIZE]);
                processed_fragments.push(pcluster.process(
                    input,
                    &mut decode_buf,
                    &mut eviction_ranges,
                ));
            }
        }

        if let Some(pcluster) = &self.inline_pcluster {
            let input = pcluster.read_inline_input(&manager);
            processed_fragments.push(pcluster.process(
                input.as_deref().map_err(|error| *error),
                &mut decode_buf,
                &mut eviction_ranges,
            ));
        }

        Self::finish_group(&manager.block_input, eviction_ranges, processed_fragments);
    }

    fn len(&self) -> usize {
        self.block_pclusters.len() + self.inline_pcluster.as_slice().len()
    }

    fn is_empty(&self) -> bool {
        self.first().is_none()
    }

    fn first(&self) -> Option<&Arc<Pcluster>> {
        self.block_pclusters
            .first()
            .or(self.inline_pcluster.as_ref())
    }

    /// Groups pclusters whose input blocks are contiguous in the image.
    fn block_input_ranges(&self) -> impl Iterator<Item = &[Arc<Pcluster>]> {
        self.block_pclusters.chunk_by(|prev, next| {
            prev.mapping.input_offset() + mm::PAGE_SIZE == next.mapping.input_offset()
        })
    }

    /// Reads contiguous input blocks and records the result for each page.
    fn read_range(
        block_input: &PclusterBlockInputCache,
        pclusters: &[Arc<Pcluster>],
        input_buf: &mut [u8],
        read_results: &mut Vec<Result<(), IoError>>,
    ) {
        let page_count = pclusters.len();
        let input_buf = &mut input_buf[..page_count * mm::PAGE_SIZE];
        read_results.clear();

        while read_results.len() < page_count {
            let start_idx = read_results.len();
            let offset = pclusters[start_idx].mapping.input_offset();
            let mut writer =
                VmWriter::from(&mut input_buf[start_idx * mm::PAGE_SIZE..]).to_fallible();
            let requested_len = writer.avail();
            let _ = block_input.cache().read_buffered(offset, &mut writer, None);

            let completed_page_count = (requested_len - writer.avail()) / mm::PAGE_SIZE;
            read_results.resize(start_idx + completed_page_count, Ok(()));

            // Skip the failed page and continue reading the remaining pages.
            if writer.has_avail() {
                read_results.push(Err(IoError::Failed));
            }
        }
    }

    /// Evicts selected input pages and completes the group's output fragments.
    fn finish_group(
        block_input: &PclusterBlockInputCache,
        eviction_ranges: Vec<Range<usize>>,
        processed_fragments: Vec<ProcessedFragments>,
    ) {
        for range in eviction_ranges {
            let _ = block_input.cache().evict_range(range);
        }

        for (output_fragments, result) in processed_fragments {
            for fragment in output_fragments {
                fragment.finish(result);
            }
        }
    }
}

/// The execution policy for pclusters with pending inputs.
pub(in erofs) enum DispatchMode {
    /// Run in the calling thread even if inputs need to be fetched.
    Foreground,
    /// Run cached inputs in the calling thread and use a worker for remaining inputs.
    ForegroundIfReady,
}
