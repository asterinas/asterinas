// SPDX-License-Identifier: MPL-2.0

//! Inode implementation for `virtiofs`.

mod cache;
mod metadata;
mod ops;
mod page_cache;

use core::{
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

use aster_fuse::{
    DirentType, EntryReply, FUSE_ROOT_ID, FuseGeneration, FuseNodeId, FuseOpenFlags, LookupCount,
    ReleaseFlags, ReleaseKind, SetattrReq, SetattrValid,
    ops::{
        link::{LinkOperation, LinkReq},
        lookup::LookupOperation,
        mkdir::{MkdirOperation, MkdirReq},
        mknod::{MknodOperation, MknodReq},
        open::{OpenReq, OpendirOperation},
        release::ReleaseOptions,
        rename::{RenameOperation, RenameReq},
        rmdir::RmdirOperation,
        symlink::SymlinkOperation,
        unlink::UnlinkOperation,
    },
};
use aster_virtio::device::filesystem::device::AttrVersion;
pub(super) use cache::InodeCache;
use device_id::DeviceId;
pub(super) use metadata::metadata_from_attr;

use super::{
    fs::VirtioFs,
    open_handle::{OpenHandles, VirtioFsOpenHandle},
    valid_until,
};
use crate::{
    fs::{
        file::{AccessMode, InodeMode, InodeType, PerOpenFileOps, StatusFlags, SyncMode},
        utils::DirentVisitor,
        vfs::{
            file_system::FileSystem,
            inode::{
                Extension, FileOps, Inode, Metadata, RenameMode, RevalidationPolicy, SymbolicLink,
            },
            path::Dentry,
        },
    },
    prelude::*,
    process::{Gid, Uid},
    vm::page_cache::{ErrorRecord, PageCache, VmoHandle},
};

/// Represents a cached virtio-fs inode and its kernel-side state.
pub(super) struct VirtioFsInode {
    nodeid: FuseNodeId,
    generation: FuseGeneration,
    type_: InodeType,
    local_error_record: Option<Arc<ErrorRecord>>,
    fs_error_record: Arc<ErrorRecord>,
    lookup_count: LookupCount,
    /// The size of this inode.
    ///
    /// This field is intentionally kept outside `inner` to avoid deadlocks.
    /// Since `VirtioFsInode` serves as its own page cache backend, page cache
    /// operations may call back into this inode through the backend interface
    /// to query the EOF position (i.e., the inode size). If the size were stored
    /// inside `inner`, acquiring the `inner` lock would be required, which could
    /// lead to a deadlock given that the `inner` lock may already be held by the
    /// caller of the page cache operation.
    size: AtomicUsize,
    /// The metadata lock also serializes file data I/O for this inode.
    ///
    /// Lock order: `self.entry_valid_until` -> `self.inner`
    ///                 -> `open_handles.handles`
    ///
    /// `lookup_count` is not protected by any lock mentioned above and may be
    /// touched at any time.
    inner: RwMutex<InodeInner>,
    entry_valid_until: Mutex<Duration>,
    open_handles: OpenHandles,
    fs: Weak<VirtioFs>,
    extension: Extension,
    weak_self: Weak<Self>,
}

impl VirtioFsInode {
    /// Creates the root inode.
    pub(super) fn new_root(
        root_entry: EntryReply,
        fs: Weak<VirtioFs>,
        container_device_id: DeviceId,
        attr_version: AttrVersion,
        fs_error_record: &Arc<ErrorRecord>,
    ) -> Arc<Self> {
        Self::new(
            FUSE_ROOT_ID,
            root_entry.generation(),
            metadata_from_attr(root_entry.attr(), container_device_id),
            fs,
            Duration::MAX,
            valid_until(root_entry.attr_valid(), root_entry.attr_valid_nsec()),
            attr_version,
            fs_error_record,
        )
    }

    /// Creates an inode from a fresh FUSE entry reply.
    pub(super) fn new_from_entry_reply(entry_reply: EntryReply, fs: &Arc<VirtioFs>) -> Arc<Self> {
        Self::new(
            entry_reply.nodeid(),
            entry_reply.generation(),
            metadata_from_attr(entry_reply.attr(), fs.container_device_id()),
            Arc::downgrade(fs),
            valid_until(entry_reply.entry_valid(), entry_reply.entry_valid_nsec()),
            valid_until(entry_reply.attr_valid(), entry_reply.attr_valid_nsec()),
            fs.session().bump_attr_version(),
            fs.fs_error_record(),
        )
    }

    #[expect(clippy::too_many_arguments)]
    fn new(
        nodeid: FuseNodeId,
        generation: FuseGeneration,
        metadata: Metadata,
        fs: Weak<VirtioFs>,
        entry_valid_until: Duration,
        attr_valid_until: Duration,
        attr_version: AttrVersion,
        fs_error_record: &Arc<ErrorRecord>,
    ) -> Arc<Self> {
        Arc::new_cyclic(|weak_self| Self {
            nodeid,
            generation,
            type_: metadata.type_,
            local_error_record: metadata
                .type_
                .is_regular_file()
                .then(|| Arc::new(ErrorRecord::default())),
            fs_error_record: fs_error_record.clone(),
            lookup_count: LookupCount::initial(),
            size: AtomicUsize::new(metadata.size),
            inner: RwMutex::new(InodeInner {
                page_cache: metadata.type_.is_regular_file().then(|| {
                    PageCache::new_with_backend(metadata.size, weak_self.clone() as _).unwrap()
                }),
                metadata,
                attr_valid_until,
                attr_version,
            }),
            entry_valid_until: Mutex::new(entry_valid_until),
            open_handles: OpenHandles::new(),
            fs,
            extension: Extension::new(),
            weak_self: weak_self.clone(),
        })
    }

    pub(super) fn fs_ref(&self) -> Arc<VirtioFs> {
        self.fs.upgrade().unwrap()
    }

    pub(super) fn nodeid(&self) -> FuseNodeId {
        self.nodeid
    }

    pub(super) fn generation(&self) -> FuseGeneration {
        self.generation
    }

    pub(super) fn size(&self) -> usize {
        self.size.load(Ordering::Acquire)
    }

    /// Updates a cached inode with a fresh FUSE entry reply.
    ///
    /// A successful entry reply gives the client one additional lookup
    /// reference and a refreshed directory-entry TTL. Even though the inode
    /// object already exists, the cached lookup count and metadata still need
    /// to observe the reply before the inode is returned to VFS.
    pub(super) fn update_from_entry_reply(
        &self,
        entry_reply: &EntryReply,
        request_attr_version: AttrVersion,
    ) -> Result<()> {
        self.commit_entry_reply(
            entry_reply,
            request_attr_version,
            metadata::StaleAttrAction::Discard,
        )?;
        *self.entry_valid_until.lock() =
            valid_until(entry_reply.entry_valid(), entry_reply.entry_valid_nsec());
        Ok(())
    }

    fn type_(&self) -> InodeType {
        self.type_
    }
}

/// An inode timestamp field updated through `SETATTR`.
pub(super) enum TimeField {
    /// The last access timestamp.
    Access,
    /// The last metadata change timestamp.
    Change,
    /// The last content modification timestamp.
    Modify,
}

/// A write offset resolved while holding the inode inner lock.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum WriteOffset {
    /// Writes at the caller-provided absolute offset.
    Absolute(usize),
    /// Writes at the current end of file.
    Append,
}

