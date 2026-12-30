// SPDX-License-Identifier: MPL-2.0

#![expect(dead_code)]
#![expect(unused_variables)]

use core::{
    num::NonZeroUsize,
    ops::Range,
    sync::atomic::{AtomicU64, Ordering},
};

use aster_block::{
    BlockDevice,
    bio::{BioCompleteFn, BioSegment},
    id::BlockId,
};
use device_id::DeviceId;
use hashbrown::HashMap;
use io_util::batch::IoBatch;
use lru::LruCache;
pub(super) use ostd::mm::VmIo;

use super::{
    bitmap::ExfatBitmap,
    fat::{ClusterID, ExfatChain, FAT_ENTRY_SIZE, FatChainFlags, FatValue},
    inode::ExfatInode,
    super_block::{ExfatBootSector, ExfatSuperBlock},
    upcase_table::ExfatUpcaseTable,
};
use crate::{
    fs::{
        exfat::{constants::*, inode::Ino},
        file::SyncMode,
        vfs::{
            file_system::{FileSystem, FsEventSubscriberStats, SuperBlock},
            inode::Inode,
            registry::{FsCache, FsCreationCtx, FsProperties, FsType},
        },
    },
    prelude::*,
    vm::page_cache::{BlockAsPageCacheBackend, ErrorRecord, PageCache},
};

#[derive(Debug)]
pub(crate) struct ExfatFs {
    block_device: Arc<dyn BlockDevice>,
    super_block: ExfatSuperBlock,

    bitmap: Arc<Mutex<ExfatBitmap>>,

    upcase_table: Arc<SpinLock<ExfatUpcaseTable>>,

    mount_option: ExfatMountOptions,
    //Used for inode allocation.
    highest_inode_number: AtomicU64,

    //inodes are indexed by their hash_value.
    inodes: RwMutex<HashMap<usize, Arc<ExfatInode>>>,

    //Cache for fat table
    fat_cache: RwLock<LruCache<ClusterID, ClusterID>>,
    meta_cache: PageCache,
    /// Writeback errors shared by the metadata cache and all inode caches.
    fs_error_record: Arc<ErrorRecord>,

    //A global lock, We need to hold the mutex before accessing bitmap or inode, otherwise there will be deadlocks.
    mutex: Mutex<()>,

    fs_event_subscriber_stats: FsEventSubscriberStats,
}

const FAT_LRU_CACHE_SIZE: usize = 1024;

pub(super) const EXFAT_ROOT_INO: Ino = 1;

impl ExfatFs {
    pub(crate) fn open(
        block_device: Arc<dyn BlockDevice>,
        mount_option: ExfatMountOptions,
    ) -> Result<Arc<Self>> {
        // Load the super_block
        let super_block = Self::read_super_block(block_device.as_ref())?;
        let fs_size = super_block.num_clusters as usize * super_block.cluster_size as usize;
        let fs_error_record = Arc::new(ErrorRecord::default());
        let exfat_fs = Arc::new_cyclic(|weak_self| ExfatFs {
            block_device,
            super_block,
            bitmap: Arc::new(Mutex::new(ExfatBitmap::default())),
            upcase_table: Arc::new(SpinLock::new(ExfatUpcaseTable::empty())),
            mount_option,
            highest_inode_number: AtomicU64::new(EXFAT_ROOT_INO + 1),
            inodes: RwMutex::new(HashMap::new()),
            fat_cache: RwLock::new(LruCache::<ClusterID, ClusterID>::new(
                NonZeroUsize::new(FAT_LRU_CACHE_SIZE).unwrap(),
            )),
            meta_cache: PageCache::new_with_backend(fs_size, weak_self.clone() as _).unwrap(),
            fs_error_record,
            mutex: Mutex::new(()),
            fs_event_subscriber_stats: FsEventSubscriberStats::new(),
        });

        // TODO: if the main superblock is corrupted, should we load the backup?

        // Verify boot region
        Self::verify_boot_region(exfat_fs.block_device())?;

        let weak_fs = Arc::downgrade(&exfat_fs);

        let root_chain = ExfatChain::new(
            weak_fs.clone(),
            super_block.root_dir,
            None,
            FatChainFlags::ALLOC_POSSIBLE,
        )?;

        let root = ExfatInode::build_root_inode(weak_fs.clone(), root_chain.clone())?;

        let upcase_table = root.read_upcase_table()?;
        *exfat_fs.upcase_table.lock() = upcase_table;

        let bitmap = root.read_bitmap()?;
        *exfat_fs.bitmap.lock() = bitmap;

        // TODO: Handle UTF-8

        // TODO: Init NLS Table

        exfat_fs.inodes.write().insert(root.hash_index(), root);

        Ok(exfat_fs)
    }

