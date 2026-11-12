// SPDX-License-Identifier: MPL-2.0

//! Exercise the journal through the same handles and backed pages as a filesystem.

use alloc::{vec, vec::Vec};

use aster_block::{
    AnyBlockDevice, BlockDeviceKind, BlockDeviceMeta, SECTOR_SIZE, WholeDisk,
    bio::{BioCompleteFn, BioEnqueueError, BioSegment, BioStatus, BioType, SubmittedBio},
};
use device_id::DeviceId;
use io_util::batch::IoBatch;
use ostd::{mm::VmIo, prelude::ktest, sync::Mutex};

use super::*;
use crate::{
    prelude::Errno,
    time::clocks,
    vm::page_cache::{BlockAsPageCacheBackend, PageCache},
};

#[ktest]
fn validation_and_uuid_mismatch_leave_the_superblock_unchanged() {
    let disk = TestDisk::new();
    let original = disk.blocks.lock()[&LOG_START].clone();

    validate_empty_journal(disk.as_ref(), UUID).unwrap();
    let foreign = ReplayedJournal::replay(disk.clone(), [0; 16], false, OPTIONS);
    assert_errno(foreign, Errno::EUCLEAN);
    assert_eq!(disk.blocks.lock()[&LOG_START], original);
}

#[ktest]
fn credits_count_distinct_home_blocks() {
    let fs = TestFs::new();
    let mut handle = fs.journal.begin(1).unwrap();
    fs.edit(&mut handle, HOME, 1).unwrap();
    fs.edit(&mut handle, HOME, 2).unwrap();
    assert_eq!(handle.remaining_credits(), 0);
    assert_errno(fs.edit(&mut handle, OTHER, 3), Errno::E2BIG);
    handle.finish().unwrap();

    fs.journal.shutdown().unwrap();
    assert_eq!(fs.disk.value(HOME), 2);
    assert_eq!(fs.disk.value(OTHER), 0);
}

#[ktest]
fn journal_blocks_cannot_be_edited_or_revoked() {
    let fs = TestFs::new();
    let mut handle = fs.journal.begin(1).unwrap();
    let page = fs.cache.lock_page(0).unwrap();
    assert_errno(handle.edit(&page, LOG_START, |_| ()), Errno::EUCLEAN);
    drop(page);
    assert_errno(handle.revoke(LOG_START), Errno::EUCLEAN);
    assert_eq!(handle.remaining_credits(), 1);
    handle.finish().unwrap();
    fs.journal.shutdown().unwrap();
}

#[ktest]
fn ordinary_writeback_skips_uncommitted_edits() {
    let fs = TestFs::new();
    let mut handle = fs.journal.begin(1).unwrap();
    fs.edit(&mut handle, HOME, 42).unwrap();
    fs.cache.flush_range(0..BLOCK_SIZE).unwrap();
    assert_eq!(fs.disk.value(HOME), 0);

    handle.finish().unwrap();
    fs.journal.flush().unwrap();
    assert_eq!(fs.disk.value(HOME), 42);
    validate_empty_journal(fs.disk.as_ref(), UUID).unwrap();
    fs.journal.shutdown().unwrap();
}

#[ktest]
fn waiting_for_an_old_commit_leaves_the_next_transaction_open() {
    let fs = TestFs::new();
    let first = fs.write(1);
    fs.journal.wait_for_commit(first).unwrap();
    let second = fs.write(2);
    assert!(second > first);

    fs.journal.wait_for_commit(first).unwrap();
    assert_eq!(fs.write(3), second);
    fs.journal.shutdown().unwrap();
    assert_eq!(fs.disk.value(HOME), 3);
}

#[ktest]
fn revoke_cancels_an_edit_and_blocks_reuse_until_commit() {
    let fs = TestFs::new();
    let mut handle = fs.journal.begin(1).unwrap();
    fs.edit(&mut handle, HOME, 1).unwrap();
    handle.revoke(HOME).unwrap();
    assert_errno(fs.edit(&mut handle, HOME, 2), Errno::EBUSY);

    handle.finish().unwrap();
    fs.journal.flush().unwrap();
    fs.cache.decommit_page(0).unwrap();
    assert_eq!(fs.disk.value(HOME), 0);
    fs.write(3);
    fs.journal.shutdown().unwrap();
    assert_eq!(fs.disk.value(HOME), 3);
}

#[ktest]
fn dropping_a_handle_aborts_only_if_it_made_changes() {
    let fs = TestFs::new();
    drop(fs.journal.begin(1).unwrap());
    let mut handle = fs.journal.begin(1).unwrap();
    fs.edit(&mut handle, HOME, 1).unwrap();
    drop(handle);

    assert_errno(fs.journal.begin(1), Errno::EIO);
    assert_errno(fs.journal.shutdown(), Errno::EIO);
    assert_eq!(fs.disk.value(HOME), 0);
}

