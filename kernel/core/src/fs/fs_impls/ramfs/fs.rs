// SPDX-License-Identifier: MPL-2.0

use core::{
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use align_ext::AlignExt;
use aster_block::SECTOR_SIZE;
use aster_util::slot_vec::SlotVec;
use device_id::DeviceId;
use hashbrown::HashMap;
use ostd::{mm::VmIo, sync::RwMutexWriteGuard};

use super::{memfd::MemfdInode, xattr::RamXattr, *};
use crate::{
    device::{self, DeviceType},
    fs::{
        file::{AccessMode, InodeMode, InodeType, PerOpenFileOps, StatusFlags, mkmod},
        pipe::Pipe,
        pseudofs::AnonDeviceId,
        utils::{self, CStr256, DirentVisitor},
        vfs::{
            file_system::{FileSystem, FsEventSubscriberStats, SuperBlock},
            inode::{
                Extension, FallocMode, FileOps, HardLinkability, Inode, Metadata, MknodType,
                RenameMode, RevalidationPolicy, SymbolicLink,
            },
            path::{Dentry, is_dot, is_dot_or_dotdot, is_dotdot},
            registry::{FsCreationCtx, FsProperties, FsType},
            xattr::{XattrName, XattrNamespace, XattrSetFlags},
        },
    },
    prelude::*,
    process::{Gid, Uid},
    time::clocks::RealTimeCoarseClock,
    util::ReadWithLen,
    vm::page_cache::{PageCache, Vmo},
};

/// A volatile file system whose data and metadata exists only in memory.
pub(crate) struct RamFs {
    name: &'static str,
    _anon_device_id: AnonDeviceId,
    revalidation_policy: RevalidationPolicy,
    /// The super block
    sb: SuperBlock,
    /// Root inode
    root: Arc<RamInode>,
    /// An inode allocator
    inode_allocator: AtomicU64,
    /// FS event subscriber stats for this file system
    fs_event_subscriber_stats: FsEventSubscriberStats,
}

impl RamFs {
    pub(crate) fn new() -> Arc<Self> {
        Self::new_internal("ramfs")
    }

    pub(in crate::fs) fn new_rootfs() -> Arc<Self> {
        Self::new_internal("rootfs")
    }

    pub(in crate::fs) fn new_with_sb(
        name: &'static str,
        anon_device_id: AnonDeviceId,
        sb: SuperBlock,
        revalidation_policy: RevalidationPolicy,
    ) -> Arc<Self> {
        let root_dev_id = anon_device_id.id();
        Arc::new_cyclic(move |weak_fs| Self {
            name,
            _anon_device_id: anon_device_id,
            revalidation_policy,
            sb,
            root: Arc::new_cyclic(|weak_root| RamInode {
                inner: Inner::new_dir(weak_root.clone(), weak_root.clone()),
                metadata: Mutex::new(InodeMeta::new_dir(
                    mkmod!(a+rx, u+w),
                    Uid::new_root(),
                    Gid::new_root(),
                )),
                ino: ROOT_INO,
                typ: InodeType::Dir,
                dir_revalidation_policy: revalidation_policy,
                this: weak_root.clone(),
                fs: weak_fs.clone(),
                container_dev_id: root_dev_id,
                extension: Extension::new(),
                to_be_revalidated: false,
                xattr: RamXattr::new(),
            }),
            inode_allocator: AtomicU64::new(ROOT_INO + 1),
            fs_event_subscriber_stats: FsEventSubscriberStats::new(),
        })
    }

    fn new_internal(name: &'static str) -> Arc<Self> {
        let anon_device_id = AnonDeviceId::acquire().expect("no device ID is available for ramfs");
        let sb = SuperBlock::new(RAMFS_MAGIC, BLOCK_SIZE, NAME_MAX, anon_device_id.id());
        Self::new_with_sb(name, anon_device_id, sb, RevalidationPolicy::empty())
    }

    fn alloc_id(&self) -> u64 {
        self.inode_allocator.fetch_add(1, Ordering::Relaxed)
    }
}

impl FileSystem for RamFs {
    fn name(&self) -> &'static str {
        self.name
    }

    fn sync(&self) -> Result<()> {
        // do nothing
        Ok(())
    }

    fn root_inode(&self) -> Arc<dyn Inode> {
        self.root.clone()
    }

    fn sb(&self) -> SuperBlock {
        self.sb.clone()
    }

    fn max_name_len(&self) -> usize {
        self.sb.namelen
    }

    fn fs_event_subscriber_stats(&self) -> &FsEventSubscriberStats {
        &self.fs_event_subscriber_stats
    }
}

/// An inode of `RamFs`.
pub(in crate::fs::fs_impls) struct RamInode {
    /// Inode inner specifics
    inner: Inner,
    /// Inode metadata
    metadata: Mutex<InodeMeta>,
    /// Inode number
    ino: u64,
    /// Type of the inode
    typ: InodeType,
    /// Directory-entry revalidation policy inherited from the filesystem.
    dir_revalidation_policy: RevalidationPolicy,
    /// Reference to self
    this: Weak<RamInode>,
    /// Reference to fs
    fs: Weak<RamFs>,
    /// Device ID.
    ///
    /// Detached inodes such as `memfd` store it directly
    /// because they do not have a valid fs reference.
    container_dev_id: DeviceId,
    /// Extensions
    extension: Extension,
    /// Whether this inode should be revalidated during VFS path lookup.
    ///
    /// Such inodes may be created or removed without updating VFS dentry
    /// caches. Filesystems that enable directory-entry revalidation use this
    /// marker to avoid trusting cached positive dentries for these inodes.
    to_be_revalidated: bool,
    /// Extended attributes
    xattr: RamXattr,
}

/// Inode inner specifics.
enum Inner {
    Dir(RwMutex<DirEntry>),
    File(Mutex<PageCache>),
    SymLink(Mutex<String>),
    BlockDevice(u64),
    CharDevice(u64),
    Socket,
    NamedPipe(Pipe),
}

pub(super) enum ToBeRevalidated {
    No,
    Yes,
}

impl ToBeRevalidated {
    fn as_bool(&self) -> bool {
        matches!(self, Self::Yes)
    }
}

impl Inner {
    pub(self) fn new_dir(this: Weak<RamInode>, parent: Weak<RamInode>) -> Self {
        Self::Dir(RwMutex::new(DirEntry::new(this, parent)))
    }

    pub(self) fn new_file() -> Self {
        Self::File(Mutex::new(PageCache::new_anon(0).unwrap()))
    }

    pub(self) fn new_symlink(target: &str) -> Self {
        Self::SymLink(Mutex::new(String::from(target)))
    }

    pub(self) fn new_block_device(dev_id: u64) -> Self {
        Self::BlockDevice(dev_id)
    }

    pub(self) fn new_char_device(dev_id: u64) -> Self {
        Self::CharDevice(dev_id)
    }

    pub(self) fn new_socket() -> Self {
        Self::Socket
    }

    pub(self) fn new_named_pipe() -> Self {
        Self::NamedPipe(Pipe::new())
    }

    pub(self) fn new_file_in_memfd() -> Self {
        Self::File(Mutex::new(PageCache::new_anon(0).unwrap()))
    }

    fn as_direntry(&self) -> Option<&RwMutex<DirEntry>> {
        match self {
            Self::Dir(dir_entry) => Some(dir_entry),
            _ => None,
        }
    }

