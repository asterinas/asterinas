// SPDX-License-Identifier: MPL-2.0

#![expect(unused_variables)]

//! Opened File Handle

use core::fmt::Display;

use super::{
    AccessMode, FileCommon, InodeHandle, SettableStatusFlags, StatusFlags, file_table::FdFlags,
    inode_handle::SeekFrom,
};
use crate::{
    fs::vfs::{inode::FallocMode, path::Path},
    net::socket::Socket,
    prelude::*,
    process::{Process, signal::Pollable},
    util::ioctl::RawIoctl,
    vm::{
        page_cache::{Readahead, VmoHandle},
        vmar::{FileMmapRequest, MapHandle},
    },
};

/// A per-operation override for a file's append status.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WriteAppendMode {
    /// Use the file description's `O_APPEND` status.
    UseFileStatus,
    /// Append this operation regardless of the file description's status.
    Append,
    /// Do not append this operation even if the file description has `O_APPEND`.
    NoAppend,
}

/// The basic operations defined on a file
pub(crate) trait FileLike: Pollable + Send + Sync + Any {
    /// Reads data from this file.
    ///
    /// By default, this method returns `EBADF`
    /// if the file is not readable,
    /// or `EINVAL` if the file type does not support `read`.
    /// These are distinct conditions:
    /// `access_mode` may say that a file is readable,
    /// while the file type still does not support `read`,
    /// as with epoll files and pid files.
    ///
    /// Implementors should override this method if the file type supports reads.
    /// An overriding implementation must check whether `access_mode` is readable
    /// before performing the operation.
    fn read(&self, writer: &mut VmWriter) -> Result<usize> {
        if !self.common().access_mode().is_readable() {
            return Err(errno!(EBADF, "the file is not opened for reading"));
        }
        Err(errno!(EINVAL, "read is not supported for this file type"))
    }

    /// Writes data to this file.
    ///
    /// By default, this method returns `EBADF`
    /// if the file is not writable,
    /// or `EINVAL` if the file type does not support `write`.
    /// These are distinct conditions:
    /// `access_mode` may say that a file is writable,
    /// while the file type still does not support `write`,
    /// as with epoll files and pid files.
    ///
    /// Implementors should override this method if the file type supports writes.
    /// An overriding implementation must check whether `access_mode` is writable
    /// before performing the operation.
    fn write(&self, reader: &mut VmReader) -> Result<usize> {
        if !self.common().access_mode().is_writable() {
            return Err(errno!(EBADF, "the file is not opened for writing"));
        }
        Err(errno!(EINVAL, "write is not supported for this file type"))
    }

    /// Writes with a per-operation append override. A `None` offset uses the
    /// file cursor as in [`Self::write`]. An explicit offset leaves the cursor
    /// unchanged as in [`Self::write_at`].
    fn write_with_flags(
        &self,
        offset: Option<usize>,
        reader: &mut VmReader,
        append_mode: WriteAppendMode,
    ) -> Result<usize> {
        if append_mode != WriteAppendMode::UseFileStatus {
            return Err(errno!(EOPNOTSUPP, "per-operation append is not supported"));
        }
        match offset {
            Some(pos) => self.write_at(pos, reader),
            None => self.write(reader),
        }
    }

    /// Read at the given file offset.
    ///
    /// The file must be seekable to support `read_at`.
    /// Unlike [`read`], `read_at` will not change the file offset.
    ///
    /// [`read`]: FileLike::read
    fn read_at(&self, offset: usize, writer: &mut VmWriter) -> Result<usize> {
        Err(errno!(ESPIPE, "read_at is not supported"))
    }

    /// Write at the given file offset.
    ///
    /// The file must be seekable to support `write_at`.
    /// Unlike [`write`], `write_at` will not change the file offset.
    /// If the file is append-only, the `offset` will be ignored.
    ///
    /// [`write`]: FileLike::write
    fn write_at(&self, offset: usize, reader: &mut VmReader) -> Result<usize> {
        Err(errno!(ESPIPE, "write_at is not supported"))
    }

