// SPDX-License-Identifier: MPL-2.0

//! Shared reading and decoding of EROFS physical clusters (pclusters).
//!
//! Each [`Erofs`] owns a [`PclusterManager`] that indexes block-backed pclusters
//! by their physical input page index. Inline pclusters belong to individual batches.
//! The inode backend registers output page fragments
//! with the [`Pcluster`] that supplies their data.
//!
//! The first request in a processing round schedules the pcluster.
//! Requests that join the same round share the input read and decoding.
//! Each pcluster fills its registered fragments by decompressing or
//! copying its input.
//! After output completion, a round that selects input eviction also attempts
//! to remove its block-backed pcluster from the shared table if idle.
//!
//! # Modules
//!
//! - [`input`] manages the block input cache.
//! - [`batch`] schedules and processes batches of pclusters.
//!
//! Reference: <https://elixir.bootlin.com/linux/v7.3.8/source/fs/erofs/zdata.c>

#![short_vis_path::add(erofs)]

use core::{mem, ops::Range};

use io_util::IoError;
use ostd::{mm, task};
use xarray::XArray;

pub(in erofs) use self::batch::{DispatchMode, PclusterBatch};
use self::input::PclusterBlockInputCache;
use super::{
    super::{
        device::ImageDevice,
        fs::{CacheStrategy, Erofs},
    },
    mapping::{PclusterMapping, ProcessingKind},
    output::OutputPageFragment,
};
use crate::{
    prelude::{Arc, Mutex, Result, Vec, Weak, vec},
    vm::page_cache::PageCache,
};

mod batch;
mod input;

/// Output fragments, processing result, and the round's input eviction decision.
type ProcessedFragments = (Vec<OutputPageFragment>, Result<(), IoError>, bool);

/// The per-filesystem table of physical clusters and their block input cache.
pub(in erofs) struct PclusterManager {
    /// The filesystem that owns this manager.
    fs: Weak<Erofs>,
    /// Shared block-backed pclusters indexed by their physical input page index.
    objects: XArray<Arc<Pcluster>>,
    /// The shared cache for block-backed pcluster input.
    block_input: PclusterBlockInputCache,
}

impl PclusterManager {
    /// Creates a pcluster manager with a shared block-input cache.
    pub(in erofs) fn new(fs: Weak<Erofs>, cache: PageCache, device: Arc<ImageDevice>) -> Self {
        Self {
            fs,
            objects: XArray::new(),
            block_input: PclusterBlockInputCache::new(cache, device),
        }
    }

    /// Registers an extent's output page fragments with its pcluster.
    ///
    /// The first request in a round adds the pcluster to its batch.
    /// Requests that join the round append their fragments.
    pub(in erofs) fn register_extent<I>(
        self: &Arc<Self>,
        mapping: &PclusterMapping,
        output_fragments: I,
        batch: &mut PclusterBatch,
    ) -> Result<()>
    where
        I: IntoIterator<Item = OutputPageFragment>,
    {
        let pcluster = loop {
            let pcluster = match self.get_or_create_pcluster(mapping) {
                Ok(pcluster) => pcluster,
                Err(error) => {
                    for fragment in output_fragments {
                        fragment.finish(Err(IoError::Failed));
                    }
                    return Err(error);
                }
            };

            let mut state_guard = pcluster.state.lock();
            let Some(state) = state_guard.as_mut() else {
                continue;
            };

            if !state.output_fragments.is_empty() {
                state.output_fragments.extend(output_fragments);
                return Ok(());
            }

            let output_fragments = Vec::from_iter(output_fragments);
            let covers_start = output_fragments.first().unwrap().pcluster_range().start == 0;
            let covers_end =
                output_fragments.last().unwrap().pcluster_range().end == mapping.extent_len();
            let options = self.fs.upgrade().unwrap().mount_options();
            state.should_evict_input = match options.cache_strategy() {
                CacheStrategy::Disabled => true,
                CacheStrategy::Readahead => covers_end,
                CacheStrategy::Readaround => covers_start && covers_end,
            };
            state.output_fragments = output_fragments;
            drop(state_guard);
            break pcluster;
        };

        batch.push(pcluster);
        Ok(())
    }

    /// Finds or creates a pcluster for the given input.
    fn get_or_create_pcluster(
        self: &Arc<Self>,
        mapping: &PclusterMapping,
    ) -> Result<Arc<Pcluster>> {
        if mapping.is_inline_input() {
            return Ok(Arc::new(Pcluster::new(self, *mapping)));
        }

        let object_key = block_input_page_index(mapping);
        {
            let guard = task::disable_preempt();
            if let Some(entry) = self.objects.load(&guard, object_key) {
                return Ok(Arc::clone(&entry));
            }
        }

        self.block_input
            .device()
            .check_range(mapping.input_offset(), mapping.input_len())?;

        let candidate = Arc::new(Pcluster::new(self, *mapping));
        let mut objects = self.objects.lock();
        match objects.load(object_key) {
            Some(entry) => Ok(Arc::clone(&entry)),
            None => {
                objects.store(object_key, Arc::clone(&candidate));
                Ok(candidate)
            }
        }
    }
}