    fn as_file(&self) -> Option<&Mutex<PageCache>> {
        match self {
            Self::File(page_cache) => Some(page_cache),
            _ => None,
        }
    }

    fn as_symlink(&self) -> Option<&Mutex<String>> {
        match self {
            Self::SymLink(link) => Some(link),
            _ => None,
        }
    }

    fn device_id(&self) -> Option<u64> {
        match self {
            Self::BlockDevice(dev_id) | Self::CharDevice(dev_id) => Some(*dev_id),
            _ => None,
        }
    }

    fn device_type(&self) -> Option<DeviceType> {
        match self {
            Self::BlockDevice(_) => Some(DeviceType::Block),
            Self::CharDevice(_) => Some(DeviceType::Char),
            _ => None,
        }
    }

    fn open(
        &self,
        access_mode: AccessMode,
        status_flags: StatusFlags,
    ) -> Option<Result<Box<dyn PerOpenFileOps>>> {
        match self {
            Self::BlockDevice(device_id) | Self::CharDevice(device_id) => {
                let Some(device_id) = DeviceId::from_encoded_u64(*device_id) else {
                    return Some(Err(errno!(ENODEV, "the device ID is invalid",)));
                };

                let device_type = self.device_type().unwrap();
                let Some(device) = device::lookup(device_type, device_id) else {
                    return Some(Err(
                        errno!(ENODEV, "the required device ID does not exist",),
                    ));
                };

                Some(device.open())
            }
            Self::NamedPipe(pipe) => Some(pipe.open_named(access_mode, status_flags)),
            _ => None,
        }
    }
}

/// Inode metadata.
#[derive(Clone, Copy, Debug)]
struct InodeMeta {
    size: usize,
    blocks: usize,
    atime: Duration,
    mtime: Duration,
    ctime: Duration,
    mode: InodeMode,
    nlinks: usize,
    /// Whether the inode may get a hard link while it has none.
    ///
    /// This is true only for a temporary file that was created hard-linkable
    /// and has not been linked yet.
    linkable_without_links: bool,
    uid: Uid,
    gid: Gid,
}

impl InodeMeta {
    pub(crate) fn new(mode: InodeMode, uid: Uid, gid: Gid) -> Self {
        let now = now();
        Self {
            size: 0,
            blocks: 0,
            atime: now,
            mtime: now,
            ctime: now,
            mode,
            nlinks: 1,
            linkable_without_links: false,
            uid,
            gid,
        }
    }

    pub(crate) fn new_dir(mode: InodeMode, uid: Uid, gid: Gid) -> Self {
        let now = now();
        Self {
            size: NUM_SPECIAL_ENTRIES,
            blocks: 1,
            atime: now,
            mtime: now,
            ctime: now,
            mode,
            nlinks: NUM_SPECIAL_ENTRIES,
            linkable_without_links: false,
            uid,
            gid,
        }
    }

    pub(crate) fn new_tmpfile(
        mode: InodeMode,
        uid: Uid,
        gid: Gid,
        hard_linkability: HardLinkability,
    ) -> Self {
        let mut meta = Self::new(mode, uid, gid);
        meta.nlinks = 0;
        meta.linkable_without_links = hard_linkability == HardLinkability::Linkable;
        meta
    }

    pub(crate) fn resize(&mut self, new_size: usize) {
        self.size = new_size;
        self.blocks = new_size.align_up(BLOCK_SIZE) / BLOCK_SIZE;
    }

    pub(crate) fn inc_size(&mut self) {
        self.size += 1;
        self.blocks = self.size.align_up(BLOCK_SIZE) / BLOCK_SIZE;
    }

    pub(crate) fn dec_size(&mut self) {
        debug_assert!(self.size > 0);
        self.size -= 1;
        self.blocks = self.size.align_up(BLOCK_SIZE) / BLOCK_SIZE;
    }

    pub(crate) fn nr_sectors_allocated(&self) -> usize {
        self.blocks
            .checked_mul(BLOCK_SIZE / SECTOR_SIZE)
            .expect("ramfs allocated sector count overflow")
    }

    pub(crate) fn set_atime(&mut self, time: Duration) {
        self.atime = time;
    }

    pub(crate) fn set_mtime(&mut self, time: Duration) {
        self.mtime = time;
    }

    pub(crate) fn set_ctime(&mut self, time: Duration) {
        self.ctime = time;
    }

    pub(crate) fn inc_nlinks(&mut self) {
        self.nlinks += 1;
    }

    /// Increments the link count for a new hard link to the inode.
    ///
    /// Fails with `ENOENT` if the inode has no links and may not get one.
    pub(crate) fn check_and_inc_nlinks(&mut self) -> Result<()> {
        if self.nlinks == 0 && !self.linkable_without_links {
            return Err(errno!(ENOENT, "the inode has no links"));
        }
        self.linkable_without_links = false;
        self.inc_nlinks();
        Ok(())
    }

    pub(crate) fn dec_nlinks(&mut self) {
        debug_assert!(self.nlinks > 0);
        self.nlinks -= 1;
    }
}

/// Represents a directory entry within a `RamInode`.
struct DirEntry {
    children: SlotVec<(CStr256, Arc<RamInode>)>,
    idx_map: HashMap<CStr256, usize>, // Used to accelerate indexing in `children`
    this: Weak<RamInode>,
    parent: Weak<RamInode>,
}

// Every directory has two special entries: "." and "..".
const NUM_SPECIAL_ENTRIES: usize = 2;

impl DirEntry {
    fn new(this: Weak<RamInode>, parent: Weak<RamInode>) -> Self {
        Self {
            children: SlotVec::new(),
            idx_map: HashMap::new(),
            this,
            parent,
        }
    }

    fn set_parent(&mut self, parent: Weak<RamInode>) {
        self.parent = parent;
    }

    fn contains_entry(&self, name: &str) -> bool {
        if is_dot_or_dotdot(name) {
            true
        } else {
            self.idx_map.contains_key(name.as_bytes())
        }
    }

    fn get_entry(&self, name: &str) -> Option<(usize, Arc<RamInode>)> {
        if is_dot(name) {
            Some((0, self.this.upgrade().unwrap()))
        } else if is_dotdot(name) {
            Some((1, self.parent.upgrade().unwrap()))
        } else {
            let idx = *self.idx_map.get(name.as_bytes())?;
            let target_inode = self
                .children
                .get(idx)
                .map(|(name_cstr256, inode)| {
                    debug_assert_eq!(name, name_cstr256.as_str().unwrap());
                    inode.clone()
                })
                .unwrap();
            Some((idx + NUM_SPECIAL_ENTRIES, target_inode))
        }
    }

    /// Checks that the entry `child_name` refers to `child`,
    /// or that there is no entry `child_name` if `child` is `None`.
    fn validate_child(&self, child_name: &str, child: Option<&RamInode>) -> Result<()> {
        let current_ino = self.get_entry(child_name).map(|(_, inode)| inode.ino);
        if current_ino != child.map(|child| child.ino) {
            return Err(errno!(ENOENT, "the entry has changed"));
        }
        Ok(())
    }

    fn append_entry(&mut self, name: &str, inode: Arc<RamInode>) -> usize {
        let name = CStr256::from_str_truncated(name);
        let idx = self.children.put((name, inode));
        self.idx_map.insert(name, idx);
        idx
    }