struct InodeInner {
    page_cache: Option<PageCache>,
    metadata: Metadata,
    attr_valid_until: Duration,
    attr_version: AttrVersion,
}

impl InodeInner {
    /// Invalidates the whole page cache, if any.
    fn invalidate_page_cache(&self) -> Result<()> {
        let Some(page_cache) = &self.page_cache else {
            return Ok(());
        };

        let cached_size = page_cache.size();
        if cached_size > 0 {
            page_cache.invalidate_range(0..cached_size)?;
        }

        Ok(())
    }

    /// Returns whether cached attributes are still inside the server TTL.
    fn is_attr_valid(&self, now: Duration) -> bool {
        now < self.attr_valid_until
    }

    /// Returns whether an incoming attribute reply can replace cached metadata.
    fn accepts_attr_version(&self, incoming: AttrVersion) -> bool {
        incoming >= self.attr_version
    }

    fn page_cache(&self) -> Option<&PageCache> {
        self.page_cache.as_ref()
    }

    fn page_cache_mut(&mut self) -> Option<&mut PageCache> {
        self.page_cache.as_mut()
    }
}

impl Inode for VirtioFsInode {
    fn size(&self) -> usize {
        self.size()
    }

    fn resize(&self, _self_dentry: &Dentry, new_size: usize) -> Result<()> {
        if self.type_() != InodeType::File {
            return Err(errno!(EISDIR, "resize on non-regular file"));
        }

        let size =
            u64::try_from(new_size).map_err(|_| errno!(EFBIG, "virtiofs resize size too large"))?;

        let setattr_req = SetattrReq::new(SetattrValid::FATTR_SIZE).set_size(size);
        self.setattr(setattr_req)
    }

