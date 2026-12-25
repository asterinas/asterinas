// SPDX-License-Identifier: MPL-2.0

//! Shared EXT2/EXT4 inode operations.
//!
//! [`Inode`] exposes file, directory, and symlink operations to the VFS.
//! [`InodeDesc`] contains decoded metadata; [`RawInode`] is its on-disk
//! representation. `block_mapping` handles file block allocation and lookup,
//! and `sync` coordinates inode writeback and reclamation.
//!
//! # Locking
//!
//! Direct reads hold `data_lock` shared across all I/O windows. Writes,
//! size changes, and preallocation hold it exclusively across all batches.
//! This also prevents growth while truncation is removing blocks beyond EOF.
//! Take `data_lock` before journal admission. No handle may wait for it.
//! Drop `inner` and the mapping lock before finishing or starting a handle.
//!
//! A user buffer can be a shared mapping of the same file. Fault handlers
//! must not take `data_lock`, since the faulting operation may already hold it.
//!
//! Xattr mutations release the attribute block lock before acquiring
//! `inner` to publish the new block number.
//!
//! Data-backed operations acquire the mapping lock under `inner`. The
//! mapping lock protects the tree while individual metadata pages are
//! read or edited. Drop the page lock before descending to a child or
//! allocating blocks.
//!
//! ```text
//! Inode::inner → BlockMapping::manager → metadata page
//! Inode::inner → BlockMapping::manager → SuperBlock::state → BlockGroup::metadata → bitmap page
//! ```
//!
//! When multiple inodes must be write-locked simultaneously, acquire them
//! in ascending `ino` order and coalesce duplicates first.
//!
//! Directory operations may acquire `BlockGroup::inode_cache` while holding
//! inode write locks. The reverse order must be avoided: inode-cache walkers
//! such as sync clone the inode handles and release the cache lock before
//! acquiring any cached inode's `inner` lock. Cache misses may load a new inode
//! under the cache lock, but must not lock an existing inode's `inner` there.

#![short_vis_path::add(ext4)]

mod attrs;
mod block_mapping;
mod dir;
mod file;
mod io_range;
mod symlink;
mod sync;

pub(super) use block_mapping::extent::{ExtentMapSnapshot, ExtentReader, OnDemandExtentReader};
use ostd::const_assert;

use self::{
    block_mapping::{BlockMapping, RawBlockPtrs},
    symlink::FastSymlinkTarget,
};
use super::{fs::Ext4, prelude::*, xattr::Xattr};
use crate::{
    fs::{ext4::utils, file::InodeMode, pipe::Pipe, vfs::inode::Extension},
    vm::page_cache::{TailBacking, VmoHandle},
};

const MAX_LINK_COUNT: u16 = 32000;
/// Inline symlink capacity in bytes, including space for the trailing NUL.
const MAX_FAST_SYMLINK_LEN: usize = size_of::<u32>() * RAW_BLOCK_PTRS_LEN;
/// Number of 32-bit block pointers that fit in the inode.
pub(super) const RAW_BLOCK_PTRS_LEN: usize = 15;
/// Logical block index within a file (0-based).
pub(super) type Iblock = u32;
/// Physical block address on the device.
pub(super) type Ext4Bid = u32;
/// On-disk inode number (ext2 format is 32-bit; the VFS widens to u64).
pub(super) type Ext4Ino = u32;

/// File permissions stored in the low 12 bits of the inode mode.
#[derive(Clone, Copy, Debug)]
pub(in ext4) struct FilePerm(u16);

impl FilePerm {
    /// Constructs a `FilePerm` from raw permission bits, discarding unknown bits.
    pub(super) fn from_bits_truncate(bits: u16) -> Self {
        Self(bits)
    }

    /// Returns the raw permission bits.
    pub(super) fn bits(self) -> u16 {
        self.0
    }
}

