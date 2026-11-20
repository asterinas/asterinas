// SPDX-License-Identifier: MPL-2.0

//! The `mqueuefs` file system instance and its type marker.

use alloc::format;
use core::ops::Bound::{Excluded, Unbounded};

use spin::Once;

use super::{
    BLOCK_SIZE, MQUEUE_MAGIC, ROOT_INO,
    inode::{MqueueInode, MqueueRootInode},
};
use crate::{
    fs::{
        file::{
            AccessMode, FileLike, InodeHandle, InodeMode, StatusFlags,
            file_table::{FileDesc, get_file_fast},
        },
        pseudofs::AnonDeviceId,
        vfs::{
            file_system::{FileSystem, FsEventSubscriberStats, SuperBlock},
            inode::Inode,
            path::{Mount, Path},
            registry::{FsCreationCtx, FsProperties, FsType},
        },
    },
    ipc::mqueue::posix::{self, MqAttr, MqueueQueue},
    prelude::*,
};

/// A `mqueuefs` file system instance.
///
/// A single instance is shared by all mounts of `mqueuefs` (the singleton
/// pattern), mirroring how Linux exposes the global `/dev/mqueue`.
pub(crate) struct MqueueFs {
    /// Anonymous device ID for this pseudo file system.
    _anon_device_id: AnonDeviceId,
    /// The super block.
    sb: SuperBlock,
    /// Root inode of the file system.
    root: Arc<dyn Inode>,
    fs_event_subscriber_stats: FsEventSubscriberStats,
    namespace: Mutex<Namespace>,
}

/// A name owns its inode until unlink. Open handles keep unlinked inodes alive.
struct Namespace {
    entries: BTreeMap<Arc<str>, Arc<MqueueInode>>,
    next_ino: u64,
}

