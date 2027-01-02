// SPDX-License-Identifier: MPL-2.0

//! Mock storage with manually scheduled BIO completion and per-page counters.

#![short_vis_path::add(tests)]

use alloc::{format, vec};
use core::fmt;

use aster_block::{
    AnyBlockDevice, BlockDeviceKind, BlockDeviceMeta, SECTOR_SIZE, WholeDisk,
    bio::{Bio, BioCompleteFn, BioEnqueueError, BioSegment, BioStatus, BioType, SubmittedBio},
    id::Sid,
};
use device_id::DeviceId;
use io_util::{
    IoError,
    batch::{IoBatch, IoCompletion as IoCompletionRecord},
};
use ostd::mm::VmIo;

use crate::{
    prelude::*,
    vm::page_cache::{BlockAsPageCacheBackend, ErrorRecord, PageCacheBackend, PageRun},
};

/// A mock backend that lets tests observe and manually drive page-cache I/O.
///
/// It models a page-addressable backend directly, so tests can coordinate
/// backend completion order without an extra fake-device wrapper or timer-based
/// sleeps.
pub(in tests) struct MockPageCacheBackend {
    state: Arc<SpinLock<MockBackendState>>,
    num_pages: usize,
    local_error_record: Arc<ErrorRecord>,
    fs_error_record: Arc<ErrorRecord>,
}

impl MockPageCacheBackend {
    /// Creates a backend with `num_pages` zero-filled persisted pages.
    pub(in tests) fn new(num_pages: usize) -> Arc<Self> {
        Arc::new(Self {
            state: Arc::new(SpinLock::new(MockBackendState::new(num_pages))),
            num_pages,
            local_error_record: Arc::new(ErrorRecord::default()),
            fs_error_record: Arc::new(ErrorRecord::default()),
        })
    }

    /// Sets how future BIOs of `kind` complete.
    pub(in tests) fn set_completion(&self, kind: IoKind, completion: IoCompletion) {
        self.state.lock().set_completion(kind, completion);
    }

    /// Makes future read submissions for `page_idx` fail immediately.
    pub(in tests) fn fail_read_submission(&self, page_idx: usize) {
        self.state.lock().read_submit_failures.insert(page_idx);
    }

    /// Enables or disables rejection of writes to `page_idx` before acceptance.
    pub(in tests) fn set_write_submit_failure(&self, page_idx: usize, fail: bool) {
        let mut state = self.state.lock();
        if fail {
            state.write_submit_failures.insert(page_idx);
        } else {
            state.write_submit_failures.remove(&page_idx);
        }
    }

    /// Returns how many times a flush has started waiting for this page's BIO.
    pub(in tests) fn write_wait_count(&self, page_idx: usize) -> usize {
        self.state.lock().write_wait_counts[page_idx]
    }

    /// Selects whether writes are submitted one page at a time or as a contiguous range.
    pub(in tests) fn set_write_submission(&self, submission: WriteSubmission) {
        self.state.lock().contiguous_writes = matches!(submission, WriteSubmission::Contiguous);
    }

    /// Sets the device limit for tests that exercise multi-page BIOs.
    pub(in tests) fn set_max_nr_segments_per_bio(&self, count: usize) {
        self.state.lock().max_nr_segments_per_bio = count;
    }

    /// Waits until the backend has queued `expected_count` deferred BIOs.
    ///
    /// Tests use this to freeze the backend at the "BIO submitted but not yet
    /// completed" point before releasing the next scheduling step.
    pub(in tests) fn wait_for_deferred_bios(&self, kind: IoKind, expected_count: usize) {
        let failure_message =
            format!("timed out waiting for {expected_count} deferred {kind:?} BIOs");
        super::wait_until(
            || self.state.lock().deferred_bios(kind).len() >= expected_count,
            &failure_message,
        );
    }

    /// Completes the next deferred BIO of `kind`.
    pub(in tests) fn complete_next_deferred_bio(&self, kind: IoKind, status: BioStatus) -> bool {
        let deferred_bio = self.state.lock().deferred_bios_mut(kind).pop_front();
        let Some(deferred_bio) = deferred_bio else {
            return false;
        };

        self.complete_bio(kind, deferred_bio.page_idx, deferred_bio.bio, status);
        true
    }

    /// Completes the newest BIO first to control overlapping flush order.
    pub(in tests) fn complete_last_deferred_bio(&self, kind: IoKind, status: BioStatus) -> bool {
        let deferred_bio = self.state.lock().deferred_bios_mut(kind).pop_back();
        let Some(deferred_bio) = deferred_bio else {
            return false;
        };

        self.complete_bio(kind, deferred_bio.page_idx, deferred_bio.bio, status);
        true
    }

    /// Returns how many read BIOs were submitted for `page_idx`.
    pub(in tests) fn read_count(&self, page_idx: usize) -> usize {
        self.state.lock().submission_count(IoKind::Read, page_idx)
    }

    /// Returns how many write BIOs were submitted for `page_idx`.
    pub(in tests) fn write_count(&self, page_idx: usize) -> usize {
        self.state.lock().submission_count(IoKind::Write, page_idx)
    }