    fn ioctl(&self, raw_ioctl: RawIoctl) -> Result<i32> {
        // `ENOTTY` means that "The specified operation does not apply to the kind of object that
        // the file descriptor references".
        // Reference: <https://man7.org/linux/man-pages/man2/ioctl.2.html>.
        Err(errno!(ENOTTY, "ioctl is not supported"))
    }

    /// Obtains the mappable object to map this file into the user address space.
    ///
    /// If this file has a corresponding mappable object of [`Mappable`],
    /// then it can be either an inode or an MMIO region.
    ///
    /// Implementations may inspect the mapping request to reject unsupported
    /// mapping semantics.
    fn mappable(&self, request: FileMmapRequest) -> Result<MappableObject<'_>> {
        // `ENODEV` means that "The underlying filesystem of the specified file does not support
        // memory mapping".
        // Reference: <https://man7.org/linux/man-pages/man2/mmap.2.html>.
        Err(errno!(ENODEV, "the file is not mappable"))
    }

    /// Returns the readahead policy shared by buffered reads and file mappings.
    fn readahead(&self) -> Option<&Readahead> {
        None
    }

    fn resize(&self, new_size: usize) -> Result<()> {
        Err(errno!(EINVAL, "resize is not supported"))
    }

    /// Returns the status flags that can be set for this file.
    fn settable_status_flags(&self) -> SettableStatusFlags {
        // `O_ASYNC` and `O_DIRECT` can only be set on file descriptions that explicitly
        // support them.
        SettableStatusFlags::minimal()
    }

    fn seek(&self, seek_from: SeekFrom) -> Result<usize> {
        Err(errno!(ESPIPE, "seek is not supported"))
    }

    fn fallocate(&self, _mode: FallocMode, _offset: usize, _len: usize) -> Result<()> {
        Err(errno!(
            ENODEV,
            "fallocate is not supported for this file type"
        ))
    }

    fn as_socket(&self) -> Option<&dyn Socket> {
        None
    }

    /// Returns the common state shared by file-like objects.
    fn common(&self) -> &FileCommon;

    /// Dumps information to appear in the `fdinfo` file under procfs.
    ///
    /// This method must not break atomic mode because it will be called with the file table's spin
    /// lock held. There are two strategies for implementing this method:
    ///  - If the necessary information can be obtained without breaking atomic mode, the method
    ///    can collect and return the information directly. `Arc<Self>` should be dropped and
    ///    should not appear in the returned `Box<dyn Display>`.
    ///  - Otherwise, if the file can be dropped asynchronously in another process, the method can
    ///    return a `Box<dyn Display>` containing the `Arc<Self>`, so that the information can be
    ///    collected later in its `Display::display()` method, after dropping the file table's spin
    ///    lock.
    fn dump_proc_fdinfo(self: Arc<Self>, fd_flags: FdFlags) -> Box<dyn Display>;

    /// Synchronizes the file according to `mode`.
    ///
    /// File-like objects do not support synchronization by default. Linux returns `EINVAL`
    /// when a file's operations do not provide an `fsync` method.
    /// Reference: <https://github.com/torvalds/linux/blob/v6.16/fs/sync.c#L179-L188>
    fn sync(&self, _mode: SyncMode) -> Result<()> {
        Err(errno!(EINVAL, "the file does not support synchronization"))
    }
}

impl dyn FileLike {
    /// Returns the path associated with the file description.
    pub(crate) fn path(&self) -> &Path {
        self.common().path()
    }

    /// Returns the access mode of this file.
    ///
    /// The access mode indicates whether the file descriptor is readable or writable.
    /// Readability is required for operations
    /// such as [`read`], [`read_at`], and read-only memory mappings.
    /// Writability is required for operations
    /// such as [`write`], [`write_at`], [`resize`], [`fallocate`],
    /// and writable memory mappings.
    ///
    /// The access mode is set when the file description is created
    /// and remains unchanged for its lifetime.
    ///
    /// [`read`]: FileLike::read
    /// [`read_at`]: FileLike::read_at
    /// [`write`]: FileLike::write
    /// [`write_at`]: FileLike::write_at
    /// [`resize`]: FileLike::resize
    /// [`fallocate`]: FileLike::fallocate
    pub(crate) fn access_mode(&self) -> AccessMode {
        self.common().access_mode()
    }

