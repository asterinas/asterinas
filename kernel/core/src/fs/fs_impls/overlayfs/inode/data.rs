// SPDX-License-Identifier: MPL-2.0

//! Data-path delegation for overlay inodes.
//!
//! Reads go through the data take point ([`OverlayInode::data_object`]), which is
//! the upper once it holds the data and the topmost lower otherwise; a
//! lower-backed read carries `O_NOATIME` so a read never updates the lower atime.
//! Writes are upper-backed by construction: the data take point
//! ([`OverlayInode::writable_data_object`]) completes a metadata-only copy-up
//! before the handle is used, so the data path never bypasses it. `resize` runs
//! that take point itself, while `write_at` and `fallocate` take the receiver's
//! own upper, which the writable open has already promoted. `O_APPEND` is
//! serialized under the per-inode transaction lock.

use super::OverlayInode;
use crate::{
    fs::{
        file::{StatusFlags, SyncMode},
        fs_impls::overlayfs::fs::mount::FsyncMode,
        vfs::{
            inode::{FallocMode, SymbolicLink},
            path::Dentry,
        },
    },
    prelude::*,
    vm::page_cache::{Readahead, Vmo},
};

impl OverlayInode {
    pub(super) fn read_at_impl(
        &self,
        offset: usize,
        writer: &mut VmWriter,
        status_flags: StatusFlags,
        readahead: Option<&Readahead>,
    ) -> Result<usize> {
        let data = self.data_object();
        let status_flags = data.status_flags_for_read(status_flags);
        if let Some(readahead) = readahead {
            data.real_inode()
                .read_at_ahead(offset, writer, status_flags, readahead)
        } else {
            data.real_inode().read_at(offset, writer, status_flags)
        }
    }

    pub(super) fn write_at_impl(
        &self,
        offset: usize,
        reader: &mut VmReader,
        status_flags: StatusFlags,
    ) -> Result<usize> {
        if status_flags.contains(StatusFlags::O_APPEND) {
            return self.append_write(reader, status_flags);
        }
        self.writable_upper()
            .real_inode()
            .write_at(offset, reader, status_flags)
    }

    fn append_write(&self, reader: &mut VmReader, status_flags: StatusFlags) -> Result<usize> {
        let _guard = self.lock();
        let real = self.writable_upper();
        let offset = real.real_inode().size();
        real.real_inode().write_at(offset, reader, status_flags)
    }

    pub(super) fn seek_end_impl(&self) -> Option<usize> {
        self.real_object().real_inode().seek_end()
    }

    // `truncate()` does no VFS `MAY_WRITE` check, so the take point runs before any side effect.
    pub(super) fn resize_impl(&self, self_dentry: &Dentry, new_size: usize) -> Result<()> {
        let upper = self.writable_data_object(self_dentry)?;
        upper.real_inode().resize(upper.dentry(), new_size)
    }

    pub(super) fn fallocate_impl(&self, mode: FallocMode, offset: usize, len: usize) -> Result<()> {
        // The writable open already ran the take point, so no second take point is needed here.
        self.writable_upper()
            .real_inode()
            .fallocate(mode, offset, len)
    }

    pub(super) fn sync_impl(&self, mode: SyncMode) -> Result<()> {
        let _guard = self.lock();
        if self.fs_arc().policy().fsync_mode() == FsyncMode::Volatile {
            return self.fs_arc().check_volatile_upper_errors();
        }
        let Some(upper) = self.upper.get() else {
            return Ok(());
        };
        if upper.real_inode().type_().is_directory() {
            return upper.real_inode().sync(mode);
        }
        // A metadata-only upper entry keeps its data in a lower, which is never synced here.
        if mode == SyncMode::Data && !self.has_upper_data() {
            return Ok(());
        }
        upper.real_inode().sync(mode)
    }

    pub(super) fn read_link_impl(&self) -> Result<SymbolicLink> {
        self.real_object().real_inode().read_link()
    }

    pub(super) fn page_cache_impl(&self) -> Option<Arc<Vmo>> {
        self.data_object().real_inode().page_cache()
    }
}
