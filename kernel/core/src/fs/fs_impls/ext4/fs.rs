// SPDX-License-Identifier: MPL-2.0

//! Mounted EXT2/EXT4 filesystems.
//!
//! [`Ext4`] coordinates inode access, filesystem-wide allocation accounting,
//! and metadata synchronization. [`BlockGroup`] provides group-local allocation
//! and inode-table access.

use core::sync::atomic::{AtomicU32, Ordering};

use aster_block::bio::BioCompleteFn;
use device_id::DeviceId;
use ostd::mm::io::util::HasVmReaderWriter;
use spin::Once;

use super::{
    block_group::BlockGroup,
    inode::{FilePerm, Inode, InodeDesc, NewInodeType, RawInode},
    journal::MetadataUpdate,
    metadata::{MetadataBackend, MetadataReader},
    prelude::*,
    super_block::{RawSuperBlock, SUPER_BLOCK_OFFSET, SuperBlock},
};
use crate::{
    fs::{
        ext4::utils,
        jbd2::JournalOptions,
        vfs::file_system::{AtomicFsFlags, FsEventSubscriberStats, FsFlags},
    },
    process::{Gid, UserNamespace, credentials::capabilities::CapSet, posix_thread::AsPosixThread},
    security::lsm::hooks as lsm_hooks,
    thread::Thread,
    vm::page_cache::ErrorRecord,
};

/// The inode number reserved for the root directory.
///
/// Reference: <https://docs.kernel.org/filesystems/ext4/special_inodes.html>
pub(super) const ROOT_INO: u32 = 2;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum MountFlavor {
    Ext2,
    Ext4,
}

/// Top-level handle for a mounted EXT2/EXT4 filesystem.
///
/// Provides inode access and coordinates allocation accounting and metadata sync.
///
/// # Main structures
///
/// ```text
/// Ext4                              (one per mounted filesystem)
/// +-- SuperBlock                    geometry and global allocation counts
/// +-- BlockAllocator                capacity reservations and sync coordination
/// +-- metadata_cache                physical metadata page cache
/// +-- block_groups[]
///     +-- BlockGroup                (one per block group)
///         +-- metadata: BlockGroupMetadata
///         |   +-- desc              decoded group descriptor
///         |   +-- block_bitmap      search hint and writeback state
///         |   +-- inode_bitmap      search hint and writeback state
///         +-- metadata_cache        shared with Ext4
///         +-- inode_cache
///             +-- Inode
///                 +-- BlockMapping  (one per data-backed inode)
///                     +-- BlockPtrTree / ExtentTree
/// ```
///
/// Filesystem-wide allocation is coordinated by `Ext4` and its block groups.
/// Each data-backed inode has its own `BlockMapping`, which manages that inode's
/// logical-to-physical mappings rather than allocation for the whole filesystem.
#[derive(Debug)]
pub(super) struct Ext4 {
    /// Backing block device.
    block_device: Arc<dyn AnyBlockDevice>,
    /// Historical `PageCache` writeback errors shared by all caches on this instance.
    fs_error_record: Arc<ErrorRecord>,
    /// Immutable superblock information with separately locked runtime state.
    super_block: SuperBlock,
    /// Block group descriptors and caches.
    block_groups: Vec<BlockGroup>,
    /// Metadata pages indexed by filesystem block number.
    /// Only journaled directories store their entries here.
    pub(super) metadata_cache: Arc<PageCache>,
    pub(super) metadata_backend: Arc<MetadataBackend>,
    allocator: super::allocator::BlockAllocator,
    /// Filesystem-specific mount options.
    mount_options: Ext4MountOptions,
    /// Present only if this instance started a journal worker at mount time.
    /// Remounting read-only leaves the worker in place.
    pub(super) journal: Once<super::journal::MountedJournal>,
    /// Recorded VFS filesystem flags.
    flags: AtomicFsFlags,
    /// FS event stats for VFS.
    fs_event_subscriber_stats: FsEventSubscriberStats,
    /// Per-filesystem inode generation counter.
    next_generation: AtomicU32,
    /// Weak self reference for inode back-pointers.
    self_ref: Weak<Ext4>,
    /// VFS mount name used to open this instance.
    mount_flavor: MountFlavor,
}

/// Policy for how `statfs` reports the total block count.
///
/// By default, the total excludes blocks reserved for superblocks,
/// group descriptors, allocation bitmaps, and inode tables.
///
/// Reference: <https://man7.org/linux/man-pages/man5/ext4.5.html#Mount_options_for_ext2>
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum StatBlockAccounting {
    /// Subtracts fixed metadata overhead from the filesystem's block count.
    #[default]
    ExcludeOverhead,
    /// Counts every block in the filesystem, including metadata blocks.
    IncludeOverhead,
}

/// Block accounting and journal settings for this mount.
///
/// Reference: <https://man7.org/linux/man-pages/man5/ext4.5.html#Mount_options_for_ext3>
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct Ext4MountOptions {
    stat_block_accounting: StatBlockAccounting,
    /// Whether to skip loading the journal even when it is clean.
    skip_journal_load: bool,
    pub(super) commit_interval: Option<Duration>,
    /// Whether an explicit mount option requires the journal to be loaded.
    require_journal: bool,
}

impl Ext4MountOptions {
    /// Parses the supported EXT2/EXT4 mount options.
    fn parse(data: Option<&str>, has_journal: bool) -> Result<Self> {
        let mut options = Self::default();
        let Some(data) = data else {
            return Ok(options);
        };

        for token in data.split(',') {
            match token.trim() {
                "bsddf" => options.stat_block_accounting = StatBlockAccounting::ExcludeOverhead,
                "minixdf" => options.stat_block_accounting = StatBlockAccounting::IncludeOverhead,
                // Preserve the existing option handling on volumes without a journal.
                _ if !has_journal => continue,
                "noload" | "norecovery" => options.skip_journal_load = true,
                "data=ordered" | "journal_checksum" => options.require_journal = true,
                "barrier" | "barrier=1" => {}
                "commit" | "data" => {
                    return Err(errno!(EINVAL, "missing journal mount option value"));
                }
                "nobarrier" | "barrier=0" | "nojournal_checksum" | "journal_async_commit" => {
                    return Err(errno!(EOPNOTSUPP, "unsupported journal durability option"));
                }
                token if token.starts_with("data=") || token.starts_with("barrier=") => {
                    return Err(errno!(EOPNOTSUPP, "unsupported journal mode"));
                }
                token if token.starts_with("commit=") => {
                    let seconds = token["commit=".len()..]
                        .parse::<u32>()
                        .map_err(|_| errno!(EINVAL, "invalid commit interval"))?;
                    options.require_journal = true;
                    options.commit_interval = Some(if seconds == 0 {
                        JournalOptions::DEFAULT_COMMIT_INTERVAL
                    } else {
                        Duration::from_secs(seconds.into())
                    });
                }
                _ => {}
            }
        }

        Ok(options)
    }
}

impl Ext4 {
    /// Opens an EXT filesystem with the feature requirements of `mount_flavor`.
    pub(super) fn open(
        device: Arc<dyn AnyBlockDevice>,
        flags: FsFlags,
        mount_flavor: MountFlavor,
        data: Option<&str>,
    ) -> Result<Arc<Self>> {
        let raw = device.read_val::<RawSuperBlock>(SUPER_BLOCK_OFFSET)?;
        let super_block = Self::validate_super_block(&raw, mount_flavor)?;
        let mount_options = Ext4MountOptions::parse(data, super_block.has_journal())?;
        if super_block.has_journal() {
            if !mount_options.skip_journal_load {
                return Self::open_with_journal(device, flags, &raw, super_block, mount_options);
            }
            if !flags.contains(FsFlags::RDONLY) || mount_options.require_journal {
                return Err(errno!(
                    EOPNOTSUPP,
                    "noload requires a read-only mount without journal options"
                ));
            }
        }

        Self::load(device, flags, mount_flavor, super_block, mount_options)?.init_root()
    }