    fn metadata(&self) -> Result<Metadata> {
        self.revalidate_attr(None)?;
        Ok(self.inner.read().metadata)
    }

    fn ino(&self) -> u64 {
        self.nodeid().as_u64()
    }

    fn type_(&self) -> InodeType {
        self.type_
    }

    fn mode(&self) -> Result<InodeMode> {
        Ok(self.metadata()?.mode)
    }

    fn set_mode(&self, _self_dentry: &Dentry, mode: InodeMode) -> Result<()> {
        let mode_bits = self.type_() as u32 | u32::from(mode.bits());
        let setattr_req = SetattrReq::new(SetattrValid::FATTR_MODE).set_mode(mode_bits);
        self.setattr(setattr_req)
    }

    fn owner(&self) -> Result<Uid> {
        Ok(self.metadata()?.uid)
    }

    fn set_owner(&self, _self_dentry: &Dentry, uid: Uid) -> Result<()> {
        let setattr_req = SetattrReq::new(SetattrValid::FATTR_UID).set_uid(uid.into());
        self.setattr(setattr_req)
    }

    fn group(&self) -> Result<Gid> {
        Ok(self.metadata()?.gid)
    }

    fn set_group(&self, _self_dentry: &Dentry, gid: Gid) -> Result<()> {
        let setattr_req = SetattrReq::new(SetattrValid::FATTR_GID).set_gid(gid.into());
        self.setattr(setattr_req)
    }

    fn atime(&self) -> Duration {
        self.inner.read().metadata.last_access_at
    }

    fn set_atime(&self, _self_dentry: &Dentry, time: Duration) {
        self.set_time(TimeField::Access, time);
    }

    fn mtime(&self) -> Duration {
        self.inner.read().metadata.last_modify_at
    }

    fn set_mtime(&self, _self_dentry: &Dentry, time: Duration) {
        self.set_time(TimeField::Modify, time);
    }

    fn ctime(&self) -> Duration {
        self.inner.read().metadata.last_meta_change_at
    }

    fn set_ctime(&self, _self_dentry: &Dentry, time: Duration) {
        self.set_time(TimeField::Change, time);
    }

    fn update_atime(&self, _self_dentry: &Dentry, _now: Duration) {
        // The server maintains the times.
    }

    fn page_cache(&self) -> Option<VmoHandle> {
        self.inner
            .read()
            .page_cache
            .as_ref()
            .map(PageCache::as_vmo)
            .map(VmoHandle::clone_handle)
    }

    fn open(
        &self,
        _self_dentry: &Dentry,
        access_mode: AccessMode,
        status_flags: StatusFlags,
    ) -> Option<Result<Box<dyn PerOpenFileOps>>> {
        match self.type_ {
            InodeType::File => Some(self.open_file(access_mode, status_flags)),
            InodeType::Dir => Some(self.open_directory(access_mode, status_flags)),
            // TODO: Support opening special files like device files and named pipes.
            _ => Some(Err(errno!(
                EOPNOTSUPP,
                "opening this virtiofs inode type is not supported",
            ))),
        }
    }

    fn lookup(&self, name: &str) -> Result<Arc<dyn Inode>> {
        let fs = self.fs_ref();
        let parent_nodeid = self.nodeid();
        let request_attr_version = fs.session().snapshot_attr_version();
        let lookup_reply = fs
            .session()
            .do_fuse_op(parent_nodeid, LookupOperation::new(name))?;

        Ok(fs.lookup_inode_from_cache(lookup_reply, request_attr_version)?)
    }

    fn create(
        &self,
        _self_dentry: &Dentry,
        name: &str,
        type_: InodeType,
        mode: InodeMode,
    ) -> Result<Arc<dyn Inode>> {
        let fs = self.fs_ref();
        let parent_nodeid = self.nodeid();
        let create_reply = match type_ {
            InodeType::File => fs.session().do_fuse_op(
                parent_nodeid,
                MknodOperation::new(
                    MknodReq::new(InodeType::File as u32 | u32::from(mode.bits()), 0),
                    name,
                ),
            )?,
            InodeType::Dir => fs.session().do_fuse_op(
                parent_nodeid,
                MkdirOperation::new(
                    MkdirReq::new(InodeType::Dir as u32 | u32::from(mode.bits())),
                    name,
                ),
            )?,
            InodeType::Socket => fs.session().do_fuse_op(
                parent_nodeid,
                MknodOperation::new(
                    MknodReq::new(InodeType::Socket as u32 | u32::from(mode.bits()), 0),
                    name,
                ),
            )?,
            _ => {
                return Err(errno!(
                    EOPNOTSUPP,
                    "virtiofs create supports file/dir/socket only"
                ));
            }
        };

        let child = VirtioFsInode::new_from_entry_reply(create_reply, &fs);
        fs.insert_inode_to_cache(&child);

        Ok(child)
    }

