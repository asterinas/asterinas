// SPDX-License-Identifier: MPL-2.0

//! Shared reading and decoding of EROFS physical clusters (pclusters).
//!
//! The compression index describes the file's logical byte range in logical clusters (lclusters).
//! A file extent covers one or more logical clusters
//! and obtains its on-disk data from a pcluster.
//! Processing the pcluster decompresses or copies its on-disk data.
//! The resulting extent bytes are written to file-cache pages in the inode's
//! [`PageCache`](crate::vm::page_cache::PageCache).
//! Requests for those pages share input reads and decoding within a [`PclusterJob`].
//! Each [`Erofs`](super::super::fs::Erofs) owns a [`PclusterManager`] that indexes
//! pclusters by input location and shares one [`PclusterBlockInputCache`] across
//! block-backed pclusters.
//! [`PclusterBlockInputCache`] caches the on-disk data read
//! for block-backed pclusters, while inline pclusters read their on-disk data through
//! [`MetadataCache`].
//!
//! # Read flow
//!
//! 1. The inode backend maps each locked output page into extent fragments.
//! 2. A [`PclusterOutputGroup`] retains the current pcluster or an unpublished candidate
//!    and collects the fragments that need its data.
//! 3. Registration selects the current object, publishes candidates for missing keys,
//!    attaches the fragments, and creates a [`PclusterJob`] when needed.
//! 4. [`PclusterJob::prepare_batch()`] orders block-backed jobs, prefetches their inputs,
//!    and places inline-input jobs after them.
//! 5. The prepared batch runs on the calling task or a worker.
//!    It reads block inputs from [`PclusterBlockInputCache`]
//!    and inline inputs from [`MetadataCache`].
//! 6. [`Pcluster::process()`] decodes LZ4 data or copies
//!    [`ProcessingKind::PlainShifted`] data into the fragments.
//! 7. The batch applies block-input retention decisions and finishes each fragment.
//!    [`OutputPageTask`](super::output::OutputPageTask) completes a page after all its
//!    fragments finish.
//!
//! # Modules
//!
//! - [`input`] owns the block input cache and its retention strategy.
//! - [`batch`] prepares and executes pcluster jobs.
//! - [`retention`] tracks consumed output ranges and selects block inputs for eviction.
//!
//! Reference: <https://github.com/torvalds/linux/blob/v6.12/fs/erofs/zdata.c>

#![short_vis_path::add(erofs)]

use core::fmt;

use aster_block::BlockDevice;
use hashbrown::HashMap;
use io_util::IoError;
use ostd::{
    mm::VmWriter,
    sync::{RwMutexReadGuard, RwMutexWriteGuard},
};

pub(in erofs) use self::batch::PclusterJob;
use self::{batch::CompletedRound, input::PclusterBlockInputCache, retention::OutputCoverage};
use super::{
    super::{decompressor::lz4, fs::CacheStrategy, meta::MetadataCache},
    mapping::{PclusterKey, PclusterMapping, ProcessingKind},
    output::PclusterOutputPageRange,
};
use crate::prelude::{Arc, Errno, Error, Mutex, Result, RwMutex, Vec, Weak, errno, vec};

mod batch;
mod input;
mod retention;

type PclusterObjectTable = Mutex<HashMap<PclusterKey, Arc<Pcluster>>>;
type PclusterAccessTable = Mutex<HashMap<PclusterKey, Weak<PclusterAccess>>>;

/// The per-filesystem table of physical clusters and their block input cache.
pub(in erofs) struct PclusterManager {
    // Strong references keep cached physical inputs paired with their current pclusters.
    objects: Arc<PclusterObjectTable>,
    // Weak references index the live access object for each block input.
    block_accesses: Arc<PclusterAccessTable>,
    // Shared by all block-backed pclusters on this filesystem.
    block_input: Arc<PclusterBlockInputCache>,
}

enum PclusterInput {
    Block {
        // Shared cache and retention policy for this filesystem.
        shared: Arc<PclusterBlockInputCache>,
        // Coordinates shared cache reads and exclusive eviction for this input block.
        access: Arc<PclusterAccess>,
    },
    Inline(Arc<MetadataCache>),
}

/// A physical input shared by requests for fragments of the same extent data.
pub(in erofs) struct Pcluster {
    // File range, input location, and processing kind for this pcluster.
    mapping: PclusterMapping,
    // Shared block cache or inline metadata source for the on-disk data.
    input: PclusterInput,
    // Object table used to remove this pcluster after its block input is evicted.
    objects: Weak<PclusterObjectTable>,
    // Output registration and retention state shared across processing rounds.
    state: Mutex<PclusterState>,
}