    /// Checks the volume geometry and features before using any block groups.
    pub(super) fn validate_super_block(
        raw: &RawSuperBlock,
        mount_flavor: MountFlavor,
    ) -> Result<SuperBlock> {
        let super_block = SuperBlock::try_from(*raw)?;
        if super_block.has_journal()
            && (mount_flavor != MountFlavor::Ext4 || raw.journal_ino != super::journal::JOURNAL_INO)
        {
            return Err(errno!(EOPNOTSUPP, "expected an internal ext4 journal"));
        }
        if mount_flavor == MountFlavor::Ext2 && super_block.has_extents() {
            return Err(errno!(EINVAL, "an extent filesystem cannot mount as ext2"));
        }
        if mount_flavor == MountFlavor::Ext4 && !super_block.has_extents() {
            return Err(errno!(EINVAL, "ext4 mount requires the extents feature"));
        }
        if mount_flavor == MountFlavor::Ext4 && super_block.has_dir_index() {
            return Err(errno!(
                EOPNOTSUPP,
                "hash-indexed directories are unsupported"
            ));
        }
        let block_size = super_block.block_size();
        if block_size != BLOCK_SIZE {
            return Err(errno!(EINVAL, "currently only 4096-byte block size"));
        }

        Ok(super_block)
    }

    /// Loads the block groups before sharing the filesystem with its inodes.
    ///
    /// On a journaled mount, reserve the journal blocks before [`Self::init_root`].
    pub(super) fn load(
        device: Arc<dyn AnyBlockDevice>,
        flags: FsFlags,
        mount_flavor: MountFlavor,
        super_block: SuperBlock,
        mount_options: Ext4MountOptions,
    ) -> Result<Self> {
        let fs_error_record = Arc::new(ErrorRecord::default());
        let metadata_backend = Arc::new(MetadataBackend::new(
            device.clone(),
            fs_error_record.clone(),
            super_block.total_blocks(),
        ));
        let metadata_cache = Arc::new(PageCache::new_with_backend(
            metadata_backend.size_bytes(),
            Arc::downgrade(&metadata_backend) as _,
        )?);

        let block_groups = {
            let nr_block_groups = super_block.nr_block_groups() as usize;
            let mut block_groups = Vec::with_capacity(nr_block_groups);
            for group_idx in 0..nr_block_groups {
                let group = BlockGroup::load(group_idx, &super_block, metadata_cache.clone())?;
                block_groups.push(group);
            }
            block_groups
        };

        let allocator =
            super::allocator::BlockAllocator::new(super_block.read_state().free_blocks_count());
        Ok(Self {
            block_device: device,
            fs_error_record,
            super_block,
            block_groups,
            metadata_cache,
            metadata_backend,
            allocator,
            mount_options,
            journal: Once::new(),
            flags: AtomicFsFlags::new(flags),
            fs_event_subscriber_stats: FsEventSubscriberStats::new(),
            next_generation: AtomicU32::new(utils::duration_to_ext2_secs(utils::now())),
            self_ref: Weak::new(),
            mount_flavor,
        })
    }

    /// Adds the journal's sorted physical ranges to the affected block groups.
    pub(super) fn reserve_journal_blocks(&mut self, mut ranges: &[Range<Ext4Bid>]) -> Result<()> {
        for group in &mut self.block_groups {
            let Some(first) = ranges.first() else {
                break;
            };
            if first.start > group.last_block() {
                continue;
            }
            let end = group.last_block() + 1;
            let count = ranges.partition_point(|range| range.start < end);
            group.add_system_zones(&ranges[..count])?;
            // Keep a crossing extent for the next group as well.
            let consumed = ranges[..count].partition_point(|range| range.end <= end);
            ranges = &ranges[consumed..];
        }
        debug_assert!(ranges.is_empty());
        Ok(())
    }

    /// Enables inode back-pointers and validates the root before publishing the mount.
    pub(super) fn init_root(mut self) -> Result<Arc<Self>> {
        let fs = Arc::new_cyclic(|weak_self| {
            self.self_ref = weak_self.clone();
            self
        });
        if !fs.root_inode()?.is_valid_root_directory() {
            return Err(match fs.mount_flavor {
                MountFlavor::Ext2 => errno!(EINVAL, "invalid ext2 root inode"),
                MountFlavor::Ext4 => errno!(EUCLEAN, "corrupt ext4 root inode"),
            });
        }
        Ok(fs)
    }

    /// Returns the block device.
    pub(super) fn block_device(&self) -> &dyn AnyBlockDevice {
        self.block_device.as_ref()
    }

    /// Returns the writeback error record shared by this filesystem's page caches.
    pub(super) fn fs_error_record(&self) -> &Arc<ErrorRecord> {
        &self.fs_error_record
    }

    pub(super) const fn fs_name(&self) -> &'static str {
        match self.mount_flavor {
            MountFlavor::Ext2 => "ext2",
            MountFlavor::Ext4 => "ext4",
        }
    }

    pub(super) const fn mount_flavor(&self) -> MountFlavor {
        self.mount_flavor
    }

    pub(super) const fn has_extents(&self) -> bool {
        self.super_block.has_extents()
    }

    /// Returns the maximum regular file size supported by this EXT instance.
    pub(super) fn max_file_size(&self) -> usize {
        self.super_block.max_file_size()
    }

    /// Returns whether the reported block count includes fixed metadata.
    pub(super) fn uses_minix_df(&self) -> bool {
        matches!(
            self.mount_options.stat_block_accounting,
            StatBlockAccounting::IncludeOverhead
        )
    }

    /// Returns the per file system flags.
    pub(super) fn fs_flags(&self) -> FsFlags {
        self.flags.load(Ordering::Relaxed)
    }

    /// Sets the per file system flags.
    pub(super) fn set_fs_flags(&self, flags: FsFlags, data: Option<&str>) -> Result<()> {
        if self.super_block.has_journal()
            && let Some(data) = data
        {
            let requested = Ext4MountOptions::parse(Some(data), true)?;
            if requested.skip_journal_load && !self.mount_options.skip_journal_load
                || requested.commit_interval.is_some_and(|interval| {
                    interval
                        != self
                            .mount_options
                            .commit_interval
                            .unwrap_or(JournalOptions::DEFAULT_COMMIT_INTERVAL)
                })
            {
                return Err(errno!(EOPNOTSUPP, "changing a live journal configuration"));
            }
        }
        if self.super_block.has_journal()
            && self.journal.get().is_none()
            && !flags.contains(FsFlags::RDONLY)
        {
            return Err(errno!(EROFS, "read-only mount has no journal worker"));
        }
        self.flags.store(flags, Ordering::Relaxed);
        Ok(())
    }

    /// Returns a reference to the block group at `group_idx`.
    pub(super) fn block_group(&self, group_idx: usize) -> &BlockGroup {
        &self.block_groups[group_idx]
    }

    /// Returns immutable superblock information and access to its runtime state.
    pub(super) fn super_block(&self) -> &SuperBlock {
        &self.super_block
    }

    /// Returns the device ID of the underlying block device.
    pub(super) fn container_device_id(&self) -> DeviceId {
        self.block_device.id()
    }

    /// Returns the fs event subscriber stats.
    pub(super) fn fs_event_subscriber_stats(&self) -> &FsEventSubscriberStats {
        &self.fs_event_subscriber_stats
    }

    /// Returns the weak back-pointer for objects owned by this mount.
    pub(super) fn self_weak(&self) -> &Weak<Self> {
        &self.self_ref
    }

    /// Returns the root inode.
    pub(super) fn root_inode(&self) -> Result<Arc<Inode>> {
        self.read_inode(ROOT_INO)
    }

    /// Reads an inode via per-block-group inode cache.
    pub(super) fn read_inode(&self, ino: Ext4Ino) -> Result<Arc<Inode>> {
        if ino == 0 {
            return Err(errno!(ENOENT, "inode 0 is not valid in ext2"));
        }
        if self.super_block.has_journal() && ino == super::journal::JOURNAL_INO {
            return Err(errno!(ENOENT, "private journal inode"));
        }
        let group = self
            .find_group(ino)
            .ok_or_else(|| errno!(EIO, "block group index out of range"))?;
        group.lookup_inode(self, ino)
    }

    /// Inserts a newly created inode into the corresponding block-group cache.
    pub(super) fn insert_inode(&self, inode: Arc<Inode>) {
        let ino = inode.ino();
        if ino == 0 {
            return;
        }
        if let Some(group) = self.find_group(ino) {
            group.insert_inode(inode);
        }
    }

    /// Removes one inode from the live block-group cache.
    pub(super) fn remove_inode(&self, ino: Ext4Ino) -> Option<Arc<Inode>> {
        if ino == 0 {
            return None;
        }
        self.find_group(ino)
            .and_then(|group| group.remove_inode(ino))
    }

    /// Writes an inode descriptor to the group's inode table in `metadata_cache`.
    pub(super) fn write_back_inode_desc(&self, ino: Ext4Ino, raw_inode: &RawInode) -> Result<()> {
        let sb = &self.super_block;
        // Apply ext2 inode-number validity rules before indexing groups.
        if (ino != ROOT_INO && ino < sb.first_ino()) || ino > sb.total_inodes() {
            return Err(errno!(EINVAL, "inode number out of valid range"));
        }

        let group = self
            .find_group(ino)
            .ok_or_else(|| errno!(EIO, "block group index out of range"))?;

        group.stage_inode(&mut self.unjournaled_update(), ino, raw_inode)
    }

    /// Restores allocation capacity for a pending free in block group `group`.
    ///
    /// `bits` must match one pending group-relative bitmap range exactly.
    /// Discard old metadata pages and drain their I/O before allowing reuse.
    pub(super) fn release_pending_frees(&self, group: usize, bits: Range<u16>) {
        let count = bits.len() as u32;
        self.block_groups[group].release_pending_frees(bits);
        self.allocator.release(count);
    }

    /// Returns a fallback block-group goal for an independent extent tree.
    pub(super) fn extent_allocation_goal(&self) -> Ext4Bid {
        let group = self.allocator.home_group(self.block_groups.len());
        self.block_groups[group].first_block()
    }
}

