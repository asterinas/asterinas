// SPDX-License-Identifier: MPL-2.0

//! Read-only EROFS filesystem instances and their inode caches.
//!
//! The mount's root dentry keeps the root inode alive.
//! The filesystem holds weak references
//! so that lookups of the same live inode share one object.
//!
//! # Compressed-read execution policy
//!
//! When some required compressed input is not ready:
//!
//! | Policy           | Demand read | Readahead                          |
//! |------------------|-------------|------------------------------------|
//! | `0` / `Auto`     | Sync        | Async                              |
//! | `1` / `ForceOn`  | Sync        | Sync up to 12 KiB, otherwise async |
//! | `2` / `ForceOff` | Async       | Async                              |
//!
//! A newly created EROFS instance uses [`SyncDecompressPolicy::Auto`] by default.
//! After mounting, select the policy for that filesystem instance by writing
//! `0` (`Auto`), `1` (`ForceOn`), or `2` (`ForceOff`) to
//! `/sys/fs/erofs/<device>/sync_decompress`.
//!
//! Sync jobs run synchronously; async jobs run in a worker.
//! If all required inputs are ready, every policy runs synchronously in the foreground.
//!
//! # Pcluster input cache strategy
//!
//! `cache_strategy` selects how block-backed pcluster input pages are retained:
//!
//! | Strategy     | Successful block-input rounds                      |
//! |--------------|----------------------------------------------------|
//! | `disabled`   | Evict inputs.                                      |
//! | `readahead`  | Retain inputs for a missing output suffix.         |
//! | `readaround` | Retain inputs until cross-round coverage is full.  |
//!
//! The strategy is evaluated after each block-input round.
//! Input read failures retain their uninitialized pages for retry.
//! Processing failures after input initialization select eviction.
//! Inline inputs follow the metadata cache
//! lifecycle instead; their pcluster objects remain in the filesystem object
//! table until unmount.
//!
//! The initial strategy is `readaround`.
//! A remount with `cache_strategy` updates
//! the existing filesystem instance; omitting it keeps the current strategy.

use core::sync::atomic::{AtomicU8, Ordering};

use aster_block::BlockDevice;
use atomic_integer_wrapper::define_atomic_version_of_integer_like_type;
use device_id::DeviceId;
use hashbrown::HashMap;
use spin::Once;

use super::{
    compressed::PclusterManager,
    inode::{ErofsInode, desc::InodeDesc},
    meta::MetadataCache,
    super_block::SuperBlock,
    systree_node::{ErofsSysfsBinding, SysErofsRootNode},
};
use crate::{
    fs::{file::InodeType, vfs::file_system::FsEventSubscriberStats},
    prelude::{Arc, Result, RwMutex, TryFromInt, Weak, errno},
};

/// The compressed-read execution policy configured for one filesystem.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, TryFromInt)]
pub(super) enum SyncDecompressPolicy {
    Auto = 0,
    ForceOn = 1,
    ForceOff = 2,
}

impl From<SyncDecompressPolicy> for u8 {
    fn from(value: SyncDecompressPolicy) -> Self {
        value as u8
    }
}

// Sysfs updates this value while readers take lock-free policy snapshots.
define_atomic_version_of_integer_like_type!(SyncDecompressPolicy, try_from = true, {
    #[derive(Debug)]
    struct AtomicSyncDecompressPolicy(AtomicU8);
});

/// The block-backed pcluster input retention policy for one filesystem.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, TryFromInt)]
pub(super) enum CacheStrategy {
    Disabled = 0,
    Readahead = 1,
    #[default]
    Readaround = 2,
}

impl From<CacheStrategy> for u8 {
    fn from(value: CacheStrategy) -> Self {
        value as u8
    }
}

// Remount updates this value while compressed readers take lock-free policy snapshots.
define_atomic_version_of_integer_like_type!(CacheStrategy, try_from = true, {
    #[derive(Debug)]
    pub(super) struct AtomicCacheStrategy(AtomicU8);
});

impl CacheStrategy {
    fn parse(value: &str) -> Result<Self> {
        match value {
            "disabled" => Ok(Self::Disabled),
            "readahead" => Ok(Self::Readahead),
            "readaround" => Ok(Self::Readaround),
            _ => Err(errno!(EINVAL, "invalid erofs cache strategy")),
        }
    }

    /// Returns the mount-option name of this strategy.
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Readahead => "readahead",
            Self::Readaround => "readaround",
        }
    }
}

/// Name of the mount option that selects the pcluster input cache strategy.
pub(super) const CACHE_STRATEGY_OPTION: &str = "cache_strategy";

/// Mount options interpreted when an EROFS filesystem instance is opened.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct ErofsMountOptions {
    cache_strategy: CacheStrategy,
}

impl ErofsMountOptions {
    pub(super) fn parse(data: Option<&str>) -> Result<Self> {
        let mut options = Self::default();
        let Some(data) = data else {
            return Ok(options);
        };

        for token in data.split(',').map(str::trim) {
            match token.split_once('=') {
                Some((CACHE_STRATEGY_OPTION, value)) => {
                    options.cache_strategy = CacheStrategy::parse(value)?;
                }
                None if token == CACHE_STRATEGY_OPTION => {
                    return Err(errno!(EINVAL, "the erofs cache strategy requires a value"));
                }
                _ => {}
            }
        }

        Ok(options)
    }