struct PclusterState {
    // Advances when output registration starts a new processing round.
    current_round_id: u64,
    // One job owns the round from its first registration until processing finishes.
    reserved: bool,
    // Fragments registered for the currently reserved processing round.
    round_outputs: Vec<PclusterOutputPageRange>,
    // Successful output bytes consumed while a Readaround block input remains cached.
    readaround_coverage: OutputCoverage,
}

/// Coordinates input reads and eviction for one block input key.
struct PclusterAccess {
    // Allows concurrent input reads or one input-page eviction.
    lock: RwMutex<()>,
    // Orders new readers behind an eviction waiting for existing readers.
    admission: Mutex<()>,
    // Block input represented by this access object.
    key: PclusterKey,
    // Per-filesystem index that weakly references this access object.
    table: Weak<PclusterAccessTable>,
}

impl PclusterAccess {
    fn new(key: PclusterKey, table: &Arc<PclusterAccessTable>) -> Self {
        Self {
            lock: RwMutex::new(()),
            admission: Mutex::new(()),
            key,
            table: Arc::downgrade(table),
        }
    }

    /// Acquires shared access after any eviction already waiting for this block.
    fn read(&self) -> RwMutexReadGuard<'_, ()> {
        let _admission = self.admission.lock();
        self.lock.read()
    }

    /// Acquires exclusive access after existing readers finish.
    fn write(&self) -> RwMutexWriteGuard<'_, ()> {
        let _admission = self.admission.lock();
        self.lock.write()
    }
}

impl Drop for PclusterAccess {
    fn drop(&mut self) {
        let Some(table) = self.table.upgrade() else {
            return;
        };
        remove_access_if_current(&mut table.lock(), self.key, self);
    }
}

fn remove_access_if_current(
    accesses: &mut HashMap<PclusterKey, Weak<PclusterAccess>>,
    key: PclusterKey,
    expected: &PclusterAccess,
) -> bool {
    if !accesses
        .get(&key)
        .is_some_and(|current| core::ptr::eq(current.as_ptr(), expected))
    {
        return false;
    }
    accesses.remove(&key);
    true
}

/// Output fragments that retain their pcluster from page preparation to submission.
pub(in erofs) struct PclusterOutputGroup {
    // Pcluster retained while the inode backend prepares the page run.
    pcluster: Arc<Pcluster>,
    // Page fragments collected during preparation but not yet registered with the pcluster.
    pending_outputs: Vec<PclusterOutputPageRange>,
}

impl PclusterOutputGroup {
    pub(in erofs) fn new(pcluster: Arc<Pcluster>) -> Self {
        Self {
            pcluster,
            pending_outputs: Vec::new(),
        }
    }

    /// Adds a page fragment to the list awaiting pcluster registration.
    pub(in erofs) fn push(&mut self, output: PclusterOutputPageRange) {
        self.pending_outputs.push(output);
    }

    /// Checks a new mapping against the pcluster retained by this output group.
    pub(in erofs) fn validate_mapping(&self, mapping: &PclusterMapping) -> Result<()> {
        ensure_mappings_compatible(&self.pcluster.mapping, mapping)
    }
}

impl fmt::Debug for PclusterManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PclusterManager")
            .field("block_input", &self.block_input)
            .finish_non_exhaustive()
    }
}

impl PclusterManager {
    /// Returns the access object shared by all candidates for one block input.
    fn block_access(&self, key: PclusterKey) -> Arc<PclusterAccess> {
        debug_assert!(matches!(key, PclusterKey::Block(_)));
        {
            let mut accesses = self.block_accesses.lock();
            if let Some(access) = accesses.get(&key).and_then(Weak::upgrade) {
                access
            } else {
                let access = Arc::new(PclusterAccess::new(key, &self.block_accesses));
                accesses.insert(key, Arc::downgrade(&access));
                access
            }
        }
    }

    /// Returns the block-backed pcluster input retention policy.
    pub(in erofs) fn cache_strategy(&self) -> CacheStrategy {
        self.block_input.cache_strategy()
    }

    /// Updates the policy used by subsequent block-backed pcluster rounds.
    pub(in erofs) fn set_cache_strategy(&self, cache_strategy: CacheStrategy) {
        self.block_input.set_cache_strategy(cache_strategy);
    }

