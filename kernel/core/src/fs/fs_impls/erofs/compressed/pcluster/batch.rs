// SPDX-License-Identifier: MPL-2.0

//! Pcluster batch preparation, execution, and output completion.
//!
//! A [`PclusterJob`] represents one registered processing round for a pcluster.
//! Demand reads select foreground or worker execution from the current input state,
//! then [`PclusterJob::prepare_batch()`] submits the required prefetches.
//! Readahead prepares the batch first and selects its executor from the resulting
//! input-cache state.
//! Both paths then run or post the [`PreparedPclusterBatch`].
//!
//! # Preparation
//!
//! Block-backed jobs are placed before inline jobs and ordered by input offset.
//! Adjacent block inputs are prefetched in ranges of at most
//! [`input::MAX_INPUT_RANGE_PAGES`].
//! The prepared batch retains the jobs and the
//! length of its block-backed prefix.
//!
//! # Execution
//!
//! Foreground and worker execution both enter [`PclusterJob::run_batch()`].
//! Adjacent block inputs are read in bounded ranges into one reusable input
//! buffer, while inline inputs are read through the metadata cache.
//! A decoded buffer is reused as each job prepares a [`CompletedRound`].
//!
//! # Completion
//!
//! Block-input retention decisions are applied before output results are delivered.
//! Each completed round then finishes its output fragments with their shared
//! result.

#![short_vis_path::add(erofs)]

use io_util::IoError;
use ostd::mm::{self, VmWriter};

use super::{Pcluster, PclusterInput, input};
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

/// Owned rounds whose required block inputs have been submitted before execution.
#[must_use]
pub(in erofs) struct PreparedPclusterBatch {
    // Each job retains its registered fragments until this batch executes.
    jobs: Vec<PclusterJob>,
    // The block-backed prefix of the sorted jobs, followed by inline inputs.
    block_input_count: usize,
}

pub(super) struct CompletedRound {
    // Processed fragments awaiting their shared completion result.
    pub(super) outputs: Vec<super::super::output::PclusterOutputPageRange>,
    // Result shared by every output fragment in the round.
    pub(super) result: Result<(), IoError>,
    // Whether the initialized block input page is selected for eviction before completion.
    pub(super) should_evict_block_input: bool,
    // Processing round that produced this completion and its retention decision.
    pub(super) round_id: u64,
}

impl PclusterJob {
    pub(super) fn new(pcluster: Arc<Pcluster>, round_id: u64) -> Self {
        Self {
            pcluster,
            round_id,
            completed: None,
        }
    }

    /// Submits required inputs while leaving owned rounds open for more output fragments.
    pub(in erofs) fn prepare_batch(mut jobs: Vec<Self>) -> PreparedPclusterBatch {
        let block_input_count = Self::prepare_batch_inputs(&mut jobs);
        PreparedPclusterBatch {
            jobs,
            block_input_count,
        }
    }