/// An in-memory EXT2/EXT4 inode, identified by its filesystem and inode number.
///
/// Provides operations appropriate to its file type. Data-backed inodes also
/// own a page cache and block mapping. See the module's locking requirements.
pub(in ext4) struct Inode {
    ino: Ext4Ino,
    type_: InodeType,
    data_lock: RwMutex<()>,
    inner: RwMutex<InodeInner>,
    block_group_idx: usize,
    fs: Weak<Ext4>,
    xattr: Option<Xattr>,
    pipe: Option<Pipe>,
    extension: Extension,
}

impl Inode {
    /// Creates a new `Inode` and returns it wrapped in `Arc`.
    pub(super) fn new(
        fs: &Ext4,
        ino: Ext4Ino,
        inode_desc: InodeDesc,
        block_group_idx: usize,
    ) -> Arc<Self> {
        let type_ = inode_desc.type_;
        let xattr = matches!(type_, InodeType::Dir | InodeType::File).then(|| {
            let goal = fs.super_block().group_first_block_no(block_group_idx);
            Xattr::new(inode_desc.file_acl, goal)
        });
        Arc::new(Self {
            ino,
            type_,
            data_lock: RwMutex::new(()),
            inner: RwMutex::new(InodeInner::new(fs, inode_desc)),
            block_group_idx,
            fs: fs.self_weak().clone(),
            xattr,
            pipe: (type_ == InodeType::NamedPipe).then(Pipe::new),
            extension: Extension::new(),
        })
    }

    /// Returns the ext2 inode number.
    pub(super) fn ino(&self) -> Ext4Ino {
        self.ino
    }

    /// Returns the block group index this inode belongs to.
    pub(super) fn block_group_idx(&self) -> usize {
        self.block_group_idx
    }

    /// Returns the hard-link count.
    pub(super) fn link_count(&self) -> u16 {
        self.inner.read().link_count()
    }

    /// Returns a reference to the owning `Ext4` filesystem.
    pub(super) fn fs(&self) -> Result<Arc<Ext4>> {
        self.fs
            .upgrade()
            .ok_or_else(|| errno!(EIO, "filesystem already dropped"))
    }

    /// Returns the logical file size in bytes.
    pub(super) fn file_size(&self) -> usize {
        self.inner.read().file_size()
    }

    /// Checks the root inode as loaded at mount time.
    pub(super) fn is_valid_root_directory(&self) -> bool {
        // Adding external attribute sectors for `stat` could mask a zero on-disk count.
        let desc = &self.inner.read().desc;
        desc.type_ == InodeType::Dir && desc.sector_count != 0 && desc.size != 0
    }

    /// Returns a reference to the VFS extension slot.
    pub(super) fn extension(&self) -> &Extension {
        &self.extension
    }

    /// Returns a reference to the pipe if this is a named-pipe inode.
    pub(in ext4) fn pipe(&self) -> Option<&Pipe> {
        self.pipe.as_ref()
    }

    /// Returns a clone of the data page cache for this inode if it has one.
    pub(super) fn page_cache(&self) -> Option<VmoHandle> {
        self.inner.read().page_cache_clone()
    }
}

impl Drop for Inode {
    fn drop(&mut self) {
        if let Err(err) = self.try_reclaim_deleted_inode() {
            warn!(
                "failed to reclaim deleted inode {} during drop: {:?}",
                self.ino, err
            );
        }
    }
}

/// The type of an inode to create, including the device number for device nodes.
#[derive(Clone, Copy)]
pub(super) enum NewInodeType {
    File,
    Dir,
    SymLink,
    Socket,
    NamedPipe,
    CharDevice(u32),
    BlockDevice(u32),
}

impl NewInodeType {
    pub(super) fn inode_type(self) -> InodeType {
        match self {
            Self::File => InodeType::File,
            Self::Dir => InodeType::Dir,
            Self::SymLink => InodeType::SymLink,
            Self::Socket => InodeType::Socket,
            Self::NamedPipe => InodeType::NamedPipe,
            Self::CharDevice(_) => InodeType::CharDevice,
            Self::BlockDevice(_) => InodeType::BlockDevice,
        }
    }
}