#[ktest]
fn shutdown_drains_pending_edits_and_rejects_new_handles() {
    let fs = TestFs::new();
    fs.write(42);
    fs.journal.shutdown().unwrap();

    assert_eq!(fs.disk.value(HOME), 42);
    validate_empty_journal(fs.disk.as_ref(), UUID).unwrap();
    assert_errno(fs.journal.begin(1), Errno::ESHUTDOWN);
}

#[ktest]
fn replay_discards_images_without_a_commit_record() {
    let fs = TestFs::new();
    fs.disk.fail_writes(Failure::Commit);
    let id = fs.write(42);
    assert_errno(fs.journal.wait_for_commit(id), Errno::EIO);

    let disk = fs.into_recovery_disk();
    disk.replay().unwrap();
    assert_eq!(disk.value(HOME), 0);
    validate_empty_journal(disk.as_ref(), UUID).unwrap();
}

#[ktest]
fn replay_restores_escaped_data_after_checkpoint_failure() {
    let fs = TestFs::new();
    fs.disk.fail_writes(Failure::Home);
    let id = fs.write(format::MAGIC);
    fs.journal.wait_for_commit(id).unwrap();
    assert_errno(fs.journal.flush(), Errno::EIO);

    let disk = fs.into_recovery_disk();
    assert_eq!(disk.value(HOME), 0);
    assert_errno(validate_empty_journal(disk.as_ref(), UUID), Errno::EUCLEAN);
    disk.replay().unwrap();
    assert_eq!(disk.value(HOME), format::MAGIC);
    validate_empty_journal(disk.as_ref(), UUID).unwrap();
}

#[ktest]
fn replay_validates_the_whole_transaction_before_writing_home() {
    let fs = TestFs::new();
    fs.disk.fail_writes(Failure::Home);
    let mut handle = fs.journal.begin(2).unwrap();
    fs.edit(&mut handle, HOME, 1).unwrap();
    fs.edit(&mut handle, OTHER, 2).unwrap();
    let id = handle.finish().unwrap();
    fs.journal.wait_for_commit(id).unwrap();

    let disk = fs.into_recovery_disk();
    // The first transaction has one descriptor followed by the two images.
    let second_image = disk.map_log_block(3).unwrap();
    assert_eq!(disk.value(second_image), 2);
    disk.blocks.lock().get_mut(&second_image).unwrap()[0] ^= 1;
    assert_errno(disk.replay(), Errno::EUCLEAN);
    assert_eq!(disk.value(HOME), 0);
    assert_eq!(disk.value(OTHER), 0);
}

#[track_caller]
fn assert_errno<T>(result: Result<T>, expected: Errno) {
    assert_eq!(result.err().map(|err| err.error()), Some(expected));
}

const UUID: [u8; 16] = [0x42; 16];
const OPTIONS: JournalOptions = JournalOptions {
    commit_interval: JournalOptions::DEFAULT_COMMIT_INTERVAL,
};
const HOME: Bid = Bid::new(0);
const OTHER: Bid = Bid::new(1);
const LOG_START: Bid = Bid::new(2);
const LOG_BLOCKS: u32 = 1024;

struct TestFs {
    journal: Journal,
    cache: PageCache,
    disk: Arc<TestDisk>,
}

impl TestFs {
    fn new() -> Self {
        clocks::init_for_ktest();
        let disk = TestDisk::new();
        let cache =
            PageCache::new_with_backend(LOG_START.to_offset(), Arc::downgrade(&disk) as _).unwrap();
        let journal = ReplayedJournal::replay(disk.clone(), UUID, false, OPTIONS)
            .unwrap()
            .start(disk.errors.clone());
        Self {
            journal,
            cache,
            disk,
        }
    }

    fn edit(&self, handle: &mut Handle, bid: Bid, value: u32) -> Result<()> {
        let page = self.cache.lock_page(bid.to_raw() as usize)?;
        handle.edit(&page, bid, |page| {
            page.write_val(0, &value.to_be()).unwrap()
        })
    }

    fn write(&self, value: u32) -> TransactionId {
        let mut handle = self.journal.begin(1).unwrap();
        self.edit(&mut handle, HOME, value).unwrap();
        handle.finish().unwrap()
    }

    // Stop all I/O and drop the old cache before replay gets exclusive access.
    fn into_recovery_disk(self) -> Arc<TestDisk> {
        assert_errno(self.journal.shutdown(), Errno::EIO);
        *self.disk.failure.lock() = None;
        self.disk
    }
}

#[derive(Debug)]
enum Failure {
    Commit,
    Home,
}

/// A sparse device shared by the journal and the two home pages.
#[derive(Debug)]
struct TestDisk {
    blocks: Mutex<BTreeMap<Bid, Vec<u8>>>,
    failure: Mutex<Option<Failure>>,
    errors: Arc<ErrorRecord>,
}

