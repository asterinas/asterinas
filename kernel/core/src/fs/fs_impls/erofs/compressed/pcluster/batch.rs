// SPDX-License-Identifier: MPL-2.0

//! Pcluster batch preparation, execution, and output completion.
//!
//! A [`PclusterJob`] represents one registered processing round for a pcluster.
//! A [`PreparedPclusterBatch`] runs in the calling thread or a worker thread.
//!
//! # Preparation
//!
//! Block-input jobs are ordered by input offset and placed before inline jobs.
//! The inode backend checks input readiness and requests prefetches for batches
//! with uncached inputs. Prefetches cover contiguous block-input ranges.
//!
//! # Execution
//!
//! Block inputs are read in contiguous ranges, while inline inputs are read
//! through the metadata cache.
//! The batch reuses its input and decode buffers across jobs.
//!
//! # Completion
//!
//! The batch applies input-retention decisions before reporting each round's
//! result to its output fragments.

#![short_vis_path::add(erofs)]

use io_util::IoError;
use ostd::mm::{self, VmWriter};

use super::{Pcluster, PclusterInput, retention};
use crate::{
    prelude::{Arc, Box, Mutex, Vec, vec},
    thread::work_queue::{self, WorkPriority, work_item::WorkItem},
    vm::page_cache::VmoMapMode,
};

/// One round of pcluster processing on behalf of its registered output fragments.
pub(in erofs) struct PclusterJob {
    // Pcluster whose registered fragments are processed by this round.
    pcluster: Arc<Pcluster>,
    // Captured when registration starts this job's round and carried into completion.
    round_id: u64,
    // Output fragments and their processing result.
    completed: Option<CompletedRound>,
}

/// A prepared batch of pcluster processing rounds.
#[must_use]
pub(in erofs) struct PreparedPclusterBatch {
    // Each job retains its registered fragments until this batch executes.
    jobs: Vec<PclusterJob>,
    // The block-backed prefix of the sorted jobs, followed by inline inputs.
    block_input_count: usize,
}

struct CompletedRound {
    // Processed fragments awaiting their shared completion result.
    outputs: Vec<super::super::output::PclusterOutputPageRange>,
    // Result shared by every output fragment in the round.
    result: Result<(), IoError>,
    // Whether the initialized block input page is selected for eviction before completion.
    should_evict_block_input: bool,
}

impl PreparedPclusterBatch {
    /// Creates a batch of pcluster processing rounds.
    ///
    /// The jobs must belong to the same filesystem.
    /// Block-input jobs are ordered by image offset and placed before inline jobs.
    pub(in erofs) fn new(mut jobs: Vec<PclusterJob>) -> Self {
        jobs.sort_unstable_by_key(|job| {
            (
                job.pcluster.mapping.is_inline_input(),
                job.pcluster.mapping.input_start_bytes(),
            )
        });
        let block_input_count = jobs.partition_point(|job| !job.pcluster.mapping.is_inline_input());
        Self {
            jobs,
            block_input_count,
        }
    }

    /// Returns whether the batch is nonempty and all required inputs are cached.
    pub(in erofs) fn all_required_inputs_ready(&self) -> bool {
        if self.jobs.is_empty() {
            return false;
        }

        self.jobs.iter().all(|job| match &job.pcluster.input {
            PclusterInput::Block { shared, access } => {
                let _access = access.read();
                shared
                    .cache()
                    .as_vmo()
                    .try_commit_page(
                        job.pcluster.mapping.input_start_bytes(),
                        VmoMapMode::SharedRead,
                    )
                    .is_ok()
            }
            PclusterInput::Inline(metadata) => {
                metadata.is_page_ready(job.pcluster.mapping.input_start_bytes())
            }
        })
    }

    /// Requests contiguous block-input prefetches in the calling thread.
    pub(in erofs) fn prefetch_inputs(&self) {
        let jobs = &self.jobs[..self.block_input_count];
        let mut start = 0;
        while start < jobs.len() {
            let end = PclusterJob::input_range_end(jobs, start);
            PclusterJob::prefetch_range(&jobs[start..end]);
            start = end;
        }
    }

    /// Processes the prepared batch in the calling thread.
    pub(in erofs) fn run_foreground(self) {
        if self.jobs.is_empty() {
            return;
        }
        self.run();
    }

    /// Submits the prepared batch to a worker thread.
    pub(in erofs) fn post(self) {
        if self.jobs.is_empty() {
            return;
        }
        // The queue takes an `Fn` callback. Only its first invocation owns the batch.
        let slot = Mutex::new(Some(self));
        let item = WorkItem::new(Box::new(move || {
            let batch = { slot.lock().take() };
            if let Some(batch) = batch {
                batch.run();
            }
        }));
        work_queue::submit_work_item(item, WorkPriority::Normal);
    }

    /// Reads pcluster inputs, decodes or copies data into output page fragments,
    /// and reports each fragment's result.
    fn run(self) {
        let Self {
            mut jobs,
            block_input_count,
        } = self;
        let buffer_len_bytes = block_input_count * mm::PAGE_SIZE;
        let mut input = vec![0; buffer_len_bytes];
        let mut decoded = Vec::new();

        // Read and process contiguous groups of block inputs.
        let mut start = 0;
        while start < block_input_count {
            let end = PclusterJob::input_range_end(&jobs[..block_input_count], start);
            PclusterJob::read_range(
                &mut jobs[start..end],
                &mut input[..(end - start) * mm::PAGE_SIZE],
                &mut decoded,
            );
            start = end;
        }

        // Read inline inputs from the metadata cache and process their fragments.
        for job in &mut jobs[block_input_count..] {
            let input = job.pcluster.read_inline_input();
            job.prepare_completion(input.as_deref().map_err(|error| *error), &mut decoded);
        }

        PclusterJob::finish_batch(jobs);
    }
}

