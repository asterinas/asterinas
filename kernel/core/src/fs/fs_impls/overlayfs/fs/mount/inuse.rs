// SPDX-License-Identifier: MPL-2.0

//! Upper/workdir exclusivity claims and the unified 64-bit overlay identity.
//!
//! This module implements the inode `Extension` runtime lease that carries
//! the claim. Each claimed root inode hosts an `OverlayInuseSlot`.
//! The non-zero unified [`Uuid`] value serves two roles:
//!
//! - claim token: the per-slot compare-and-swap (CAS) on the slot's owner
//!   token guards this value so only one overlay can hold the claim;
//! - persisted overlay UUID: when effective, the value is stored under the
//!   mount's selected private-prefix uuid record (`trusted.overlay.uuid` by
//!   default, `user.overlay.uuid` in `userxattr` mode) on the upper root.
//!
//! The module also owns the staging-name generator: `next_temp_name` is the one place a workdir
//! temp name is built, so the counter it reads stays private to the claim.

#![short_vis_path::add(overlayfs)]

use alloc::{boxed::ThinBox, format};
use core::sync::atomic::{AtomicU64, Ordering};

use super::options::UuidMode;
use crate::{
    fs::{
        file::{InodeMode, InodeType},
        fs_impls::overlayfs::{
            inode::OverlayXattrType, layer::ensure_distinct_non_overlapping, real::read_child_names,
        },
        utils::NAME_MAX,
        vfs::{
            path::{Dentry, Path},
            xattr::XattrNamespace,
        },
    },
    prelude::*,
};

/// The wire width of the persisted uuid record: one `u64` in little-endian bytes.
pub(super) const OVERLAY_UUID_SIZE: usize = 8;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(in super::super) struct Uuid(u64);

impl Uuid {
    fn try_new(value: u64) -> Result<Self> {
        if value == 0 {
            return Err(errno!(EINVAL, "the overlay uuid must be non-zero"));
        }
        Ok(Self(value))
    }

    pub(in super::super) fn value(&self) -> u64 {
        self.0
    }

    pub(super) fn generate() -> Self {
        loop {
            let mut bytes = [0u8; OVERLAY_UUID_SIZE];
            crate::util::random::getrandom(&mut bytes);
            let value = u64::from_le_bytes(bytes);
            if let Ok(uuid) = Self::try_new(value) {
                return uuid;
            }
        }
    }
}

/// The inode-owned runtime claim slot used by overlayfs mounts.
struct OverlayInuseSlot {
    owner_token: AtomicU64,
}

impl OverlayInuseSlot {
    fn new() -> Self {
        Self {
            owner_token: AtomicU64::new(0),
        }
    }

    /// Claims this slot for a non-zero owner token.
    fn try_claim(&self, token: u64) -> Result<()> {
        if token == 0 {
            return Err(errno!(EINVAL, "the overlay inuse token must be non-zero"));
        }
        self.owner_token
            .compare_exchange(0, token, Ordering::Acquire, Ordering::Relaxed)
            .map_err(|_| errno!(EBUSY, "the inode is already in use"))?;
        Ok(())
    }

    /// Releases this slot only when `token` still owns it.
    fn release(&self, token: u64) {
        let _ = self
            .owner_token
            .compare_exchange(token, 0, Ordering::Release, Ordering::Relaxed);
    }
}

/// Keeps the claimed inode from being evicted while this guard is held.
#[derive(Debug)]
struct InuseGuard {
    dentry: Arc<Dentry>,
    token: Uuid,
}

impl InuseGuard {
    fn try_claim(dentry: &Arc<Dentry>, identity: Uuid) -> Result<Self> {
        let slot: &OverlayInuseSlot = dentry
            .inode()
            .extension()
            .group3()
            .call_once(|| ThinBox::new_unsize(OverlayInuseSlot::new()))
            .downcast_ref()
            .expect("the overlay claim extension group holds only the claim slot");
        slot.try_claim(identity.value())?;
        Ok(Self {
            dentry: dentry.clone(),
            token: identity,
        })
    }
}

impl Drop for InuseGuard {
    fn drop(&mut self) {
        let slot: &OverlayInuseSlot = self
            .dentry
            .inode()
            .extension()
            .group3()
            .get()
            .and_then(|boxed| boxed.downcast_ref())
            .expect("a claimed inode hosts the overlay claim slot");
        slot.release(self.token.value());
    }
}

/// The claim a mount holds on its upper and workdir root inodes, together with the private staging
/// workspace it prepares under the workdir; every staged object is created in that workspace.
#[derive(Debug)]
pub(in overlayfs) struct UpperWorkdirInuse {
    workdir: InuseGuard,
    upper: InuseGuard,
    workspace: Option<Arc<Dentry>>,
    next_temp: AtomicU64,
}