/// When the allocator may reuse blocks whose bitmap bits have been cleared.
#[derive(Clone, Copy, PartialEq)]
enum BlockReuse {
    Immediate,
    AfterDiscard,
    AfterCommit,
}

impl MetadataUpdate<'_> {
    /// Allocates up to `count` contiguous blocks.
    pub(super) fn alloc_blocks(&mut self, count: u32, goal: Ext4Bid) -> Result<Range<Ext4Bid>> {
        if count == 0 {
            return Err(errno!(EINVAL, "zero block allocation requested"));
        }

        let fs = self.fs;
        let _operation = (!self.is_journaled()).then(|| fs.allocator.operation());
        let sb = &fs.super_block;
        let nr_block_groups = sb.nr_block_groups() as usize;
        let first_data_block = sb.first_data_block();
        let nr_blocks_per_group = sb.nr_blocks_per_group();
        let reserved_floor = if sb.reserved_blocks_count() == 0
            || Ext4::can_use_reserved_blocks(sb.default_reserved_uid(), sb.default_reserved_gid())
        {
            0
        } else {
            sb.reserved_blocks_count()
        };
        let reservation = fs.allocator.claim(count, reserved_floor)?;
        let count = reservation.count();

        let goal_group = if goal > first_data_block {
            ((goal - first_data_block) / nr_blocks_per_group) as usize
        } else {
            0
        }
        .min(nr_block_groups - 1);

        for group_search_offset in 0..nr_block_groups {
            let group_idx = (goal_group + group_search_offset) % nr_block_groups;
            let group = &fs.block_groups[group_idx];

            let range = group.alloc_blocks(self, count)?;
            if !range.is_empty() {
                let allocated_count = range.end - range.start;
                // The group guard has been released before publishing counts.
                let mut state = sb.write_state();
                if let Err(error) = state.dec_free_blocks(allocated_count) {
                    let first = group.first_block();
                    let bits = (range.start - first)..(range.end - first);
                    group
                        .free_validated_blocks(self, bits, false)
                        .inspect_err(|_| self.abort_journal())?;
                    return Err(error);
                }
                self.mark_group_dirty(group_idx);
                reservation.consume(allocated_count);
                return Ok(range);
            }
        }

        Err(errno!(ENOSPC, "no free blocks available in any group"))
    }

    /// Frees `count` physical blocks starting at `start`, possibly across groups.
    ///
    /// With a journal, the bitmap and free counts change immediately but the
    /// allocator cannot reuse the blocks until the freeing transaction commits.
    /// An error may leave only part of the range freed.
    pub(super) fn free_blocks(&mut self, start: Ext4Bid, count: u32) -> Result<()> {
        let reuse = if self.is_journaled() {
            BlockReuse::AfterCommit
        } else {
            BlockReuse::Immediate
        };
        self.free_blocks_with_reuse(start, count, reuse)
    }

    /// Frees one metadata block, preserving its cached contents if the free fails.
    ///
    /// The caller must exclude other users of the block until this returns.
    pub(super) fn free_metadata_block(&mut self, bid: Ext4Bid) -> Result<()> {
        if self.is_journaled() {
            self.retire_metadata_block(bid)?;
            return self.free_blocks(bid, 1);
        }
        self.free_blocks_with_reuse(bid, 1, BlockReuse::AfterDiscard)
    }

    fn free_blocks_with_reuse(
        &mut self,
        start: Ext4Bid,
        count: u32,
        reuse: BlockReuse,
    ) -> Result<()> {
        if count == 0 {
            return Ok(());
        }

        let fs = self.fs;
        let journaled = self.is_journaled();
        let _operation = (!journaled).then(|| fs.allocator.operation());
        let sb = &fs.super_block;
        // A later group may contain a system zone. Reject the entire range
        // before clearing any bits in the first group.
        let mut range = fs.validate_data_range(start, count).map_err(|err| {
            if journaled {
                err
            } else {
                errno!(EIO, "freeing invalid data block range")
            }
        })?;
        let mut state = sb.write_state();
        if state.free_blocks_count().checked_add(count).is_none() {
            return Err(errno!(EIO, "free block counter overflow"));
        }
        let nr_blocks_per_group = sb.nr_blocks_per_group();
        let first_data_block = sb.first_data_block();

        while !range.is_empty() {
            let group_idx = ((range.start - first_data_block) / nr_blocks_per_group) as usize;
            let group = &fs.block_groups[group_idx];
            let end = range.end.min(group.last_block() + 1);
            let bits = (range.start - group.first_block())..(end - group.first_block());
            let defer_reuse = reuse != BlockReuse::Immediate;
            let freed_count = group.free_validated_blocks(self, bits.clone(), defer_reuse)?;
            if freed_count > 0 {
                state.inc_free_blocks(freed_count)?;
                self.mark_group_dirty(group_idx);
                let bits = bits.start as u16..bits.end as u16;
                match reuse {
                    BlockReuse::Immediate => fs.allocator.release(freed_count),
                    BlockReuse::AfterCommit => self.defer_block_reuse(group_idx, bits),
                    BlockReuse::AfterDiscard => {
                        debug_assert_eq!(count, 1);
                        // The group withholds the block while we drain the old page.
                        // Keep the allocator's sync gate until capacity is restored.
                        drop(state);
                        fs.metadata_cache
                            .decommit_page(start as usize)
                            .expect("the live metadata cache covers every validated block");
                        fs.release_pending_frees(group_idx, bits);
                        return Ok(());
                    }
                }
            }
            range.start = end;
        }

        Ok(())
    }

    /// Allocates and initializes a new inode.
    pub(super) fn create_inode(
        &mut self,
        parent_ino: Ext4Ino,
        kind: NewInodeType,
        perm: FilePerm,
    ) -> Result<Arc<Inode>> {
        let inode_type = kind.inode_type();
        let ino = self.alloc_ino(parent_ino, inode_type)?;
        let (uid, gid) = Thread::current()
            .and_then(|thread| {
                thread
                    .as_posix_thread()
                    .map(|posix_thread| posix_thread.credentials())
            })
            .map(|credentials| {
                (
                    u32::from(credentials.fsuid()),
                    u32::from(credentials.fsgid()),
                )
            })
            .unwrap_or((0, 0));
        let now = utils::now();
        let generation = self.fs.next_generation.fetch_add(1, Ordering::Relaxed);
        let inode_desc = InodeDesc::new(self.fs, kind, perm, uid, gid, generation, now);

        let block_group = self
            .fs
            .find_group(ino)
            .ok_or_else(|| errno!(EIO, "block group index out of range"))?;

        // Journaled creation publishes the initialized inode and its dirent together.
        if !self.is_journaled()
            && let Err(err) = self
                .fs
                .write_back_inode_desc(ino, &RawInode::from(&inode_desc))
        {
            // A concurrent sync may have persisted the allocation already.
            // Rollback must register a new dirty group along with the counters.
            if let Err(cleanup_err) = self.free_inode(ino, inode_type) {
                warn!(
                    "failed to roll back inode {} creation: {:?}",
                    ino, cleanup_err
                );
            }

            return Err(err);
        }

        Ok(Inode::new(
            self.fs,
            ino,
            inode_desc,
            block_group.group_idx(),
        ))
    }

    /// Frees an inode by number.
    pub(super) fn free_inode(&mut self, ino: Ext4Ino, inode_type: InodeType) -> Result<()> {
        let sb = &self.fs.super_block;
        let mut state = sb.write_state();
        let total_inodes = sb.total_inodes();
        let first_ino = sb.first_ino();
        if ino < first_ino || ino > total_inodes {
            return Err(errno!(EIO, "inode number out of valid range for free"));
        }

        let group = self
            .fs
            .find_group(ino)
            .ok_or_else(|| errno!(EIO, "block group index out of range"))?;

        if state.free_inodes_count().checked_add(1).is_none() {
            return Err(errno!(EIO, "free inode counter overflow"));
        }
        let was_allocated = group.free_inode(self, ino, inode_type)?;
        if was_allocated {
            state.inc_free_inodes()?;
            self.mark_group_dirty(group.group_idx());
        }

        Ok(())
    }

    /// Allocates a new inode number.
    fn alloc_ino(&mut self, parent_ino: Ext4Ino, inode_type: InodeType) -> Result<Ext4Ino> {
        let sb = &self.fs.super_block;
        let mut state = sb.write_state();
        let nr_block_groups = sb.nr_block_groups() as usize;
        let nr_inodes_per_group = sb.nr_inodes_per_group();
        let total_inodes = sb.total_inodes();
        if parent_ino < ROOT_INO || parent_ino > total_inodes {
            return Err(errno!(EIO, "parent inode number out of range"));
        }
        if state.free_inodes_count() == 0 {
            return Err(errno!(ENOSPC, "no free inodes on device"));
        }

        let parent_group_idx = ((parent_ino - 1) / nr_inodes_per_group) as usize;
        for group_search_offset in 0..nr_block_groups {
            let group_idx = (parent_group_idx + group_search_offset) % nr_block_groups;
            let group = &self.fs.block_groups[group_idx];
            let Some(inode_idx) = group.alloc_ino(self, inode_type)? else {
                continue;
            };

            let ino = (group_idx as u32) * nr_inodes_per_group + inode_idx + 1;
            if ino < sb.first_ino() || ino > total_inodes {
                return Err(errno!(EIO, "allocated inode number out of valid range"));
            }
            state.dec_free_inodes()?;
            self.mark_group_dirty(group_idx);

            return Ok(ino);
        }

        Err(errno!(ENOSPC, "no free inodes available in any group"))
    }
}