    fn create_symlink(
        &self,
        _self_dentry: &Dentry,
        name: &str,
        target: &str,
        _mode: InodeMode,
    ) -> Result<Arc<dyn Inode>> {
        let fs = self.fs_ref();
        let child = {
            let entry_reply = fs
                .session()
                .do_fuse_op(self.nodeid(), SymlinkOperation::new(name, target))?;
            VirtioFsInode::new_from_entry_reply(entry_reply, &fs)
        };
        fs.insert_inode_to_cache(&child);

        Ok(child)
    }

    fn link(&self, _self_dentry: &Dentry, old_dentry: &Dentry, name: &str) -> Result<()> {
        let old = old_dentry.inode().downcast_ref::<VirtioFsInode>().unwrap();

        let fs = self.fs_ref();
        let request_attr_version = fs.session().snapshot_attr_version();
        let link_reply = fs.session().do_fuse_op(
            self.nodeid(),
            LinkOperation::new(LinkReq::new(old.nodeid()), name),
        )?;
        old.commit_entry_reply(
            &link_reply,
            request_attr_version,
            metadata::StaleAttrAction::MergeLink,
        )?;

        Ok(())
    }

    fn unlink(&self, child_dentry: &Dentry) -> Result<()> {
        let fs = self.fs_ref();
        let name = child_dentry.name();
        let child = child_dentry
            .inode()
            .downcast_ref::<VirtioFsInode>()
            .unwrap();

        fs.session()
            .do_fuse_op(self.nodeid(), UnlinkOperation::new(&name))?;

        self.expire_attr_cache();
        child.expire_attr_cache();

        Ok(())
    }

    fn rmdir(&self, child_dentry: &Dentry) -> Result<()> {
        let fs = self.fs_ref();
        let name = child_dentry.name();
        let child = child_dentry
            .inode()
            .downcast_ref::<VirtioFsInode>()
            .unwrap();

        fs.session()
            .do_fuse_op(self.nodeid(), RmdirOperation::new(&name))?;

        self.expire_attr_cache();
        child.expire_attr_cache();

        Ok(())
    }

    fn rename(
        &self,
        old_child_dentry: &Dentry,
        new_dir_dentry: &Dentry,
        new_name: &str,
        replaced_inode: Option<&Arc<dyn Inode>>,
        mode: RenameMode,
    ) -> Result<()> {
        if mode == RenameMode::Exchange {
            return Err(errno!(
                EINVAL,
                "RENAME_EXCHANGE is not supported on virtiofs"
            ));
        }

        let new_dir_inode = new_dir_dentry
            .inode()
            .downcast_ref::<VirtioFsInode>()
            .unwrap();
        let old_inode = old_child_dentry
            .inode()
            .downcast_ref::<VirtioFsInode>()
            .unwrap();
        let replaced_inode =
            replaced_inode.map(|inode| inode.downcast_ref::<VirtioFsInode>().unwrap());
        let old_name = old_child_dentry.name();

        let fs = self.fs_ref();

        // TODO: Invalidate the stale positive dentry for `old_name`
        // when encountering `ENOENT` once the rename interface can
        // pass the cached old dentry down.
        fs.session().do_fuse_op(
            self.nodeid(),
            RenameOperation::new(RenameReq::new(new_dir_inode.nodeid()), &old_name, new_name),
        )?;

        self.expire_attr_cache();
        if self.nodeid() != new_dir_inode.nodeid() {
            new_dir_inode.expire_attr_cache();
        }
        old_inode.expire_attr_cache();
        if let Some(replaced_inode) = replaced_inode {
            replaced_inode.expire_attr_cache();
        }

        Ok(())
    }

    fn sync(&self, _mode: SyncMode) -> Result<()> {
        let inner = self.inner.write();
        let Some(page_cache) = &inner.page_cache else {
            return Ok(());
        };
        let cached_size = page_cache.size();
        if cached_size > 0 {
            page_cache.flush_range(0..cached_size)?;
        }

        Ok(())
    }