impl UpperWorkdirInuse {
    /// Validates the workdir/upper pair: one underlying filesystem, one mount, distinct roots.
    pub(super) fn validate_pair(upper: &Path, workdir: &Path) -> Result<()> {
        if upper.metadata()?.container_dev_id != workdir.metadata()?.container_dev_id {
            return Err(errno!(
                EINVAL,
                "workdir and upperdir must be on the same underlying filesystem"
            ));
        }
        if !Arc::ptr_eq(upper.mount_node(), workdir.mount_node()) {
            return Err(errno!(
                EINVAL,
                "workdir and upperdir must reside under the same mount"
            ));
        }
        ensure_distinct_non_overlapping(upper.dentry(), workdir.dentry())
    }

    pub(super) fn determine_identity(
        upper_dentry: &Dentry,
        uuid_mode: UuidMode,
        namespace: XattrNamespace,
    ) -> Result<Uuid> {
        match uuid_mode {
            UuidMode::On => match Self::read_identity_from_upper(upper_dentry, namespace)? {
                Some(existing) => Ok(existing),
                None => Ok(Uuid::generate()),
            },
            UuidMode::Auto => match Self::read_identity_from_upper(upper_dentry, namespace) {
                Ok(Some(existing)) => Ok(existing),
                Ok(None) | Err(_) => Ok(Uuid::generate()),
            },
            UuidMode::Off | UuidMode::Null => Ok(Uuid::generate()),
        }
    }

    pub(super) fn claim(
        upper_dentry: &Arc<Dentry>,
        workdir_dentry: &Arc<Dentry>,
        identity: Uuid,
    ) -> Result<Self> {
        let upper = InuseGuard::try_claim(upper_dentry, identity)?;
        let workdir = match InuseGuard::try_claim(workdir_dentry, identity) {
            Ok(workdir) => workdir,
            Err(err) => {
                drop(upper);
                return Err(err);
            }
        };
        Ok(Self {
            workdir,
            upper,
            workspace: None,
            next_temp: AtomicU64::new(0),
        })
    }

    pub(super) fn upper_dentry(&self) -> &Dentry {
        &self.upper.dentry
    }

    /// Builds the next staged name from `label`, one `#` separator, and the hex counter, all within
    /// `NAME_MAX`.
    ///
    /// The returned name is never empty (`format!` always writes the separator and the counter)
    /// and never repeats within this mount (the counter is bumped by `fetch_add`), which is the
    /// guarantee a staged object's identity rests on.
    pub(in overlayfs) fn next_temp_name(&self, label: &str) -> String {
        /// The counter's width in lowercase hex digits: the width of `u64`.
        const TEMP_NAME_COUNTER_HEX_DIGITS: usize = (u64::BITS / 4) as usize;
        /// The bytes the one `#` separator occupies in the generated name.
        const TEMP_NAME_SEPARATOR_BYTES: usize = 1;
        /// The largest byte count the target-name copy may keep within `NAME_MAX`.
        const TEMP_NAME_TARGET_MAX_BYTES: usize =
            NAME_MAX - TEMP_NAME_SEPARATOR_BYTES - TEMP_NAME_COUNTER_HEX_DIGITS;
        let suffix = self.next_temp.fetch_add(1, Ordering::Relaxed);
        let label_component = &label[..label.floor_char_boundary(TEMP_NAME_TARGET_MAX_BYTES)];
        format!(
            "{label_component}#{suffix:0width$x}",
            width = TEMP_NAME_COUNTER_HEX_DIGITS
        )
    }

    /// Prepares this mount's private staging workspace inside the workdir.
    ///
    /// It clears any residue at the `work` entry and creates a fresh directory there for the objects
    /// this mount stages. The placement and the name align with Linux: the `work` subdirectory
    /// lives inside the workdir the caller named, and its residue is cleared before it is
    /// recreated.
    ///
    /// Reference:
    /// <https://elixir.bootlin.com/linux/v7.2/source/fs/overlayfs/super.c>.
    pub(super) fn prepare_workdir(&mut self) -> Result<()> {
        const WORKDIR_NAME: &str = "work";
        const WORKDIR_MODE: InodeMode = InodeMode::from_bits_truncate(0o700);

        let workspace = {
            let workdir = self.workdir.dentry.as_dir_dentry_or_err()?;
            match workdir.lookup_child(WORKDIR_NAME) {
                Ok(residue) if residue.type_().is_directory() => {
                    self.remove_work_entries(&residue, 0)?;
                    workdir.rmdir(WORKDIR_NAME)?;
                }
                Ok(_) => workdir.unlink(WORKDIR_NAME)?,
                Err(err) if err.error() == Errno::ENOENT => {}
                Err(err) => return Err(err),
            }
            workdir.create_child(WORKDIR_NAME, || {
                workdir
                    .inode()
                    .create(&workdir, WORKDIR_NAME, InodeType::Dir, WORKDIR_MODE)
            })?
        };
        self.workspace = Some(workspace);
        Ok(())
    }

