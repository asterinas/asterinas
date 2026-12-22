// SPDX-License-Identifier: MPL-2.0

//! The Squashfs filesystem: one instance's state and the validation a mount performs.
//!
//! One [`Squashfs`] value is one filesystem instance: the opened image, the decompression
//! handle, the metadata and data caches, the block-list index, the id, fragment, and xattr
//! id tables, and the inode cache.

use aster_block::BlockDevice;
use device_id::DeviceId;

use super::{
    format::{
        dir::MAX_NAME_LEN,
        inode::{InodeKind, InodeRef},
        superblock::SuperBlock,
    },
    fs_type::SQUASHFS_NAME,
    image::{
        DataCache, Decompressor, FragmentTable, IdTable, Image, InodeRecord, MetaIndex,
        MetadataCache, MetadataReader, ReadContext, XattrIdTable,
    },
    inode::SquashfsInode,
};
use crate::{
    fs::vfs::{
        file_system::{FsEventSubscriberStats, FsFlags, SuperBlock as VfsSuperBlock},
        inode::Inode,
    },
    prelude::*,
    vm::page_cache::ErrorRecord,
};

/// One mounted Squashfs instance: the image and the state every inode shares.
pub(super) struct Squashfs {
    /// The id of the device the image was opened on.
    device_id: DeviceId,
    /// The opened image; its superblock's `stored_bytes` limits every read.
    image: Image,
    /// The handle that decompresses stored metadata and data blocks.
    decompressor: Decompressor,
    /// The cache of decoded metadata blocks that every table reader shares.
    metadata_cache: MetadataCache,
    /// The cache of decoded data and fragment blocks.
    data_cache: DataCache,
    /// The index that shortens a long walk through a file's block list.
    meta_index: MetaIndex,
    /// The id table that maps owner and group indexes to user and group ids.
    ids: IdTable,
    /// The fragment table that indexes the blocks holding fragment tails.
    fragments: FragmentTable,
    /// The xattr id table, absent when the image states none.
    xattrs: Option<XattrIdTable>,
    /// The decoded root inode record.
    root: InodeRecord,
    /// The cache that keeps one inode object per image record.
    inode_cache: InodeCache,
    /// The page-cache error record shared by every inode on this mount.
    fs_error_record: Arc<ErrorRecord>,
    fs_event_stats: FsEventSubscriberStats,
    self_weak: Weak<Squashfs>,
}

impl Squashfs {
    /// Opens the image and builds the mount.
    ///
    /// The gzip (id 1) and LZ4 (id 5) compression ids are accepted; any other id fails with
    /// `EINVAL`.
    /// An LZ4 image must carry its version-1 compression options block, which the
    /// decompressor validates here.
    /// The tables load before the root inode, whose record refers to entries in them.
    pub(super) fn open(device: Arc<dyn BlockDevice>) -> Result<Arc<Self>> {
        let device_id = device.id();
        let image = Image::open(device)?;

        let decompressor = Decompressor::new(&image)?;
        let metadata_cache = MetadataCache::new();
        let data_cache = DataCache::new(image.super_block().block_size());
        let meta_index = MetaIndex::new(image.super_block().inode_table_start());
        let ids = IdTable::load(&image)?;
        let fragments = FragmentTable::load(&image)?;
        let xattrs = XattrIdTable::load(&image)?;
        let fs_error_record = Arc::new(ErrorRecord::default());

        let context = ReadContext::new(&image, &metadata_cache, &decompressor, &data_cache);
        let root = Self::read_checked_record_from(
            context,
            &fragments,
            &ids,
            image.super_block().root_inode(),
        )?;

        Ok(Arc::new_cyclic(|self_weak| Self {
            device_id,
            image,
            decompressor,
            metadata_cache,
            data_cache,
            meta_index,
            ids,
            fragments,
            xattrs,
            root,
            inode_cache: InodeCache::new(),
            fs_error_record,
            fs_event_stats: FsEventSubscriberStats::new(),
            self_weak: self_weak.clone(),
        }))
    }

    /// Reads an inode record from this mount and checks the tables its fields refer to.
    pub(super) fn read_checked_record(&self, reference: InodeRef) -> Result<InodeRecord> {
        Self::read_checked_record_from(self.read_context(), self.fragments(), self.ids(), reference)
    }

