// SPDX-License-Identifier: MPL-2.0

//! Read-only EROFS filesystem instances and their inode caches.
//!
//! # Mount options
//!
//! The table lists options accepted or explicitly rejected by this reader.
//!
//! | Option                                         | Meaning                                                     | Support                              |
//! |------------------------------------------------|-------------------------------------------------------------|--------------------------------------|
//! | `cache_strategy=disabled/readahead/readaround` | Pcluster input retention policy.                            | Supported; defaults to `readaround`. |
//! | `user_xattr` / `nouser_xattr`                  | Enable or disable access to `user.*` extended attributes.   | Supported; enabled by default.       |
//! | `acl` / `noacl`                                | Enable or disable POSIX ACL permission checks.              | Unsupported.                         |
//! | `dax` / `dax=always/never`                     | Access data without the page cache on a DAX-capable device. | Unsupported.                         |
//! | `device=<path>`                                | Add a device containing external file data.                 | Unsupported.                         |
//! | `fsid=<id>`                                    | Image-ID option explicitly rejected by this reader.         | Unsupported.                         |
//! | `domain_id=<id>`                               | Trusted domain for page-cache sharing with `inode_share`.   | Unsupported.                         |
//!
//! Mount and remount requests require `MS_RDONLY`; `MS_SILENT` is also accepted.
//! The `ro` and `rw` data strings are unsupported.
//!
//! # Inode cache
//!
//! A node identifier (NID) locates an inode record in the EROFS image.
//! The mount's root dentry keeps the root inode alive.
//! The filesystem holds weak references
//! so that lookups of the same live inode share one object.
//!
//! # Compressed-read execution policy
//!
//! These rules select the thread for a new pcluster processing round.
//! Requests that join an existing round use the thread already selected for it.
//!
//! Input pages are ready when the required on-disk data is available
//! in the pcluster input cache or metadata cache.
//! Sync processes the input in the calling thread;
//! Async processes it in a worker thread.
//! When any required input is not ready, the policy selects the execution thread:
//!
//! | Policy                                   | Demand read | Readahead                          |
//! |------------------------------------------|-------------|------------------------------------|
//! | `0` / [`SyncDecompressPolicy::Auto`]     | Sync        | Async                              |
//! | `1` / [`SyncDecompressPolicy::ForceOn`]  | Sync        | Sync up to 12 KiB, otherwise Async |
//! | `2` / [`SyncDecompressPolicy::ForceOff`] | Async       | Async                              |
//!
//! The 12 KiB limit refers to the total size of the file pages requested for readahead.
//! If all required input pages are ready,
//! every policy processes the input in the calling thread.
//!
//! A newly created EROFS instance uses [`SyncDecompressPolicy::Auto`] by default.
//! After mounting, select the policy for that filesystem instance by writing
//! `0`, `1`, or `2` to
//! `/sys/fs/erofs/<device>/sync_decompress`.
//!
//! # Pcluster input cache strategy
//!
//! `cache_strategy` controls how long cached on-disk input pages are kept
//! for block-backed pclusters.
//! Retaining these pages lets later file-page requests reuse the input.
//! One pcluster can supply several file pages.
//! A processing round fills the file ranges requested from that pcluster at that time.
//!
//! After a successful round, the strategy selects whether to retain the input pages:
//!
//! | Strategy     | Select input pages for eviction when                                   |
//! |--------------|------------------------------------------------------------------------|
//! | `disabled`   | The round completes.                                                   |
//! | `readahead`  | The round reaches the end of the pcluster's file range.                |
//! | `readaround` | Ranges processed across rounds cover the pcluster's entire file range. |
//!
//! Input read failures retain their uninitialized pages for retry.
//! Processing failures after input initialization select eviction.
//! Inline inputs follow the metadata cache lifecycle instead of this retention policy.
//! Their pcluster objects remain in the filesystem object table
//! until the filesystem instance is dropped.
//!
//! A new filesystem instance uses `readaround`.
//! Remounting updates the shared instance used by all mounts of the device.
//! Omitting `cache_strategy` from a remount restores `readaround`.
//!
//! For Linux mount-option meanings and defaults:
//! Reference: <https://github.com/gregkh/linux/blob/v7.3.8/fs/erofs/super.c>

use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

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

/// A read-only filesystem owning its device and validated configuration.
pub(super) struct Erofs {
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
    /// Access to user extended attributes for this filesystem instance.
    user_xattr_enabled: AtomicBool,
    /// One-time binding that keeps the per-device sysfs node registered until instance drop.
    sysfs_binding: Once<ErofsSysfsBinding>,
}

impl Erofs {
    /// Opens a read-only filesystem from a block device.
    ///
    /// `data` accepts comma-separated mount options.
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

        let pcluster_manager = PclusterManager::new(device, mount_options.cache_strategy)?;