    fn fs(&self) -> Arc<dyn FileSystem> {
        self.fs_ref()
    }

    fn revalidation_policy(&self) -> RevalidationPolicy {
        match self.type_ {
            InodeType::Dir => {
                RevalidationPolicy::REVALIDATE_EXISTS | RevalidationPolicy::REVALIDATE_ABSENT
            }
            _ => RevalidationPolicy::empty(),
        }
    }

    fn revalidate_exists(&self, name: &str, child: &dyn Inode) -> bool {
        let Some(child) = child.downcast_ref::<VirtioFsInode>() else {
            return false;
        };

        child.revalidate_lookup(self.nodeid(), name).is_ok()
    }

    fn revalidate_absent(&self, _name: &str) -> bool {
        // FIXME: FUSE negative-entry caching is not implemented yet.
        // Force a fresh `FUSE_LOOKUP` for each negative lookup.
        false
    }

    fn read_link(&self) -> Result<SymbolicLink> {
        if self.type_ != InodeType::SymLink {
            return Err(errno!(EINVAL, "read_link on non-symlink"));
        }

        let fs = self.fs_ref();
        let target = fs.session().readlink(self.nodeid())?;

        Ok(SymbolicLink::Plain(target))
    }

    fn extension(&self) -> &Extension {
        &self.extension
    }
}

impl FileOps for VirtioFsInode {
    fn read_at(
        &self,
        offset: usize,
        writer: &mut VmWriter,
        status_flags: StatusFlags,
    ) -> Result<usize> {
        if self.type_ != InodeType::File {
            return Err(errno!(
                EBADF,
                "virtiofs inode I/O requires an open file handle"
            ));
        }

        // `execve` may call `read_at` on the inode directly, bypassing the
        // normal file-open path. Open a transient handle so FUSE I/O still has
        // a server-provided file handle when this inode has no cached open.
        let handle = self.open_transient_handle(AccessMode::O_RDONLY)?;
        let file_flags = AccessMode::O_RDONLY as u32 | status_flags.bits();
        self.direct_read_at(offset, writer, handle.fh(), file_flags)
    }

    fn write_at(
        &self,
        _offset: usize,
        _reader: &mut VmReader,
        _status_flags: StatusFlags,
    ) -> Result<usize> {
        // No current path should call inode-level `write_at` for virtio-fs:
        // normal writes go through the per-open `VirtioFsFile`, which owns the
        // server-provided handle from `FUSE_OPEN`. If a future direct-inode
        // writer appears, it must define the handle semantics explicitly.
        Err(errno!(
            EOPNOTSUPP,
            "virtiofs inode write_at without an open file handle is not supported"
        ))
    }

    fn readdir_at(&self, offset: usize, visitor: &mut dyn DirentVisitor) -> Result<usize> {
        let fs = self.fs_ref();
        let open_out = fs
            .session()
            .do_fuse_op(self.nodeid(), OpendirOperation::new(OpenReq::new(0)))?;

        let dir_handle = VirtioFsOpenHandle::new(
            open_out.fh(),
            self.nodeid(),
            AccessMode::O_RDONLY,
            StatusFlags::empty(),
            open_out.open_flags(),
            self.fs.clone(),
            ReleaseOptions::new(ReleaseKind::Directory, ReleaseFlags::empty()),
        );

        if !dir_handle
            .open_flags()
            .contains(FuseOpenFlags::FOPEN_KEEP_CACHE)
        {
            self.invalidate_whole_page_cache()?;
        }

        // FIXME: `readdir_at` exposes the delta-based interface, while
        // FUSE readdir offsets are opaque continuation cookies.
        // FIXME: `readdir_at` should pass current status flags to the
        // filesystem backend. The `FileOps` interface currently does not
        // expose them, so `FUSE_READDIR` uses the transient handle flags.
        self.readdir(dir_handle.fh(), offset, dir_handle.file_flags(), visitor)
    }
}

impl From<DirentType> for InodeType {
    fn from(type_: DirentType) -> Self {
        match type_ {
            DirentType::Dir => InodeType::Dir,
            DirentType::Regular => InodeType::File,
            DirentType::Link => InodeType::SymLink,
            DirentType::Char => InodeType::CharDevice,
            DirentType::Block => InodeType::BlockDevice,
            DirentType::Fifo => InodeType::NamedPipe,
            DirentType::Sock => InodeType::Socket,
            DirentType::Unknown => InodeType::Unknown,
        }
    }
}