impl Ext4 {
    /// Submits an asynchronous block read starting at `bid`.
    pub(super) fn read_blocks_async(
        &self,
        bid: Ext4Bid,
        bio_segment: BioSegment,
        complete_fn: Option<BioCompleteFn>,
        io_batch: &mut IoBatch,
    ) -> Result<()> {
        self.block_device.read_blocks_async(
            Bid::new(bid as u64),
            vec![bio_segment],
            complete_fn,
            io_batch,
        )?;
        Ok(())
    }

    /// Submits a write to blocks validated by the mapping or allocator.
    pub(super) fn write_blocks_async(
        &self,
        bid: Ext4Bid,
        bio_segment: BioSegment,
        complete_fn: Option<BioCompleteFn>,
        io_batch: &mut IoBatch,
    ) -> Result<()> {
        self.block_device.write_blocks_async(
            Bid::new(bid as u64),
            vec![bio_segment],
            complete_fn,
            io_batch,
        )?;
        Ok(())
    }

    /// Synchronizes cached inodes and allocation metadata across all groups.
    ///
    /// The caller issues the final device flush after filesystem writeback.
    pub(super) fn sync_all(&self) -> Result<()> {
        for group in &self.block_groups {
            group.sync_inodes()?;
            // The journal checkpoints the inode-table pages it actually
            // touched. Avoid scanning the entire table on a journaled mount.
            if self.journal.get().is_none() {
                group.sync_inode_table()?;
            }
        }
        self.sync_allocation_metadata()
    }

    /// Synchronizes allocation bitmaps, group descriptors, and the superblock.
    ///
    /// With a journal this waits for checkpoint. Otherwise the bitmap writes
    /// precede the primary descriptor table, and the superblock stays dirty
    /// until all backup copies have been written.
    pub(super) fn sync_allocation_metadata(&self) -> Result<()> {
        if let Some(mount) = self.journal.get() {
            return mount.flush();
        }
        // Wait for bitmap/count publication before taking the state lock.
        // Allocation holds the shared gate, never a group guard while publishing.
        let _synchronization = self.allocator.synchronize();
        let sb = &self.super_block;
        let mut state = sb.write_state();
        let dirty_groups: Vec<_> = self
            .block_groups
            .iter()
            .filter(|group| group.is_desc_dirty())
            .collect();
        if dirty_groups.is_empty() && !state.is_dirty() {
            return Ok(());
        }

        let mut update = self.unjournaled_update();
        for group in &dirty_groups {
            group.stage_metadata(&mut update)?;
        }
        let mut total_free_blocks = 0u32;
        let mut total_free_inodes = 0u32;
        for group in &self.block_groups {
            total_free_blocks += u32::from(group.free_blocks_count());
            total_free_inodes += u32::from(group.free_inodes_count());
        }
        state.set_free_blocks_count(total_free_blocks);
        self.allocator.reconcile(total_free_blocks);
        state.set_free_inodes_count(total_free_inodes);
        state.set_wtime(utils::now());

        // A failed write can leave a clean cache page. Keep the decoded
        // descriptors dirty until the primary table can be used for retries.
        let primary = sb.group_descriptors_bid(0) as usize;
        let blocks = sb.group_descriptor_blocks_count() as usize;
        self.metadata_cache
            .flush_range(primary * BLOCK_SIZE..(primary + blocks) * BLOCK_SIZE)?;
        for group in dirty_groups {
            group.clear_desc_dirty();
        }
        let mut raw = sb.to_raw(&state);
        update.write_bytes(0, SUPER_BLOCK_OFFSET, raw.as_bytes())?;
        self.flush_metadata_block(0)?;
        for group_idx in 1..sb.nr_block_groups() as usize {
            if !sb.is_backup_group(group_idx) {
                continue;
            }
            let backup = sb.group_descriptors_bid(group_idx) as usize;
            for index in 0..blocks {
                // The allocator's exclusive lock keeps the primary contents
                // stable. Release the source page lock before locking the
                // backup. The frame remains readable even if reclaimed.
                let page = self.metadata_cache.lock_page(primary + index)?.unlock();
                self.metadata_cache.write(
                    (backup + index) * BLOCK_SIZE,
                    &mut page.reader().to_fallible(),
                )?;
            }
            self.metadata_cache
                .flush_range(backup * BLOCK_SIZE..(backup + blocks) * BLOCK_SIZE)?;
            raw.block_group_idx = group_idx as u16;
            update.write_bytes(sb.bid(group_idx), 0, raw.as_bytes())?;
            self.flush_metadata_block(sb.bid(group_idx))?;
        }
        state.clear_dirty();
        Ok(())
    }