/// Parsed in-memory mirror of an on-disk inode's metadata fields.
///
/// Unlike `RawInode`, fields are decoded into Rust types
/// (e.g., `Duration` for timestamps, `InodeType` for file type).
#[derive(Clone, Copy, Debug)]
pub(super) struct InodeDesc {
    type_: InodeType,
    perm: FilePerm,
    uid: u32,
    gid: u32,
    size: u64,
    atime: Duration,
    ctime: Duration,
    mtime: Duration,
    dtime: Duration,
    link_count: u16,
    sector_count: u32,
    flags: FileFlags,
    file_acl: u32,
    generation: u32,
    block_ptrs: [u32; RAW_BLOCK_PTRS_LEN],
    /// Original disk image used to preserve fields that this driver does not model.
    raw: RawInode,
}

impl InodeDesc {
    pub(super) fn new(
        fs: &Ext4,
        kind: NewInodeType,
        perm: FilePerm,
        uid: u32,
        gid: u32,
        generation: u32,
        now: Duration,
    ) -> Self {
        let type_ = kind.inode_type();
        let extent_based = fs.has_extents() && matches!(type_, InodeType::File | InodeType::Dir);
        Self {
            type_,
            perm,
            uid,
            gid,
            size: 0,
            atime: now,
            ctime: now,
            mtime: now,
            dtime: Duration::ZERO,
            link_count: if type_.is_directory() { 2 } else { 1 },
            sector_count: 0,
            flags: if extent_based {
                FileFlags::EXTENTS
            } else {
                FileFlags::empty()
            },
            file_acl: 0,
            generation,
            block_ptrs: match kind {
                NewInodeType::CharDevice(id) | NewInodeType::BlockDevice(id) => {
                    RawBlockPtrs::from_device_id(id.into()).block_ptrs
                }
                _ if extent_based => block_mapping::extent::empty_extent_root(),
                _ => [0; RAW_BLOCK_PTRS_LEN],
            },
            raw: RawInode::default(),
        }
    }

    pub(super) fn inode_type(&self) -> InodeType {
        self.type_
    }

    pub(super) fn link_count(&self) -> u16 {
        self.link_count
    }

    pub(super) fn size_bytes(&self) -> u64 {
        self.size
    }

    pub(super) fn uses_extents(&self) -> bool {
        self.flags.contains(FileFlags::EXTENTS)
    }

    pub(super) fn is_indexed_directory(&self) -> bool {
        self.type_ == InodeType::Dir && self.flags.contains(FileFlags::INDEX_DIR)
    }

    /// Snapshots a fully initialized extent mapping and its physical block ranges.
    ///
    /// The caller must verify that this inode uses extents and that the file
    /// spans exactly `nr_blocks` whole blocks.
    pub(super) fn snapshot_extent_map(
        &self,
        fs: &impl ExtentReader,
        nr_blocks: u32,
    ) -> Result<(ExtentMapSnapshot, Vec<Range<Ext4Bid>>)> {
        debug_assert!(self.uses_extents());
        debug_assert_eq!(self.size, u64::from(nr_blocks) * BLOCK_SIZE as u64);
        let ptrs = RawBlockPtrs::new(self.sector_count, self.block_ptrs);
        block_mapping::extent::ExtentTree::new(ptrs)?.snapshot_map(fs, nr_blocks)
    }
}

impl TryFrom<&RawInode> for InodeDesc {
    type Error = Error;
    fn try_from(raw: &RawInode) -> Result<Self> {
        if raw.link_count == 0 {
            return Err(errno!(ESTALE, "inode has been deleted"));
        }

        Self::decode(raw)
    }
}