    /// Returns the bytes currently persisted for `page_idx`.
    pub(in tests) fn persisted_page_bytes(&self, page_idx: usize) -> Vec<u8> {
        self.state.lock().persisted_pages[page_idx].clone()
    }

    /// Preloads the persisted bytes for `page_idx`.
    pub(in tests) fn set_persisted_page_bytes(&self, page_idx: usize, data: &[u8]) {
        assert_eq!(data.len(), PAGE_SIZE);
        self.state.lock().persisted_pages[page_idx].copy_from_slice(data);
    }
}

/// Distinguishes read BIOs from write BIOs in the mock backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in tests) enum IoKind {
    Read,
    Write,
}

/// Selects whether a mock BIO completes inline or waits for the test.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in tests) enum IoCompletion {
    Immediate,
    Deferred,
}

/// The backend's write submission mode: one page at a time or a contiguous range.
#[derive(Clone, Copy, Debug)]
pub(in tests) enum WriteSubmission {
    PerPage,
    Contiguous,
}

impl BlockAsPageCacheBackend for MockPageCacheBackend {
    fn local_error_record(&self) -> Option<&Arc<ErrorRecord>> {
        Some(&self.local_error_record)
    }

    fn fs_error_record(&self) -> &Arc<ErrorRecord> {
        &self.fs_error_record
    }

    fn submit_read_bio(
        &self,
        page_idx: usize,
        bio_segment: BioSegment,
        complete_fn: BioCompleteFn,
        io_batch: &mut IoBatch,
    ) -> Result<()> {
        if page_idx >= self.num_pages {
            return Err(errno!(EINVAL));
        }
        {
            let mut state = self.state.lock();
            if state.should_fail_submit(IoKind::Read, page_idx) {
                state.record_submission(IoKind::Read, page_idx);
                return Err(errno!(EIO));
            }
        }
        self.submit_bio(IoKind::Read, page_idx, bio_segment, complete_fn, io_batch)
    }

    fn submit_write_bio(
        &self,
        page_idx: usize,
        bio_segment: BioSegment,
        complete_fn: BioCompleteFn,
        io_batch: &mut IoBatch,
    ) -> Result<()> {
        if page_idx >= self.num_pages {
            return Err(errno!(EINVAL));
        }
        self.submit_bio(IoKind::Write, page_idx, bio_segment, complete_fn, io_batch)
    }

    fn submit_write_page_run(&self, mut pages: PageRun<'_>, io_batch: &mut IoBatch) -> Result<()> {
        if self.state.lock().contiguous_writes {
            let start_bid = aster_block::id::Bid::new(pages.start_idx() as u64);
            let len = pages.len();
            return pages.submit_contiguous_write_pages(self, start_bid, len, self, io_batch);
        }

        for (idx, locked_page) in pages.into_indexed() {
            self.write_page_async(idx, locked_page, io_batch)?;
        }
        Ok(())
    }
}

impl AnyBlockDevice for MockPageCacheBackend {
    fn enqueue(&self, bio: SubmittedBio) -> Result<(), BioEnqueueError> {
        let page_idx = bio.sid_range().start.to_offset() / PAGE_SIZE;
        let kind = IoKind::from_bio_type(bio.type_());

        let completion = {
            let mut state = self.state.lock();
            state.record_submission(kind, page_idx);
            if state.should_fail_submit(kind, page_idx) {
                return Err(BioEnqueueError::Refused);
            }
            let completion = state.completion_mode(kind);
            if matches!(completion, IoCompletion::Deferred) {
                state
                    .deferred_bios_mut(kind)
                    .push_back(DeferredBio { page_idx, bio });
                return Ok(());
            }
            completion
        };

        debug_assert_eq!(completion, IoCompletion::Immediate);
        self.complete_bio(kind, page_idx, bio, BioStatus::Complete);
        Ok(())
    }

    fn metadata(&self) -> BlockDeviceMeta {
        BlockDeviceMeta {
            max_nr_segments_per_bio: self.state.lock().max_nr_segments_per_bio,
            nr_sectors: self.num_pages * (PAGE_SIZE / SECTOR_SIZE),
        }
    }

    fn name(&self) -> &str {
        "mock-page-cache"
    }

    fn id(&self) -> DeviceId {
        DeviceId::null()
    }

    fn kind(&self) -> BlockDeviceKind<'_> {
        BlockDeviceKind::Disk(self)
    }
}

impl WholeDisk for MockPageCacheBackend {}

impl Debug for MockPageCacheBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MockPageCacheBackend")
            .field("num_pages", &self.num_pages)
            .finish_non_exhaustive()
    }
}

impl MockPageCacheBackend {
    fn submit_bio(
        &self,
        kind: IoKind,
        page_idx: usize,
        bio_segment: BioSegment,
        complete_fn: BioCompleteFn,
        io_batch: &mut IoBatch,
    ) -> Result<()> {
        let bio = Bio::new(
            kind.bio_type(),
            Sid::from_offset(page_idx * PAGE_SIZE),
            vec![bio_segment],
            Some(complete_fn),
        );
        let mut submitted = IoBatch::new();
        bio.submit(self, &mut submitted)
            .map_err(ostd::Error::from)
            .map_err(Error::from)?;
        io_batch.push(Arc::new(MockCompletion {
            completion: submitted[0].clone(),
            state: self.state.clone(),
            kind,
            page_idx,
        }));
        Ok(())
    }