    /// Returns the current pcluster or creates an unpublished candidate.
    pub(in erofs) fn prepare_object(
        &self,
        mapping: &PclusterMapping,
        metadata_cache: &Arc<MetadataCache>,
    ) -> Result<Arc<Pcluster>> {
        let key = mapping.key();
        if let Some(pcluster_object) = self.objects.lock().get(&key).cloned() {
            return compatible_object(pcluster_object, mapping);
        }

        let input = match key {
            PclusterKey::Block(_) => PclusterInput::Block {
                shared: self.block_input.clone(),
                access: self.block_access(key),
            },
            PclusterKey::Inline(_) => PclusterInput::Inline(metadata_cache.clone()),
        };
        let candidate = Arc::new(Pcluster {
            mapping: mapping.clone(),
            input,
            objects: Arc::downgrade(&self.objects),
            state: Mutex::new(PclusterState {
                current_round_id: 0,
                reserved: false,
                round_outputs: Vec::new(),
                readaround_coverage: OutputCoverage::default(),
            }),
        });
        Ok(candidate)
    }

    /// Publishes prepared objects and registers all of their output fragments.
    pub(in erofs) fn register_groups(
        &self,
        groups: Vec<PclusterOutputGroup>,
    ) -> Result<Vec<PclusterJob>> {
        let mut block_pclusters = groups
            .iter()
            .filter(|&group| matches!(&group.pcluster.input, PclusterInput::Block { .. }))
            .map(|group| group.pcluster.clone())
            .collect::<Vec<_>>();
        block_pclusters.sort_unstable_by_key(|pcluster| pcluster.mapping.input_start_bytes());
        block_pclusters.dedup_by_key(|pcluster| pcluster.mapping.key());
        // Lock order: block inputs by physical offset, then the object table,
        // then each pcluster's state.
        let _accesses = block_pclusters
            .iter()
            .map(|pcluster| match &pcluster.input {
                PclusterInput::Block { access, .. } => access.read(),
                PclusterInput::Inline(_) => unreachable!(),
            })
            .collect::<Vec<_>>();

        let mut objects = self.objects.lock();
        let mut selected_by_key: HashMap<PclusterKey, Arc<Pcluster>> = HashMap::new();
        let mut registrations = Vec::with_capacity(groups.len());
        for group in groups {
            let PclusterOutputGroup {
                pcluster: prepared,
                pending_outputs,
            } = group;
            let key = prepared.mapping.key();
            let current = objects
                .get(&key)
                .or_else(|| selected_by_key.get(&key))
                .cloned()
                .unwrap_or(prepared.clone());
            ensure_mappings_compatible(&current.mapping, &prepared.mapping)?;
            selected_by_key.insert(key, current.clone());
            registrations.push((key, current, pending_outputs));
        }

        for (key, pcluster, _) in &registrations {
            if !objects.contains_key(key) {
                objects.insert(*key, pcluster.clone());
            }
        }

        let mut jobs = Vec::with_capacity(registrations.len());
        for (_, pcluster, pending_outputs) in registrations {
            if let Some(round_id) = pcluster.insert_output_to_pcluster(pending_outputs) {
                jobs.push(PclusterJob::new(pcluster, round_id));
            }
        }
        Ok(jobs)
    }

    /// Creates an empty object table and an independent, demand-paged input VMO.
    pub(in erofs) fn new(
        device: Arc<dyn BlockDevice>,
        cache_strategy: CacheStrategy,
    ) -> Result<Self> {
        let block_input = Arc::new(PclusterBlockInputCache::new(device, cache_strategy)?);
        Ok(Self {
            objects: Arc::new(Mutex::new(HashMap::new())),
            block_accesses: Arc::new(Mutex::new(HashMap::new())),
            block_input,
        })
    }
}

impl Pcluster {
    /// Appends pending fragments to the current round and reserves it for a job.
    ///
    /// Returns the new round identifier when this registration starts the round.
    fn insert_output_to_pcluster(
        self: &Arc<Self>,
        mut pending_outputs: Vec<PclusterOutputPageRange>,
    ) -> Option<u64> {
        let mut state = self.state.lock();
        state.round_outputs.append(&mut pending_outputs);
        let starts_new_round = !state.reserved;
        if starts_new_round {
            state.current_round_id = state.current_round_id.wrapping_add(1);
        }
        state.reserved = true;
        starts_new_round.then_some(state.current_round_id)
    }

    /// Processes the fragments registered for this round and returns their shared result.
    fn prepare_completed_round(
        &self,
        input: core::result::Result<&[u8], IoError>,
        decoded: &mut Vec<u8>,
        round_id: u64,
    ) -> CompletedRound {
        let mut state = self.state.lock();
        let outputs: Vec<PclusterOutputPageRange> = core::mem::take(&mut state.round_outputs);
        // Holding the state lock until processing finishes makes later registrations
        // start a new round.
        // Take only one output task's mutex at a time.
        // Waiting for a whole page here could block on another pcluster.
        let input_initialized = input.is_ok();
        let result = self.process(input, &outputs, decoded);
        let should_evict_block_input = match &self.input {
            PclusterInput::Inline(_) => false,
            PclusterInput::Block { shared, .. } => {
                let output_len_bytes = self.mapping.file_range_bytes().len();
                retention::should_evict_block_input_after_round(
                    input_initialized,
                    &result,
                    shared.cache_strategy(),
                    outputs.iter().map(|output| output.source_range_bytes()),
                    output_len_bytes,
                    &mut state.readaround_coverage,
                )
            }
        };
        state.reserved = false;
        drop(state);
        CompletedRound {
            outputs,
            result,
            should_evict_block_input,
            round_id,
        }
    }