impl InodeDesc {
    // Orphan recovery may decode a zero-link inode after validating its
    // membership in the orphan chain. Normal lookup must reject it.
    pub(super) fn decode(raw: &RawInode) -> Result<Self> {
        let mode = raw.mode;
        let type_ = InodeType::from_raw_mode(mode)?;
        let perm = FilePerm::from_bits_truncate(mode & 0o7777);
        let uid = (raw.uid as u32) | ((raw.uid_high as u32) << 16);
        let gid = (raw.gid as u32) | ((raw.gid_high as u32) << 16);
        let atime = Duration::from_secs(raw.atime as u64);
        let ctime = Duration::from_secs(raw.ctime as u64);
        let mtime = Duration::from_secs(raw.mtime as u64);

        let mut size = raw.size_lo as u64;
        if type_ == InodeType::File {
            size |= (raw.size_high as u64) << 32;
        }

        // The target and its trailing NUL must fit in one filesystem block.
        // Reference: <https://elixir.bootlin.com/linux/v7.0/source/fs/ext2/namei.c#L162-L166>
        if type_ == InodeType::SymLink && size >= BLOCK_SIZE as u64 {
            return Err(errno!(EUCLEAN, "corrupted symlink on disk"));
        }
        if size > i64::MAX as u64 {
            return Err(errno!(EUCLEAN, "corrupted inode on disk"));
        }

        let flags =
            FileFlags::from_bits(raw.flags).ok_or_else(|| errno!(EIO, "invalid inode flags"))?;
        if flags.contains(FileFlags::EXTENTS) {
            block_mapping::extent::ExtentTree::validate_root(&raw.block)?;
        }
        let raw_block_ptrs = RawBlockPtrs::new(raw.sector_count, raw.block);

        Ok(InodeDesc {
            type_,
            perm,
            uid,
            gid,
            size,
            atime,
            ctime,
            mtime,
            dtime: Duration::from_secs(raw.dtime as u64),
            link_count: raw.link_count,
            sector_count: raw_block_ptrs.sector_count,
            flags,
            file_acl: raw.file_acl,
            generation: raw.generation,
            block_ptrs: raw_block_ptrs.block_ptrs,
            raw: *raw,
        })
    }
}

impl From<&InodeDesc> for RawInode {
    fn from(desc: &InodeDesc) -> Self {
        let mode = (desc.type_ as u16) | (desc.perm.0 & 0o7777);
        let uid = desc.uid as u16;
        let gid = desc.gid as u16;
        let uid_high = (desc.uid >> 16) as u16;
        let gid_high = (desc.gid >> 16) as u16;

        let (size_lo, size_high) = if desc.type_ == InodeType::File {
            (desc.size as u32, (desc.size >> 32) as u32)
        } else {
            (desc.size as u32, 0)
        };

        let mut raw = desc.raw;
        raw.mode = mode;
        raw.uid = uid;
        raw.size_lo = size_lo;
        raw.atime = utils::duration_to_ext2_secs(desc.atime);
        raw.ctime = utils::duration_to_ext2_secs(desc.ctime);
        raw.mtime = utils::duration_to_ext2_secs(desc.mtime);
        raw.dtime = utils::duration_to_ext2_secs(desc.dtime);
        raw.gid = gid;
        raw.link_count = desc.link_count;
        raw.sector_count = desc.sector_count;
        raw.flags = desc.flags.bits();
        raw.block = desc.block_ptrs;
        raw.generation = desc.generation;
        raw.file_acl = desc.file_acl;
        raw.size_high = size_high;
        raw.uid_high = uid_high;
        raw.gid_high = gid_high;
        raw
    }
}

