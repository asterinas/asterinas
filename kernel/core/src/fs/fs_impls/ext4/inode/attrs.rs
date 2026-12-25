// SPDX-License-Identifier: MPL-2.0

//! Inode metadata operations: mode, ownership, timestamps, and xattr.
//!
//! Ext4 inode metadata includes the file mode, user and group ownership,
//! timestamps, and extended attributes. Attribute mutations must update the
//! relevant change timestamps and mark the inode descriptor dirty so the
//! on-disk inode can be refreshed during writeback.

#![short_vis_path::add(ext4)]

use device_id::DeviceId;

use crate::{
    fs::{
        ext4::{
            inode::{Inode, InodeInner},
            journal::{MetadataUpdate, UpdateKind},
            prelude::*,
            utils,
            xattr::{Xattr, XattrEntryData},
        },
        file::InodeMode,
        vfs::{
            inode::Metadata,
            xattr::{XattrName, XattrNamespace, XattrSetFlags},
        },
    },
    process::{Gid, Uid},
};

impl Inode {
    /// Returns the encoded device ID for special files.
    pub(in ext4) fn device_id(&self) -> u64 {
        debug_assert!(self.type_ == InodeType::CharDevice || self.type_ == InodeType::BlockDevice);

        let inner = self.inner.read();
        match &inner.payload {
            super::InodePayload::Device { device_id } => *device_id,
            _ => 0,
        }
    }

    /// Returns the inode metadata snapshot for stat-like queries.
    pub(in ext4) fn metadata(&self) -> Metadata {
        let inner = self.inner.read();
        let block_meta = inner.raw_block_ptrs();

        let container_dev_id = match self.fs.upgrade() {
            Some(fs) => fs.block_device().id(),
            None => DeviceId::null(),
        };
        let self_dev_id =
            if self.type_ == InodeType::CharDevice || self.type_ == InodeType::BlockDevice {
                DeviceId::from_encoded_u64(block_meta.read_device_id())
            } else {
                None
            };
        Metadata {
            ino: self.ino as u64,
            size: inner.file_size(),
            optimal_block_size: BLOCK_SIZE,
            nr_sectors_allocated: block_meta.sector_count as usize,
            last_access_at: inner.atime(),
            last_modify_at: inner.mtime(),
            last_meta_change_at: inner.ctime(),
            type_: self.type_,
            mode: inner.mode(),
            nr_hard_links: inner.link_count() as usize,
            uid: Uid::new(inner.uid()),
            gid: Gid::new(inner.gid()),
            container_dev_id,
            self_dev_id,
            birth_at: None,
        }
    }

    /// Returns the inode type.
    pub(in ext4) fn inode_type(&self) -> InodeType {
        self.type_
    }

    /// Returns the file permission mode.
    pub(in ext4) fn mode(&self) -> InodeMode {
        let inner = self.inner.read();
        inner.mode()
    }

    /// Sets the file permission mode.
    pub(in ext4) fn set_mode(&self, mode: InodeMode) -> Result<()> {
        self.update_attributes(|inner| {
            inner.set_mode(mode);
            inner.set_ctime(utils::now());
        })
    }

    /// Returns the owner user ID.
    pub(in ext4) fn uid(&self) -> u32 {
        self.inner.read().uid()
    }

    /// Sets the owner user ID.
    pub(in ext4) fn set_uid(&self, uid: u32) -> Result<()> {
        self.update_attributes(|inner| {
            inner.set_uid(uid);
            inner.set_ctime(utils::now());
        })
    }

    /// Returns the owner group ID.
    pub(in ext4) fn gid(&self) -> u32 {
        self.inner.read().gid()
    }

    /// Sets the owner group ID.
    pub(in ext4) fn set_gid(&self, gid: u32) -> Result<()> {
        self.update_attributes(|inner| {
            inner.set_gid(gid);
            inner.set_ctime(utils::now());
        })
    }

    /// Returns the last access time.
    pub(in ext4) fn atime(&self) -> Duration {
        self.inner.read().atime()
    }