    /// Parses remount options and returns an explicitly selected cache strategy.
    ///
    /// Returns the last explicitly selected strategy, or `None` when the option is absent.
    pub(super) fn parse_remount(data: Option<&str>) -> Result<Option<CacheStrategy>> {
        let mut cache_strategy = None;
        let Some(data) = data else {
            return Ok(cache_strategy);
        };

        for token in data.split(',').map(str::trim) {
            if token.is_empty() || token == "silent" {
                continue;
            }

            match token.split_once('=') {
                Some((CACHE_STRATEGY_OPTION, value)) => {
                    cache_strategy = Some(CacheStrategy::parse(value)?);
                }
                None if token == CACHE_STRATEGY_OPTION => {
                    return Err(errno!(EINVAL, "the erofs cache strategy requires a value"));
                }
                _ => {
                    return Err(errno!(EOPNOTSUPP, "unsupported erofs remount option"));
                }
            }
        }

        Ok(cache_strategy)
    }
}

/// A read-only filesystem owning its device and validated configuration.
pub(super) struct Erofs {
    /// Backing device shared with the metadata cache backend.
    block_device: Arc<dyn BlockDevice>,
    /// Raw image pages shared by metadata and inline file data.
    metadata_cache: Arc<MetadataCache>,
    /// Compressed clusters and input pages shared across inodes on this filesystem.
    pcluster_manager: PclusterManager,
    /// On-disk parameters validated when the filesystem was opened.
    super_block: SuperBlock,
    /// VFS event subscriber count for this filesystem instance.
    fs_event_subscriber_stats: FsEventSubscriberStats,
    /// Weak filesystem reference passed to newly created inodes.
    self_ref: Weak<Self>,
    /// Live inodes indexed by NID and shared while a strong reference exists.
    inodes: RwMutex<HashMap<u64, Weak<ErofsInode>>>,
    /// Compressed-read execution policy updated through sysfs and snapshotted by readers.
    sync_decompress: AtomicSyncDecompressPolicy,
    /// One-time binding that keeps the per-device sysfs node registered until instance drop.
    sysfs_binding: Once<ErofsSysfsBinding>,
}

impl Erofs {
    /// Returns the shared raw-image cache used by metadata and inline file data.
    pub(super) fn metadata_cache(&self) -> &Arc<MetadataCache> {
        &self.metadata_cache
    }

    /// Returns the manager for compressed clusters and their input pages.
    pub(super) fn pcluster_manager(&self) -> &PclusterManager {
        &self.pcluster_manager
    }

    /// Returns the on-disk parameters validated when the filesystem was opened.
    pub(super) fn super_block(&self) -> &SuperBlock {
        &self.super_block
    }

    /// Returns the VFS event subscriber count for this filesystem instance.
    pub(super) fn fs_event_subscriber_stats(&self) -> &FsEventSubscriberStats {
        &self.fs_event_subscriber_stats
    }

    /// Opens a read-only filesystem from a block device.
    ///
    /// `data` accepts comma-separated mount options; unknown options are ignored.
    pub(super) fn open(device: Arc<dyn BlockDevice>, data: Option<&str>) -> Result<Arc<Self>> {
        let mount_options = ErofsMountOptions::parse(data)?;
        let super_block = SuperBlock::load(device.as_ref())?;
        let metadata_cache = Arc::new(MetadataCache::new(device.clone())?);
        let root_nid = u64::from(super_block.root_nid());
        let root_inode_desc = InodeDesc::load_cached(&metadata_cache, &super_block, root_nid)?;
        if root_inode_desc.inode_type() != InodeType::Dir {
            ostd::error!(
                "erofs root inode {:?} has type {:?}, expected a directory",
                root_nid,
                root_inode_desc.inode_type(),
            );
            return Err(errno!(EINVAL));
        }

        let pcluster_manager = PclusterManager::new(device.clone(), mount_options.cache_strategy)?;

        Ok(Arc::new_cyclic(|self_ref| Self {
            block_device: device,
            metadata_cache,
            pcluster_manager,
            super_block,
            fs_event_subscriber_stats: FsEventSubscriberStats::new(),
            self_ref: self_ref.clone(),
            inodes: RwMutex::new(HashMap::new()),
            sync_decompress: AtomicSyncDecompressPolicy::new(SyncDecompressPolicy::Auto),
            sysfs_binding: Once::new(),
        }))
    }

    pub(super) fn bind_sysfs(self: &Arc<Self>, root: &Arc<SysErofsRootNode>) -> Result<()> {
        let binding = root.bind(self, self.block_device.name())?;
        self.sysfs_binding.call_once(|| binding);
        Ok(())
    }

    pub(super) fn sync_decompress_policy(&self) -> SyncDecompressPolicy {
        self.sync_decompress.load(Ordering::Relaxed)
    }

    pub(super) fn set_sync_decompress_policy(&self, policy: SyncDecompressPolicy) {
        self.sync_decompress.store(policy, Ordering::Relaxed);
    }

    /// Returns the shared live inode for a node identifier.
    pub(super) fn lookup_inode(&self, nid: u64) -> Result<Arc<ErofsInode>> {
        let cached = self.inodes.read().get(&nid).and_then(Weak::upgrade);
        if let Some(inode) = cached {
            return Ok(inode);
        }

        // Perform I/O and construction outside the cache lock, then recheck before publishing.
        let inode_desc = InodeDesc::load_cached(self.metadata_cache(), self.super_block(), nid)?;
        let candidate = ErofsInode::new(
            nid,
            inode_desc,
            self.self_ref.clone(),
            self.metadata_cache().backend().clone(),
        );

        let mut inodes = self.inodes.write();
        if let Some(inode) = inodes.get(&nid).and_then(Weak::upgrade) {
            // The lock is dropped before the losing candidate is released.
            return Ok(inode);
        }
        inodes.insert(nid, Arc::downgrade(&candidate));
        Ok(candidate)
    }

    /// Returns the ID of the device backing this filesystem.
    pub(super) fn device_id(&self) -> DeviceId {
        self.block_device.id()
    }
}