/// On-disk inode structure used by ext4's default 256-byte inode format.
///
/// The first 128 bytes are layout-compatible with ext2. Callers must honor the
/// filesystem's actual inode slot size when transferring this structure.
///
/// Reference: <https://docs.kernel.org/filesystems/ext4/inodes.html>
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(super) struct RawInode {
    pub(in ext4) mode: u16,
    /// Low 16 bits of the owner ID.
    pub(in ext4) uid: u16,
    pub(in ext4) size_lo: u32,
    pub(in ext4) atime: u32,
    pub(in ext4) ctime: u32,
    pub(in ext4) mtime: u32,
    /// Deletion time, or the next inode number while on the orphan list.
    pub(in ext4) dtime: u32,
    /// Low 16 bits of the group ID.
    pub(in ext4) gid: u16,
    pub(in ext4) link_count: u16,
    /// Allocated space in 512-byte sectors, including metadata.
    pub(in ext4) sector_count: u32,
    pub(in ext4) flags: u32,
    /// OS-specific word preserved during writeback.
    pub(in ext4) osd1: u32,
    /// Space for a block map, an extent root, a symlink target, or a device number.
    pub(in ext4) block: [u32; RAW_BLOCK_PTRS_LEN],
    pub(in ext4) generation: u32,
    /// Low 32 bits of the external attribute block number.
    pub(in ext4) file_acl: u32,
    /// High 32 bits of the regular file size.
    pub(in ext4) size_high: u32,
    /// Obsolete fragment address.
    pub(in ext4) obso_faddr: u32,
    /// High 16 bits of the allocation count.
    pub(in ext4) blocks_high: u16,
    /// High 16 bits of the external attribute block number.
    pub(in ext4) file_acl_high: u16,
    pub(in ext4) uid_high: u16,
    pub(in ext4) gid_high: u16,
    pub(in ext4) checksum_lo: u16,
    pub(in ext4) osd2_reserved: u16,
    /// Size in bytes of the extra fields beyond the original 128-byte inode.
    pub(in ext4) extra_isize: u16,
    pub(in ext4) checksum_hi: u16,
    pub(in ext4) ctime_extra: u32,
    pub(in ext4) mtime_extra: u32,
    pub(in ext4) atime_extra: u32,
    pub(in ext4) crtime: u32,
    pub(in ext4) crtime_extra: u32,
    pub(in ext4) version_hi: u32,
    pub(in ext4) projid: u32,
    /// Unmodeled bytes preserved during inode writeback.
    tail: [u8; 96],
}

impl Default for RawInode {
    fn default() -> Self {
        Self::new_zeroed()
    }
}

const_assert!(size_of::<RawInode>() == 256);

/// Mutable inode metadata and file-type-specific state.
#[derive(Debug)]
struct InodeInner {
    /// Full persistence mirror of the on-disk inode.
    desc: Dirty<InodeDesc>,
    /// Decoded contents of the inode's block pointer area.
    payload: InodePayload,
    /// Legacy 128-byte inodes store timestamps in whole seconds.
    seconds_only: bool,
    /// Preserve the orphan link even on unrelated inode edits between batches.
    truncating: bool,
    /// Last transaction that staged this inode, published under the inode lock.
    last_staged_transaction_id: Option<crate::fs::jbd2::TransactionId>,
}

/// File-type-specific interpretation of the inode's block pointer area.
#[derive(Debug)]
enum InodePayload {
    /// Regular files, directories, and slow symlinks backed by data blocks.
    DataBacked {
        page_cache: PageCache,
        block_manager: Arc<BlockMapping>,
    },
    /// Symlink target stored inline.
    FastSymlink { target: FastSymlinkTarget },
    /// Encoded character or block device number.
    Device { device_id: u64 },
    /// Special inode types that do not carry an ext2 inode payload.
    NoPayload,
}