        Ok(Arc::new_cyclic(|self_ref| Self {
            metadata_cache,
            pcluster_manager,
            super_block,
            fs_event_subscriber_stats: FsEventSubscriberStats::new(),
            self_ref: self_ref.clone(),
            inodes: RwMutex::new(HashMap::new()),
            sync_decompress: AtomicSyncDecompressPolicy::new(SyncDecompressPolicy::Auto),
            user_xattr_enabled: AtomicBool::new(mount_options.user_xattr_enabled),
            sysfs_binding: Once::new(),
        }))
    }

    pub(super) fn bind_sysfs(self: &Arc<Self>, root: &Arc<SysErofsRootNode>) -> Result<()> {
        let binding = root.bind(self, self.metadata_cache().backend().block_device().name())?;
        self.sysfs_binding.call_once(|| binding);
        Ok(())
    }

    /// Returns the shared live inode for a node identifier (NID).
    pub(super) fn lookup_inode(&self, nid: u64) -> Result<Arc<ErofsInode>> {
        let cached = self.inodes.read().get(&nid).and_then(Weak::upgrade);
        if let Some(inode) = cached {
            return Ok(inode);
        }

        // Loading the inode may block on I/O, so do it without holding the cache lock.
        let inode_desc = InodeDesc::load_cached(self.metadata_cache(), self.super_block(), nid)?;
        let candidate = ErofsInode::new(
            nid,
            inode_desc,
            self.self_ref.clone(),
            self.metadata_cache().backend().clone(),
        );

        let mut inodes = self.inodes.write();
        // Another thread may have cached this inode while it was being loaded.
        if let Some(inode) = inodes.get(&nid).and_then(Weak::upgrade) {
            // The lock is dropped before the losing candidate is released.
            return Ok(inode);
        }
        inodes.insert(nid, Arc::downgrade(&candidate));
        Ok(candidate)
    }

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

    pub(super) fn sync_decompress_policy(&self) -> SyncDecompressPolicy {
        self.sync_decompress.load(Ordering::Relaxed)
    }

    pub(super) fn set_sync_decompress_policy(&self, policy: SyncDecompressPolicy) {
        self.sync_decompress.store(policy, Ordering::Relaxed);
    }

    pub(super) fn user_xattr_enabled(&self) -> bool {
        self.user_xattr_enabled.load(Ordering::Relaxed)
    }

    pub(super) fn set_user_xattr_enabled(&self, enabled: bool) {
        self.user_xattr_enabled.store(enabled, Ordering::Relaxed);
    }

    /// Returns the ID of the device backing this filesystem.
    pub(super) fn device_id(&self) -> DeviceId {
        self.metadata_cache().backend().block_device().id()
    }
}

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
    /// Returns the mount-option name of this strategy.
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Readahead => "readahead",
            Self::Readaround => "readaround",
        }
    }

    fn parse(value: &str) -> Result<Self> {
        match value {
            "disabled" => Ok(Self::Disabled),
            "readahead" => Ok(Self::Readahead),
            "readaround" => Ok(Self::Readaround),
            _ => Err(errno!(EINVAL, "invalid erofs cache strategy")),
        }
    }
}

/// Name of the mount option that selects the pcluster input cache strategy.
pub(super) const CACHE_STRATEGY_OPTION: &str = "cache_strategy";

/// Mount options for an EROFS filesystem instance.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ErofsMountOptions {
    cache_strategy: CacheStrategy,
    user_xattr_enabled: bool,
}

impl ErofsMountOptions {
    /// Parses mount options, using defaults for omitted options.
    pub(super) fn parse(data: Option<&str>) -> Result<Self> {
        let mut options = Self::default();
        let Some(data) = data else {
            return Ok(options);
        };

        for token in data.split(',').map(str::trim) {
            if token.is_empty() {
                continue;
            }

            let (name, value) = token
                .split_once('=')
                .map_or((token, None), |(name, value)| (name, Some(value)));
            match (name, value) {
                (CACHE_STRATEGY_OPTION, Some(value)) => {
                    options.cache_strategy = CacheStrategy::parse(value)?;
                }
                ("user_xattr", None) => options.user_xattr_enabled = true,
                ("nouser_xattr", None) => options.user_xattr_enabled = false,
                ("acl" | "noacl" | "dax" | "device" | "fsid" | "domain_id", _) => {
                    return Err(errno!(EOPNOTSUPP, "unsupported erofs mount option"));
                }
                _ => {
                    return Err(errno!(EINVAL));
                }
            }
        }

        Ok(options)
    }

    pub(super) fn cache_strategy(&self) -> CacheStrategy {
        self.cache_strategy
    }

    pub(super) fn user_xattr_enabled(&self) -> bool {
        self.user_xattr_enabled
    }
}

impl Default for ErofsMountOptions {
    fn default() -> Self {
        Self {
            cache_strategy: CacheStrategy::default(),
            user_xattr_enabled: true,
        }
    }
}