    fn remove_entry(&mut self, idx: usize) -> Option<(CStr256, Arc<RamInode>)> {
        assert!(idx >= NUM_SPECIAL_ENTRIES);
        let removed = self.children.remove(idx - NUM_SPECIAL_ENTRIES)?;
        self.idx_map.remove(&removed.0);
        Some(removed)
    }

    fn substitute_entry(
        &mut self,
        idx: usize,
        new_entry: (CStr256, Arc<RamInode>),
    ) -> Option<(CStr256, Arc<RamInode>)> {
        assert!(idx >= NUM_SPECIAL_ENTRIES);
        let new_name = new_entry.0;
        let idx_children = idx - NUM_SPECIAL_ENTRIES;

        let substitute = self.children.put_at(idx_children, new_entry)?;
        let removed = self.idx_map.remove(&substitute.0);
        debug_assert_eq!(removed.unwrap(), idx_children);
        self.idx_map.insert(new_name, idx_children);
        Some(substitute)
    }

    fn exchange_entry_inodes(&mut self, idx_a: usize, idx_b: usize) {
        assert!(idx_a >= NUM_SPECIAL_ENTRIES && idx_b >= NUM_SPECIAL_ENTRIES);
        let child_idx_a = idx_a - NUM_SPECIAL_ENTRIES;
        let child_idx_b = idx_b - NUM_SPECIAL_ENTRIES;

        let (name_a, inode_a) = self.children.remove(child_idx_a).unwrap();
        let (name_b, inode_b) = self.children.remove(child_idx_b).unwrap();

        self.children.put_at(child_idx_a, (name_a, inode_b));
        self.children.put_at(child_idx_b, (name_b, inode_a));
    }

    fn visit_entry(&self, idx: usize, visitor: &mut dyn DirentVisitor) -> Result<usize> {
        // The visitor's offset is where the next directory read should resume.
        let try_visit = |idx: &mut usize, visitor: &mut dyn DirentVisitor| -> Result<()> {
            // Read the two special entries("." and "..").
            if *idx == 0 {
                let this_inode = self.this.upgrade().unwrap();
                visitor.visit(".", this_inode.ino, this_inode.typ, *idx + 1)?;
                *idx += 1;
            }
            if *idx == 1 {
                let parent_inode = self.parent.upgrade().unwrap();
                visitor.visit("..", parent_inode.ino, parent_inode.typ, *idx + 1)?;
                *idx += 1;
            }
            // Read the normal child entries.
            let start_idx = *idx;
            for (offset_children, (name, child)) in self
                .children
                .idxes_and_items()
                .skip_while(|(offset, _)| offset + NUM_SPECIAL_ENTRIES < start_idx)
            {
                let offset = offset_children + NUM_SPECIAL_ENTRIES;
                visitor.visit(name.as_str().unwrap(), child.ino, child.typ, offset + 1)?;
                *idx = offset + 1;
            }
            Ok(())
        };

        let mut iterate_idx = idx;
        match try_visit(&mut iterate_idx, visitor) {
            Err(e) if idx == iterate_idx => Err(e),
            _ => Ok(iterate_idx - idx),
        }
    }

    fn is_empty_children(&self) -> bool {
        self.children.is_empty()
    }
}

impl RamInode {
    fn new_dir(
        fs: &Arc<RamFs>,
        mode: InodeMode,
        uid: Uid,
        gid: Gid,
        parent: &Weak<RamInode>,
        to_be_revalidated: ToBeRevalidated,
    ) -> Arc<Self> {
        Arc::new_cyclic(|weak_self| RamInode {
            inner: Inner::new_dir(weak_self.clone(), parent.clone()),
            metadata: Mutex::new(InodeMeta::new_dir(mode, uid, gid)),
            ino: fs.alloc_id(),
            typ: InodeType::Dir,
            dir_revalidation_policy: fs.revalidation_policy,
            this: weak_self.clone(),
            fs: Arc::downgrade(fs),
            container_dev_id: fs.sb.container_dev_id,
            extension: Extension::new(),
            to_be_revalidated: to_be_revalidated.as_bool(),
            xattr: RamXattr::new(),
        })
    }

    fn new_file(
        fs: &Arc<RamFs>,
        mode: InodeMode,
        uid: Uid,
        gid: Gid,
        to_be_revalidated: ToBeRevalidated,
    ) -> Arc<Self> {
        Arc::new_cyclic(|weak_self| RamInode {
            inner: Inner::new_file(),
            metadata: Mutex::new(InodeMeta::new(mode, uid, gid)),
            ino: fs.alloc_id(),
            typ: InodeType::File,
            dir_revalidation_policy: RevalidationPolicy::empty(),
            this: weak_self.clone(),
            fs: Arc::downgrade(fs),
            container_dev_id: fs.sb.container_dev_id,
            extension: Extension::new(),
            to_be_revalidated: to_be_revalidated.as_bool(),
            xattr: RamXattr::new(),
        })
    }

    fn new_tmpfile(
        fs: &Arc<RamFs>,
        mode: InodeMode,
        uid: Uid,
        gid: Gid,
        hard_linkability: HardLinkability,
        to_be_revalidated: ToBeRevalidated,
    ) -> Arc<Self> {
        Arc::new_cyclic(|weak_self| RamInode {
            inner: Inner::new_file(),
            metadata: Mutex::new(InodeMeta::new_tmpfile(mode, uid, gid, hard_linkability)),
            ino: fs.alloc_id(),
            typ: InodeType::File,
            dir_revalidation_policy: RevalidationPolicy::empty(),
            this: weak_self.clone(),
            fs: Arc::downgrade(fs),
            container_dev_id: fs.sb.container_dev_id,
            extension: Extension::new(),
            to_be_revalidated: to_be_revalidated.as_bool(),
            xattr: RamXattr::new(),
        })
    }

    /// Creates a `RamInode` that is detached from any `RamFs`, and resides in a `MemfdInode`.
    pub(super) fn new_file_detached_in_memfd(
        weak_self: &Weak<MemfdInode>,
        dev_id: DeviceId,
        mode: InodeMode,
        uid: Uid,
        gid: Gid,
    ) -> Self {
        Self {
            inner: Inner::new_file_in_memfd(),
            metadata: Mutex::new(InodeMeta::new(mode, uid, gid)),
            ino: weak_self.as_ptr() as u64,
            typ: InodeType::File,
            dir_revalidation_policy: RevalidationPolicy::empty(),
            this: Weak::new(),
            fs: Weak::new(),
            container_dev_id: dev_id,
            extension: Extension::new(),
            to_be_revalidated: false,
            xattr: RamXattr::new(),
        }
    }

    fn new_symlink(
        fs: &Arc<RamFs>,
        mode: InodeMode,
        uid: Uid,
        gid: Gid,
        target: &str,
        to_be_revalidated: ToBeRevalidated,
    ) -> Arc<Self> {
        Arc::new_cyclic(|weak_self| RamInode {
            inner: Inner::new_symlink(target),
            metadata: Mutex::new({
                let mut metadata = InodeMeta::new(mode, uid, gid);
                metadata.size = target.len();
                metadata
            }),
            ino: fs.alloc_id(),
            typ: InodeType::SymLink,
            dir_revalidation_policy: RevalidationPolicy::empty(),
            this: weak_self.clone(),
            fs: Arc::downgrade(fs),
            container_dev_id: fs.sb.container_dev_id,
            extension: Extension::new(),
            to_be_revalidated: to_be_revalidated.as_bool(),
            xattr: RamXattr::new(),
        })
    }