    pub(super) fn alloc_inode_number(&self) -> Ino {
        self.highest_inode_number.fetch_add(1, Ordering::Relaxed)
    }

    pub(super) fn find_opened_inode(&self, hash: usize) -> Option<Arc<ExfatInode>> {
        self.inodes.read().get(&hash).cloned()
    }

    pub(super) fn remove_inode(&self, hash: usize) {
        let _ = self.inodes.write().remove(&hash);
    }

    pub(super) fn evict_inode(&self, hash: usize) -> Result<()> {
        if let Some(inode) = self.inodes.read().get(&hash).cloned() {
            if inode.is_deleted() {
                inode.reclaim_space()?;
            } else {
                inode.sync(SyncMode::Full)?;
            }
        }
        self.inodes.write().remove(&hash);
        Ok(())
    }

    pub(super) fn insert_inode(&self, inode: Arc<ExfatInode>) -> Option<Arc<ExfatInode>> {
        self.inodes.write().insert(inode.hash_index(), inode)
    }

    pub(super) fn sync_meta_at(&self, range: Range<usize>) -> Result<()> {
        self.meta_cache.flush_range(range)?;
        Ok(())
    }

    pub(super) fn write_meta_at(&self, offset: usize, buf: &[u8]) -> Result<()> {
        self.meta_cache.write_bytes(offset, buf)?;
        Ok(())
    }

    pub(super) fn read_meta_at(&self, offset: usize, buf: &mut [u8]) -> Result<()> {
        self.meta_cache.read_bytes(offset, buf)?;
        Ok(())
    }

    pub(super) fn read_next_fat(&self, cluster: ClusterID) -> Result<FatValue> {
        {
            let mut cache_inner = self.fat_cache.write();

            let cache = cache_inner.get(&cluster);
            if let Some(&value) = cache {
                return Ok(FatValue::from(value));
            }
        }

        let sb: ExfatSuperBlock = self.super_block();
        let sector_size = sb.sector_size;

        if !self.is_valid_cluster(cluster) {
            return Err(errno!(EIO, "invalid access to FAT"));
        }

        let position =
            sb.fat1_start_sector * sector_size as u64 + (cluster as u64) * FAT_ENTRY_SIZE as u64;
        let mut buf: [u8; FAT_ENTRY_SIZE] = [0; FAT_ENTRY_SIZE];
        self.read_meta_at(position as usize, &mut buf)?;

        let value = u32::from_le_bytes(buf);
        self.fat_cache.write().put(cluster, value);

        Ok(FatValue::from(value))
    }

    pub(super) fn write_next_fat(
        &self,
        cluster: ClusterID,
        value: FatValue,
        sync: bool,
    ) -> Result<()> {
        let sb: ExfatSuperBlock = self.super_block();
        let sector_size = sb.sector_size;
        let raw_value: u32 = value.into();

        // We expect the fat table to change less frequently, so we write its content to disk immediately instead of absorbing it.
        let position =
            sb.fat1_start_sector * sector_size as u64 + (cluster as u64) * FAT_ENTRY_SIZE as u64;

        self.write_meta_at(position as usize, &raw_value.to_le_bytes())?;
        if sync {
            self.sync_meta_at(position as usize..position as usize + FAT_ENTRY_SIZE)?;
        }

        if sb.fat1_start_sector != sb.fat2_start_sector {
            let mirror_position = sb.fat2_start_sector * sector_size as u64
                + (cluster as u64) * FAT_ENTRY_SIZE as u64;
            self.write_meta_at(mirror_position as usize, &raw_value.to_le_bytes())?;
            if sync {
                self.sync_meta_at(
                    mirror_position as usize..mirror_position as usize + FAT_ENTRY_SIZE,
                )?;
            }
        }

        self.fat_cache.write().put(cluster, raw_value);

        Ok(())
    }

    fn verify_boot_region(block_device: &dyn BlockDevice) -> Result<()> {
        // TODO: Check boot signature and boot checksum.
        Ok(())
    }

