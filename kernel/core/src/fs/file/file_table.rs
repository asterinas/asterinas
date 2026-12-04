// SPDX-License-Identifier: MPL-2.0

use core::{
    fmt::Display,
    sync::atomic::{AtomicU8, Ordering},
};

use aster_util::{ranged_integer::RangedU32, slot_vec::SlotVec};
use ostd::sync::RwArc;

use super::file_handle::FileLike;
use crate::{
    fs::vfs::range_lock::RangeLockOwner,
    prelude::*,
    process::{
        ResourceType,
        posix_thread::{AsPosixThread, FileTableRefMut},
    },
};

/// Represents a validated, non-negative file descriptor.
///
/// The value is guaranteed to be in the range `[0, i32::MAX]`.
/// Use [`RawFileDesc`] at syscall boundaries,
/// then convert to `FileDesc` via `TryFrom` for kernel-internal use.
///
/// Some system calls (e.g., `fcntl`) reinterpret
/// values of types other than [`RawFileDesc`] (e.g., `u64` or `usize`)
/// as file descriptors. Linux typically truncates the high bits
/// without checking whether the full argument fits in range.
/// To avoid accidental misuse, we do not implement `TryFrom` for
/// those types. The syscall layer should first convert them to
/// a [`RawFileDesc`] in an explicit, syscall-specific way,
/// and then convert that value to a `FileDesc`.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct FileDesc(RangedU32<0, { i32::MAX as _ }>);

/// A raw file descriptor as received from or returned to user space.
///
/// This is the `int` type from Linux syscall signatures.
/// It may hold negative sentinel values like `AT_FDCWD` (-100).
/// Convert to [`FileDesc`] via `TryFrom` before use.
pub(crate) type RawFileDesc = i32;

impl FileDesc {
    /// File descriptor 0.
    pub(crate) const ZERO: Self = Self(RangedU32::new(0));
}

impl Display for FileDesc {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}", self.0.get())
    }
}

impl From<FileDesc> for RawFileDesc {
    fn from(value: FileDesc) -> Self {
        value.0.get() as _
    }
}

impl From<FileDesc> for isize {
    fn from(value: FileDesc) -> Self {
        value.0.get() as _
    }
}

impl From<FileDesc> for u32 {
    fn from(value: FileDesc) -> Self {
        value.0.get()
    }
}

impl From<FileDesc> for u64 {
    fn from(value: FileDesc) -> Self {
        value.0.get() as _
    }
}

impl From<FileDesc> for usize {
    fn from(value: FileDesc) -> Self {
        value.0.get() as _
    }
}

// Intentionally, `TryFrom<RawFileDesc>` is
// the only `TryFrom` implementation for `FileDesc`.
//
// We do not implement conversions from wider integer types
// for Linux compatibility reasons; see the `FileDesc` type docs.
// We also do not implement `TryFrom<u32>` directly,
// to encourage callers to name `RawFileDesc` explicitly
// instead of using a plain `u32`.
impl TryFrom<RawFileDesc> for FileDesc {
    type Error = Error;

    fn try_from(value: RawFileDesc) -> Result<Self> {
        if value < 0 {
            return_errno_with_message!(Errno::EBADF, "negative FDs are not valid");
        }
        Ok(Self(RangedU32::new(value.cast_unsigned())))
    }
}

/// A file table.
///
/// A file table is created within an [`RwArc`] and remains within it (see [`Self::new`] and
/// [`Self::fork_from`]). The file table's address is used as a [`RangeLockOwner`], so users should
/// not try to move the file table to a different address.
pub(crate) struct FileTable {
    table: SlotVec<FileTableEntry>,
}

impl FileTable {
    /// Creates a new file table.
    pub(crate) fn new() -> RwArc<Self> {
        RwArc::new(Self {
            table: SlotVec::new(),
        })
    }

    /// Creates a new file table containing clones of all entries in `parent`.
    pub(crate) fn fork_from(parent: &Self) -> RwArc<Self> {
        RwArc::new(Self {
            table: parent.table.clone(),
        })
    }

    /// Returns the range-lock owner of `file_table`.
    pub(crate) fn range_lock_owner(file_table: &RwArc<Self>) -> RangeLockOwner {
        RangeLockOwner::from_address(file_table.as_ptr().addr())
    }

    fn as_range_lock_owner(&self) -> RangeLockOwner {
        RangeLockOwner::from_address(self as *const Self as usize)
    }

    pub(crate) fn len(&self) -> usize {
        self.table.slots_len()
    }