    /// Finds the block group that owns an inode number.
    pub(super) fn find_group(&self, ino: Ext4Ino) -> Option<&BlockGroup> {
        debug_assert!(ino > 0);
        let group_idx = ((ino - 1) / self.super_block.nr_inodes_per_group()) as usize;
        self.block_groups.get(group_idx)
    }

    /// Returns whether the caller may consume the filesystem's reserved blocks.
    fn can_use_reserved_blocks(reserved_uid: u32, reserved_gid: u32) -> bool {
        let Some(thread) = Thread::current() else {
            return true;
        };
        let Some(posix_thread) = thread.as_posix_thread() else {
            return true;
        };

        if lsm_hooks::on_capable(lsm_hooks::CapableContext::new(
            UserNamespace::get_init_singleton().as_ref(),
            posix_thread,
            CapSet::SYS_RESOURCE,
        ))
        .is_ok()
        {
            return true;
        }

        let credentials = posix_thread.credentials();
        if u32::from(credentials.fsuid()) == reserved_uid {
            return true;
        }

        let reserved_gid_value = Gid::from(reserved_gid);
        if !reserved_gid_value.is_root() {
            if credentials.fsgid() == reserved_gid_value {
                return true;
            }
            if credentials.groups().contains(&reserved_gid_value) {
                return true;
            }
        }

        false
    }
}

#[cfg(ktest)]
mod test {

    use ostd::prelude::*;

    use super::{super::block_group::RawBlockGroup, *};
    use crate::{
        fs::{
            file::SyncMode,
            fs_impls::ext4::test_utils::{
                BlockBitmapInit, ExtFixtureBuilder, InodeBitmapInit, RawInodeBuilder, assert_errno,
                create_file, default_fixture, write_raw_inode_to_disk,
            },
            utils::BitmapState,
            vfs::{file_system::FileSystem as FileSystemTrait, inode::Inode as VfsInodeTrait},
        },
        time::clocks,
    };

    fn make_raw_inode(mode: u16, link_count: u16, dtime: u32) -> RawInode {
        RawInodeBuilder::new(mode)
            .link_count(link_count)
            .dtime(dtime)
            .build()
    }

    #[ktest]
    fn mount_reports_feature_errors() {
        clocks::init_for_ktest();

        // Check mount errors separately for volumes that support directory
        // indexing and directories that actually use an index.
        let cases = [
            (
                "extents as ext2",
                MountFlavor::Ext2,
                0,
                1 << 6,
                false,
                Some(Errno::EINVAL),
            ),
            (
                "ext4 without extents",
                MountFlavor::Ext4,
                0,
                0,
                false,
                Some(Errno::EINVAL),
            ),
            (
                "journal",
                MountFlavor::Ext4,
                1 << 2,
                0,
                false,
                Some(Errno::EOPNOTSUPP),
            ),
            (
                "ext4 dir_index",
                MountFlavor::Ext4,
                1 << 5,
                1 << 6,
                false,
                Some(Errno::EOPNOTSUPP),
            ),
            ("ext2 dir_index", MountFlavor::Ext2, 1 << 5, 0, false, None),
            (
                "ext4 indexed inode",
                MountFlavor::Ext4,
                0,
                1 << 6,
                true,
                Some(Errno::EOPNOTSUPP),
            ),
            ("ext2 indexed inode", MountFlavor::Ext2, 0, 0, true, None),
            (
                "ext4 linear directory",
                MountFlavor::Ext4,
                0,
                1 << 6,
                false,
                None,
            ),
        ];
        for (case, flavor, compat, incompat, indexed, mount_error) in cases {
            let f = ExtFixtureBuilder::new(1, 256).build().unwrap();
            let mut raw = f
                .disk
                .segment()
                .read_val::<RawSuperBlock>(SUPER_BLOCK_OFFSET)
                .unwrap();
            raw.feature_compat |= compat;
            raw.feature_incompat |= incompat;
            f.disk.write_super_block(&raw);
            if indexed {
                const INDEX_DIR: u32 = 1 << 12;
                let group = f.fs.find_group(ROOT_INO).unwrap();
                let mut root = group
                    .read_raw_inode(group.inode_idx_in_group(ROOT_INO))
                    .unwrap();
                root.flags |= INDEX_DIR;
                write_raw_inode_to_disk(&f.sb, &f.descs, ROOT_INO, &root, &f.disk);
            }
            let mounted = Ext4::open(
                f.disk.clone() as Arc<dyn AnyBlockDevice>,
                FsFlags::empty(),
                flavor,
                None,
            );
            if let Some(error) = mount_error {
                assert_errno!(mounted, error, "{}", case);
            } else {
                mounted.unwrap().root_inode().unwrap();
            }
        }
    }

    #[ktest]
    fn mount_rejects_overlapping_group_metadata() {
        clocks::init_for_ktest();
        let mut f = ExtFixtureBuilder::new(2, 256)
            .with_mount_flavor(MountFlavor::Ext4)
            .build()
            .unwrap();

        // Each target is already allocated, so checking the block bitmap alone
        // cannot distinguish it from a valid inode bitmap.
        for group_idx in 0..2 {
            let desc = f.descs[group_idx];
            for bid in [
                desc.block_bitmap_bid,
                desc.inode_table_bid + f.sb.nr_inode_table_blocks_per_group() - 1,
                f.sb.bid(group_idx),
                f.sb.group_descriptors_bid(group_idx),
            ] {
                f.descs[group_idx].inode_bitmap_bid = bid;
                f.disk.write_group_desc_table(&f.sb, &f.descs);
                assert_errno!(
                    Ext4::open(f.disk.clone(), FsFlags::empty(), MountFlavor::Ext4, None),
                    Errno::EINVAL,
                    "group {group_idx}, inode bitmap block {bid}"
                );
            }
            f.descs[group_idx] = desc;
        }
    }