    /// Returns the status flags of the file description.
    pub(crate) fn status_flags(&self) -> StatusFlags {
        self.common().status_flags()
    }

    /// Updates file status flags atomically.
    ///
    /// `O_ASYNC` is ignored if it is not supported. An attempt to enable
    /// unsupported `O_DIRECT` returns `EINVAL`.
    pub(crate) fn update_status_flags(&self, mut update: StatusFlagsUpdate) -> Result<()> {
        let settable_flags = self.settable_status_flags();
        if update.flags().contains(StatusFlags::O_DIRECT)
            && !settable_flags.contains(StatusFlags::O_DIRECT)
        {
            return Err(errno!(EINVAL, "the `O_DIRECT` flag is not supported"));
        }
        if !settable_flags.contains(StatusFlags::O_ASYNC) {
            update.ignore(StatusFlags::O_ASYNC);
        }

        self.common().update_status_flags(self, update);
        Ok(())
    }

    /// Updates the `O_NONBLOCK` status flag.
    pub(crate) fn update_status_nonblock(&self, is_nonblocking: bool) {
        let update = if is_nonblocking {
            StatusFlagsUpdate::set(StatusFlags::O_NONBLOCK)
        } else {
            StatusFlagsUpdate::unset(StatusFlags::O_NONBLOCK)
        };

        self.common().update_status_flags(self, update);
    }

    /// Updates the `O_ASYNC` status flag.
    ///
    /// An attempt to enable `O_ASYNC` on a file that does not support it returns
    /// `ENOTTY`.
    pub(crate) fn update_status_async(&self, is_async: bool) -> Result<()> {
        let settable_flags = self.settable_status_flags();
        if is_async && !settable_flags.contains(StatusFlags::O_ASYNC) {
            return Err(errno!(ENOTTY, "signal-driven I/O is not supported"));
        }

        let update = if is_async {
            StatusFlagsUpdate::set(StatusFlags::O_ASYNC)
        } else {
            StatusFlagsUpdate::unset(StatusFlags::O_ASYNC)
        };

        self.common().update_status_flags(self, update);
        Ok(())
    }

    /// Sets a process as the owner of the file description.
    ///
    /// Passing `None` clears the current owner.
    ///
    /// The owner receives `SIGIO` for I/O events on the file description when `O_ASYNC` is set.
    pub(crate) fn set_owner(&self, owner: Option<&Arc<Process>>, ctx: &Context) {
        self.common().owner().set(self, owner, ctx);
    }

    pub(crate) fn downcast_ref<T: FileLike>(&self) -> Option<&T> {
        (self as &dyn Any).downcast_ref::<T>()
    }

    pub(crate) fn read_bytes(&self, buf: &mut [u8]) -> Result<usize> {
        let mut writer = VmWriter::from(buf).to_fallible();
        self.read(&mut writer)
    }

    pub(crate) fn write_bytes(&self, buf: &[u8]) -> Result<usize> {
        let mut reader = VmReader::from(buf).to_fallible();
        self.write(&mut reader)
    }

    pub(crate) fn read_bytes_at(&self, offset: usize, buf: &mut [u8]) -> Result<usize> {
        let mut writer = VmWriter::from(buf).to_fallible();
        self.read_at(offset, &mut writer)
    }

    #[expect(dead_code)]
    pub(crate) fn write_bytes_at(&self, offset: usize, buf: &[u8]) -> Result<usize> {
        let mut reader = VmReader::from(buf).to_fallible();
        self.write_at(offset, &mut reader)
    }

    pub(crate) fn as_socket_or_err(&self) -> Result<&dyn Socket> {
        self.as_socket()
            .ok_or_else(|| errno!(ENOTSOCK, "the file is not a socket"))
    }