    fn new_device(
        fs: &Arc<RamFs>,
        mode: InodeMode,
        uid: Uid,
        gid: Gid,
        dev_type: DeviceType,
        dev_id: u64,
        to_be_revalidated: ToBeRevalidated,
    ) -> Arc<Self> {
        let inner = match dev_type {
            DeviceType::Block => Inner::new_block_device(dev_id),
            DeviceType::Char => Inner::new_char_device(dev_id),
        };

        Arc::new_cyclic(|weak_self| RamInode {
            inner,
            metadata: Mutex::new(InodeMeta::new(mode, uid, gid)),
            ino: fs.alloc_id(),
            typ: dev_type.into(),
            dir_revalidation_policy: RevalidationPolicy::empty(),
            this: weak_self.clone(),
            fs: Arc::downgrade(fs),
            container_dev_id: fs.sb.container_dev_id,
            extension: Extension::new(),
            to_be_revalidated: to_be_revalidated.as_bool(),
            xattr: RamXattr::new(),
        })
    }

    fn new_socket(
        fs: &Arc<RamFs>,
        mode: InodeMode,
        uid: Uid,
        gid: Gid,
        to_be_revalidated: ToBeRevalidated,
    ) -> Arc<Self> {
        Arc::new_cyclic(|weak_self| RamInode {
            inner: Inner::new_socket(),
            metadata: Mutex::new(InodeMeta::new(mode, uid, gid)),
            ino: fs.alloc_id(),
            typ: InodeType::Socket,
            dir_revalidation_policy: RevalidationPolicy::empty(),
            this: weak_self.clone(),
            fs: Arc::downgrade(fs),
            container_dev_id: fs.sb.container_dev_id,
            extension: Extension::new(),
            to_be_revalidated: to_be_revalidated.as_bool(),
            xattr: RamXattr::new(),
        })
    }

    fn new_named_pipe(
        fs: &Arc<RamFs>,
        mode: InodeMode,
        uid: Uid,
        gid: Gid,
        to_be_revalidated: ToBeRevalidated,
    ) -> Arc<Self> {
        Arc::new_cyclic(|weak_self| RamInode {
            inner: Inner::new_named_pipe(),
            metadata: Mutex::new(InodeMeta::new(mode, uid, gid)),
            ino: fs.alloc_id(),
            typ: InodeType::NamedPipe,
            dir_revalidation_policy: RevalidationPolicy::empty(),
            this: weak_self.clone(),
            fs: Arc::downgrade(fs),
            container_dev_id: fs.sb.container_dev_id,
            extension: Extension::new(),
            to_be_revalidated: to_be_revalidated.as_bool(),
            xattr: RamXattr::new(),
        })
    }

    fn find(&self, name: &str) -> Result<Arc<Self>> {
        if self.typ != InodeType::Dir {
            return Err(errno!(ENOTDIR, "self is not dir"));
        }

        let (_, inode) = self
            .inner
            .as_direntry()
            .unwrap()
            .read()
            .get_entry(name)
            .ok_or(errno!(ENOENT))?;
        Ok(inode)
    }

    fn set_parent_if_dir(&self, parent: Weak<RamInode>) {
        if self.typ != InodeType::Dir {
            return;
        }

        self.inner.as_direntry().unwrap().write().set_parent(parent);
    }
}

impl RamInode {
    pub(in crate::fs::fs_impls) fn to_be_revalidated(&self) -> bool {
        self.to_be_revalidated
    }

    /// Creates a directory whose dentries must be revalidated.
    pub(in crate::fs::fs_impls) fn mkdir_with_revalidation(
        &self,
        name: &str,
        mode: InodeMode,
    ) -> Result<Arc<dyn Inode>> {
        self.create_impl(name, InodeType::Dir, mode, None, ToBeRevalidated::Yes)
    }

    /// Creates a device inode whose dentry must be revalidated.
    pub(in crate::fs::fs_impls) fn mknod_with_revalidation(
        &self,
        name: &str,
        mode: InodeMode,
        type_: MknodType,
    ) -> Result<Arc<dyn Inode>> {
        self.mknod_impl(name, mode, type_, ToBeRevalidated::Yes)
    }

    /// Unlinks entry `name` if `predicate` returns true for the target inode.
    ///
    /// The predicate is called while the parent directory is locked.
    /// The result distinguishes the following outcomes:
    ///
    /// - `Ok(true)` if the entry is unlinked;
    /// - `Ok(false)` if the predicate returns false;
    /// - `Err(error)` if the unlink operation fails.
    pub(in crate::fs::fs_impls) fn unlink_if<F>(&self, name: &str, predicate: F) -> Result<bool>
    where
        F: FnOnce(&Self) -> bool,
    {
        if is_dot_or_dotdot(name) {
            return Err(errno!(EISDIR, "unlink . or .."));
        }
        if self.typ != InodeType::Dir {
            return Err(errno!(ENOTDIR, "self is not dir"));
        }

        self.unlink_impl(name, predicate)
    }

    fn unlink_impl<F>(&self, name: &str, predicate: F) -> Result<bool>
    where
        F: FnOnce(&Self) -> bool,
    {
        // When we got the lock, the directory may have been modified by another thread.
        let mut self_dir = self.inner.as_direntry().unwrap().write();
        let (idx, target) = self_dir.get_entry(name).ok_or(errno!(ENOENT))?;
        if target.typ == InodeType::Dir {
            return Err(errno!(EISDIR, "unlink on dir"));
        }
        if !predicate(&target) {
            return Ok(false);
        }
        self_dir.remove_entry(idx);
        drop(self_dir);

        let now = now();
        let mut self_meta = self.metadata.lock();
        self_meta.dec_size();
        self_meta.set_mtime(now);
        self_meta.set_ctime(now);
        drop(self_meta);
        let mut target_meta = target.metadata.lock();
        target_meta.dec_nlinks();
        target_meta.set_ctime(now);

        Ok(true)
    }

    /// Removes directory entry `name` if `predicate` returns true for the target inode.
    ///
    /// The predicate is called while the parent and target directories are locked.
    /// The result distinguishes the following outcomes:
    ///
    /// - `Ok(true)` if the directory is removed;
    /// - `Ok(false)` if the predicate returns false;
    /// - `Err(error)` if the removal operation fails.
    pub(in crate::fs::fs_impls) fn rmdir_if<F>(&self, name: &str, predicate: F) -> Result<bool>
    where
        F: FnOnce(&Self) -> bool,
    {
        if is_dot(name) {
            return Err(errno!(EINVAL, "rmdir on ."));
        }
        if is_dotdot(name) {
            return Err(errno!(ENOTEMPTY, "rmdir on .."));
        }
        if self.typ != InodeType::Dir {
            return Err(errno!(ENOTDIR, "self is not dir"));
        }

        let target = self.find(name)?;
        self.rmdir_impl(name, &target, predicate)
    }