    fn read_super_block(block_device: &dyn BlockDevice) -> Result<ExfatSuperBlock> {
        let boot_sector = block_device.read_val::<ExfatBootSector>(0)?;
        /* Check the validity of BOOT */
        if boot_sector.signature != BOOT_SIGNATURE {
            return Err(errno!(EINVAL, "invalid boot record signature"));
        }

        if !boot_sector.fs_name.eq(STR_EXFAT.as_bytes()) {
            return Err(errno!(EINVAL, "invalid fs name"));
        }

        /*
         * must_be_zero field must be filled with zero to prevent mounting
         * from FAT volume.
         */
        if boot_sector.must_be_zero.iter().any(|&x| x != 0) {
            return Err(errno!(
                EINVAL,
                "must_be_zero field must be filled with zero"
            ));
        }

        if boot_sector.num_fats != 1 && boot_sector.num_fats != 2 {
            return Err(errno!(EINVAL, "bogus number of FAT structure"));
        }

        // sect_size_bits could be at least 9 and at most 12.
        if boot_sector.sector_size_bits < EXFAT_MIN_SECT_SIZE_BITS
            || boot_sector.sector_size_bits > EXFAT_MAX_SECT_SIZE_BITS
        {
            return Err(errno!(EINVAL, "bogus sector size bits"));
        }

        if u32::from(boot_sector.sector_per_cluster_bits) + u32::from(boot_sector.sector_size_bits)
            > 25
        {
            return Err(errno!(EINVAL, "bogus sector size bits per cluster"));
        }

        let super_block = ExfatSuperBlock::try_from(boot_sector)?;

        /* Check consistencies */
        if ((super_block.num_fat_sectors as u64) << boot_sector.sector_size_bits)
            < (super_block.num_clusters as u64) * 4
        {
            return Err(errno!(EINVAL, "bogus fat length"));
        }

        if super_block.data_start_sector
            < super_block.fat1_start_sector
                + (super_block.num_fat_sectors as u64 * boot_sector.num_fats as u64)
        {
            return Err(errno!(EINVAL, "bogus data start vector"));
        }

        if (super_block.vol_flags & VOLUME_DIRTY as u32) != 0 {
            warn!("Volume was not properly unmounted. Some data may be corrupt. Please run fsck.")
        }

        if (super_block.vol_flags & MEDIA_FAILURE as u32) != 0 {
            warn!("Medium has reported failures. Some data may be lost.")
        }

        Self::calibrate_blocksize(&super_block, 1 << boot_sector.sector_size_bits)?;

        Ok(super_block)
    }

    fn calibrate_blocksize(super_block: &ExfatSuperBlock, logical_sec: u32) -> Result<()> {
        // TODO: logical_sect should be larger than block_size.
        Ok(())
    }

    pub(super) fn block_device(&self) -> &dyn BlockDevice {
        self.block_device.as_ref()
    }

    pub(super) fn fs_error_record(&self) -> &Arc<ErrorRecord> {
        &self.fs_error_record
    }

    pub(super) fn container_device_id(&self) -> DeviceId {
        self.block_device.id()
    }

    pub(super) fn super_block(&self) -> ExfatSuperBlock {
        self.super_block
    }

    pub(super) fn bitmap(&self) -> Arc<Mutex<ExfatBitmap>> {
        self.bitmap.clone()
    }

    pub(super) fn upcase_table(&self) -> Arc<SpinLock<ExfatUpcaseTable>> {
        self.upcase_table.clone()
    }

    pub(super) fn root_inode(&self) -> Arc<ExfatInode> {
        self.inodes.read().get(&ROOT_INODE_HASH).unwrap().clone()
    }

    pub(super) fn sector_size(&self) -> usize {
        self.super_block.sector_size as usize
    }

    pub(super) fn fs_size(&self) -> usize {
        self.super_block.cluster_size as usize * self.super_block.num_clusters as usize
    }