    pub(crate) fn as_inode_handle_or_err(&self) -> Result<&InodeHandle> {
        self.downcast_ref()
            .ok_or_else(|| errno!(EINVAL, "the file is not related to an inode"))
    }
}

/// An atomic update to a subset of file status flags.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StatusFlagsUpdate {
    mask: StatusFlags,
    flags: StatusFlags,
}

impl StatusFlagsUpdate {
    /// Creates an update that replaces all updatable flags with `flags`.
    ///
    /// Replacing flags outside [`StatusFlags::SETFL_MASK`] is a no-op.
    pub(crate) fn replace(mut flags: StatusFlags) -> Self {
        flags &= StatusFlags::SETFL_MASK;
        Self::new(StatusFlags::SETFL_MASK, flags)
    }

    /// Creates an update that sets `flags`.
    ///
    /// Setting flags outside [`StatusFlags::SETFL_MASK`] is a no-op.
    pub(crate) fn set(mut flags: StatusFlags) -> Self {
        flags &= StatusFlags::SETFL_MASK;
        Self::new(flags, flags)
    }

    /// Creates an update that unsets `flags`.
    ///
    /// Unsetting flags outside [`StatusFlags::SETFL_MASK`] is a no-op.
    pub(crate) fn unset(mut flags: StatusFlags) -> Self {
        flags &= StatusFlags::SETFL_MASK;
        Self::new(flags, StatusFlags::empty())
    }

    /// Makes this update leave `flags` unchanged.
    fn ignore(&mut self, flags: StatusFlags) {
        self.mask.remove(flags);
        self.flags &= self.mask;
    }

    fn new(mask: StatusFlags, flags: StatusFlags) -> Self {
        Self { mask, flags }
    }

    /// Returns the flags that this update will set.
    pub(super) fn flags(self) -> StatusFlags {
        self.flags
    }

    /// Returns whether this update affects any of the specified flags.
    pub(super) fn affects(self, flags: StatusFlags) -> bool {
        self.mask.intersects(flags)
    }

    /// Applies this update to the current file status flags.
    pub(super) fn apply(self, current: StatusFlags) -> StatusFlags {
        (current - self.mask) | self.flags
    }
}

/// An object that may be memory mapped into the user address space.
pub enum MappableObject<'a> {
    /// A VMO (i.e., page cache).
    Vmo(VmoHandle),
    /// A device mapping.
    Device(&'a dyn Mappable),
}

/// A trait that describes memory mapping behavior for special files (in `mmap`).
pub trait Mappable {
    /// Fills the memory region to map with `handle`.
    ///
    /// `offset` specifies the file offset, which must be page-aligned.
    ///
    /// This method may fail after some pages have already been installed
    /// through `handle`. In this case, the caller should remove those pages
    /// and destroy the memory mapping.
    fn map(&self, offset: usize, handle: MapHandle) -> Result<Box<dyn MappedObject>>;
}

/// A trait that describes memory mapping behavior for special files (after `mmap`).
pub trait MappedObject: Send + Sync + Debug {
    /// Duplicates the memory mapping at the specific offset.
    ///
    /// `offset` specifies the memory address offset within the mapping, which must be smaller than
    /// the mapping size and page-aligned.
    fn dup_at_offset(&self, offset: usize) -> Box<dyn MappedObject>;

    /// Handles the page fault.
    ///
    /// `offset` specifies the memory address offset within the mapping, which must be smaller than
    /// the mapping size and page-aligned.
    fn handle_page_fault(&self, _offset: usize, _handle: MapHandle) -> Result<()> {
        Err(errno!(
            EFAULT,
            "device memory page faults cannot be resolved"
        ))
    }
}

impl dyn MappedObject {
    /// Duplicates the memory mapping.
    pub(crate) fn dup(&self) -> Box<dyn MappedObject> {
        self.dup_at_offset(0)
    }
}

/// Specifies the extent of a file synchronization operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SyncMode {
    /// Synchronizes file data and the metadata required to retrieve it.
    Data,
    /// Synchronizes file data and all associated metadata.
    Full,
}