    fn rmdir_impl<F>(&self, name: &str, target: &Self, predicate: F) -> Result<bool>
    where
        F: FnOnce(&Self) -> bool,
    {
        if target.typ != InodeType::Dir {
            return Err(errno!(ENOTDIR, "rmdir on not dir"));
        }

        // When we got the lock, the directory may have been modified by another thread.
        let [self_dir, target_dir] = write_lock_direntries_by_ino([
            Some((self.ino, self.inner.as_direntry().unwrap())),
            Some((target.ino, target.inner.as_direntry().unwrap())),
        ]);
        let (mut self_dir, target_dir) = (self_dir.unwrap(), target_dir.unwrap());
        if !target_dir.is_empty_children() {
            return Err(errno!(ENOTEMPTY, "dir not empty"));
        }
        let Some((idx, current)) = self_dir.get_entry(name) else {
            return Err(errno!(ENOENT));
        };
        if !core::ptr::eq(&*current, target) {
            return Err(errno!(ENOENT));
        }
        if !predicate(target) {
            return Ok(false);
        }
        self_dir.remove_entry(idx);

        // Drop the link count while `target_dir` is still locked, so that
        // `check_dir_not_removed` sees it under the same lock.
        let mut target_meta = target.metadata.lock();
        target_meta.dec_nlinks();
        target_meta.dec_nlinks();
        drop(target_meta);
        drop(self_dir);
        drop(target_dir);

        let now = now();
        let mut self_meta = self.metadata.lock();
        self_meta.dec_size();
        self_meta.dec_nlinks();
        self_meta.set_mtime(now);
        self_meta.set_ctime(now);

        Ok(true)
    }

    fn create_impl(
        &self,
        name: &str,
        type_: InodeType,
        mode: InodeMode,
        symlink_target: Option<&str>,
        to_be_revalidated: ToBeRevalidated,
    ) -> Result<Arc<dyn Inode>> {
        if self.typ != InodeType::Dir {
            return Err(errno!(ENOTDIR, "self is not dir"));
        }

        let mut self_dir = self.inner.as_direntry().unwrap().write();
        self.check_dir_not_removed()?;
        if self_dir.contains_entry(name) {
            return Err(errno!(EEXIST, "entry exists"));
        }

        let fs = self.fs.upgrade().unwrap();
        let (uid, gid) = utils::current_fs_ids();
        let new_inode = match type_ {
            InodeType::File => RamInode::new_file(&fs, mode, uid, gid, to_be_revalidated),
            InodeType::Socket => RamInode::new_socket(&fs, mode, uid, gid, to_be_revalidated),
            InodeType::Dir => RamInode::new_dir(&fs, mode, uid, gid, &self.this, to_be_revalidated),
            InodeType::SymLink => RamInode::new_symlink(
                &fs,
                mode,
                uid,
                gid,
                symlink_target.expect("a symlink target must be provided"),
                to_be_revalidated,
            ),
            _ => panic!("unsupported inode type"),
        };

        self_dir.append_entry(name, new_inode.clone());
        drop(self_dir);

        let now = now();
        let mut inode_meta = self.metadata.lock();
        inode_meta.set_mtime(now);
        inode_meta.set_ctime(now);
        inode_meta.inc_size();
        if type_ == InodeType::Dir {
            inode_meta.inc_nlinks();
        }

        Ok(new_inode)
    }

    fn mknod_impl(
        &self,
        name: &str,
        mode: InodeMode,
        type_: MknodType,
        to_be_revalidated: ToBeRevalidated,
    ) -> Result<Arc<dyn Inode>> {
        if self.typ != InodeType::Dir {
            return Err(errno!(ENOTDIR, "self is not dir"));
        }

        let mut self_dir = self.inner.as_direntry().unwrap().write();
        self.check_dir_not_removed()?;
        if self_dir.contains_entry(name) {
            return Err(errno!(EEXIST, "entry exists"));
        }

        let (uid, gid) = utils::current_fs_ids();
        let new_inode = match type_ {
            MknodType::CharDevice(dev_id) | MknodType::BlockDevice(dev_id) => {
                let dev_type = type_.device_type().unwrap();
                RamInode::new_device(
                    &self.fs.upgrade().unwrap(),
                    mode,
                    uid,
                    gid,
                    dev_type,
                    dev_id,
                    to_be_revalidated,
                )
            }
            MknodType::NamedPipe => RamInode::new_named_pipe(
                &self.fs.upgrade().unwrap(),
                mode,
                uid,
                gid,
                to_be_revalidated,
            ),
        };

        self_dir.append_entry(name, new_inode.clone());
        drop(self_dir);

        let now = now();
        let mut inode_meta = self.metadata.lock();
        inode_meta.set_mtime(now);
        inode_meta.set_ctime(now);
        inode_meta.inc_size();

        Ok(new_inode)
    }

    /// Returns `ENOENT` if this directory has been removed.
    ///
    /// `rmdir`, and `rename` when it replaces a directory, drop the link count
    /// of the directory to zero while holding the lock on the directory's entries,
    /// so the caller must hold that lock too.
    fn check_dir_not_removed(&self) -> Result<()> {
        if self.metadata.lock().nlinks == 0 {
            return Err(errno!(ENOENT, "the directory has been removed"));
        }
        Ok(())
    }

    fn resize_impl(&self, new_size: usize) -> Result<()> {
        if self.typ == InodeType::Dir {
            return Err(errno!(EISDIR, "the inode is a directory"));
        }
        if self.typ != InodeType::File {
            return Err(errno!(EINVAL, "the inode is not a regular file"));
        }
        if new_size > MAX_FILE_SIZE {
            return Err(errno!(EFBIG, "the file size exceeds the maximum"));
        }

        let mut page_cache = self.inner.as_file().unwrap().lock();
        let mut inode_meta = self.metadata.lock();
        let file_size = inode_meta.size;
        if file_size == new_size {
            return Ok(());
        }
        let now = now();
        inode_meta.set_mtime(now);
        inode_meta.set_ctime(now);

        if new_size > file_size {
            inode_meta.resize(new_size);
            drop(inode_meta);
            page_cache.resize(new_size, file_size)?;
        } else {
            drop(inode_meta);
            page_cache.resize(new_size, file_size)?;
            self.metadata.lock().resize(new_size);
        }

        Ok(())
    }
}

impl FileOps for RamInode {
    fn read_at(
        &self,
        offset: usize,
        writer: &mut VmWriter,
        _status_flags: StatusFlags,
    ) -> Result<usize> {
        let read_len = match &self.inner {
            Inner::File(page_cache) => {
                // Lock before reading the size or the `resize` may shrink the cache.
                let page_cache = page_cache.lock();
                let (offset, read_len) = {
                    let file_size = self.size();
                    let start = file_size.min(offset);
                    let end = file_size.min(offset + writer.avail());
                    (start, end - start)
                };
                page_cache.read_with_len(offset, writer, read_len)?;
                read_len
            }
            _ => return Err(errno!(EISDIR, "read is not supported")),
        };

        if self.typ == InodeType::File {
            self.metadata.lock().set_atime(now());
        }
        Ok(read_len)
    }

    fn write_at(
        &self,
        offset: usize,
        reader: &mut VmReader,
        _status_flags: StatusFlags,
    ) -> Result<usize> {
        let written_len = match self.typ {
            InodeType::File => {
                let write_len = reader.remain();
                // An empty write must leave file data and metadata unchanged.
                if write_len == 0 {
                    return Ok(0);
                }

                let now = now();

                let mut page_cache = self.inner.as_file().unwrap().lock();

                let mut inode_meta = self.metadata.lock();
                let file_size = inode_meta.size;
                if offset >= MAX_FILE_SIZE {
                    return Err(errno!(EFBIG, "the file size exceeds the maximum"));
                }
                let write_len = write_len.min(MAX_FILE_SIZE - offset);
                let new_size = offset + write_len;
                let should_expand_size = new_size > file_size;
                let new_size_aligned = new_size.align_up(BLOCK_SIZE);
                inode_meta.set_mtime(now);
                inode_meta.set_ctime(now);
                if should_expand_size {
                    inode_meta.size = new_size;
                    inode_meta.blocks = new_size_aligned / BLOCK_SIZE;
                }
                drop(inode_meta);

                if should_expand_size {
                    page_cache.resize(new_size_aligned, file_size)?;
                }
                let mut limited_reader = reader.clone();
                let result = page_cache.write(offset, limited_reader.limit(write_len));
                reader.skip(write_len - limited_reader.remain());
                result?;

                write_len
            }
            _ => return Err(errno!(EISDIR, "write is not supported")),
        };
        Ok(written_len)
    }