    /// Duplicates `fd` onto the lowest-numbered available descriptor equal to
    /// or greater than `ceil_fd`.
    pub(crate) fn dup_ceil(
        &mut self,
        fd: FileDesc,
        ceil_fd: FileDesc,
        flags: FdFlags,
    ) -> Result<FileDesc> {
        let entry = self.duplicate_entry(fd, flags)?;

        // Get the lowest-numbered available fd equal to or greater than `ceil_fd`.
        let get_min_free_fd = || -> usize {
            let ceil_fd = ceil_fd.into();
            if self.table.get(ceil_fd).is_none() {
                return ceil_fd;
            }

            for idx in ceil_fd + 1..self.len() {
                if self.table.get(idx).is_none() {
                    return idx;
                }
            }
            self.len()
        };

        let min_free_fd = get_min_free_fd();
        // `F_DUPFD` is subject to `RLIMIT_NOFILE` too, even with a floor at or
        // beyond the limit (Linux `alloc_fd()` in `fs/file.c`).
        if min_free_fd >= current_nofile_limit() {
            return_errno_with_message!(
                Errno::EMFILE,
                "the per-process file descriptor limit is reached"
            );
        }
        self.table.put_at(min_free_fd, entry);
        // Resource limits guarantee the table never exceeds `i32::MAX` entries.
        Ok((min_free_fd as RawFileDesc).try_into().unwrap())
    }

    /// Duplicates `fd` onto the exact descriptor number `new_fd`.
    pub(crate) fn dup_exact(
        &mut self,
        fd: FileDesc,
        new_fd: FileDesc,
        flags: FdFlags,
    ) -> Result<Option<ClosedFile>> {
        let entry = self.duplicate_entry(fd, flags)?;
        let closed_file = self.close_file(new_fd);
        self.table.put_at(new_fd.into(), entry);
        Ok(closed_file)
    }

    fn duplicate_entry(&self, fd: FileDesc, flags: FdFlags) -> Result<FileTableEntry> {
        let file = self
            .table
            .get(fd.into())
            .map(|entry| entry.installed_file().cloned())
            .and_then(|file| file)
            .ok_or_else(|| Error::with_message(Errno::EBADF, "the FD does not exist"))?;
        Ok(FileTableEntry::new(file, flags))
    }

    /// Inserts a file into the table, returning `EMFILE` when the descriptor
    /// would reach the soft `RLIMIT_NOFILE` limit, as Linux's `alloc_fd()` does.
    pub(crate) fn insert(&mut self, item: Arc<dyn FileLike>, flags: FdFlags) -> Result<FileDesc> {
        let limit = current_nofile_limit();
        let entry = FileTableEntry::new(item, flags);
        let Some(raw_fd) = self.table.put_below(entry, limit) else {
            return_errno_with_message!(
                Errno::EMFILE,
                "the per-process file descriptor limit is reached"
            );
        };
        // Resource limits guarantee the table never exceeds `i32::MAX` entries.
        Ok((raw_fd as RawFileDesc).try_into().unwrap())
    }

    /// Inserts a file without consulting `RLIMIT_NOFILE`; only for kernel-side
    /// wiring that runs before any user process exists (stdin/stdout/stderr).
    pub(crate) fn insert_force(&mut self, item: Arc<dyn FileLike>, flags: FdFlags) -> FileDesc {
        let entry = FileTableEntry::new(item, flags);
        // Resource limits guarantee the table never exceeds `i32::MAX` entries.
        (self.table.put(entry) as RawFileDesc).try_into().unwrap()
    }

    /// Reserves a descriptor (Linux's `get_unused_fd_flags()`), so a caller can
    /// secure the budget before its side effect and race-free against threads
    /// sharing the table. Unusable until [`Self::install`].
    pub(crate) fn reserve(&mut self, flags: FdFlags) -> Result<FileDesc> {
        let entry = FileTableEntry::reserved(flags);
        let Some(raw_fd) = self.table.put_below(entry, current_nofile_limit()) else {
            return_errno_with_message!(
                Errno::EMFILE,
                "the per-process file descriptor limit is reached"
            );
        };
        // Resource limits guarantee the table never exceeds `i32::MAX` entries.
        Ok((raw_fd as RawFileDesc).try_into().unwrap())
    }

    pub(crate) fn install(&mut self, fd: FileDesc, file: Arc<dyn FileLike>) {
        let entry = self
            .table
            .get_mut(fd.into())
            .expect("the reserved descriptor must exist");
        entry.install(file);
    }

    pub(crate) fn reserve_pair(&mut self, flags: FdFlags) -> Result<(FileDesc, FileDesc)> {
        let first = self.reserve(flags)?;
        match self.reserve(flags) {
            Ok(second) => Ok((first, second)),
            Err(e) => {
                self.table.remove(first.into());
                Err(e)
            }
        }
    }