    #[ktest]
    fn inode_sync_serializes_superblock_and_allocation_metadata() {
        for flavor in [MountFlavor::Ext2, MountFlavor::Ext4] {
            clocks::init_for_ktest();
            let f = ExtFixtureBuilder::new(1, 256)
                .with_free_blocks(64, 64)
                .with_free_inodes(1000, 1000)
                .with_group0_used_dirs(1)
                .build()
                .unwrap();
            let mut raw = f
                .disk
                .segment()
                .read_val::<RawSuperBlock>(SUPER_BLOCK_OFFSET)
                .unwrap();
            if flavor == MountFlavor::Ext4 {
                raw.feature_incompat |= 1 << 6;
            }
            raw.feature_compat |= 1 << 31;
            raw.uuid = [0x37; 16];
            raw.mtime = Duration::from_secs(123).into();
            raw.mnt_count = 7;
            f.disk.write_super_block(&raw);
            let ext4 = Ext4::open(
                f.disk.clone() as Arc<dyn AnyBlockDevice>,
                FsFlags::empty(),
                flavor,
                None,
            )
            .unwrap();
            assert_eq!(
                ext4.fs_name(),
                if flavor == MountFlavor::Ext4 {
                    "ext4"
                } else {
                    "ext2"
                }
            );
            let file = ext4
                .unjournaled_update()
                .create_inode(
                    ROOT_INO,
                    NewInodeType::File,
                    FilePerm::from_bits_truncate(0o644),
                )
                .unwrap();
            let free_before = ext4.super_block().read_state().free_blocks_count();
            let block_bitmap_offset = Bid::new(f.descs[0].block_bitmap_bid.into()).to_offset();
            let mut block_bitmap_before = [0u8; BLOCK_SIZE];
            f.disk
                .segment()
                .read_bytes(block_bitmap_offset, &mut block_bitmap_before)
                .unwrap();
            let data = [0x5au8; BLOCK_SIZE];
            let mut reader = VmReader::from(&data[..]).to_fallible();
            assert_eq!(file.write_at(0, &mut reader).unwrap(), BLOCK_SIZE);
            file.sync_data().unwrap();
            f.disk.reset_flush_count();

            VfsInodeTrait::sync(file.as_ref(), SyncMode::Full).unwrap();
            assert_eq!(f.disk.flush_count(), 1);
            assert_eq!(
                ext4.super_block().read_state().free_blocks_count(),
                free_before - 1
            );

            let persisted_sb = f
                .disk
                .segment()
                .read_val::<RawSuperBlock>(SUPER_BLOCK_OFFSET)
                .unwrap();
            assert_eq!(
                persisted_sb.free_blocks_count,
                ext4.super_block().read_state().free_blocks_count()
            );
            // Serialization preserves both halves, apart from updated counters
            // and write time, plus the normalized legacy inode layout fields.
            let mut expected_sb = raw;
            expected_sb.first_ino = ext4.super_block().first_ino();
            expected_sb.inode_size = ext4.super_block().inode_size() as u16;
            expected_sb.free_blocks_count = persisted_sb.free_blocks_count;
            expected_sb.free_inodes_count = persisted_sb.free_inodes_count;
            expected_sb.wtime = persisted_sb.wtime;
            assert_eq!(persisted_sb.as_bytes(), expected_sb.as_bytes());
            let desc_offset = Bid::new(f.sb.group_descriptors_bid(0).into()).to_offset();
            let persisted_desc = f
                .disk
                .segment()
                .read_val::<RawBlockGroup>(desc_offset)
                .unwrap();
            assert_eq!(
                persisted_desc.free_blocks_count,
                ext4.block_group(0).free_blocks_count()
            );
            let mut block_bitmap_after = [0u8; BLOCK_SIZE];
            f.disk
                .segment()
                .read_bytes(block_bitmap_offset, &mut block_bitmap_after)
                .unwrap();
            assert_ne!(block_bitmap_after, block_bitmap_before);
        }
    }

    #[ktest]
    fn inode_sync_reports_flush_failure() {
        clocks::init_for_ktest();
        let f = ExtFixtureBuilder::new(1, 256)
            .with_free_blocks(64, 64)
            .with_free_inodes(1000, 1000)
            .with_group0_used_dirs(1)
            .build()
            .unwrap();
        let file =
            f.fs.unjournaled_update()
                .create_inode(
                    ROOT_INO,
                    NewInodeType::File,
                    FilePerm::from_bits_truncate(0o644),
                )
                .unwrap();
        f.disk.set_fail_flush(true);

        assert_errno!(
            VfsInodeTrait::sync(file.as_ref(), SyncMode::Full),
            Errno::EIO
        );
        assert_eq!(f.disk.flush_count(), 1);
    }

    #[ktest]
    fn filesystem_sync_stages_cached_inodes_before_one_final_flush() {
        clocks::init_for_ktest();
        let f = ExtFixtureBuilder::new(1, 256)
            .with_free_blocks(64, 64)
            .with_free_inodes(1000, 1000)
            .with_group0_used_dirs(1)
            .build()
            .unwrap();
        let root = f.root();
        let first = create_file(&root, "first");
        let second = create_file(&root, "second");
        let first_ino = first.ino();
        let second_ino = second.ino();
        let data = [0x5au8; BLOCK_SIZE];
        let mut first_reader = VmReader::from(&data[..]).to_fallible();
        let mut second_reader = VmReader::from(&data[..]).to_fallible();
        first.write_at(0, &mut first_reader).unwrap();
        second.write_at(0, &mut second_reader).unwrap();
        f.disk.reset_flush_count();

        FileSystemTrait::sync(f.fs.as_ref()).unwrap();

        assert_eq!(f.disk.flush_count(), 1);
        let persisted_sb = f
            .disk
            .segment()
            .read_val::<RawSuperBlock>(SUPER_BLOCK_OFFSET)
            .unwrap();
        assert_eq!(
            persisted_sb.free_blocks_count,
            f.fs.super_block().read_state().free_blocks_count()
        );
        assert_eq!(
            persisted_sb.free_inodes_count,
            f.fs.super_block().read_state().free_inodes_count()
        );
        let desc_offset = Bid::new(f.sb.group_descriptors_bid(0).into()).to_offset();
        let persisted_desc = f
            .disk
            .segment()
            .read_val::<RawBlockGroup>(desc_offset)
            .unwrap();
        assert_eq!(
            persisted_desc.free_blocks_count,
            f.fs.block_group(0).free_blocks_count()
        );

        let remounted = Ext4::open(
            f.disk.clone() as Arc<dyn AnyBlockDevice>,
            FsFlags::empty(),
            MountFlavor::Ext2,
            None,
        )
        .unwrap();
        for ino in [first_ino, second_ino] {
            let persisted_file = remounted.read_inode(ino).unwrap();
            let mut readback = [0u8; BLOCK_SIZE];
            let mut writer = VmWriter::from(&mut readback[..]).to_fallible();
            assert_eq!(
                persisted_file.read_at(0, &mut writer, None).unwrap(),
                BLOCK_SIZE
            );
            assert_eq!(readback, data);
        }
    }