    pub(super) fn lock(&self) -> MutexGuard<'_, ()> {
        self.mutex.lock()
    }

    pub(super) fn cluster_size(&self) -> usize {
        self.super_block.cluster_size as usize
    }

    pub(super) fn num_free_clusters(&self) -> u32 {
        self.bitmap.lock().num_free_clusters()
    }

    pub(super) fn cluster_to_off(&self, cluster: u32) -> usize {
        (((((cluster - EXFAT_RESERVED_CLUSTERS) as u64) << self.super_block.sect_per_cluster_bits)
            + self.super_block.data_start_sector)
            * self.super_block.sector_size as u64) as usize
    }

    pub(super) fn is_valid_cluster(&self, cluster: u32) -> bool {
        cluster >= EXFAT_RESERVED_CLUSTERS && cluster <= self.super_block.num_clusters
    }

    pub(super) fn is_cluster_range_valid(&self, clusters: Range<ClusterID>) -> bool {
        clusters.start >= EXFAT_RESERVED_CLUSTERS && clusters.end <= self.super_block.num_clusters
    }

    pub(super) fn set_volume_dirty(&mut self) {
        todo!();
    }

    pub(crate) fn mount_option(&self) -> ExfatMountOptions {
        self.mount_option.clone()
    }
}

impl BlockAsPageCacheBackend for ExfatFs {
    fn fs_error_record(&self) -> &Arc<ErrorRecord> {
        self.fs_error_record()
    }

    fn submit_read_bio(
        &self,
        idx: usize,
        bio_segment: BioSegment,
        complete_fn: BioCompleteFn,
        io_batch: &mut IoBatch,
    ) -> Result<()> {
        if self.fs_size() < idx * PAGE_SIZE {
            return Err(errno!(EINVAL, "invalid read size"));
        }
        self.block_device.read_blocks_async(
            BlockId::new(idx as u64),
            vec![bio_segment],
            Some(complete_fn),
            io_batch,
        )?;
        Ok(())
    }

    fn submit_write_bio(
        &self,
        idx: usize,
        bio_segment: BioSegment,
        complete_fn: BioCompleteFn,
        io_batch: &mut IoBatch,
    ) -> Result<()> {
        if self.fs_size() < idx * PAGE_SIZE {
            return Err(errno!(EINVAL, "invalid write size"));
        }
        self.block_device.write_blocks_async(
            BlockId::new(idx as u64),
            vec![bio_segment],
            Some(complete_fn),
            io_batch,
        )?;
        Ok(())
    }
}

impl FileSystem for ExfatFs {
    fn name(&self) -> &'static str {
        "exfat"
    }

    fn sync(&self) -> Result<()> {
        for inode in self.inodes.read().values() {
            inode.sync(SyncMode::Full)?;
        }
        self.meta_cache.flush_range(0..self.fs_size())?;
        Ok(())
    }

    fn root_inode(&self) -> Arc<dyn Inode> {
        self.root_inode()
    }

    fn sb(&self) -> SuperBlock {
        SuperBlock::new(
            BOOT_SIGNATURE as u64,
            self.sector_size(),
            MAX_NAME_LENGTH,
            self.block_device.id(),
        )
    }

    fn max_name_len(&self) -> usize {
        MAX_NAME_LENGTH
    }

    fn fs_event_subscriber_stats(&self) -> &FsEventSubscriberStats {
        &self.fs_event_subscriber_stats
    }
}

#[derive(Clone, Debug, Default)]
// Error handling
pub(crate) enum ExfatErrorMode {
    #[default]
    Continue,
    Panic,
    ReadOnly,
}

#[derive(Clone, Debug, Default)]
//Mount options
pub(crate) struct ExfatMountOptions {
    pub(super) fs_uid: usize,
    pub(super) fs_gid: usize,
    pub(super) fs_fmask: u16,
    pub(super) fs_dmask: u16,
    pub(super) allow_utime: u16,
    pub(super) iocharset: String,
    pub(super) errors: ExfatErrorMode,
    pub(super) utf8: bool,
    pub(super) sys_tz: bool,
    pub(super) discard: bool,
    pub(super) keep_last_dots: bool,
    pub(super) time_offset: i32,
    pub(super) zero_size_dir: bool,
}

pub(super) struct ExfatType {
    cache: FsCache<DeviceId>,
}

pub(super) static EXFAT_TYPE: ExfatType = ExfatType {
    cache: FsCache::new(),
};

impl FsType for ExfatType {
    type Key = DeviceId;

    fn name(&self) -> &'static str {
        "exfat"
    }

    fn properties(&self) -> FsProperties {
        FsProperties::NEED_DISK
    }

    fn create(&self, fs_creation_ctx: &mut FsCreationCtx) -> Result<Arc<dyn FileSystem>> {
        let disk = fs_creation_ctx.resolve_block_device()?.clone();
        Ok(ExfatFs::open(disk, ExfatMountOptions::default())?)
    }

    fn obtain_key_and_cache(
        &self,
        fs_creation_ctx: &mut FsCreationCtx,
    ) -> Option<(DeviceId, &FsCache<DeviceId>)> {
        let key = fs_creation_ctx
            .resolve_block_device()
            .ok()
            .map(|disk| disk.id())?;

        Some((key, &self.cache))
    }

    fn sysnode(&self) -> Option<Arc<dyn aster_systree::SysNode>> {
        None
    }
}