    fn readdir_at(&self, offset: usize, visitor: &mut dyn DirentVisitor) -> Result<usize> {
        if self.typ != InodeType::Dir {
            return Err(errno!(ENOTDIR, "self is not dir"));
        }

        let cnt = self
            .inner
            .as_direntry()
            .unwrap()
            .read()
            .visit_entry(offset, visitor)?;

        self.metadata.lock().set_atime(now());

        Ok(cnt)
    }
}

impl Inode for RamInode {
    fn page_cache(&self) -> Option<Arc<Vmo>> {
        self.inner
            .as_file()
            .map(|page_cache| page_cache.lock().as_vmo().clone())
    }

    fn size(&self) -> usize {
        self.metadata.lock().size
    }

    fn resize(&self, _self_dentry: &Dentry, new_size: usize) -> Result<()> {
        self.resize_impl(new_size)
    }

    fn atime(&self) -> Duration {
        self.metadata.lock().atime
    }

    fn set_atime(&self, _self_dentry: &Dentry, time: Duration) {
        self.metadata.lock().set_atime(time);
    }

    fn mtime(&self) -> Duration {
        self.metadata.lock().mtime
    }

    fn set_mtime(&self, _self_dentry: &Dentry, time: Duration) {
        self.metadata.lock().set_mtime(time);
    }

    fn ctime(&self) -> Duration {
        self.metadata.lock().ctime
    }

    fn set_ctime(&self, _self_dentry: &Dentry, time: Duration) {
        self.metadata.lock().set_ctime(time);
    }

    fn ino(&self) -> u64 {
        self.ino
    }

    fn type_(&self) -> InodeType {
        self.typ
    }

    fn mode(&self) -> Result<InodeMode> {
        Ok(self.metadata.lock().mode)
    }

    fn set_mode(&self, _self_dentry: &Dentry, mode: InodeMode) -> Result<()> {
        let mut inode_meta = self.metadata.lock();
        inode_meta.mode = mode;
        inode_meta.set_ctime(now());
        Ok(())
    }

    fn owner(&self) -> Result<Uid> {
        Ok(self.metadata.lock().uid)
    }

    fn set_owner(&self, _self_dentry: &Dentry, uid: Uid) -> Result<()> {
        let mut inode_meta = self.metadata.lock();
        inode_meta.uid = uid;
        inode_meta.set_ctime(now());
        Ok(())
    }

    fn group(&self) -> Result<Gid> {
        Ok(self.metadata.lock().gid)
    }

    fn set_group(&self, _self_dentry: &Dentry, gid: Gid) -> Result<()> {
        let mut inode_meta = self.metadata.lock();
        inode_meta.gid = gid;
        inode_meta.set_ctime(now());
        Ok(())
    }

    fn mknod(
        &self,
        _self_dentry: &Dentry,
        name: &str,
        mode: InodeMode,
        type_: MknodType,
    ) -> Result<Arc<dyn Inode>> {
        self.mknod_impl(name, mode, type_, ToBeRevalidated::No)
    }

    fn open(
        &self,
        _self_dentry: &Dentry,
        access_mode: AccessMode,
        status_flags: StatusFlags,
    ) -> Option<Result<Box<dyn PerOpenFileOps>>> {
        self.inner.open(access_mode, status_flags)
    }

    fn create(
        &self,
        _self_dentry: &Dentry,
        name: &str,
        type_: InodeType,
        mode: InodeMode,
    ) -> Result<Arc<dyn Inode>> {
        self.create_impl(name, type_, mode, None, ToBeRevalidated::No)
    }

    fn create_symlink(
        &self,
        _self_dentry: &Dentry,
        name: &str,
        target: &str,
        mode: InodeMode,
    ) -> Result<Arc<dyn Inode>> {
        self.create_impl(
            name,
            InodeType::SymLink,
            mode,
            Some(target),
            ToBeRevalidated::No,
        )
    }

    fn create_tmpfile(
        &self,
        _self_dentry: &Dentry,
        mode: InodeMode,
        hard_linkability: HardLinkability,
    ) -> Result<Arc<dyn Inode>> {
        if self.typ != InodeType::Dir {
            return Err(errno!(ENOTDIR, "self is not dir"));
        }

        let fs = self.fs.upgrade().unwrap();
        let (uid, gid) = utils::current_fs_ids();
        Ok(RamInode::new_tmpfile(
            &fs,
            mode,
            uid,
            gid,
            hard_linkability,
            ToBeRevalidated::No,
        ))
    }

    fn link(&self, _self_dentry: &Dentry, old_dentry: &Dentry, name: &str) -> Result<()> {
        if self.typ != InodeType::Dir {
            return Err(errno!(ENOTDIR, "self is not dir"));
        }

        let old = old_dentry.inode().downcast_ref::<RamInode>().unwrap();
        if old.typ == InodeType::Dir {
            return Err(errno!(EPERM, "old is a dir"));
        }

        let mut self_dir = self.inner.as_direntry().unwrap().write();
        self.check_dir_not_removed()?;
        if self_dir.contains_entry(name) {
            return Err(errno!(EEXIST, "entry exist"));
        }
        let now = now();

        // Add the link before exposing the new entry to concurrent lookup or unlink.
        let mut old_meta = old.metadata.lock();
        old_meta.check_and_inc_nlinks()?;
        old_meta.set_ctime(now);
        drop(old_meta);
        self_dir.append_entry(name, old.this.upgrade().unwrap());
        drop(self_dir);

        let mut self_meta = self.metadata.lock();
        self_meta.set_mtime(now);
        self_meta.set_ctime(now);
        self_meta.inc_size();

        Ok(())
    }

    fn unlink(&self, child_dentry: &Dentry) -> Result<()> {
        let target = child_dentry.inode().downcast_ref::<RamInode>().unwrap();
        let name = child_dentry.name();
        if !self.unlink_impl(&name, |entry| entry.ino == target.ino)? {
            return Err(errno!(ENOENT));
        }
        Ok(())
    }

    fn rmdir(&self, child_dentry: &Dentry) -> Result<()> {
        let target = child_dentry.inode().downcast_ref::<RamInode>().unwrap();
        let name = child_dentry.name();
        self.rmdir_impl(&name, target, |_| true)?;
        Ok(())
    }

    fn lookup(&self, name: &str) -> Result<Arc<dyn Inode>> {
        let inode = self.find(name)?;
        Ok(inode as _)
    }