impl InodeInner {
    fn new(fs: &Ext4, mut inode_desc: InodeDesc) -> Self {
        let seconds_only = fs.super_block().inode_size() == 128;
        if seconds_only {
            inode_desc.atime = Duration::from_secs(inode_desc.atime.as_secs());
            inode_desc.mtime = Duration::from_secs(inode_desc.mtime.as_secs());
            inode_desc.ctime = Duration::from_secs(inode_desc.ctime.as_secs());
        }
        let payload = InodePayload::new(fs, &inode_desc);

        Self {
            desc: Dirty::new(inode_desc),
            payload,
            seconds_only,
            truncating: false,
            last_staged_transaction_id: None,
        }
    }

    fn page_cache(&self) -> &PageCache {
        self.payload
            .page_cache()
            .expect("data-backed inode must have a page cache")
    }

    fn block_manager(&self) -> Result<&Arc<BlockMapping>> {
        self.payload.block_manager()
    }

    fn raw_block_ptrs(&self) -> RawBlockPtrs {
        self.payload.raw_block_ptrs(self.desc.file_acl)
    }

    fn page_cache_clone(&self) -> Option<VmoHandle> {
        self.payload
            .page_cache()
            .map(PageCache::as_vmo)
            .map(VmoHandle::clone_handle)
    }

    fn resize_page_cache(&mut self, new_size_bytes: usize, old_size_bytes: usize) -> Result<()> {
        let InodePayload::DataBacked {
            page_cache,
            block_manager,
        } = &mut self.payload
        else {
            return Err(errno!(EINVAL, "inode has no data page cache"));
        };
        // A hole or unwritten extent reads as zeros. A shared mapping may
        // still have modified the cached page on an unjournaled mount.
        page_cache.resize_with_tail(new_size_bytes, old_size_bytes, |index| {
            let iblock = Iblock::try_from(index).map_err(|_| errno!(EFBIG))?;
            Ok(match block_manager.lookup_readable_block(iblock)? {
                Some(_) => TailBacking::MayContainData,
                None => TailBacking::ReadsAsZero,
            })
        })?;
        // Reset the npages to let the `PageCacheBackend` know the size of page cache.
        block_manager.set_npages(new_size_bytes.div_ceil(PAGE_SIZE));
        Ok(())
    }

    fn clear_dirty(&mut self) {
        self.desc.clear_dirty();
        if let Ok(block_manager) = self.block_manager() {
            block_manager.clear_inode_dirty();
        }
    }

    fn is_dirty(&self) -> bool {
        self.desc.is_dirty()
            || self
                .block_manager()
                .is_ok_and(|block_manager| block_manager.has_dirty_metadata())
    }

    fn inode_type(&self) -> InodeType {
        self.desc.inode_type()
    }

    fn mode(&self) -> InodeMode {
        InodeMode::from_bits_truncate(self.desc.perm.bits())
    }

    fn set_mode(&mut self, mode: InodeMode) {
        self.desc.perm = FilePerm::from_bits_truncate(mode.bits());
    }

    fn uid(&self) -> u32 {
        self.desc.uid
    }

    fn set_uid(&mut self, uid: u32) {
        self.desc.uid = uid;
    }

    fn gid(&self) -> u32 {
        self.desc.gid
    }

    fn set_gid(&mut self, gid: u32) {
        self.desc.gid = gid;
    }

    fn file_size(&self) -> usize {
        self.desc.size_bytes() as usize
    }

    fn uses_extents(&self) -> bool {
        self.desc.uses_extents()
    }

    fn set_file_size(&mut self, new_size: usize) {
        self.desc.size = new_size as u64;
    }

    fn truncate_time(&self, time: Duration) -> Duration {
        if self.seconds_only {
            Duration::from_secs(time.as_secs())
        } else {
            time
        }
    }

    fn atime(&self) -> Duration {
        self.desc.atime
    }

    fn set_atime(&mut self, time: Duration) {
        self.desc.atime = self.truncate_time(time);
    }

    fn mtime(&self) -> Duration {
        self.desc.mtime
    }

    fn set_mtime(&mut self, time: Duration) {
        self.desc.mtime = self.truncate_time(time);
    }

