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
//! Registration replaces a dead entry for the same NID and periodically sweeps other dead entries.
//!
//! # Compressed-read execution policy
//!
//! These rules select the thread for a new pcluster processing round.
//! Requests that join an existing round use the thread already selected for it.
//!
//! Input pages are ready when the required on-disk data is available
//! in the pcluster input cache or metadata cache.
//! Ready inputs are processed in the calling thread.
//! Demand reads also process pending inputs in the calling thread;
//! readahead uses a worker thread for pending inputs.
//!
//! # Pcluster input cache strategy
//!
//! `cache_strategy` controls how long cached on-disk input pages are kept
//! for block-backed pclusters.
//! Retaining these pages lets later file-page requests reuse the input.
//! One pcluster can supply several file pages.
//! A processing round fills the file ranges requested from that pcluster at that time.
//!
//! The request starting a round fixes its input eviction decision using its own
//! intersection with the complete pcluster output range. Later requests may add
//! output fragments without changing that decision.
//!
//! | Strategy     | Select input pages for eviction when                         |
//! |--------------|--------------------------------------------------------------|
//! | `disabled`   | Every round finishes.                                        |
//! | `readahead`  | The responsible request reaches the end of the extent.       |
//! | `readaround` | The responsible request covers the complete extent.          |
//!
//! All strategies read through the input cache first. Successful processing,
//! input read failures, and decoding failures use the same saved decision.
//! Eviction skips input pages that remain uninitialized.
//! Inline inputs follow the metadata cache lifecycle instead of this retention policy.
//! After output completion, a round selecting input eviction also attempts to
//! remove its block-backed pcluster if no other request or batch holds it.
//! Pclusters retained in the shared table can be reused by later rounds.
//! Inline pclusters belong to their batches and never enter the shared table.
//!
//! A new filesystem instance defaults to `readaround` and `user_xattr`.
//! Remounting replaces both options together for all mounts of the device.
//! The updated strategy applies to rounds started after the change.
//! Omitted options revert to their defaults on remount.
//!
//! For Linux mount-option meanings and defaults:
//! Reference: <https://elixir.bootlin.com/linux/v7.3.8/source/fs/erofs/super.c>

use core::sync::atomic::{AtomicU8, AtomicU64, Ordering};

use aster_block::{BlockDevice, BlockDeviceExt};
use atomic_integer_wrapper::define_atomic_version_of_integer_like_type;
use device_id::DeviceId;
use hashbrown::HashMap;
use int_to_c_enum::{TryFromInt, TryFromIntError};

use super::{
    compressed::PclusterManager,
    device::ImageDevice,
    inode::{ErofsInode, desc::InodeDesc},
    meta::MetadataCache,
    super_block::SuperBlock,
};
use crate::{
    fs::{file::InodeType, vfs::file_system::FsEventSubscriberStats},
    prelude::{Arc, Result, RwMutex, Weak, errno},
};

/// Name of the mount option that selects the pcluster input cache strategy.
pub(super) const CACHE_STRATEGY_OPTION: &str = "cache_strategy";

/// A read-only filesystem owning its device and validated configuration.
pub(super) struct Erofs {
    /// Raw image pages shared by metadata and inline file data.
    metadata_cache: Arc<MetadataCache>,
    /// Compressed clusters and input pages shared across inodes on this filesystem.
    pcluster_manager: Arc<PclusterManager>,
    /// Image device shared by the caches and borrowed for flat file reads.
    device: Arc<ImageDevice>,
    /// On-disk parameters validated when the filesystem was opened.
    super_block: SuperBlock,
    /// VFS event subscriber count for this filesystem instance.
    fs_event_subscriber_stats: FsEventSubscriberStats,
    /// Weak filesystem reference passed to newly created inodes.
    self_ref: Weak<Self>,
    /// Live inodes shared by NID.
    inode_cache: InodeCache,
    /// Options shared by all mounts of this instance and replaced together on remount.
    mount_options: AtomicErofsMountOptions,
}

/// Live inode reuse with periodic cleanup of dead entries.
struct InodeCache {
    /// Inodes indexed by NID and shared while a strong reference exists.
    entries: RwMutex<HashMap<u64, Weak<ErofsInode>>>,
    /// Registration misses accumulated across cache sweeps.
    misses_since_sweep: AtomicU64,
}