    fn rename(
        &self,
        old_child_dentry: &Dentry,
        new_dir_dentry: &Dentry,
        new_name: &str,
        replaced_inode: Option<&Arc<dyn Inode>>,
        mode: RenameMode,
    ) -> Result<()> {
        let old_name = old_child_dentry.name();
        // Perform necessary checks to ensure that `dst_inode` can be replaced by `src_inode`.
        let check_replace_inode_fn =
            |src_inode: &Arc<RamInode>, dst_inode: &Arc<RamInode>| -> Result<()> {
                if src_inode.ino == dst_inode.ino {
                    return Ok(());
                }

                match (src_inode.typ, dst_inode.typ) {
                    (InodeType::Dir, InodeType::Dir) => {}
                    (InodeType::Dir, _) => {
                        return Err(errno!(ENOTDIR, "old is not dir"));
                    }
                    (_, InodeType::Dir) => {
                        return Err(errno!(EISDIR, "new is dir"));
                    }
                    _ => {}
                }
                Ok(())
            };
        // Drops the links held by the name of `dst_inode`, which has been replaced.
        // A replaced directory is empty, so it also loses the link of its `.` entry.
        let drop_replaced_links_fn = |dst_inode: &RamInode, now: Duration| {
            let mut dst_meta = dst_inode.metadata.lock();
            dst_meta.dec_nlinks();
            if dst_inode.typ == InodeType::Dir {
                dst_meta.dec_nlinks();
            }
            dst_meta.set_ctime(now);
        };

        let new_dir_inode = new_dir_dentry.inode().downcast_ref::<RamInode>().unwrap();
        // `old_inode` and `replaced_inode` are what the VFS layer found for `old_name` and
        // `new_name` under its locks. Code that changes directories without the VFS locks,
        // such as devtmpfs, may change the entries in the meantime,
        // so they are validated again under the locks below.
        let old_inode = old_child_dentry.inode().downcast_ref::<RamInode>().unwrap();
        let replaced_inode = replaced_inode.map(|inode| inode.downcast_ref::<RamInode>().unwrap());
        // A directory that is replaced is locked together with the parent directories,
        // from the check that it is empty until its link count drops,
        // so that no entry can be added to it in between.
        let replaced_dir = replaced_inode
            .filter(|inode| inode.typ == InodeType::Dir && mode != RenameMode::Exchange)
            .map(|inode| (inode.ino, inode.inner.as_direntry().unwrap()));

        // Rename in the same directory
        if self.ino == new_dir_inode.ino {
            let [self_dir, dst_dir] = write_lock_direntries_by_ino([
                Some((self.ino, self.inner.as_direntry().unwrap())),
                replaced_dir,
            ]);
            let mut self_dir = self_dir.unwrap();
            self_dir.validate_child(&old_name, Some(old_inode))?;
            self_dir.validate_child(new_name, replaced_inode)?;
            // The source is guaranteed to exist (checked by `validate_child`).
            let (src_idx, src_inode) = self_dir.get_entry(&old_name).unwrap();

            if mode == RenameMode::Exchange {
                // The destination is guaranteed to exist for `RenameMode::Exchange` (checked by VFS layer).
                let (dst_idx, dst_inode) = self_dir.get_entry(new_name).unwrap();
                self_dir.exchange_entry_inodes(src_idx, dst_idx);
                drop(self_dir);

                let now = now();
                DirChange::touch().apply(self, now);
                src_inode.metadata.lock().set_ctime(now);
                dst_inode.metadata.lock().set_ctime(now);
            } else if let Some((dst_idx, dst_inode)) = self_dir.get_entry(new_name) {
                check_replace_inode_fn(&src_inode, &dst_inode)?;
                if dst_dir.as_ref().is_some_and(|dir| !dir.is_empty_children()) {
                    return Err(errno!(ENOTEMPTY, "dir not empty"));
                }
                self_dir.remove_entry(dst_idx);
                self_dir.substitute_entry(
                    src_idx,
                    (CStr256::from_str_truncated(new_name), src_inode.clone()),
                );
                let now = now();
                drop_replaced_links_fn(&dst_inode, now);
                drop(dst_dir);
                drop(self_dir);

                DirChange::del(&src_inode).apply(self, now);
                src_inode.metadata.lock().set_ctime(now);
            } else {
                self_dir.substitute_entry(
                    src_idx,
                    (CStr256::from_str_truncated(new_name), src_inode.clone()),
                );
                drop(self_dir);

                let now = now();
                DirChange::touch().apply(self, now);
                src_inode.metadata.lock().set_ctime(now);
            }
        }
        // Or rename across different directories
        else {
            // The directory to replace is the parent of the source, so it is not empty.
            // Checking this before locking also keeps `self` from being locked twice.
            if replaced_dir.is_some_and(|(ino, _)| ino == self.ino) {
                return Err(errno!(ENOTEMPTY));
            }
            let [self_dir, target_dir, dst_dir] = write_lock_direntries_by_ino([
                Some((self.ino, self.inner.as_direntry().unwrap())),
                Some((
                    new_dir_inode.ino,
                    new_dir_inode.inner.as_direntry().unwrap(),
                )),
                replaced_dir,
            ]);
            let (mut self_dir, mut target_dir) = (self_dir.unwrap(), target_dir.unwrap());
            new_dir_inode.check_dir_not_removed()?;
            self_dir.validate_child(&old_name, Some(old_inode))?;
            target_dir.validate_child(new_name, replaced_inode)?;
            // The source is guaranteed to exist (checked by `validate_child`).
            let (src_idx, src_inode) = self_dir.get_entry(&old_name).unwrap();

            if mode == RenameMode::Exchange {
                // The destination is guaranteed to exist for `RenameMode::Exchange` (checked by VFS layer).
                let (dst_idx, dst_inode) = target_dir.get_entry(new_name).unwrap();

                self_dir.remove_entry(src_idx);
                target_dir.remove_entry(dst_idx);
                self_dir.append_entry(&old_name, dst_inode.clone());
                target_dir.append_entry(new_name, src_inode.clone());
                drop(self_dir);
                drop(target_dir);

                let now = now();
                DirChange::exchange(&src_inode, &dst_inode).apply(self, now);
                DirChange::exchange(&dst_inode, &src_inode).apply(new_dir_inode, now);
                src_inode.metadata.lock().set_ctime(now);
                dst_inode.metadata.lock().set_ctime(now);

                dst_inode.set_parent_if_dir(self.this.clone());
            } else if let Some((dst_idx, dst_inode)) = target_dir.get_entry(new_name) {
                check_replace_inode_fn(&src_inode, &dst_inode)?;
                if dst_dir.as_ref().is_some_and(|dir| !dir.is_empty_children()) {
                    return Err(errno!(ENOTEMPTY, "dir not empty"));
                }
                self_dir.remove_entry(src_idx);
                target_dir.remove_entry(dst_idx);
                target_dir.append_entry(new_name, src_inode.clone());
                let now = now();
                drop_replaced_links_fn(&dst_inode, now);
                drop(dst_dir);
                drop(self_dir);
                drop(target_dir);

                DirChange::del(&src_inode).apply(self, now);
                DirChange::exchange(&dst_inode, &src_inode).apply(new_dir_inode, now);
                src_inode.metadata.lock().set_ctime(now);
            } else {
                self_dir.remove_entry(src_idx);
                target_dir.append_entry(new_name, src_inode.clone());
                drop(self_dir);
                drop(target_dir);

                let now = now();
                DirChange::del(&src_inode).apply(self, now);
                DirChange::add(&src_inode).apply(new_dir_inode, now);
                src_inode.metadata.lock().set_ctime(now);
            }

            src_inode.set_parent_if_dir(new_dir_inode.this.clone());
        }
        Ok(())
    }

