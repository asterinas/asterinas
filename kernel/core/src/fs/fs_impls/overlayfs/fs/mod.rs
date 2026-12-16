// SPDX-License-Identifier: MPL-2.0

//! The overlay filesystem object and its VFS-facing superblock surface.
//!
//! [`OverlayFs`] is the overlay filesystem object. Its [`FileSystem`]
//! impl forwards the superblock surface to the underlying real filesystem.
//!
//! The `overlay` registration and the mount requests answered under it live in
//! [`fs_type`].

#![short_vis_path::add(overlayfs)]

mod fs_type;
pub(super) mod mount;

pub(in crate::fs::fs_impls) fn init() {
    crate::fs::vfs::registry::register(&fs_type::OverlayFsType).unwrap();
}

use self::mount::{FsyncMode, inuse::UpperWorkdirInuse, policy::MountPolicy};
use crate::{
    fs::{
        fs_impls::overlayfs::{
            fs::fs_type::OVERLAY_FS_NAME,
            inode::{IdentityPolicy, InodeCache, WhiteoutCache},
            layer::{Layer, LayerStack},
            real::{RealObject, RealObjectStack},
        },
        vfs::{
            file_system::{FileSystem, FsEventSubscriberStats, FsFlags, SuperBlock},
            inode::Inode,
        },
    },
    prelude::*,
    vm::page_cache::{ErrorObserver, ErrorRecord},
};

/// Holds one mount's overlay state: what construction settled and what every VFS entry reads.
pub(super) struct OverlayFs {
    layer_stack: LayerStack,
    policy: MountPolicy,
    identity: IdentityPolicy,
    upper_workdir_inuse: Option<UpperWorkdirInuse>,
    /// The immutable upper error token sampled at mount time for volatile mounts.
    volatile_error_token: Option<ErrorObserver>,
    whiteout_cache: WhiteoutCache,
    inodes: InodeCache,
    /// Serializes the moves that cross parents or compose or rewrite redirect records.
    rename_lock: Mutex<()>,
    fs_event_stats: FsEventSubscriberStats,
    self_weak: Weak<OverlayFs>,
}

impl OverlayFs {
    /// Returns the upper and workdir this mount holds in use; only a mount given both has one.
    pub(super) fn upper_workdir_inuse(&self) -> &UpperWorkdirInuse {
        self.upper_workdir_inuse
            .as_ref()
            .expect("a writable overlay mount claims the upper and workdir pair")
    }

    pub(super) fn policy(&self) -> &MountPolicy {
        &self.policy
    }

    pub(super) fn self_weak(&self) -> &Weak<OverlayFs> {
        &self.self_weak
    }

    pub(super) fn inodes(&self) -> &InodeCache {
        &self.inodes
    }

    pub(super) fn identity(&self) -> &IdentityPolicy {
        &self.identity
    }

    pub(super) fn whiteout_cache(&self) -> &WhiteoutCache {
        &self.whiteout_cache
    }

    /// Returns the mount's lower layers in merge order, topmost first.
    pub(in overlayfs) fn lower_layers(&self) -> &[Layer] {
        self.layer_stack.lower_layers()
    }

    /// Takes the lock that serializes the moves that cross parents or compose or rewrite redirect
    /// records.
    pub(in overlayfs) fn lock_renames(&self) -> MutexGuard<'_, ()> {
        self.rename_lock.lock()
    }

    /// Checks the upper filesystem's writeback record against the mount's volatile token.
    ///
    /// It succeeds immediately for non-volatile mounts. A volatile mount fails closed with `EIO`
    /// when its token or the upper record is absent, and otherwise returns the read-only
    /// comparison result without mutating the record or the token.
    pub(in overlayfs) fn check_volatile_upper_errors(&self) -> Result<()> {
        if self.policy.fsync_mode() != FsyncMode::Volatile {
            return Ok(());
        }
        let Some(token) = self.volatile_error_token.as_ref() else {
            return Err(errno!(
                EIO,
                "the volatile overlay mount has no upper error token"
            ));
        };
        let upper = self.layer_stack.upper_layer()?;
        let Some(record) = upper.fs().error_record() else {
            return Err(errno!(
                EIO,
                "the volatile overlay upper filesystem has no writeback error record"
            ));
        };
        record.check_error_since(token)
    }
}

impl FileSystem for OverlayFs {
    fn name(&self) -> &'static str {
        OVERLAY_FS_NAME
    }

    /// Syncs the upper layer, or checks the volatile mount's upper error token.
    ///
    /// A volatile mount never syncs the upper and reports any recorded upper error as `EIO`. A
    /// mount without an upper has nothing to sync.
    fn sync(&self) -> Result<()> {
        if self.policy.fsync_mode() == FsyncMode::Volatile {
            self.check_volatile_upper_errors()
                .map_err(|_| errno!(EIO, "volatile overlay filesystem synchronization failed"))?;
            return Ok(());
        }
        match self.layer_stack.upper_layer().ok() {
            Some(upper) => upper.fs().sync(),
            None => Ok(()),
        }
    }

    fn error_record(&self) -> Option<&ErrorRecord> {
        // Like synchronization, error reporting covers the entire upper filesystem.
        self.layer_stack.upper_layer().ok()?.fs().error_record()
    }

    fn root_inode(&self) -> Arc<dyn Inode> {
        let upper = self
            .layer_stack
            .upper_layer()
            .ok()
            .map(|layer| RealObject::new_upper(layer.root_dentry().clone()));
        let lowers: Vec<_> = self
            .layer_stack
            .lower_layers()
            .iter()
            .enumerate()
            .map(|(layer_index, layer)| {
                RealObject::new_lower(layer_index + 1, layer.root_dentry().clone())
            })
            .collect();
        let facts = RealObjectStack::new(upper, lowers);
        // A mount root is a directory, so its projection reads no hard-link count and cannot fail.
        self.project_inode(facts)
            .expect("the mount root is a directory, so its projection reads no hard-link count")
    }

    fn sb(&self) -> SuperBlock {
        let topmost_layer = self
            .layer_stack
            .upper_layer()
            .ok()
            .unwrap_or(&self.layer_stack.lower_layers()[0]);
        let mut super_block = topmost_layer.fs().sb();
        if let Some(uuid) = self.policy.uuid() {
            super_block.fsid = uuid.value();
        }
        super_block
    }

    fn max_name_len(&self) -> usize {
        let topmost_layer = self
            .layer_stack
            .upper_layer()
            .ok()
            .unwrap_or(&self.layer_stack.lower_layers()[0]);
        topmost_layer.fs().max_name_len()
    }

    fn flags(&self) -> FsFlags {
        if self.policy.is_effective_read_only() {
            FsFlags::RDONLY
        } else {
            FsFlags::empty()
        }
    }

    fn set_fs_flags(&self, flags: FsFlags, _data: Option<&str>, _ctx: &Context) -> Result<()> {
        let current_flags = self.flags();
        if current_flags.contains(FsFlags::RDONLY) && !flags.contains(FsFlags::RDONLY) {
            return Err(errno!(EROFS));
        }
        if flags != current_flags {
            return Err(errno!(EINVAL, "unsupported overlayfs remount delta"));
        }
        Ok(())
    }

    fn options(&self) -> Option<String> {
        Some(self.policy.render_fs_options(self.identity.mode()))
    }

    fn fs_event_subscriber_stats(&self) -> &FsEventSubscriberStats {
        &self.fs_event_stats
    }
}