impl MqueueFs {
    /// Returns the `mqueuefs` singleton.
    pub(crate) fn singleton() -> Result<&'static Arc<Self>> {
        static SINGLETON: Once<Arc<MqueueFs>> = Once::new();
        SINGLETON.try_call_once(Self::new)
    }

    fn new() -> Result<Arc<Self>> {
        let anon_device_id = AnonDeviceId::acquire().ok_or_else(|| errno!(ENOSPC))?;
        let sb = SuperBlock::new(
            MQUEUE_MAGIC,
            BLOCK_SIZE,
            posix::NAME_MAX,
            anon_device_id.id(),
        );
        Ok(Arc::new_cyclic(|weak_fs| Self {
            _anon_device_id: anon_device_id,
            sb: sb.clone(),
            root: MqueueRootInode::new_root(weak_fs.clone(), &sb),
            fs_event_subscriber_stats: FsEventSubscriberStats::new(),
            namespace: Mutex::new(Namespace {
                entries: BTreeMap::new(),
                next_ino: ROOT_INO + 1,
            }),
        }))
    }

    pub(super) fn lookup(&self, name: &str) -> Result<Arc<MqueueInode>> {
        posix::validate_name(name)?;
        self.namespace
            .lock()
            .entries
            .get(name)
            .cloned()
            .ok_or_else(|| errno!(ENOENT))
    }

    /// Copy a bounded batch of names and numbers before visiting user memory.
    /// Resume by name within this call so each batch avoids rescanning the prefix.
    pub(super) fn visit_entries(
        &self,
        mut skip: usize,
        mut visit: impl FnMut(&str, u64) -> Result<()>,
    ) -> Result<()> {
        const BATCH_SIZE: usize = 32;
        let mut batch = Vec::with_capacity(BATCH_SIZE);
        let mut after: Option<Arc<str>> = None;
        loop {
            let start = after.as_ref().map_or(Unbounded, Excluded);
            let ns = self.namespace.lock();
            batch.extend(
                ns.entries
                    .range::<Arc<str>, _>((start, Unbounded))
                    .skip(skip)
                    .take(BATCH_SIZE)
                    .map(|(name, inode)| (name.clone(), inode.ino())),
            );
            drop(ns);
            for (name, ino) in &batch {
                visit(name, *ino)?;
            }
            if batch.len() < BATCH_SIZE {
                return Ok(());
            }
            after = batch.pop().map(|(name, _)| name);
            batch.clear();
            skip = 0;
        }
    }

    pub(crate) fn unlink(&self, name: &str) -> Result<()> {
        posix::validate_name(name)?;
        let owner = posix::unlink_owner();
        let mut ns = self.namespace.lock();
        let inode = ns.entries.get(name).ok_or_else(|| errno!(ENOENT))?;
        if owner.is_some_and(|uid| uid != inode.queue().owner()) {
            return Err(errno!(
                EACCES,
                "only the owner of the message queue may unlink it"
            ));
        }
        let removed = ns.entries.remove(name);
        drop(ns);
        drop(removed);
        Ok(())
    }

    /// For a new name, serialize creation and descriptor installation.
    /// The namespace lock precedes the file table lock. Existing names only
    /// need a reference under the lock; permission checks run after release.
    pub(crate) fn open_queue<T>(
        self: &Arc<Self>,
        name: &str,
        create: Option<(InodeMode, MqAttr, bool)>,
        access_mode: AccessMode,
        status_flags: StatusFlags,
        install: impl FnOnce(Arc<dyn FileLike>) -> Result<T>,
    ) -> Result<T> {
        posix::validate_name(name)?;
        static MOUNT: Once<Arc<Mount>> = Once::new();
        let mount = MOUNT.try_call_once(|| Mount::new_pseudo(self.clone()))?;
        let path = |inode| {
            Path::new_pseudo(mount.clone(), inode, |inode| {
                format!("mqueue:[{}]", inode.ino())
            })
        };
        let privileged = create.is_some() && posix::has_cap_sys_resource();
        let mut ns = self.namespace.lock();
        if let Some(inode) = ns.entries.get(name).cloned() {
            drop(ns);
            if matches!(create, Some((_, _, true))) {
                return Err(errno!(EEXIST));
            }
            return install(Arc::new(InodeHandle::new(
                path(inode),
                access_mode,
                status_flags,
            )?));
        }
        let (mode, attr, _) = create.ok_or_else(|| errno!(ENOENT))?;
        let queue = posix::new_queue(mode, attr, ns.entries.len(), privileged)?;
        let ino = ns.next_ino;
        let next_ino = ino.checked_add(1).ok_or_else(|| errno!(ENOSPC))?;
        let inode = MqueueInode::new(
            ino,
            queue.mode(),
            queue,
            Arc::<MqueueFs>::downgrade(self),
            &self.sb,
        );
        // Creation grants the requested access even when the new mode
        // disallows reopening the queue. Errors drop the unpublished inode.
        let handle =
            InodeHandle::new_unchecked_access(path(inode.clone()), access_mode, status_flags)?;
        let fd = install(Arc::new(handle))?;
        ns.next_ino = next_ino;
        ns.entries.insert(Arc::from(name), inode);
        Ok(fd)
    }

    /// Looks up the queue behind `mqdes` together with its non-blocking flag.
    pub(crate) fn queue_from_fd(mqdes: i32, ctx: &Context) -> Result<(Arc<MqueueQueue>, bool)> {
        let mut file_table = ctx.thread_local.borrow_file_table_mut();
        let fd = FileDesc::try_from(mqdes)?;
        let file = get_file_fast!(&mut file_table, fd);

        // Only message queue file descriptors carry a queue.
        let inode_handle = file
            .downcast_ref::<InodeHandle>()
            .ok_or_else(|| errno!(EBADF))?;
        let queue = inode_handle
            .path()
            .inode()
            .downcast_ref::<MqueueInode>()
            .ok_or_else(|| errno!(EBADF))?
            .queue()
            .clone();
        let nonblock = file.status_flags().contains(StatusFlags::O_NONBLOCK);

        Ok((queue, nonblock))
    }
}

impl FileSystem for MqueueFs {
    fn name(&self) -> &'static str {
        "mqueue"
    }

    fn sync(&self) -> Result<()> {
        // `mqueuefs` is a pseudo file system; sync is a no-op.
        Ok(())
    }

    fn root_inode(&self) -> Arc<dyn Inode> {
        self.root.clone()
    }

    fn sb(&self) -> SuperBlock {
        self.sb.clone()
    }

    fn max_name_len(&self) -> usize {
        posix::NAME_MAX
    }

    fn fs_event_subscriber_stats(&self) -> &FsEventSubscriberStats {
        &self.fs_event_subscriber_stats
    }
}

/// The registered type of the `mqueuefs` file system.
pub(crate) struct MqueueFsType;

impl FsType for MqueueFsType {
    type Key = ();

    fn name(&self) -> &'static str {
        "mqueue"
    }

    fn properties(&self) -> FsProperties {
        FsProperties::empty()
    }

    fn create(&self, _fs_creation_ctx: &mut FsCreationCtx) -> Result<Arc<dyn FileSystem>> {
        Ok(MqueueFs::singleton()?.clone())
    }

    fn sysnode(&self) -> Option<Arc<dyn aster_systree::SysNode>> {
        None
    }
}