    fn read_link(&self) -> Result<SymbolicLink> {
        if self.typ != InodeType::SymLink {
            return Err(errno!(EINVAL, "self is not symlink"));
        }

        let link = self.inner.as_symlink().unwrap().lock();
        Ok(SymbolicLink::Plain(link.clone()))
    }

    fn metadata(&self) -> Result<Metadata> {
        let rdev = self.inner.device_id().unwrap_or(0);
        let inode_metadata = self.metadata.lock();
        Ok(Metadata {
            ino: self.ino as _,
            size: inode_metadata.size,
            optimal_block_size: BLOCK_SIZE,
            nr_sectors_allocated: inode_metadata.nr_sectors_allocated(),
            last_access_at: inode_metadata.atime,
            last_modify_at: inode_metadata.mtime,
            last_meta_change_at: inode_metadata.ctime,
            type_: self.typ,
            mode: inode_metadata.mode,
            nr_hard_links: inode_metadata.nlinks,
            uid: inode_metadata.uid,
            gid: inode_metadata.gid,
            container_dev_id: self.container_dev_id,
            self_dev_id: if rdev == 0 {
                None
            } else {
                DeviceId::from_encoded_u64(rdev)
            },
            birth_at: None,
        })
    }

    fn fs(&self) -> Arc<dyn FileSystem> {
        Weak::upgrade(&self.fs).unwrap()
    }

    fn revalidation_policy(&self) -> RevalidationPolicy {
        self.dir_revalidation_policy
    }

    fn revalidate_exists(&self, _name: &str, child: &dyn Inode) -> bool {
        let child = child.downcast_ref::<Self>().unwrap();
        !child.to_be_revalidated()
    }

    fn revalidate_absent(&self, _name: &str) -> bool {
        false
    }

    fn fallocate(&self, mode: FallocMode, offset: usize, len: usize) -> Result<()> {
        // The support for flags is consistent with Linux
        match mode {
            FallocMode::Allocate => {
                let new_size = offset + len;
                if new_size > self.size() {
                    self.resize_impl(new_size)?;
                }
                Ok(())
            }
            FallocMode::AllocateKeepSize => {
                // Do nothing
                Ok(())
            }
            FallocMode::PunchHoleKeepSize => {
                let page_cache = self.inner.as_file().unwrap().lock();
                let file_size = self.size();
                if offset >= file_size {
                    return Ok(());
                }
                let end = file_size.min(offset + len);
                let aligned_offset = offset.align_up(PAGE_SIZE);
                let aligned_end = end.align_down(PAGE_SIZE);

                // Preserve data outside the hole in partial boundary pages.
                if aligned_end <= aligned_offset {
                    return page_cache.fill_zeros(offset..end);
                }
                page_cache.fill_zeros(offset..aligned_offset)?;
                page_cache.fill_zeros(aligned_end..end)?;
                page_cache.evict_range(aligned_offset..aligned_end)
            }
            _ => Err(errno!(
                EOPNOTSUPP,
                "fallocate with the specified flags is not supported"
            )),
        }
    }

    fn extension(&self) -> &Extension {
        &self.extension
    }

    fn set_xattr(
        &self,
        _self_dentry: &Dentry,
        name: XattrName,
        value_reader: &mut VmReader,
        flags: XattrSetFlags,
    ) -> Result<()> {
        RamXattr::check_file_type_for_xattr(self.typ)?;
        self.xattr.set(name, value_reader, flags)
    }

    fn get_xattr(&self, name: XattrName, value_writer: &mut VmWriter) -> Result<usize> {
        RamXattr::check_file_type_for_xattr(self.typ)
            .map_err(|_| errno!(ENODATA, "no available xattrs"))?;
        self.xattr.get(name, value_writer)
    }

    fn list_xattr(&self, namespace: XattrNamespace, list_writer: &mut VmWriter) -> Result<usize> {
        if RamXattr::check_file_type_for_xattr(self.typ).is_err() {
            return Ok(0);
        }
        self.xattr.list(namespace, list_writer)
    }

    fn remove_xattr(&self, _self_dentry: &Dentry, name: XattrName) -> Result<()> {
        RamXattr::check_file_type_for_xattr(self.typ)?;
        self.xattr.remove(name)
    }
}

/// Describes how a single entry slot of a directory changed during a rename,
/// for metadata accounting.
///
/// `old_type` is the type of the entry that left the slot (if any) and
/// `new_type` is the type of the entry that took its place (if any).
struct DirChange {
    new_type: Option<InodeType>,
    old_type: Option<InodeType>,
}

impl DirChange {
    /// An entry of `inode`'s type was added to the directory.
    fn add(inode: &RamInode) -> Self {
        Self {
            new_type: Some(inode.typ),
            old_type: None,
        }
    }

    /// An entry of `inode`'s type was removed from the directory.
    fn del(inode: &RamInode) -> Self {
        Self {
            new_type: None,
            old_type: Some(inode.typ),
        }
    }

    /// The `old` entry of the directory was replaced in place by the `new` entry.
    fn exchange(old: &RamInode, new: &RamInode) -> Self {
        Self {
            new_type: Some(new.typ),
            old_type: Some(old.typ),
        }
    }

    /// No entry was added or removed; the directory is only touched (e.g., an
    /// in-place rename).
    fn touch() -> Self {
        Self {
            new_type: None,
            old_type: None,
        }
    }

    /// Applies this change to `dir`'s own metadata, also bumping its mtime/ctime
    /// to `now`.
    fn apply(self, dir: &RamInode, now: Duration) {
        let mut meta = dir.metadata.lock();
        match (self.old_type, self.new_type) {
            (Some(_), None) => meta.dec_size(),
            (None, Some(_)) => meta.inc_size(),
            _ => {}
        }
        if self.old_type == Some(InodeType::Dir) {
            meta.dec_nlinks();
        }
        if self.new_type == Some(InodeType::Dir) {
            meta.inc_nlinks();
        }
        meta.set_mtime(now);
        meta.set_ctime(now);
    }
}

/// Write-locks the entries of the given directories in ascending inode number order.
///
/// Each directory is given as its inode number and its entries.
/// A `None` is skipped and yields `None`. The directories must be different.
fn write_lock_direntries_by_ino<'a, const N: usize>(
    dirs: [Option<(u64, &'a RwMutex<DirEntry>)>; N],
) -> [Option<RwMutexWriteGuard<'a, DirEntry>>; N] {
    let mut order: [usize; N] = core::array::from_fn(|i| i);
    order.sort_unstable_by_key(|&i| dirs[i].map(|(ino, _)| ino));
    let mut guards = core::array::from_fn(|_| None);
    for i in order {
        if let Some((_, entries)) = dirs[i] {
            guards[i] = Some(entries.write());
        }
    }
    guards
}

fn now() -> Duration {
    RealTimeCoarseClock::get().read_time()
}

pub(super) struct RamFsType;

impl FsType for RamFsType {
    type Key = ();

    fn name(&self) -> &'static str {
        "ramfs"
    }

    fn properties(&self) -> FsProperties {
        FsProperties::empty()
    }

    fn create(&self, _fs_creation_ctx: &mut FsCreationCtx) -> Result<Arc<dyn FileSystem>> {
        Ok(RamFs::new())
    }

    fn sysnode(&self) -> Option<Arc<dyn aster_systree::SysNode>> {
        None
    }
}