    /// Returns whether the table still points to this pcluster and no newer round has started.
    fn is_current_object_and_round(self: &Arc<Self>, round_id: u64) -> bool {
        let Some(objects) = self.objects.upgrade() else {
            return false;
        };
        let key = self.mapping.key();
        let objects = objects.lock();
        if !objects
            .get(&key)
            .is_some_and(|current| Arc::ptr_eq(current, self))
        {
            return false;
        }
        self.state.lock().current_round_id == round_id
    }

    /// Removes this pcluster from the object table after its block input is evicted.
    ///
    /// The table entry is removed by object identity.
    /// Existing `Arc` owners retain the pcluster through output completion.
    fn remove_from_object_table_if_current(self: &Arc<Self>) {
        let Some(objects) = self.objects.upgrade() else {
            return;
        };
        let key = self.mapping.key();
        let mut objects = objects.lock();
        if remove_object_if_current(&mut objects, key, self) {
            self.state.lock().readaround_coverage = OutputCoverage::default();
        }
    }

    /// Reads this pcluster's inline bytes through the metadata cache.
    fn read_inline_input(&self) -> core::result::Result<Vec<u8>, IoError> {
        let PclusterInput::Inline(metadata) = &self.input else {
            unreachable!()
        };
        let input_len_bytes = self.mapping.input_len_bytes();
        let mut bytes = vec![0; input_len_bytes];
        let mut writer = VmWriter::from(bytes.as_mut_slice()).to_fallible();
        metadata
            .read(self.mapping.input_start_bytes(), &mut writer)
            .map_err(|error| completion_error(&error))?;
        Ok(bytes)
    }

    /// Fills the registered output page fragments from this pcluster's input.
    ///
    /// Called by `prepare_completed_round()` during batch processing.
    /// Plain data is copied directly;
    /// compressed data is decoded into the batch's reusable buffer,
    /// then copied to the output fragments.
    fn process(
        &self,
        input: core::result::Result<&[u8], IoError>,
        outputs: &[PclusterOutputPageRange],
        decoded: &mut Vec<u8>,
    ) -> core::result::Result<(), IoError> {
        let input = input?;
        match self.mapping.kind() {
            ProcessingKind::PlainShifted => {
                self.copy_outputs(input, outputs);
            }
            ProcessingKind::Lz4 => {
                let prepared_input = lz4::prepare_input(input)?;
                let output_len_bytes = self.mapping.file_range_bytes().len();
                // Reuse the batch buffer across extents of different lengths.
                if output_len_bytes > decoded.len() {
                    decoded.resize(output_len_bytes, 0);
                }
                let output = &mut decoded[..output_len_bytes];
                lz4::decompress(prepared_input, output)?;
                self.copy_outputs(output, outputs);
            }
        }
        Ok(())
    }

    fn copy_outputs(&self, source: &[u8], outputs: &[PclusterOutputPageRange]) {
        for page_fragment in outputs {
            page_fragment.write(source);
        }
    }
}

fn remove_object_if_current<T>(
    objects: &mut HashMap<PclusterKey, Arc<T>>,
    key: PclusterKey,
    expected: &Arc<T>,
) -> bool {
    if !objects
        .get(&key)
        .is_some_and(|current| Arc::ptr_eq(current, expected))
    {
        return false;
    }
    objects.remove(&key);
    true
}

/// Returns the existing pcluster when its mapping can process the requested output.
///
/// Input length, output length, and processing kind must match because the
/// existing mapping drives processing for newly registered fragments.
fn compatible_object(
    pcluster_object: Arc<Pcluster>,
    mapping: &PclusterMapping,
) -> Result<Arc<Pcluster>> {
    ensure_mappings_compatible(&pcluster_object.mapping, mapping)?;
    Ok(pcluster_object)
}

fn ensure_mappings_compatible(
    existing: &PclusterMapping,
    requested: &PclusterMapping,
) -> Result<()> {
    if !existing.is_compatible_with(requested) {
        return Err(errno!(
            EINVAL,
            "pcluster mapping conflicts with the existing input key"
        ));
    }
    Ok(())
}

fn completion_error(error: &Error) -> IoError {
    if error.error() == Errno::EOPNOTSUPP {
        IoError::Unsupported
    } else {
        IoError::Failed
    }
}