    fn ctime(&self) -> Duration {
        self.desc.ctime
    }

    fn set_ctime(&mut self, time: Duration) {
        self.desc.ctime = self.truncate_time(time);
    }

    fn set_mtime_ctime(&mut self, time: Duration) {
        self.set_mtime(time);
        self.set_ctime(time);
    }

    fn set_dtime(&mut self, time: Duration) {
        self.desc.dtime = time;
    }

    fn link_count(&self) -> u16 {
        self.desc.link_count()
    }

    fn set_link_count(&mut self, count: u16) {
        self.desc.link_count = count;
    }

    fn inc_link_count(&mut self, delta: u16) {
        debug_assert!(self.desc.link_count <= u16::MAX - delta);
        self.desc.link_count += delta;
    }

    fn dec_link_count(&mut self, delta: u16) {
        debug_assert!(self.desc.link_count >= delta);
        self.desc.link_count = self.desc.link_count.saturating_sub(delta);
    }

    fn remove_flags(&mut self, flags: FileFlags) {
        self.desc.flags.remove(flags);
    }

    fn set_file_acl(&mut self, file_acl: u32) {
        self.desc.file_acl = file_acl;
    }
}

impl InodePayload {
    fn new(fs: &Ext4, inode_desc: &InodeDesc) -> Self {
        match inode_desc.type_ {
            InodeType::SymLink if Self::is_fast_symlink(inode_desc) => Self::FastSymlink {
                target: FastSymlinkTarget::new(inode_desc.block_ptrs),
            },
            InodeType::File | InodeType::Dir | InodeType::SymLink => {
                Self::new_data_backed(fs, inode_desc)
            }
            InodeType::CharDevice | InodeType::BlockDevice => Self::Device {
                device_id: RawBlockPtrs::new(0, inode_desc.block_ptrs).read_device_id(),
            },
            _ => Self::NoPayload,
        }
    }

    fn new_data_backed(fs: &Ext4, inode_desc: &InodeDesc) -> Self {
        // The inode's sector count includes external attributes allocated outside the tree.
        let mapping_sectors = inode_desc
            .sector_count
            .saturating_sub(Self::xattr_sectors(inode_desc.file_acl));
        let raw_block_ptrs = RawBlockPtrs::new(mapping_sectors, inode_desc.block_ptrs);
        let page_cache_size = (inode_desc.size as usize).align_up(PAGE_SIZE);
        let page_count = page_cache_size / PAGE_SIZE;
        let block_manager = Arc::new(if inode_desc.uses_extents() {
            BlockMapping::new_extent(fs, raw_block_ptrs, page_count)
                .expect("extent root was validated while decoding the inode")
        } else {
            BlockMapping::new_indirect(fs, raw_block_ptrs, page_count)
        });
        let page_cache_backend: Weak<dyn PageCacheBackend> = Arc::downgrade(&block_manager) as _;
        // Keep page-cache capacity aligned with inode size so `npages`/VMO window
        // and on-disk data extent stay consistent from mount time.
        let page_cache = PageCache::new_with_backend(page_cache_size, page_cache_backend)
            .expect("ext2 inode page cache allocation failed");

        Self::DataBacked {
            page_cache,
            block_manager,
        }
    }

    fn is_fast_symlink(inode_desc: &InodeDesc) -> bool {
        let xattr_sectors = Self::xattr_sectors(inode_desc.file_acl);
        inode_desc.type_ == InodeType::SymLink && inode_desc.sector_count == xattr_sectors
    }

    fn xattr_sectors(file_acl: u32) -> u32 {
        if file_acl == 0 {
            0
        } else {
            (BLOCK_SIZE / SECTOR_SIZE) as u32
        }
    }

    fn page_cache(&self) -> Option<&PageCache> {
        match self {
            Self::DataBacked { page_cache, .. } => Some(page_cache),
            _ => None,
        }
    }

