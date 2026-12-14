// SPDX-License-Identifier: MPL-2.0

//! Shared reading and decoding of EROFS physical clusters (pclusters).
//!
//! Each [`Erofs`] owns a [`PclusterManager`] that indexes pclusters
//! by input location. The inode backend registers output page fragments
//! with the [`Pcluster`] that supplies their data.
//!
//! The first request in a processing round schedules the pcluster.
//! Requests that join the same round share the input read and decoding.
//! Each pcluster fills its registered fragments by decompressing or
//! copying its input.
//!
//! # Modules
//!
//! - [`input`] manages the block input cache.
//! - [`batch`] schedules and processes batches of pclusters.
//!
//! Reference: <https://github.com/gregkh/linux/blob/v7.3.8/fs/erofs/zdata.c>

#![short_vis_path::add(erofs)]

use core::{mem, ops::Range};

use hashbrown::{HashMap, hash_map::Entry};
use io_util::IoError;
use ostd::mm;

pub(in erofs) use self::batch::{DispatchMode, PclusterBatch};
use self::input::PclusterBlockInputCache;
use super::{
    super::{
        device::ImageDevice,
        fs::{CacheStrategy, Erofs},
    },
    mapping::{PclusterKey, PclusterMapping, ProcessingKind},
    output::OutputPageFragment,
};
use crate::{
    prelude::{Arc, Mutex, Result, Vec, Weak, vec},
    vm::page_cache::PageCache,
};

mod batch;
mod input;

/// Processed fragments and their result, retained until the processing group completes.
type ProcessedFragments = (Vec<OutputPageFragment>, Result<(), IoError>);

/// The per-filesystem table of physical clusters and their block input cache.
pub(in erofs) struct PclusterManager {
    /// The filesystem that owns this manager.
    fs: Weak<Erofs>,
    /// Pclusters indexed by input location for the filesystem's lifetime.
    objects: Mutex<HashMap<PclusterKey, Arc<Pcluster>>>,
    /// The shared cache for block-backed pcluster input.
    block_input: PclusterBlockInputCache,
}

impl PclusterManager {
    /// Creates a pcluster manager with a shared block-input cache.
    pub(in erofs) fn new(fs: Weak<Erofs>, cache: PageCache, device: Arc<ImageDevice>) -> Self {
        Self {
            fs,
            objects: Mutex::new(HashMap::new()),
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
        let pcluster = match self.get_or_create_pcluster(mapping) {
            Ok(pcluster) => pcluster,
            Err(error) => {
                for fragment in output_fragments {
                    fragment.finish(Err(IoError::Failed));
                }
                return Err(error);
            }
        };

        let mut state = pcluster.state.lock();
        if !state.output_fragments.is_empty() {
            state.output_fragments.extend(output_fragments);
            return Ok(());
        }

        let output_fragments = Vec::from_iter(output_fragments);
        let covers_extent_start = output_fragments.first().unwrap().pcluster_range().start == 0;
        let covers_extent_end =
            output_fragments.last().unwrap().pcluster_range().end == mapping.extent_len();
        // The inode backend holds the filesystem alive throughout registration.
        let options = self.fs.upgrade().unwrap().mount_options();
        state.should_evict_input = match options.cache_strategy() {
            CacheStrategy::Disabled => true,
            CacheStrategy::Readahead => covers_extent_end,
            CacheStrategy::Readaround => covers_extent_start && covers_extent_end,
        };
        state.output_fragments = output_fragments;
        drop(state);

        batch.push(mapping, pcluster);
        Ok(())
    }

    /// Finds or creates a pcluster for the given input.
    fn get_or_create_pcluster(
        self: &Arc<Self>,
        mapping: &PclusterMapping,
    ) -> Result<Arc<Pcluster>> {
        let key = mapping.key();
        let existing = self.objects.lock().get(&key).cloned();
        let pcluster = if let Some(existing) = existing {
            existing
        } else {
            if !mapping.is_inline_input() {
                self.block_input
                    .device()
                    .check_range(mapping.input_offset(), mapping.input_len())?;
            }

            let candidate = Arc::new(Pcluster {
                manager: Arc::downgrade(self),
                mapping: *mapping,
                state: Mutex::new(PclusterState::default()),
            });

            let mut objects = self.objects.lock();
            match objects.entry(key) {
                Entry::Occupied(entry) => entry.get().clone(),
                Entry::Vacant(entry) => {
                    entry.insert(candidate.clone());
                    return Ok(candidate);
                }
            }
        };
        Ok(pcluster)
    }
}

/// A physical input shared by requests for fragments of the same extent data.
struct Pcluster {
    /// The manager that owns this pcluster.
    manager: Weak<PclusterManager>,
    /// The input location, extent length, and processing kind.
    mapping: PclusterMapping,
    /// Serializes fragment registration and pcluster processing.
    state: Mutex<PclusterState>,
}

impl Pcluster {
    /// Reports a read failure to every fragment registered for this round.
    fn fail_pending_fragments(&self) {
        let output_fragments = {
            let mut state = self.state.lock();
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
        let mut state = self.state.lock();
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
        (output_fragments, result)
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