impl Erofs {
    /// Opens a read-only filesystem from a block device.
    ///
    /// `data` accepts comma-separated mount options.
    pub(super) fn open(device: Arc<BlockDevice>, data: Option<&str>) -> Result<Arc<Self>> {
        let mount_options = ErofsMountOptions::parse(data)?;
        let image_device = Arc::new(ImageDevice::new(device.clone())?);
        let super_block = SuperBlock::load(device.block_payload())?;
        let metadata_cache = Arc::new(MetadataCache::new(image_device.clone())?);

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

        let block_cache = image_device.new_page_cache()?;

        Ok(Arc::new_cyclic(|self_ref| Self {
            metadata_cache,
            pcluster_manager: Arc::new(PclusterManager::new(
                self_ref.clone(),
                block_cache,
                image_device.clone(),
            )),
            device: image_device,
            super_block,
            fs_event_subscriber_stats: FsEventSubscriberStats::new(),
            self_ref: self_ref.clone(),
            inode_cache: InodeCache {
                entries: RwMutex::new(HashMap::new()),
                misses_since_sweep: AtomicU64::new(0),
            },
            mount_options: AtomicErofsMountOptions::new(mount_options),
        }))
    }

    /// Returns the shared live inode for a node identifier (NID).
    pub(super) fn lookup_inode(&self, nid: u64) -> Result<Arc<ErofsInode>> {
        let inode_cache = &self.inode_cache;
        let cached = inode_cache.entries.read().get(&nid).and_then(Weak::upgrade);
        if let Some(inode) = cached {
            return Ok(inode);
        }

        // Loading the inode may block on I/O, so do it without holding the cache lock.
        let cache = self.metadata_cache();
        let inode_desc = InodeDesc::load_cached(cache, self.super_block(), nid)?;
        let candidate = ErofsInode::new(
            nid,
            inode_desc,
            self.self_ref.clone(),
            cache,
            self.device.fs_error_record().clone(),
        )?;

        let mut inodes = inode_cache.entries.write();
        // Another thread may have cached this inode while it was being loaded.
        if let Some(inode) = inodes.get(&nid).and_then(Weak::upgrade) {
            return Ok(inode);
        }

        /// Number of registration misses between sweeps of dead inode entries.
        const SWEEP_INTERVAL: u64 = 1024;
        let misses = inode_cache
            .misses_since_sweep
            .fetch_add(1, Ordering::Relaxed)
            + 1;
        if misses.is_multiple_of(SWEEP_INTERVAL) {
            inodes.retain(|_, inode| inode.strong_count() > 0);
        }

        inodes.insert(nid, Arc::downgrade(&candidate));
        Ok(candidate)
    }

    /// Returns the image device for direct reads into file pages.
    pub(super) fn device(&self) -> &ImageDevice {
        &self.device
    }

    /// Returns the shared raw-image cache used by metadata and inline file data.
    pub(super) fn metadata_cache(&self) -> &Arc<MetadataCache> {
        &self.metadata_cache
    }

    /// Returns the manager for compressed clusters and their input pages.
    pub(super) fn pcluster_manager(&self) -> &Arc<PclusterManager> {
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

    /// Returns a consistent snapshot of the active mount options.
    pub(super) fn mount_options(&self) -> ErofsMountOptions {
        // The complete configuration is one atomic value and publishes no other data.
        self.mount_options.load(Ordering::Relaxed)
    }

    /// Replaces the mount options for all mounts of this instance.
    pub(super) fn set_mount_options(&self, options: ErofsMountOptions) {
        self.mount_options.store(options, Ordering::Relaxed);
    }

    pub(super) fn user_xattr_enabled(&self) -> bool {
        self.mount_options().user_xattr_enabled()
    }

    /// Returns the ID of the device backing this filesystem.
    pub(super) fn device_id(&self) -> DeviceId {
        self.device.id()
    }
}

/// The block-backed pcluster input retention policy for one filesystem.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, TryFromInt)]
pub(super) enum CacheStrategy {
    Disabled = 0,
    Readahead = 1,
    #[default]
    Readaround = 2,
}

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

/// Mount options for an EROFS filesystem instance.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ErofsMountOptions {
    /// Policy for retaining block-backed pcluster input pages.
    cache_strategy: CacheStrategy,
    /// Whether access to `user.*` extended attributes is enabled.
    user_xattr_enabled: bool,
}

impl ErofsMountOptions {
    /// The bit that enables access to `user.*` extended attributes.
    const USER_XATTR_BIT: u8 = 1 << 4;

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

impl From<ErofsMountOptions> for u8 {
    fn from(options: ErofsMountOptions) -> Self {
        let mut bits = options.cache_strategy as u8;
        if options.user_xattr_enabled {
            bits |= ErofsMountOptions::USER_XATTR_BIT;
        }
        bits
    }
}

impl TryFrom<u8> for ErofsMountOptions {
    type Error = TryFromIntError;

    fn try_from(bits: u8) -> Result<Self, Self::Error> {
        Ok(Self {
            cache_strategy: CacheStrategy::try_from(bits & !Self::USER_XATTR_BIT)?,
            user_xattr_enabled: bits & Self::USER_XATTR_BIT != 0,
        })
    }
}

define_atomic_version_of_integer_like_type!(ErofsMountOptions, try_from = true, {
    /// The mount options encoded and atomically replaced as one value.
    struct AtomicErofsMountOptions(AtomicU8);
});