    pub(crate) fn install_pair(
        &mut self,
        first: FileDesc,
        first_file: Arc<dyn FileLike>,
        second: FileDesc,
        second_file: Arc<dyn FileLike>,
    ) {
        self.install(first, first_file);
        self.install(second, second_file);
    }

    pub(crate) fn close_file(&mut self, fd: FileDesc) -> Option<ClosedFile> {
        let removed_entry = self.table.remove(fd.into())?;
        let file = removed_entry.file?;
        // POSIX record locks are process-associated and Linux drops them when any fd for the inode is
        // closed by that process, even if duplicated descriptors still exist.
        //
        // Reference: <https://man7.org/linux/man-pages/man2/fcntl_locking.2.html>
        Some(ClosedFile::new(file, self.as_range_lock_owner()))
    }

    pub(crate) fn close_files_on_exec(&mut self) -> Vec<ClosedFile> {
        self.close_files(|entry| entry.flags().contains(FdFlags::CLOEXEC))
    }

    fn close_files<F>(&mut self, should_close: F) -> Vec<ClosedFile>
    where
        F: Fn(&FileTableEntry) -> bool,
    {
        let mut closed_files = Vec::new();
        let closed_fds: Vec<FileDesc> = self
            .table
            .idxes_and_items()
            .filter_map(|(idx, entry)| {
                if should_close(entry) {
                    // Resource limits guarantee the table never exceeds `i32::MAX` entries.
                    Some((idx as RawFileDesc).try_into().unwrap())
                } else {
                    None
                }
            })
            .collect();

        for fd in closed_fds {
            if let Some(closed_file) = self.close_file(fd) {
                closed_files.push(closed_file);
            }
        }

        closed_files
    }

    pub(crate) fn get_file(&self, fd: FileDesc) -> Result<&Arc<dyn FileLike>> {
        self.table
            .get(fd.into())
            .and_then(|entry| entry.installed_file())
            .ok_or_else(|| Error::with_message(Errno::EBADF, "the FD does not exist"))
    }

    pub(crate) fn get_entry(&self, fd: FileDesc) -> Result<&FileTableEntry> {
        let entry = self
            .table
            .get(fd.into())
            .ok_or_else(|| Error::with_message(Errno::EBADF, "the FD does not exist"))?;
        if entry.installed_file().is_none() {
            return_errno_with_message!(Errno::EBADF, "the FD is not installed yet");
        }
        Ok(entry)
    }

    pub(crate) fn get_entry_mut(&mut self, fd: FileDesc) -> Result<&mut FileTableEntry> {
        let entry = self
            .table
            .get_mut(fd.into())
            .ok_or_else(|| Error::with_message(Errno::EBADF, "the FD does not exist"))?;
        if entry.installed_file().is_none() {
            return_errno_with_message!(Errno::EBADF, "the FD is not installed yet");
        }
        Ok(entry)
    }

    pub(crate) fn fds_and_files(&self) -> impl Iterator<Item = (FileDesc, &'_ Arc<dyn FileLike>)> {
        // Resource limits guarantee the table never exceeds `i32::MAX` entries.
        self.table
            .idxes_and_items()
            .filter_map(|(idx, entry)| entry.installed_file().map(|file| (idx, file)))
            .map(|(idx, file)| ((idx as RawFileDesc).try_into().unwrap(), file))
    }
}

impl Drop for FileTable {
    fn drop(&mut self) {
        for (_, file) in self.fds_and_files() {
            if let Ok(inode_handle) = file.as_inode_handle_or_err() {
                inode_handle.release_range_locks(self.as_range_lock_owner());
            }
        }
    }
}

/// A file removed from a [`FileTable`] whose close cleanup is pending.
///
/// Dropping this value may block, so it must be dropped after releasing the file-table lock.
#[must_use = "close cleanup runs when this value is dropped"]
pub(crate) struct ClosedFile {
    file: Arc<dyn FileLike>,
    range_lock_owner: RangeLockOwner,
}

impl ClosedFile {
    fn new(file: Arc<dyn FileLike>, range_lock_owner: RangeLockOwner) -> Self {
        Self {
            file,
            range_lock_owner,
        }
    }
}

impl Drop for ClosedFile {
    fn drop(&mut self) {
        if let Ok(inode_handle) = self.file.as_inode_handle_or_err() {
            inode_handle.release_range_locks(self.range_lock_owner);
        }
    }
}

/// A helper trait that provides methods to operate the file table.
pub(crate) trait WithFileTable {
    /// Calls `f` with the file table.
    ///
    /// This method is lockless if the file table is not shared. Otherwise, `f` is called while
    /// holding the read lock on the file table.
    fn read_with<R>(&mut self, f: impl FnOnce(&FileTable) -> R) -> R;
}

