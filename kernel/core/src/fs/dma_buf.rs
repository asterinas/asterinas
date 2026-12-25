// SPDX-License-Identifier: MPL-2.0

//! Buffer sharing through dma-buf file descriptors.
//!
//! A dma-buf file holds a reference to a [`DmaBuf`].
//! Processes can pass the file descriptor over a Unix domain socket
//! and map the same backing storage with `MAP_SHARED`.
//! Each mapping keeps the storage alive even after the last descriptor is closed.

use core::fmt::{self, Display};

use ostd::task::Task;

use crate::{
    dispatch_ioctl,
    events::IoEvents,
    fs::{
        file::{
            AccessMode, CreationFlags, FileCommon, FileLike, Mappable, MappableObject,
            MappedObject, SeekFrom, StatusFlags,
            file_table::{FdFlags, FileTableInsert},
        },
        pseudofs::AnonInodeFs,
    },
    prelude::*,
    process::signal::{PollHandle, Pollable},
    util::ioctl::RawIoctl,
    vm::vmar::{FileMmapRequest, MapHandle},
};

/// A shareable CPU-coherent buffer.
pub trait DmaBuf: Mappable + Any + Debug + Send + Sync {
    /// Returns the fixed, nonzero, page-aligned buffer size in bytes.
    fn size(&self) -> usize;
}

impl dyn DmaBuf {
    /// Exports a dma-buf file in the current process and returns its descriptor.
    pub fn into_fd(self: Arc<Self>, access_mode: AccessMode, fd_flags: FdFlags) -> Result<i32> {
        let size = self.size();
        if size == 0 || !size.is_multiple_of(PAGE_SIZE) || size > isize::MAX as usize {
            return Err(errno!(EINVAL, "the dma-buf size is invalid"));
        }

        let file = Arc::new(DmaBufFile {
            buffer: self,
            size,
            common: FileCommon::new(
                AnonInodeFs::new_path_with_size(size, |_| "anon_inode:[dmabuf]".to_string()),
                access_mode,
                StatusFlags::empty(),
            ),
        });

        let task = Task::current().unwrap();
        let thread_local = task.as_thread_local().unwrap();
        let file_table = thread_local.borrow_file_table();
        let fd = file_table.lock_and_insert(file, fd_flags)?;
        Ok(fd.into())
    }

    /// Returns an owned reference to the buffer associated with an open dma-buf descriptor.
    pub fn from_fd(raw_fd: i32) -> Result<Arc<Self>> {
        let task = Task::current().unwrap();
        let thread_local = task.as_thread_local().unwrap();
        let file = {
            let file_table = thread_local.borrow_file_table();
            file_table.read().get_file(raw_fd.try_into()?)?.clone()
        };

        let file = file
            .downcast_ref::<DmaBufFile>()
            .ok_or_else(|| errno!(EINVAL, "the file is not a dma-buf"))?;
        Ok(file.buffer.clone())
    }

    pub fn downcast_ref<T: DmaBuf>(&self) -> Option<&T> {
        (self as &dyn Any).downcast_ref()
    }
}

struct DmaBufFile {
    buffer: Arc<dyn DmaBuf>,
    size: usize,
    common: FileCommon,
}

impl FileLike for DmaBufFile {
    fn common(&self) -> &FileCommon {
        &self.common
    }

    fn mappable(&self, request: FileMmapRequest) -> Result<MappableObject<'_>> {
        if !request.is_shared() {
            return Err(errno!(EINVAL, "private dma-buf mappings are not supported"));
        }
        Ok(MappableObject::Device(self))
    }

    fn seek(&self, seek_from: SeekFrom) -> Result<usize> {
        // Only allows size discovery and seeking to zero.
        // Reference: <https://elixir.bootlin.com/linux/v6.17/source/drivers/dma-buf/dma-buf.c#L236-L239>.
        match seek_from {
            SeekFrom::Start(0) => Ok(0),
            SeekFrom::End(0) => Ok(self.size),
            _ => Err(errno!(EINVAL, "the dma-buf seek is invalid")),
        }
    }

    fn ioctl(&self, raw_ioctl: RawIoctl) -> Result<i32> {
        use ioctl_defs::Sync;

        dispatch_ioctl!(match raw_ioctl {
            cmd @ Sync => {
                bitflags::bitflags! {
                    /// Flags for synchronizing CPU access to a dma-buf.
                    ///
                    /// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/linux/dma-buf.h#L55-L74>.
                    struct DmaBufSyncFlags: u64 {
                        const READ  = 1 << 0;
                        const WRITE = 1 << 1;
                        const END   = 1 << 2;
                    }
                }

                let args = cmd.read()?;
                let access_flags = DmaBufSyncFlags::READ | DmaBufSyncFlags::WRITE;
                if DmaBufSyncFlags::from_bits(args.flags)
                    .is_none_or(|flags| !flags.intersects(access_flags))
                {
                    return Err(errno!(EINVAL, "the dma-buf sync flags are invalid"));
                }

                // TODO: Add and dispatch CPU access callbacks before supporting
                // exporters that require cache maintenance.
                Ok(0)
            }
            _ => Err(errno!(ENOTTY, "the dma-buf ioctl is not supported")),
        })
    }

    fn dump_proc_fdinfo(self: Arc<Self>, fd_flags: FdFlags) -> Box<dyn Display> {
        struct FdInfo {
            file: Arc<DmaBufFile>,
            flags: FdFlags,
        }

        impl Display for FdInfo {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                let mut flags =
                    self.file.common.status_flags().bits() | self.file.common.access_mode() as u32;
                if self.flags.contains(FdFlags::CLOEXEC) {
                    flags |= CreationFlags::O_CLOEXEC.bits();
                }
                let path = self.file.common.path();
                writeln!(f, "pos:\t0")?;
                writeln!(f, "flags:\t0{:o}", flags)?;
                writeln!(f, "mnt_id:\t{}", path.mount_node().id())?;
                writeln!(f, "ino:\t{}", path.inode().ino())?;
                writeln!(f, "size:\t{}", self.file.size)
            }
        }

        Box::new(FdInfo {
            file: self,
            flags: fd_flags,
        })
    }
}

impl Mappable for DmaBufFile {
    fn map(&self, offset: usize, handle: MapHandle) -> Result<Box<dyn MappedObject>> {
        let size = handle.size();
        if !offset.is_multiple_of(PAGE_SIZE)
            || size == 0
            || offset.checked_add(size).is_none_or(|end| end > self.size)
        {
            return Err(errno!(EINVAL, "the dma-buf mapping exceeds the buffer"));
        }
        self.buffer.map(offset, handle)
    }
}

impl Pollable for DmaBufFile {
    fn poll(&self, mask: IoEvents, _poller: Option<&mut PollHandle>) -> IoEvents {
        mask & (IoEvents::IN | IoEvents::OUT)
    }
}

mod ioctl_defs {
    use crate::{ioc, util::ioctl::InData};

    pub(super) type Sync = ioc!(DMA_BUF_IOCTL_SYNC, b'b', 0, InData<DmaBufSync>);

    /// `struct dma_buf_sync` in Linux.
    ///
    /// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/linux/dma-buf.h#L25-L76>.
    #[repr(C)]
    #[derive(Clone, Copy, Debug, Pod)]
    pub(super) struct DmaBufSync {
        pub(super) flags: u64,
    }
}