    #[ktest]
    fn sync_metadata_writes_primary_and_backup() {
        clocks::init_for_ktest();
        let fixture = ExtFixtureBuilder::new(3, 512)
            .with_free_blocks(0, 10)
            .with_free_inodes(16, 16)
            .build()
            .unwrap();
        let ext2 = &fixture.fs;
        let disk = &fixture.disk;
        let sb = &fixture.sb;

        let _allocated_ino = ext2
            .unjournaled_update()
            .alloc_ino(ROOT_INO, InodeType::File)
            .unwrap();
        let expected_free_inodes = ext2.super_block().read_state().free_inodes_count();
        assert!(ext2.block_group(0).is_desc_dirty());

        // Each failure occurs after bitmap writeback and descriptor staging.
        // The superblock stays dirty until primary and backup copies succeed.
        for failed_bid in [
            sb.group_descriptors_bid(0),
            sb.group_descriptors_bid(1),
            sb.bid(1),
        ] {
            disk.fail_write_block(Some(failed_bid as usize));
            assert!(ext2.sync_allocation_metadata().is_err());
            assert!(ext2.super_block().read_state().is_dirty());
            assert_eq!(
                ext2.block_group(0).is_desc_dirty(),
                failed_bid == sb.group_descriptors_bid(0)
            );
        }
        disk.fail_write_block(None);
        ext2.sync_allocation_metadata().unwrap();
        assert!(disk.block_writes(sb.bid(1) as usize) > 0);
        let primary = disk
            .segment()
            .read_val::<RawSuperBlock>(SUPER_BLOCK_OFFSET)
            .unwrap();
        assert_eq!(primary.free_inodes_count, expected_free_inodes);

        // Preserve the original clean-sync shortcut without a backup flag.
        let backup_writes = disk.block_writes(sb.bid(1) as usize);
        disk.fail_write_block(Some(sb.bid(1) as usize));
        ext2.sync_allocation_metadata().unwrap();
        assert_eq!(disk.block_writes(sb.bid(1) as usize), backup_writes);
        disk.fail_write_block(None);
        ext2.sync_all().unwrap();

        assert!(!ext2.super_block().read_state().is_dirty());
        assert!(!ext2.block_group(0).is_desc_dirty());

        let nr_block_groups = sb.nr_block_groups() as usize;
        let desc_bytes = nr_block_groups * size_of::<RawBlockGroup>();
        let primary_desc_offset = Bid::new(sb.group_descriptors_bid(0) as u64).to_offset();

        let mut primary_desc = vec![0u8; desc_bytes];
        disk.segment()
            .read_bytes(primary_desc_offset, &mut primary_desc)
            .unwrap();
        let primary_sb = disk
            .segment()
            .read_val::<RawSuperBlock>(SUPER_BLOCK_OFFSET)
            .unwrap();
        assert_eq!(primary_sb.free_inodes_count, expected_free_inodes);

        for idx in 1..nr_block_groups {
            if !sb.is_backup_group(idx) {
                continue;
            }

            let backup_sb = disk
                .segment()
                .read_val::<RawSuperBlock>(Bid::new(sb.bid(idx) as u64).to_offset())
                .unwrap();
            assert_eq!(backup_sb.block_group_idx, idx as u16);

            let mut primary_cmp = primary_sb;
            let mut backup_cmp = backup_sb;
            primary_cmp.block_group_idx = 0;
            backup_cmp.block_group_idx = 0;
            assert_eq!(backup_cmp.as_bytes(), primary_cmp.as_bytes());

            let mut backup_desc = vec![0u8; desc_bytes];
            disk.segment()
                .read_bytes(
                    Bid::new(sb.group_descriptors_bid(idx) as u64).to_offset(),
                    &mut backup_desc,
                )
                .unwrap();
            assert_eq!(backup_desc, primary_desc);
        }

        // Recounted group capacity must also be available to the allocator.
        let mut update = ext2.unjournaled_update();
        let range = update.alloc_blocks(1, sb.first_data_block()).unwrap();
        assert_eq!(range.end - range.start, 1);
        update.free_blocks(range.start, 1).unwrap();
        assert_eq!(
            ext2.super_block().read_state().free_blocks_count(),
            primary_sb.free_blocks_count
        );
    }

    #[ktest]
    fn block_allocation_scans_outside_superblock_publication_lock() {
        use ostd::{
            sync::Mutex,
            task::{Task, TaskOptions},
        };
        clocks::init_for_ktest();
        let f = ExtFixtureBuilder::new(3, 1536)
            .with_blocks_per_group(512)
            .with_group_free_blocks(&[100, 100, 100])
            .build()
            .unwrap();
        let fs = f.fs.clone();
        let results = Arc::new(Mutex::new(Vec::new()));
        let state = fs.super_block().write_state();
        for group in [1, 2] {
            let worker_fs = fs.clone();
            let completed = results.clone();
            TaskOptions::new(move || {
                let result = worker_fs.unjournaled_update().alloc_blocks(4, group * 512);
                completed.lock().push(result);
            })
            .data(())
            .spawn()
            .unwrap();
        }
        let mut bitmaps_progressed = false;
        for _ in 0..100 {
            Task::yield_now();
            if fs.block_group(1).free_blocks_count() == 96
                && fs.block_group(2).free_blocks_count() == 96
            {
                bitmaps_progressed = true;
                break;
            }
        }
        let sync_result = Arc::new(Mutex::new(None));
        let sync_fs = fs.clone();
        let completed = sync_result.clone();
        TaskOptions::new(move || {
            *completed.lock() = Some(sync_fs.sync_allocation_metadata());
        })
        .data(())
        .spawn()
        .unwrap();
        for _ in 0..20 {
            Task::yield_now();
        }
        let sync_waited_for_publication = sync_result.lock().is_none();
        // Release before asserting so failure cannot strand any worker.
        drop(state);
        while results.lock().len() != 2 || sync_result.lock().is_none() {
            Task::yield_now();
        }
        assert!(bitmaps_progressed);
        assert!(sync_waited_for_publication);
        sync_result.lock().take().unwrap().unwrap();
        assert_eq!(fs.super_block().read_state().free_blocks_count(), 292);
        let mut update = fs.unjournaled_update();
        for range in results.lock().drain(..) {
            let range = range.unwrap();
            assert!(range.start >= 512 && range.end <= 1536);
            update.free_blocks(range.start, 4).unwrap();
        }
        assert_eq!(fs.super_block().read_state().free_blocks_count(), 300);
    }

    #[ktest]
    fn block_alloc_and_free_single_group_ok() {
        // Happy path: allocate a contiguous run and then free it back.
        let f = ExtFixtureBuilder::new(1, 128)
            .with_free_blocks(31, 31)
            .block_bitmap(BlockBitmapInit::MetadataOnly)
            .build()
            .unwrap();

        // System metadata must remain allocated and outside allocator results.
        let first = f.sb.group_first_block_no(0);
        let page =
            f.fs.lock_metadata_page(f.descs[0].block_bitmap_bid)
                .unwrap();
        let group_size = f.sb.group_last_block_no(0) - first + 1;
        let state = BitmapState::from_page(&page, group_size as u16);
        let bitmap = state.bitmap(&page);
        for bid in [
            f.descs[0].block_bitmap_bid,
            f.descs[0].inode_bitmap_bid,
            f.descs[0].inode_table_bid,
        ] {
            assert!(bitmap.is_allocated((bid - first) as u16));
        }
        drop(page);

        let before_sb_free = f.fs.super_block().read_state().free_blocks_count();
        let before_group_free = f.fs.block_group(0).free_blocks_count();

        let mut update = f.fs.unjournaled_update();
        let range = update.alloc_blocks(8, first).unwrap();
        let alloc_len = range.end - range.start;
        assert!((1..=8).contains(&alloc_len));

        {
            let sb = f.fs.super_block();
            assert!(sb.is_data_block_valid(range.start, alloc_len));
            let first_data = sb.first_data_block();
            let start_group = (range.start - first_data) / sb.nr_blocks_per_group();
            let end_group = (range.end - 1 - first_data) / sb.nr_blocks_per_group();
            assert_eq!(start_group, end_group);
        }

        assert_eq!(
            f.fs.block_group(0).free_blocks_count(),
            before_group_free - alloc_len as u16
        );
        assert_eq!(
            f.fs.super_block().read_state().free_blocks_count(),
            before_sb_free - alloc_len
        );

        update.free_blocks(range.start, alloc_len).unwrap();
        assert_eq!(f.fs.block_group(0).free_blocks_count(), before_group_free);
        assert_eq!(
            f.fs.super_block().read_state().free_blocks_count(),
            before_sb_free
        );
    }