impl WithFileTable for FileTableRefMut<'_> {
    fn read_with<R>(&mut self, f: impl FnOnce(&FileTable) -> R) -> R {
        let file_table = self.unwrap();

        if let Some(inner) = file_table.get() {
            f(inner)
        } else {
            f(&file_table.read())
        }
    }
}

/// Gets a file from a file descriptor as fast as possible.
///
/// `file_table` should be a mutable borrow of the file table contained in the `file_table` field
/// (which is a [`RefCell`]) in [`ThreadLocal`]. A mutable borrow is required because its
/// exclusivity can be useful for achieving lockless file lookups.
///
/// If the file table is not shared with another thread, this macro will be free of locks
/// ([`RwArc::read`]) and free of reference counting ([`Arc::clone`]).
///
/// If the file table is shared, the read lock is taken, the file is cloned, and then the read lock
/// is released. Cloning and releasing the lock is necessary because we cannot hold such locks when
/// operating on files, since many operations on files can block.
///
/// Note: This has to be a macro due to a limitation in the Rust borrow check implementation. Once
/// <https://github.com/rust-lang/rust/issues/58910> is fixed, we can try to convert this macro to
/// a function.
///
/// [`RefCell`]: core::cell::RefCell
/// [`ThreadLocal`]: crate::process::posix_thread::ThreadLocal
/// [`RwArc::read`]: ostd::sync::RwArc::read
macro_rules! get_file_fast {
    ($file_table:expr, $file_desc:expr) => {{
        use alloc::borrow::Cow;

        use ostd::sync::RwArc;
        use $crate::{
            fs::file::file_table::{FileDesc, FileTable},
            process::posix_thread::FileTableRefMut,
        };

        let file_table: &mut FileTableRefMut<'_> = $file_table;
        let file_table: &mut RwArc<FileTable> = file_table.unwrap();
        let file_desc: FileDesc = $file_desc;

        if let Some(inner) = file_table.get() {
            // Fast path: The file table is not shared, we can get the file in a lockless way.
            Cow::Borrowed(inner.get_file(file_desc)?)
        } else {
            // Slow path: The file table is shared, we need to hold the lock and clone the file.
            Cow::Owned(file_table.read().get_file(file_desc)?.clone())
        }
    }};
}

pub(crate) use get_file_fast;

pub(crate) struct FileTableEntry {
    /// `None` while the descriptor is reserved but the file has not been
    /// installed yet (see [`FileTable::reserve`]). A reserved descriptor is
    /// not usable by user space.
    file: Option<Arc<dyn FileLike>>,
    flags: AtomicU8,
}

impl FileTableEntry {
    pub(crate) fn new(file: Arc<dyn FileLike>, flags: FdFlags) -> Self {
        Self {
            file: Some(file),
            flags: AtomicU8::new(flags.bits()),
        }
    }

    /// Creates a reserved entry that holds no file yet.
    fn reserved(flags: FdFlags) -> Self {
        Self {
            file: None,
            flags: AtomicU8::new(flags.bits()),
        }
    }

    /// Installs the file of a reserved entry.
    fn install(&mut self, file: Arc<dyn FileLike>) {
        debug_assert!(self.file.is_none());
        self.file = Some(file);
    }

    pub(crate) fn file(&self) -> &Arc<dyn FileLike> {
        self.file
            .as_ref()
            .expect("a reserved descriptor has no file until it is installed")
    }

    /// Returns the file, or `None` if the descriptor is only reserved.
    fn installed_file(&self) -> Option<&Arc<dyn FileLike>> {
        self.file.as_ref()
    }

    pub(crate) fn flags(&self) -> FdFlags {
        FdFlags::from_bits(self.flags.load(Ordering::Relaxed)).unwrap()
    }

    pub(crate) fn set_flags(&self, flags: FdFlags) {
        self.flags.store(flags.bits(), Ordering::Relaxed);
    }
}

impl Clone for FileTableEntry {
    fn clone(&self) -> Self {
        Self {
            file: self.file.clone(),
            flags: AtomicU8::new(self.flags.load(Ordering::Relaxed)),
        }
    }
}

bitflags! {
    pub(crate) struct FdFlags: u8 {
        /// Close on exec
        const CLOEXEC = 1;
    }
}

/// Returns the soft `RLIMIT_NOFILE` limit of the current process.
///
/// Kernel threads have no process and are therefore not subject to the limit;
/// they get `usize::MAX`.
fn current_nofile_limit() -> usize {
    let current = current_thread!();
    let Some(posix_thread) = current.as_posix_thread() else {
        return usize::MAX;
    };
    let process = posix_thread.process();
    let resource_limits = process.resource_limits();
    let limit = resource_limits
        .get_rlimit(ResourceType::RLIMIT_NOFILE)
        .get_cur();
    limit as usize
}