#[cfg(ktest)]
mod test {
    use core::fmt;

    use aster_block::{
        BLOCK_SIZE, BlockDeviceMeta, SECTOR_SIZE,
        bio::{BioEnqueueError, BioStatus, SubmittedBio},
    };
    use device_id::{MajorId, MinorId};
    use ostd::{
        mm::{FrameAllocOptions, HasSize, Segment, io::util::HasVmReaderWriter},
        prelude::ktest,
    };

    use super::*;

    /// A read-only in-memory block device that only serves the boot sector.
    struct BootSectorDisk {
        segment: Segment<()>,
    }

    impl BootSectorDisk {
        fn new(boot_sector: &ExfatBootSector) -> Self {
            let segment = FrameAllocOptions::new()
                .zeroed(true)
                .alloc_segment(BLOCK_SIZE.div_ceil(PAGE_SIZE))
                .unwrap();
            segment.write_val(0, boot_sector).unwrap();
            Self { segment }
        }
    }

    impl Debug for BootSectorDisk {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("BootSectorDisk").finish()
        }
    }

    impl BlockDevice for BootSectorDisk {
        fn enqueue(&self, bio: SubmittedBio) -> core::result::Result<(), BioEnqueueError> {
            let mut cur_device_ofs = bio.sid_range().start.to_raw() as usize * SECTOR_SIZE;
            for seg in bio.segments() {
                let io_size = seg
                    .dma_slice()
                    .writer()
                    .unwrap()
                    .write(self.segment.reader().skip(cur_device_ofs));
                cur_device_ofs += io_size;
            }
            bio.complete(BioStatus::Complete);
            Ok(())
        }

        fn metadata(&self) -> BlockDeviceMeta {
            BlockDeviceMeta {
                max_nr_segments_per_bio: usize::MAX,
                nr_sectors: self.segment.size() / SECTOR_SIZE,
            }
        }

        fn name(&self) -> &str {
            "exfat-boot-sector-disk"
        }

        fn id(&self) -> DeviceId {
            DeviceId::new(MajorId::new(1), MinorId::new(0))
        }
    }

    fn valid_boot_sector() -> ExfatBootSector {
        let mut boot_sector = ExfatBootSector::new_zeroed();
        boot_sector.fs_name.copy_from_slice(STR_EXFAT.as_bytes());
        boot_sector.fat_offset = 32;
        boot_sector.fat_length = 8;
        boot_sector.cluster_offset = 64;
        boot_sector.cluster_count = 100;
        boot_sector.root_cluster = 4;
        boot_sector.sector_size_bits = EXFAT_MIN_SECT_SIZE_BITS;
        boot_sector.sector_per_cluster_bits = 0;
        boot_sector.num_fats = 1;
        boot_sector.signature = BOOT_SIGNATURE;
        boot_sector
    }

    #[ktest]
    fn sector_per_cluster_bits_overflow_is_rejected() {
        // `sector_per_cluster_bits` is unvalidated, so the sum may exceed `u8::MAX`.
        let mut boot_sector = valid_boot_sector();
        boot_sector.sector_per_cluster_bits = u8::MAX;

        let disk = BootSectorDisk::new(&boot_sector);
        let err = ExfatFs::read_super_block(&disk).unwrap_err();
        assert_eq!(err.error(), Errno::EINVAL);
    }

    #[ktest]
    fn sector_per_cluster_bits_limit_is_enforced() {
        let mut boot_sector = valid_boot_sector();
        boot_sector.sector_per_cluster_bits = 25 - EXFAT_MIN_SECT_SIZE_BITS;
        let disk = BootSectorDisk::new(&boot_sector);
        assert!(ExfatFs::read_super_block(&disk).is_ok());

        boot_sector.sector_per_cluster_bits += 1;
        let disk = BootSectorDisk::new(&boot_sector);
        let err = ExfatFs::read_super_block(&disk).unwrap_err();
        assert_eq!(err.error(), Errno::EINVAL);
    }
}