    #[ktest]
    fn block_alloc_and_free_invalid_returns_err() {
        // No-space and invalid-request checks.
        let f_nospc = ExtFixtureBuilder::new(1, 128)
            .with_free_blocks(0, 0)
            .block_bitmap(BlockBitmapInit::MetadataOnly)
            .build()
            .unwrap();
        let mut update = f_nospc.fs.unjournaled_update();
        let goal = f_nospc.sb.first_data_block();
        assert_errno!(update.alloc_blocks(1, goal), Errno::ENOSPC);
        assert_errno!(update.alloc_blocks(0, goal), Errno::EINVAL);

        // Inconsistent counters/bitmap shape should surface as EIO on allocation.
        let f_corrupt = ExtFixtureBuilder::new(1, 128)
            .with_free_blocks(1, 1)
            .block_bitmap(BlockBitmapInit::Full)
            .build()
            .unwrap();
        assert_errno!(
            f_corrupt
                .fs
                .unjournaled_update()
                .alloc_blocks(1, f_corrupt.sb.first_data_block()),
            Errno::EIO
        );

        // Free-path boundary and system-zone guards.
        let f_free = ExtFixtureBuilder::new(1, 128)
            .with_free_blocks(31, 31)
            .block_bitmap(BlockBitmapInit::MetadataOnly)
            .build()
            .unwrap();
        let mut update = f_free.fs.unjournaled_update();
        assert!(update.free_blocks(10, 0).is_ok());
        assert_errno!(
            update.free_blocks(f_free.sb.first_data_block(), 1),
            Errno::EIO
        );
    }

    #[ktest]
    fn failed_inode_creation_after_allocation_sync_restores_disk_accounting() {
        clocks::init_for_ktest();
        for flavor in [MountFlavor::Ext2, MountFlavor::Ext4] {
            // Inode 33 lives on a different table page from the root, so the
            // first descriptor write must read that page before modifying it.
            let f = ExtFixtureBuilder::new(1, 256)
                .with_mount_flavor(flavor)
                .with_free_inodes(992, 992)
                .inode_bitmap(InodeBitmapInit::ReservedPlus((1..=32).collect()))
                .build()
                .unwrap();
            let bitmap_offset = Bid::new(f.descs[0].inode_bitmap_bid.into()).to_offset();
            let mut bitmap_before = [0u8; BLOCK_SIZE];
            f.disk
                .segment()
                .read_bytes(bitmap_offset, &mut bitmap_before)
                .unwrap();
            let table_bid = f.descs[0].inode_table_bid as usize + 1;
            f.disk.fail_read_block(Some(table_bid));
            let fs = Arc::downgrade(&f.fs);
            f.disk.before_failed_read(move || {
                // Reproduce another inode's fsync between allocation and the
                // failed descriptor write, persisting the temporary allocation.
                let fs = fs.upgrade().unwrap();
                assert!(fs.block_group(0).is_inode_allocated(33).unwrap());
                fs.sync_allocation_metadata().unwrap();
            });
            assert_errno!(
                f.fs.unjournaled_update().create_inode(
                    ROOT_INO,
                    NewInodeType::File,
                    FilePerm::from_bits_truncate(0o644)
                ),
                Errno::EIO
            );
            f.disk.fail_read_block(None);
            assert!(!f.fs.block_group(0).is_inode_allocated(33).unwrap());
            assert_eq!(f.fs.super_block().read_state().free_inodes_count(), 992);
            assert_eq!(f.fs.block_group(0).free_inodes_count(), 992);

            f.fs.sync_allocation_metadata().unwrap();
            let mut bitmap_after = [0u8; BLOCK_SIZE];
            f.disk
                .segment()
                .read_bytes(bitmap_offset, &mut bitmap_after)
                .unwrap();
            assert_eq!(bitmap_after, bitmap_before);
            let desc_offset = Bid::new(f.sb.group_descriptors_bid(0).into()).to_offset();
            let desc = f
                .disk
                .segment()
                .read_val::<RawBlockGroup>(desc_offset)
                .unwrap();
            let sb = f
                .disk
                .segment()
                .read_val::<RawSuperBlock>(SUPER_BLOCK_OFFSET)
                .unwrap();
            assert_eq!(desc.free_inodes_count, 992);
            assert_eq!(sb.free_inodes_count, 992);
        }
    }

    #[ktest]
    fn inode_alloc_and_free_single_group_ok() {
        // Allocate one directory inode and verify bitmap/counter transitions.
        let f = ExtFixtureBuilder::new(1, 128)
            .with_free_inodes(16, 16)
            .inode_bitmap(InodeBitmapInit::ReservedOnly)
            .build()
            .unwrap();

        let before_sb_free = f.fs.super_block().read_state().free_inodes_count();
        let group = f.fs.block_group(0);
        let before_group_free = group.free_inodes_count();
        let before_used_dirs = group.used_dirs_count();

        let ino =
            f.fs.unjournaled_update()
                .alloc_ino(ROOT_INO, InodeType::Dir)
                .unwrap();
        assert!(ino >= f.sb.first_ino() && ino <= f.sb.total_inodes());

        assert!(group.is_inode_allocated(ino).unwrap());
        assert_eq!(
            f.fs.super_block().read_state().free_inodes_count(),
            before_sb_free - 1
        );
        assert_eq!(group.free_inodes_count(), before_group_free - 1);
        assert_eq!(group.used_dirs_count(), before_used_dirs + 1);

        // Free path now takes caller-provided inode type; no inode-table read is needed.
        let raw_dir = make_raw_inode(0o040755, 1, 0);
        f.fs.write_back_inode_desc(ino, &raw_dir).unwrap();
        f.fs.unjournaled_update()
            .free_inode(ino, InodeType::Dir)
            .unwrap();
        assert_eq!(
            f.fs.super_block().read_state().free_inodes_count(),
            before_sb_free
        );
        assert_eq!(group.free_inodes_count(), before_group_free);
        assert_eq!(group.used_dirs_count(), before_used_dirs);
    }

    #[ktest]
    fn inode_alloc_and_free_invalid_returns_err() {
        // No free inode counter means ENOSPC without bitmap scan.
        let f_nospc = ExtFixtureBuilder::new(1, 128)
            .with_free_inodes(0, 0)
            .inode_bitmap(InodeBitmapInit::ReservedOnly)
            .build()
            .unwrap();
        assert_errno!(
            f_nospc
                .fs
                .unjournaled_update()
                .alloc_ino(ROOT_INO, InodeType::File),
            Errno::ENOSPC
        );
        assert_errno!(
            f_nospc
                .fs
                .unjournaled_update()
                .alloc_ino(f_nospc.sb.total_inodes() + 1, InodeType::File),
            Errno::EIO
        );

        // All inode bitmap bits set -> no allocatable inode.
        let f_full = ExtFixtureBuilder::new(1, 128)
            .with_free_inodes(8, 8)
            .inode_bitmap(InodeBitmapInit::Full)
            .build()
            .unwrap();
        assert_errno!(
            f_full
                .fs
                .unjournaled_update()
                .alloc_ino(ROOT_INO, InodeType::File),
            Errno::ENOSPC
        );

        let f_free = ExtFixtureBuilder::new(1, 128)
            .with_free_inodes(8, 8)
            .inode_bitmap(InodeBitmapInit::ReservedOnly)
            .build()
            .unwrap();
        assert_errno!(
            f_free
                .fs
                .unjournaled_update()
                .free_inode(f_free.sb.first_ino() - 1, InodeType::File),
            Errno::EIO
        );

        // Already-free inode: should return Ok and keep counters unchanged.
        let target_ino = f_free.sb.first_ino();
        let raw_file = make_raw_inode(0o100644, 1, 0);
        f_free
            .fs
            .write_back_inode_desc(target_ino, &raw_file)
            .unwrap();

        let before_sb = f_free.fs.super_block().read_state().free_inodes_count();
        let before_group = f_free.fs.block_group(0).free_inodes_count();
        f_free
            .fs
            .unjournaled_update()
            .free_inode(target_ino, InodeType::File)
            .unwrap();
        assert_eq!(
            f_free.fs.super_block().read_state().free_inodes_count(),
            before_sb
        );
        assert_eq!(f_free.fs.block_group(0).free_inodes_count(), before_group);
    }

    #[ktest]
    fn inode_cache_reuses_live_inode() {
        let (f, root) = default_fixture();

        let child = create_file(&root, "cache_file");
        let child_ino = child.ino();

        let cached = f.fs.read_inode(child_ino).unwrap();
        assert!(Arc::ptr_eq(&child, &cached));
    }
}