impl TestDisk {
    fn new() -> Arc<Self> {
        // Minimal clean v2 superblock, before the first writable mount enables checksums.
        let mut block = vec![0; BLOCK_SIZE];
        block[0..4].copy_from_slice(&format::MAGIC.to_be_bytes());
        block[4..8].copy_from_slice(&(format::BlockType::SuperblockV2 as u32).to_be_bytes());
        block[12..16].copy_from_slice(&(BLOCK_SIZE as u32).to_be_bytes());
        block[16..20].copy_from_slice(&LOG_BLOCKS.to_be_bytes());
        block[20..24].copy_from_slice(&1u32.to_be_bytes()); // First log slot
        block[48..64].copy_from_slice(&UUID);
        block[64..68].copy_from_slice(&1u32.to_be_bytes()); // One user

        Arc::new(Self {
            blocks: Mutex::new(BTreeMap::from([(LOG_START, block)])),
            failure: Mutex::new(None),
            errors: Arc::new(ErrorRecord::default()),
        })
    }

    fn value(&self, bid: Bid) -> u32 {
        u32::from_be_bytes(self.blocks.lock()[&bid][..4].try_into().unwrap())
    }

    fn fail_writes(&self, failure: Failure) {
        *self.failure.lock() = Some(failure);
    }

    fn replay(self: &Arc<Self>) -> Result<ReplayedJournal> {
        ReplayedJournal::replay(self.clone(), UUID, true, OPTIONS)
    }
}

impl JournalStorage for TestDisk {
    fn block_device(&self) -> &dyn AnyBlockDevice {
        self
    }

    fn log_blocks(&self) -> u32 {
        LOG_BLOCKS
    }

    fn map_log_block(&self, index: u32) -> Result<Bid> {
        if index >= LOG_BLOCKS {
            return Err(errno!(EUCLEAN));
        }
        Ok(LOG_START + u64::from(index))
    }

    fn is_valid_home_block(&self, bid: Bid) -> bool {
        bid < LOG_START
    }
}

impl BlockAsPageCacheBackend for TestDisk {
    fn fs_error_record(&self) -> &Arc<ErrorRecord> {
        &self.errors
    }

    fn submit_read_bio(
        &self,
        idx: usize,
        segment: BioSegment,
        complete_fn: BioCompleteFn,
        batch: &mut IoBatch,
    ) -> Result<()> {
        let bid = Bid::new(idx as u64);
        self.block_device()
            .read_blocks_async(bid, vec![segment], Some(complete_fn), batch)?;
        Ok(())
    }

    fn submit_write_bio(
        &self,
        idx: usize,
        segment: BioSegment,
        complete_fn: BioCompleteFn,
        batch: &mut IoBatch,
    ) -> Result<()> {
        let bid = Bid::new(idx as u64);
        self.block_device()
            .write_blocks_async(bid, vec![segment], Some(complete_fn), batch)?;
        Ok(())
    }
}

impl AnyBlockDevice for TestDisk {
    fn enqueue(&self, bio: SubmittedBio) -> Result<(), BioEnqueueError> {
        let bid = Bid::from_offset(bio.sid_range().start.to_offset());
        let status = match bio.type_() {
            BioType::Read => {
                let mut blocks = self.blocks.lock();
                let block = blocks.entry(bid).or_insert_with(|| vec![0; BLOCK_SIZE]);
                bio.segments()[0].dma_slice().write_bytes(0, block).unwrap();
                BioStatus::Complete
            }
            BioType::Write => {
                let mut block = vec![0; BLOCK_SIZE];
                bio.segments()[0]
                    .dma_slice()
                    .read_bytes(0, &mut block)
                    .unwrap();
                let fail = match *self.failure.lock() {
                    Some(Failure::Commit) => {
                        block[..4] == format::MAGIC.to_be_bytes()
                            && block[4..8] == (format::BlockType::Commit as u32).to_be_bytes()
                    }
                    Some(Failure::Home) => self.is_valid_home_block(bid),
                    None => false,
                };
                if fail {
                    BioStatus::IoError
                } else {
                    self.blocks.lock().insert(bid, block);
                    BioStatus::Complete
                }
            }
            BioType::Flush => BioStatus::Complete,
        };
        bio.complete(status);
        Ok(())
    }

    fn metadata(&self) -> BlockDeviceMeta {
        BlockDeviceMeta {
            max_nr_segments_per_bio: 1,
            nr_sectors: (LOG_START + u64::from(LOG_BLOCKS)).to_offset() / SECTOR_SIZE,
        }
    }

    fn name(&self) -> &str {
        "jbd2-test"
    }

    fn id(&self) -> DeviceId {
        DeviceId::null()
    }

    fn kind(&self) -> BlockDeviceKind<'_> {
        BlockDeviceKind::Disk(self)
    }
}

impl WholeDisk for TestDisk {}