    /// Sets the last access time.
    pub(in ext4) fn set_atime(&self, time: Duration) {
        {
            let inner = self.inner.read();
            if inner.atime() == inner.truncate_time(time) {
                return;
            }
        }
        let _ = self.update_attributes(|inner| inner.set_atime(time));
    }

    /// Returns the last data modification time.
    pub(in ext4) fn mtime(&self) -> Duration {
        self.inner.read().mtime()
    }

    /// Sets the last data modification time.
    pub(in ext4) fn set_mtime(&self, time: Duration) {
        let _ = self.update_attributes(|inner| inner.set_mtime(time));
    }

    /// Returns the last metadata change time.
    pub(in ext4) fn ctime(&self) -> Duration {
        self.inner.read().ctime()
    }

    /// Sets the last metadata change time.
    pub(in ext4) fn set_ctime(&self, time: Duration) {
        let _ = self.update_attributes(|inner| inner.set_ctime(time));
    }

    /// Reads one extended-attribute value and writes it to `value_writer`.
    pub(in ext4) fn get_xattr(
        &self,
        name: XattrName,
        value_writer: &mut VmWriter,
    ) -> Result<usize> {
        let xattr = self
            .xattr
            .as_ref()
            .ok_or_else(|| errno!(ENODATA, "xattr not supported on this inode type"))?;
        let fs = self.fs()?;
        xattr.get_xattr(&fs, name, value_writer)
    }

    /// Writes the extended attribute names selected by `namespace` to `list_writer`.
    pub(in ext4) fn list_xattr(
        &self,
        namespace: XattrNamespace,
        list_writer: &mut VmWriter,
    ) -> Result<usize> {
        let Some(xattr) = self.xattr.as_ref() else {
            return Ok(0);
        };
        let fs = self.fs()?;
        xattr.list_xattr(&fs, namespace, list_writer)
    }

    /// Creates or replaces one extended attribute.
    pub(in ext4) fn set_xattr(
        &self,
        name: XattrName,
        value_reader: &mut VmReader,
        flags: XattrSetFlags,
    ) -> Result<()> {
        let xattr = self.xattr_for_update()?;
        // A page fault can wait for `munmap`, which may reclaim an inode and
        // wait for our transaction to commit. Copy before joining it.
        let entry = XattrEntryData::from_reader(name, value_reader)?;
        self.update_xattr(xattr, |update| xattr.set_xattr(update, entry, flags))
    }

    /// Removes one extended attribute.
    pub(in ext4) fn remove_xattr(&self, name: XattrName) -> Result<()> {
        let xattr = self.xattr_for_update()?;
        self.update_xattr(xattr, |update| xattr.remove_xattr(update, name))
    }

    fn xattr_for_update(&self) -> Result<&Xattr> {
        self.xattr
            .as_ref()
            .ok_or_else(|| errno!(EPERM, "xattr not supported on this inode type"))
    }

    fn update_xattr(
        &self,
        xattr: &Xattr,
        modify_fn: impl FnOnce(&mut MetadataUpdate<'_>) -> Result<()>,
    ) -> Result<()> {
        let fs = self.fs()?;
        let mut update = fs.begin_update(UpdateKind::Xattr)?;
        let mutation_guard = xattr.mutation_lock.lock();
        modify_fn(&mut update)?;
        let new_bid = xattr.bid();

        let mut inner = self.inner.write();
        inner.set_file_acl(new_bid);
        inner.set_ctime(utils::now());
        inner.stage(&mut update, self.ino)?;
        drop(inner);
        drop(mutation_guard);
        update.finish()
    }

    fn update_attributes(&self, modify: impl FnOnce(&mut InodeInner)) -> Result<()> {
        let fs = self.fs()?;
        let mut update = fs.begin_update(UpdateKind::Attribute)?;
        let mut inner = self.inner.write();
        modify(&mut inner);
        inner.stage(&mut update, self.ino)?;
        drop(inner);
        update.finish()
    }
}