    /// Checks that an existing `work/incompat` directory is empty.
    pub(super) fn check_workdir_compat(&self) -> Result<()> {
        let work = {
            let workdir = self.workdir.dentry.as_dir_dentry_or_err()?;
            let work = match workdir.lookup_child("work") {
                Ok(work) => work,
                Err(err) if err.error() == Errno::ENOENT => return Ok(()),
                Err(err) => return Err(err),
            };
            if !work.type_().is_directory() {
                return Ok(());
            }
            work
        };

        let incompat = {
            let work = work.as_dir_dentry_or_err()?;
            let incompat = match work.lookup_child("incompat") {
                Ok(incompat) => incompat,
                Err(err) if err.error() == Errno::ENOENT => return Ok(()),
                Err(err) => return Err(err),
            };
            if !incompat.type_().is_directory() {
                return Ok(());
            }
            incompat
        };

        if !read_child_names(incompat.inode())?.is_empty() {
            error!("the overlay workdir has a non-empty `work/incompat` directory");
            return Err(errno!(
                EINVAL,
                "the workdir contains an unsupported non-empty `work/incompat` directory"
            ));
        }

        Ok(())
    }

    /// Creates or reuses the volatile marker at `<workdir>/work/incompat/volatile/dirty`.
    pub(super) fn create_volatile_marker(&self) -> Result<()> {
        const COMPONENTS: [(&str, InodeType); 3] = [
            ("incompat", InodeType::Dir),
            ("volatile", InodeType::Dir),
            ("dirty", InodeType::File),
        ];

        let mut parent = Arc::clone(self.workdir_workspace()?);
        for (name, kind) in COMPONENTS {
            let parent_dir = parent.as_dir_dentry_or_err()?;
            parent = match parent_dir.lookup_child(name) {
                Ok(child) => {
                    if kind == InodeType::Dir && !child.type_().is_directory() {
                        return Err(errno!(
                            ENOTDIR,
                            "an overlay marker entry is not a directory"
                        ));
                    }
                    child
                }
                Err(err) if err.error() == Errno::ENOENT => {
                    parent_dir.create_child(name, || {
                        parent_dir
                            .inode()
                            .create(&parent_dir, name, kind, InodeMode::empty())
                    })?
                }
                Err(err) => return Err(err),
            };
        }
        Ok(())
    }

    /// Persists the claimed overlay uuid on the upper root and returns it.
    pub(super) fn persist_identity(&self, namespace: XattrNamespace) -> Result<Uuid> {
        let value = self.workdir.token.value().to_le_bytes();
        OverlayXattrType::Uuid.set_value_on(
            &self.upper.dentry,
            namespace,
            Some(value.as_slice()),
        )?;
        Ok(self.workdir.token)
    }

    pub(in overlayfs) fn workdir_workspace(&self) -> Result<&Arc<Dentry>> {
        self.workspace
            .as_ref()
            .ok_or_else(|| errno!(EROFS, "the overlay workdir workspace is not prepared",))
    }

    fn remove_work_entries(&self, dir_dentry: &Arc<Dentry>, level: usize) -> Result<()> {
        const WORKDIR_CLEANUP_MAX_DEPTH: usize = 2;

        let names = read_child_names(dir_dentry.inode())?;
        let dir = dir_dentry.as_dir_dentry_or_err()?;
        for name in names {
            let child = dir.lookup_child(&name)?;
            if child.type_().is_directory() {
                if level < WORKDIR_CLEANUP_MAX_DEPTH {
                    self.remove_work_entries(&child, level + 1)?;
                }
                dir.rmdir(&name)?;
            } else {
                dir.unlink(&name)?;
            }
        }
        Ok(())
    }

    fn read_identity_from_upper(
        upper_dentry: &Dentry,
        namespace: XattrNamespace,
    ) -> Result<Option<Uuid>> {
        let mut value = [0u8; OVERLAY_UUID_SIZE];
        match OverlayXattrType::Uuid.get_value_from(upper_dentry, namespace, &mut value) {
            Ok(written) if written == OVERLAY_UUID_SIZE => {
                Ok(Some(Uuid::try_new(u64::from_le_bytes(value))?))
            }
            Ok(_) => Err(errno!(
                EINVAL,
                "the persisted overlay uuid must be 8 bytes long"
            )),
            Err(err) if err.error() == Errno::ENODATA => Ok(None),
            Err(err) => Err(err),
        }
    }
}
