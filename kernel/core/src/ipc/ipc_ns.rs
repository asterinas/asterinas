// SPDX-License-Identifier: MPL-2.0

//! Defines the IPC namespace abstraction.
//!
//! An IPC namespace isolates System V IPC resources from other namespaces.
//! It currently manages semaphore sets only, while message queues and shared
//! memory remain to be added.
//!
//! Each namespace stores its semaphore sets in a per-namespace map keyed by
//! IPC key and uses a dedicated ID allocator to assign semaphore identifiers.

use aster_rights::ReadOp;
use spin::Once;

use super::{
    IPC_PRIVATE, IpcFlags, IpcId, IpcKey,
    ipc_ids::IpcIds,
    semaphore::system_v::{
        PermissionMode,
        sem_set::{SEMMNI, SemaphoreSet},
    },
};
use crate::{
    fs::pseudofs::{NsCommonOps, NsType, StashedDentry},
    prelude::*,
    process::{
        Credentials, UserNamespace, credentials::capabilities::CapSet, posix_thread::PosixThread,
    },
    security::lsm::hooks as lsm_hooks,
};

/// The IPC namespace.
///
/// An IPC namespace isolates System V IPC objects
/// (semaphores, message queues, shared memory).
/// Each namespace maintains its own independent set
/// of IPC resources and identifier allocator.
///
/// Lock ordering:
/// `sem_ids` -> `SemaphoreSet::inner`.
pub(crate) struct IpcNamespace {
    /// Semaphore sets within this namespace.
    sem_ids: IpcIds<SemaphoreSet>,
    /// Owner user namespace.
    owner: Arc<UserNamespace>,
    /// Stashed dentry for nsfs.
    stashed_dentry: StashedDentry,
}

impl IpcNamespace {
    /// Returns a reference to the singleton initial IPC namespace.
    pub(crate) fn get_init_singleton() -> &'static Arc<IpcNamespace> {
        static INIT: Once<Arc<IpcNamespace>> = Once::new();