/// A physical input shared by requests for fragments of the same extent data.
struct Pcluster {
    /// The manager that owns this pcluster.
    manager: Weak<PclusterManager>,
    /// The input location, extent length, and processing kind.
    mapping: PclusterMapping,
    /// Serializes registration and processing; `None` marks a removed table entry.
    state: Mutex<Option<PclusterState>>,
}

impl Pcluster {
    /// Creates a pcluster with an empty, active processing state.
    fn new(manager: &Arc<PclusterManager>, mapping: PclusterMapping) -> Self {
        Self {
            manager: Arc::downgrade(manager),
            mapping,
            state: Mutex::new(Some(PclusterState::default())),
        }
    }

    /// Reports a read failure to every fragment registered for this round.
    fn fail_pending_fragments(&self) {
        let output_fragments = {
            let mut state_guard = self.state.lock();
            let state = state_guard.as_mut().unwrap();
            mem::take(&mut state.output_fragments)
        };

        for fragment in output_fragments {
            fragment.finish(Err(IoError::Failed));
        }
    }

    /// Processes this round and records its input eviction range for the batch.
    fn process(
        &self,
        input: Result<&[u8], IoError>,
        decode_buf: &mut Vec<u8>,
        eviction_ranges: &mut Vec<Range<usize>>,
    ) -> ProcessedFragments {
        let mut state_guard = self.state.lock();
        let state = state_guard.as_mut().unwrap();
        let output_fragments = mem::take(&mut state.output_fragments);
        let result =
            input.and_then(|input| self.decompress_or_copy(input, &output_fragments, decode_buf));

        // Apply the input eviction decision made at the start of this round.
        if !self.mapping.is_inline_input() && state.should_evict_input {
            let offset = self.mapping.input_offset();
            let end = offset + mm::PAGE_SIZE;
            // Merge adjacent input pages into a single eviction range.
            if let Some(previous) = eviction_ranges.last_mut()
                && previous.end == offset
            {
                previous.end = end;
            } else {
                eviction_ranges.push(offset..end);
            }
        }
        (output_fragments, result, state.should_evict_input)
    }

    /// Attempts to remove a block-backed pcluster after completing its output fragments.
    fn try_reclaim(self: &Arc<Self>) {
        if self.mapping.is_inline_input() {
            return;
        }

        let Some(manager) = self.manager.upgrade() else {
            return;
        };

        // Lock order: pcluster state -> shared object table.
        let mut state_guard = self.state.lock();
        let mut objects = manager.objects.lock();

        // Only the table and the current batch hold this pcluster.
        // A higher count means another request or batch still holds a reference.
        if Arc::strong_count(self) == 2 {
            let object_key = block_input_page_index(&self.mapping);
            let _ = objects.remove(object_key);
            // An RCU reader may still clone the old Arc and must retry registration.
            *state_guard = None;
        }
    }

    /// Fills output fragments by decoding or copying this pcluster's input.
    fn decompress_or_copy(
        &self,
        input: &[u8],
        output_fragments: &[OutputPageFragment],
        decode_buf: &mut Vec<u8>,
    ) -> Result<(), IoError> {
        let pcluster_output: &[u8] = match self.mapping.kind() {
            ProcessingKind::Plain => input,
            ProcessingKind::Compressed(algorithm) => {
                let prepared_input = algorithm.prepare_input(input)?;
                let output_len = self.mapping.extent_len();

                // Reuse the batch buffer across extents of different lengths.
                if output_len > decode_buf.len() {
                    decode_buf.resize(output_len, 0);
                }

                let output = &mut decode_buf[..output_len];
                algorithm.decompress(prepared_input, output)?;
                output
            }
        };

        // Copy each requested range of the pcluster output into its destination page.
        for fragment in output_fragments {
            fragment.write(pcluster_output);
        }
        Ok(())
    }

    /// Reads this pcluster's inline bytes through the metadata cache.
    fn read_inline_input(&self, manager: &PclusterManager) -> Result<Vec<u8>, IoError> {
        let fs = manager.fs.upgrade().ok_or(IoError::Failed)?;
        let metadata = fs.metadata_cache();
        let input_len = self.mapping.input_len();
        let mut bytes = vec![0; input_len];
        metadata
            .read_bytes(self.mapping.input_offset(), &mut bytes)
            .map_err(|_| IoError::Failed)?;
        Ok(bytes)
    }
}

/// The state of a pcluster's current processing round.
#[derive(Default)]
struct PclusterState {
    /// Output page fragments registered for this round.
    output_fragments: Vec<OutputPageFragment>,
    /// Whether to evict the block input after processing this round.
    should_evict_input: bool,
}

/// Returns the shared object-table key for a block-backed pcluster mapping.
fn block_input_page_index(mapping: &PclusterMapping) -> u64 {
    (mapping.input_offset() / mm::PAGE_SIZE) as u64
}