    fn complete_bio(&self, kind: IoKind, page_idx: usize, bio: SubmittedBio, status: BioStatus) {
        if status == BioStatus::Complete {
            let mut state = self.state.lock();
            for (offset, segment) in bio.segments().iter().enumerate() {
                let page_idx = page_idx + offset;
                match kind {
                    IoKind::Read => segment
                        .dma_slice()
                        .write_bytes(0, &state.persisted_pages[page_idx])
                        .unwrap(),
                    IoKind::Write => {
                        let mut persisted_page = vec![0; PAGE_SIZE];
                        segment
                            .dma_slice()
                            .read_bytes(0, &mut persisted_page)
                            .unwrap();
                        state.persisted_pages[page_idx] = persisted_page;
                    }
                }
            }
        }

        bio.complete(status);
    }
}

#[derive(Debug)]
struct MockBackendState {
    persisted_pages: Vec<Vec<u8>>,
    read_counts: Vec<usize>,
    write_counts: Vec<usize>,
    write_wait_counts: Vec<usize>,
    contiguous_writes: bool,
    max_nr_segments_per_bio: usize,
    read_submit_failures: BTreeSet<usize>,
    write_submit_failures: BTreeSet<usize>,
    read_completion: IoCompletion,
    write_completion: IoCompletion,
    deferred_reads: VecDeque<DeferredBio>,
    deferred_writes: VecDeque<DeferredBio>,
}

impl MockBackendState {
    fn new(num_pages: usize) -> Self {
        Self {
            persisted_pages: vec![vec![0; PAGE_SIZE]; num_pages],
            read_counts: vec![0; num_pages],
            write_counts: vec![0; num_pages],
            write_wait_counts: vec![0; num_pages],
            contiguous_writes: false,
            max_nr_segments_per_bio: 1,
            read_submit_failures: BTreeSet::new(),
            write_submit_failures: BTreeSet::new(),
            read_completion: IoCompletion::Immediate,
            write_completion: IoCompletion::Immediate,
            deferred_reads: VecDeque::new(),
            deferred_writes: VecDeque::new(),
        }
    }

    fn completion_mode(&self, kind: IoKind) -> IoCompletion {
        match kind {
            IoKind::Read => self.read_completion,
            IoKind::Write => self.write_completion,
        }
    }

    fn set_completion(&mut self, kind: IoKind, completion: IoCompletion) {
        match kind {
            IoKind::Read => self.read_completion = completion,
            IoKind::Write => self.write_completion = completion,
        }
    }

    fn should_fail_submit(&self, kind: IoKind, page_idx: usize) -> bool {
        let failures = match kind {
            IoKind::Read => &self.read_submit_failures,
            IoKind::Write => &self.write_submit_failures,
        };
        failures.contains(&page_idx)
    }

    fn record_submission(&mut self, kind: IoKind, page_idx: usize) {
        match kind {
            IoKind::Read => self.read_counts[page_idx] += 1,
            IoKind::Write => self.write_counts[page_idx] += 1,
        }
    }

    fn deferred_bios(&self, kind: IoKind) -> &VecDeque<DeferredBio> {
        match kind {
            IoKind::Read => &self.deferred_reads,
            IoKind::Write => &self.deferred_writes,
        }
    }

    fn deferred_bios_mut(&mut self, kind: IoKind) -> &mut VecDeque<DeferredBio> {
        match kind {
            IoKind::Read => &mut self.deferred_reads,
            IoKind::Write => &mut self.deferred_writes,
        }
    }

    fn submission_count(&self, kind: IoKind, page_idx: usize) -> usize {
        match kind {
            IoKind::Read => self.read_counts[page_idx],
            IoKind::Write => self.write_counts[page_idx],
        }
    }
}

struct MockCompletion {
    completion: Arc<dyn IoCompletionRecord>,
    state: Arc<SpinLock<MockBackendState>>,
    kind: IoKind,
    page_idx: usize,
}

impl IoCompletionRecord for MockCompletion {
    fn wait(&self) -> Result<(), IoError> {
        if self.kind == IoKind::Write {
            self.state.lock().write_wait_counts[self.page_idx] += 1;
        }
        self.completion.wait()
    }
}

#[derive(Debug)]
struct DeferredBio {
    page_idx: usize,
    bio: SubmittedBio,
}

impl IoKind {
    fn from_bio_type(type_: BioType) -> Self {
        match type_ {
            BioType::Read => Self::Read,
            BioType::Write => Self::Write,
            _ => unimplemented!("mock page-cache backend only supports read/write BIOs"),
        }
    }

    fn bio_type(self) -> BioType {
        match self {
            Self::Read => BioType::Read,
            Self::Write => BioType::Write,
        }
    }
}