        INIT.call_once(|| {
            let owner = UserNamespace::get_init_singleton().clone();
            Self::new(owner)
        })
    }

    fn new(owner: Arc<UserNamespace>) -> Arc<Self> {
        const MAX_SEM_ID: IpcId = {
            assert!(SEMMNI <= u32::MAX as usize);
            IpcId::new(SEMMNI as u32)
        };

        let sem_ids = IpcIds::new(MAX_SEM_ID);
        let stashed_dentry = StashedDentry::new();

        Arc::new(Self {
            sem_ids,
            owner,
            stashed_dentry,
        })
    }

    /// Clones a new IPC namespace from `self`.
    ///
    /// The new namespace starts with an empty set of IPC resources.
    pub(crate) fn new_clone(
        &self,
        owner: Arc<UserNamespace>,
        posix_thread: &PosixThread,
    ) -> Result<Arc<Self>> {
        lsm_hooks::on_capable(lsm_hooks::CapableContext::new(
            owner.as_ref(),
            posix_thread,
            CapSet::SYS_ADMIN,
        ))?;
        Ok(Self::new(owner))
    }

    /// Calls `op` with the semaphore set identified by `semid`.
    pub(crate) fn with_sem_set<T, F>(
        &self,
        semid: IpcId,
        required_perm: PermissionMode,
        op: F,
    ) -> Result<T>
    where
        F: FnOnce(&SemaphoreSet) -> Result<T>,
    {
        self.sem_ids.with(semid, |sem_set| {
            Self::validate_sem_set(sem_set, required_perm)?;
            op(sem_set)
        })?
    }

    /// Removes the semaphore set identified by `semid`.
    ///
    /// The caller (`posix_thread`) should be the creator or the owner of the
    /// semaphore set, or hold `CAP_SYS_ADMIN` in the owner user namespace.
    /// Otherwise, this method will fail.
    pub(crate) fn remove_sem_set(&self, semid: IpcId, posix_thread: &PosixThread) -> Result<()> {
        let euid = posix_thread.credentials().euid();
        let can_remove_fn = |sem_set: &SemaphoreSet| -> Result<()> {
            let permission = sem_set.permission();
            if euid != permission.uid()
                && euid != permission.cuid()
                && lsm_hooks::on_capable(lsm_hooks::CapableContext::new(
                    self.owner.as_ref(),
                    posix_thread,
                    CapSet::SYS_ADMIN,
                ))
                .is_err()
            {
                return Err(errno!(
                    EPERM,
                    "the process does not have permission to remove the semaphore set"
                ));
            }

            Ok(())
        };

        self.sem_ids.remove(semid, can_remove_fn)
    }

    /// Returns the existing semaphore set or creates a new one.
    pub(crate) fn get_or_create_sem_set(
        &self,
        key: IpcKey,
        num_sems: usize,
        flags: IpcFlags,
        mode: u16,
        credentials: Credentials<ReadOp>,
    ) -> Result<IpcId> {
        if key == IPC_PRIVATE {
            return self.create_sem_set(num_sems, mode, credentials);
        }

        // For now, we compute `semid` by hashing `key`. If the hash conflicts, we will simply
        // return an error. See the TODO below.
        const { assert!(SEMMNI <= u32::MAX as usize) };
        let semid = IpcId::new(key.cast_unsigned() % SEMMNI as u32 + 1);

        loop {
            match self.sem_ids.with(semid, |sem_set| {
                if sem_set.permission().key() != key {
                    if flags.contains(IpcFlags::IPC_CREAT) {
                        // TODO: Manage all keys in a data structure (e.g., a map)
                        return Err(errno!(ENOSPC, "key hashes conflict"));
                    }
                    return Err(errno!(ENOENT, "the key does not exist"));
                }

                // Linux reports these two failures before it checks the
                // permission of the existing set.
                if flags.contains(IpcFlags::IPC_CREAT | IpcFlags::IPC_EXCL) {
                    return Err(errno!(
                        EEXIST,
                        "the semaphore set already exists with IPC_EXCL"
                    ));
                }

                if sem_set.num_sems() < num_sems {
                    return Err(errno!(EINVAL, "the semaphore set is too small"));
                }

                sem_set
                    .check_permission(PermissionMode::ALTER | PermissionMode::READ, &credentials)?;

                Ok(semid)
            }) {
                Err(_id_not_exist) if flags.contains(IpcFlags::IPC_CREAT) => {}
                Err(_id_not_exist) => {
                    return Err(errno!(ENOENT, "the key does not exist"));
                }
                Ok(result) => return result,
            }

            match self.sem_ids.insert_at(semid, |_| {
                SemaphoreSet::new(key, num_sems, mode, &credentials)
            }) {
                Ok(()) => return Ok(semid),
                Err(err) if err.error() == Errno::EEXIST => continue,
                Err(err) => return Err(err),
            }
        }
    }

    fn validate_sem_set(_sem_set: &SemaphoreSet, required_perm: PermissionMode) -> Result<()> {
        if !required_perm.is_empty() {
            // TODO: Support permission check
            warn!("Semaphore doesn't support permission check now");
        }

        Ok(())
    }

    /// Creates a new semaphore set and returns its ID.
    fn create_sem_set(
        &self,
        num_sems: usize,
        mode: u16,
        credentials: Credentials<ReadOp>,
    ) -> Result<IpcId> {
        self.sem_ids
            .insert_auto(|_| SemaphoreSet::new(IPC_PRIVATE, num_sems, mode, &credentials))
    }
}

impl NsCommonOps for IpcNamespace {
    const TYPE: NsType = NsType::Ipc;

    fn owner_user_ns(&self) -> Option<&Arc<UserNamespace>> {
        Some(&self.owner)
    }

    fn parent(&self) -> Result<&Arc<Self>> {
        Err(errno!(
            EINVAL,
            "an IPC namespace does not have a parent namespace"
        ))
    }

    fn stashed_dentry(&self) -> &StashedDentry {
        &self.stashed_dentry
    }
}