    /// Returns whether every job's required input page is ready in cache.
    pub(in erofs) fn all_required_inputs_ready(jobs: &[Self]) -> bool {
        if jobs.is_empty() {
            return false;
        }

        jobs.iter().all(|job| match &job.pcluster.input {
            PclusterInput::Block { shared, access } => {
                let _access = access.read();
                shared
                    .cache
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

    /// Prefetches block inputs in contiguous ranges.
    ///
    /// Places block-input jobs first and orders them by image offset so adjacent
    /// input pages can share a prefetch range and a subsequent batch read.
    /// Inline-input jobs follow and read through the metadata cache during execution.
    /// Returns the number of block-input jobs at the start of the reordered slice.
    fn prepare_batch_inputs(jobs: &mut [Self]) -> usize {
        jobs.sort_unstable_by_key(|job| {
            (
                job.pcluster.mapping.is_inline_input(),
                job.pcluster.mapping.input_start_bytes(),
            )
        });
        let block_input_count = jobs.partition_point(|job| !job.pcluster.mapping.is_inline_input());
        Self::prefetch_required_inputs(&jobs[..block_input_count]);
        block_input_count
    }

    /// Submits block-input reads on the calling task before the batch runs locally
    /// or is posted to a decompression worker.
    fn prefetch_required_inputs(jobs: &[Self]) {
        let mut start = 0;
        while start < jobs.len() {
            let end = Self::input_range_end(jobs, start);
            Self::prefetch_range(&jobs[start..end]);
            start = end;
        }
    }

    /// Returns the end of the bounded contiguous block-input range at `start`.
    fn input_range_end(jobs: &[Self], start: usize) -> usize {
        let mut end = start + 1;
        while end < jobs.len()
            && end - start < input::MAX_INPUT_RANGE_PAGES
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
            .map(|job| match &job.pcluster.input {
                PclusterInput::Block { access, .. } => access.read(),
                PclusterInput::Inline(_) => unreachable!(),
            })
            .collect::<Vec<_>>();
        let start_bytes = jobs[0].pcluster.mapping.input_start_bytes();
        let end_bytes = start_bytes + jobs.len() * mm::PAGE_SIZE;
        let _ = shared.cache.prefetch(start_bytes..end_bytes);
    }

    /// Reads pcluster inputs, decodes or copies data into output page fragments,
    /// and reports each fragment's result.
    fn run_batch(mut jobs: Vec<Self>, block_input_count: usize) {
        let buffer_len_bytes = block_input_count.min(input::MAX_INPUT_RANGE_PAGES) * mm::PAGE_SIZE;
        let mut input = vec![0; buffer_len_bytes];
        let mut decoded = Vec::new();

        // Read and process contiguous groups of block inputs.
        let mut start = 0;
        while start < block_input_count {
            let end = Self::input_range_end(&jobs[..block_input_count], start);
            Self::read_range(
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

        Self::finish_batch(jobs);
    }

    fn read_range(jobs: &mut [Self], bytes: &mut [u8], decoded: &mut Vec<u8>) {
        let PclusterInput::Block { shared, .. } = &jobs[0].pcluster.input else {
            unreachable!()
        };
        let shared = shared.clone();
        let mut results = [Ok(()); input::MAX_INPUT_RANGE_PAGES];
        {
            let _accesses = jobs
                .iter()
                .map(|job| match &job.pcluster.input {
                    PclusterInput::Block { access, .. } => access.read(),
                    PclusterInput::Inline(_) => unreachable!(),
                })
                .collect::<Vec<_>>();
            let end = jobs.len();
            let mut start = 0;
            while start < end {
                let len_bytes = (end - start) * mm::PAGE_SIZE;
                let mut writer =
                    VmWriter::from(&mut bytes[start * mm::PAGE_SIZE..end * mm::PAGE_SIZE])
                        .to_fallible();
                let offset_bytes = jobs[start].pcluster.mapping.input_start_bytes();
                let result = shared.cache.as_vmo().read(offset_bytes, &mut writer, None);
                // A failed read still owns its complete copied prefix. Only the
                // first unfinished page fails; retry the suffix with a fresh window.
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

    fn prepare_completion(&mut self, input: Result<&[u8], IoError>, decoded: &mut Vec<u8>) {
        self.completed = Some(
            self.pcluster
                .prepare_completed_round(input, decoded, self.round_id),
        );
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
            let round_id = job.completed.as_ref().unwrap().round_id;
            if !job.pcluster.is_current_object_and_round(round_id) {
                continue;
            }
            let offset_bytes = job.pcluster.mapping.input_start_bytes();
            if let Err(error) = shared
                .cache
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
        // Deliver each round's result to its output page fragments.
        for job in &mut jobs {
            let completed = job.completed.take().unwrap();
            for fragment in completed.outputs {
                fragment.finish(completed.result);
            }
        }
    }
}

impl PreparedPclusterBatch {
    /// Returns whether the prepared batch's inputs are ready in cache.
    pub(in erofs) fn all_required_inputs_ready(&self) -> bool {
        PclusterJob::all_required_inputs_ready(&self.jobs)
    }

    /// Processes the prepared batch on the calling task.
    pub(in erofs) fn run_foreground(self) {
        if self.jobs.is_empty() {
            return;
        }
        PclusterJob::run_batch(self.jobs, self.block_input_count);
    }

    /// Submits the prepared batch to a decompression worker.
    pub(in erofs) fn post(self) {
        if self.jobs.is_empty() {
            return;
        }
        // The queue takes an `Fn` callback. Only its first invocation owns the batch.
        let slot = Mutex::new(Some(self));
        let item = WorkItem::new(Box::new(move || {
            let batch = { slot.lock().take() };
            if let Some(batch) = batch {
                PclusterJob::run_batch(batch.jobs, batch.block_input_count);
            }
        }));
        work_queue::submit_work_item(item, WorkPriority::Normal);
    }
}