    fn block_manager(&self) -> Result<&Arc<BlockMapping>> {
        match self {
            Self::DataBacked { block_manager, .. } => Ok(block_manager),
            _ => Err(errno!(EINVAL, "inode payload has no block manager",)),
        }
    }

    fn raw_block_ptrs(&self, file_acl: u32) -> RawBlockPtrs {
        match self {
            Self::DataBacked { block_manager, .. } => {
                let mut ptrs = block_manager.raw_block_ptrs();
                ptrs.sector_count = ptrs
                    .sector_count
                    .saturating_add(Self::xattr_sectors(file_acl));
                ptrs
            }
            Self::FastSymlink { target } => {
                RawBlockPtrs::new(Self::xattr_sectors(file_acl), target.block_ptrs())
            }
            Self::Device { device_id } => RawBlockPtrs::from_device_id(*device_id),
            Self::NoPayload => RawBlockPtrs::new(0, [0; RAW_BLOCK_PTRS_LEN]),
        }
    }
}

bitflags! {
    #[derive(Clone, Copy, Debug)]
    struct FileFlags: u32 {
        /// Secure deletion.
        const SECURE_DEL   = 1 << 0;
        /// Undelete.
        const UNDELETE     = 1 << 1;
        /// Compresses the file.
        const COMPRESS     = 1 << 2;
        /// Synchronous updates.
        const SYNC_UPDATE  = 1 << 3;
        /// Immutable file.
        const IMMUTABLE    = 1 << 4;
        /// Append only.
        const APPEND_ONLY  = 1 << 5;
        /// Do not dump file.
        const NO_DUMP      = 1 << 6;
        /// Does not update `atime`.
        const NO_ATIME     = 1 << 7;
        /// Dirty.
        const DIRTY        = 1 << 8;
        /// One or more compressed clusters.
        const COMPRESS_BLK = 1 << 9;
        /// Does not compress.
        const NO_COMPRESS  = 1 << 10;
        /// Encrypted file.
        const ENCRYPT      = 1 << 11;
        /// Hash-indexed directory.
        const INDEX_DIR    = 1 << 12;
        /// AFS directory.
        const IMAGIC       = 1 << 13;
        /// Journal file data.
        const JOURNAL_DATA = 1 << 14;
        /// File tail should not be merged.
        const NO_TAIL      = 1 << 15;
        /// Dirsync behavior (directories only).
        const DIR_SYNC     = 1 << 16;
        /// Top of directory hierarchies.
        const TOP_DIR      = 1 << 17;
        /// The inode stores the root of an extent tree.
        const EXTENTS      = 1 << 19;
        /// Reserved for the ext2 library.
        const RESERVED     = 1 << 31;
    }
}

#[cfg(ktest)]
mod test {
    use super::*;
    use crate::fs::fs_impls::ext4::test_utils;

    /// Reads a `RawInode` directly from the test fixture's disk image.
    pub(super) fn read_raw_inode_from_disk(f: &test_utils::ExtFixture, ino: u32) -> RawInode {
        let nr_inodes_per_group = f.sb.nr_inodes_per_group();
        let group_idx = ((ino - 1) / nr_inodes_per_group) as usize;
        let inode_idx = (ino - 1) % nr_inodes_per_group;
        let inode_size = f.sb.inode_size();
        let offset_bytes = (inode_idx as usize) * inode_size;
        let block_index = offset_bytes / BLOCK_SIZE;
        let offset_in_block = offset_bytes % BLOCK_SIZE;
        let table_block = f.descs[group_idx].inode_table_bid + block_index as u32;
        let mut raw = RawInode::default();
        f.disk
            .segment()
            .read_bytes(
                Bid::new(table_block as u64).to_offset() + offset_in_block,
                &mut raw.as_mut_bytes()[..inode_size],
            )
            .unwrap();
        raw
    }
}