    /// Returns the mount's read path, borrowed from the mount.
    pub(super) fn read_context(&self) -> ReadContext<'_> {
        ReadContext::new(
            &self.image,
            &self.metadata_cache,
            &self.decompressor,
            &self.data_cache,
        )
    }

    /// Returns the id of the device the image was opened on.
    pub(super) fn device_id(&self) -> DeviceId {
        self.device_id
    }

    /// Returns the mount's block-list index.
    pub(super) fn meta_index(&self) -> &MetaIndex {
        &self.meta_index
    }

    /// Returns the mount's id table.
    pub(super) fn ids(&self) -> &IdTable {
        &self.ids
    }

    /// Returns the mount's fragment table.
    pub(super) fn fragments(&self) -> &FragmentTable {
        &self.fragments
    }

    /// Returns the mount's xattr id table, or `None` when the image states none.
    pub(super) fn xattrs(&self) -> Option<&XattrIdTable> {
        self.xattrs.as_ref()
    }

    /// Returns the cached inode for `inode_number` if it is still live.
    pub(super) fn lookup_cached_inode(&self, inode_number: u64) -> Option<Arc<dyn Inode>> {
        self.inode_cache.lookup(inode_number)
    }

    /// Inserts `inode` into the mount's cache or returns the existing live instance.
    pub(super) fn cache_inode(&self, inode_number: u64, inode: Arc<dyn Inode>) -> Arc<dyn Inode> {
        self.inode_cache.insert(inode_number, inode)
    }

    /// Returns the mount's shared page-cache error record.
    pub(super) fn fs_error_record(&self) -> &Arc<ErrorRecord> {
        &self.fs_error_record
    }

    /// Returns the maximum component name length supported by Squashfs.
    pub(super) fn max_name_len_impl(&self) -> usize {
        MAX_NAME_LEN
    }

    /// Returns the mount's filesystem event statistics.
    pub(super) fn fs_event_stats_impl(&self) -> &FsEventSubscriberStats {
        &self.fs_event_stats
    }

    /// Returns the name the mount was registered under.
    pub(super) fn name_impl(&self) -> &'static str {
        SQUASHFS_NAME
    }

    /// Succeeds without writing anything, as the image cannot change.
    pub(super) fn sync_impl(&self) -> Result<()> {
        Ok(())
    }

    /// Returns the root inode, creating and caching it on first use.
    pub(super) fn root_inode_impl(&self) -> Arc<dyn Inode> {
        let inode_number = self.root.inode_number();
        if let Some(inode) = self.inode_cache.lookup(inode_number) {
            return inode;
        }

        let record = self.root.clone();
        let fs = self.self_weak.clone();
        let fs_error_record = self.fs_error_record.clone();
        let inode = Arc::new_cyclic(|self_weak| {
            SquashfsInode::new(record, fs, self_weak, fs_error_record)
                .expect("the root inode's page cache is allocated when the inode is created")
        });
        self.inode_cache.insert(inode_number, inode)
    }

    /// Reports the superblock fields the VFS reads; `blocks` counts the image's stored bytes
    /// in mount blocks.
    pub(super) fn super_block_impl(&self) -> VfsSuperBlock {
        let super_block = self.image.super_block();
        let block_size = super_block.block_size();
        let mut sb = VfsSuperBlock::new(
            u64::from(SuperBlock::MAGIC),
            block_size,
            MAX_NAME_LEN,
            self.device_id(),
        );
        sb.blocks = (super_block.stored_bytes() as usize).div_ceil(block_size);
        sb.files = super_block.inodes() as usize;
        sb
    }

    /// Reports the mount as read-only.
    pub(super) fn flags_impl(&self) -> FsFlags {
        FsFlags::RDONLY
    }

    /// Reads an inode record and checks the tables its fields refer to, taking those tables
    /// as arguments so a mount can use it before the mount value exists.
    fn read_checked_record_from(
        context: ReadContext<'_>,
        fragments: &FragmentTable,
        ids: &IdTable,
        reference: InodeRef,
    ) -> Result<InodeRecord> {
        let position = reference
            .to_metadata_ref(context.image().super_block().inode_table_start())
            .ok_or_else(|| errno!(EIO, "the inode reference lies past its metadata block"))?;
        let mut reader = MetadataReader::new(context, position);
        let record = InodeRecord::read(&mut reader, context.image().super_block())?;
        if matches!(record.kind(), InodeKind::File | InodeKind::ExtendedFile) {
            record.file().validate_fragment(fragments, context)?;
        }
        Self::resolve_owner_ids(ids, &record, context)?;
        Ok(record)
    }

    /// Reads the ids the record names, so a corrupt id block fails `EIO` here rather than at the
    /// first owner lookup; an out-of-range index is already `EINVAL` from `InodeRecord::read`.
    fn resolve_owner_ids(
        ids: &IdTable,
        record: &InodeRecord,
        context: ReadContext<'_>,
    ) -> Result<()> {
        let header = record.header();
        ids.value(header.uid_index(), context)?;
        ids.value(header.gid_index(), context)?;
        Ok(())
    }
}

/// The inode cache of one mount: live inode instances held as weak references.
///
/// An inode with no other owner is freed; `insert` returns an existing live instance under
/// the same inode number, so racing callers share one instance per inode number.
struct InodeCache {
    entries: Mutex<BTreeMap<u64, Weak<dyn Inode>>>,
}

impl InodeCache {
    fn new() -> Self {
        Self {
            entries: Mutex::new(BTreeMap::new()),
        }
    }

    fn lookup(&self, inode_number: u64) -> Option<Arc<dyn Inode>> {
        self.entries
            .lock()
            .get(&inode_number)
            .and_then(|inode| inode.upgrade())
    }

    fn insert(&self, inode_number: u64, inode: Arc<dyn Inode>) -> Arc<dyn Inode> {
        let mut entries = self.entries.lock();
        if let Some(winner) = entries.get(&inode_number).and_then(|inode| inode.upgrade()) {
            return winner;
        }

        entries.insert(inode_number, Arc::downgrade(&inode));
        inode
    }
}