impl PclusterJob {
    pub(super) fn new(pcluster: Arc<Pcluster>, round_id: u64) -> Self {
        Self {
            pcluster,
            round_id,
            completed: None,
        }
    }

    /// Returns the exclusive end index of the contiguous block-input run at `start`.
    fn input_range_end(jobs: &[Self], start: usize) -> usize {
        let mut end = start + 1;
        while end < jobs.len()
            && jobs[end].pcluster.mapping.input_start_bytes()
                == jobs[end - 1].pcluster.mapping.input_start_bytes() + mm::PAGE_SIZE
        {
            end += 1;
        }
        end
    }

    /// Prefetches one sorted, contiguous run while protecting every input block.
    fn prefetch_range(jobs: &[Self]) {
        let PclusterInput::Block { shared, .. } = &jobs[0].pcluster.input else {
            unreachable!()
        };
        let _accesses = jobs
            .iter()
            .map(|job| job.pcluster.read_block_input_access())
            .collect::<Vec<_>>();
        let start_bytes = jobs[0].pcluster.mapping.input_start_bytes();
        let end_bytes = start_bytes + jobs.len() * mm::PAGE_SIZE;
        let _ = shared.cache().prefetch(start_bytes..end_bytes);
    }

    fn read_range(jobs: &mut [Self], bytes: &mut [u8], decoded: &mut Vec<u8>) {
        let PclusterInput::Block { shared, .. } = &jobs[0].pcluster.input else {
            unreachable!()
        };
        let mut results = vec![Ok(()); jobs.len()];
        {
            let _accesses = jobs
                .iter()
                .map(|job| job.pcluster.read_block_input_access())
                .collect::<Vec<_>>();
            let end = jobs.len();
            let mut start = 0;
            while start < end {
                let len_bytes = (end - start) * mm::PAGE_SIZE;
                let mut writer =
                    VmWriter::from(&mut bytes[start * mm::PAGE_SIZE..end * mm::PAGE_SIZE])
                        .to_fallible();
                let offset_bytes = jobs[start].pcluster.mapping.input_start_bytes();
                let result = shared
                    .cache()
                    .as_vmo()
                    .read(offset_bytes, &mut writer, None);
                // Fully copied pages remain valid when a later page fails.
                // Mark the first unfinished page as failed and retry the remaining pages.
                let complete_pages = (len_bytes - writer.avail()) / mm::PAGE_SIZE;
                start += complete_pages;
                if start < end {
                    results[start] = Err(result
                        .as_ref()
                        .err()
                        .map_or(IoError::Failed, super::completion_error));
                    start += 1;
                }
            }
        }
        for (index, job) in jobs.iter_mut().enumerate() {
            job.prepare_completion(
                results[index].map(|()| &bytes[index * mm::PAGE_SIZE..(index + 1) * mm::PAGE_SIZE]),
                decoded,
            );
        }
    }

    /// Processes this round's fragments and saves their completion record.
    ///
    /// Output fragments are filled here and completed later by the batch.
    fn prepare_completion(&mut self, input: Result<&[u8], IoError>, decoded: &mut Vec<u8>) {
        let mut state = self.pcluster.state.lock();
        let outputs = core::mem::take(&mut state.round_outputs);
        // Holding the state lock until processing finishes makes later registrations
        // start a new round.
        // Take only one output task's mutex at a time.
        // Waiting for a whole page here could block on another pcluster.
        let input_initialized = input.is_ok();
        let result = self.pcluster.process(input, &outputs, decoded);
        let should_evict_block_input = match &self.pcluster.input {
            PclusterInput::Inline(_) => false,
            PclusterInput::Block { shared, .. } => {
                let output_len_bytes = self.pcluster.mapping.file_range_bytes().len();
                retention::should_evict_block_input_after_round(
                    input_initialized,
                    &result,
                    shared.cache_strategy(),
                    outputs
                        .iter()
                        .map(|output| output.pcluster_output_range_bytes()),
                    output_len_bytes,
                    &mut state.readaround_coverage,
                )
            }
        };
        state.reserved = false;
        drop(state);
        self.completed = Some(CompletedRound {
            outputs,
            result,
            should_evict_block_input,
        });
    }

    /// Applies selected input-page eviction decisions, then reports each fragment's result.
    fn finish_batch(mut jobs: Vec<Self>) {
        for job in &jobs {
            if !job.completed.as_ref().unwrap().should_evict_block_input {
                continue;
            }
            let PclusterInput::Block { shared, access } = &job.pcluster.input else {
                continue;
            };
            let _access = access.write();
            if !job.pcluster.is_current_object_and_round(job.round_id) {
                continue;
            }
            let offset_bytes = job.pcluster.mapping.input_start_bytes();
            if let Err(error) = shared
                .cache()
                .evict_range(offset_bytes..offset_bytes + mm::PAGE_SIZE)
            {
                ostd::error!(
                    "failed to evict erofs input page at {}: {:?}",
                    offset_bytes,
                    error
                );
            } else {
                job.pcluster.remove_from_object_table_if_current();
            }
        }
        for job in &mut jobs {
            let completed = job.completed.take().unwrap();
            for fragment in completed.outputs {
                fragment.finish(completed.result);
            }
        }
    }
}
