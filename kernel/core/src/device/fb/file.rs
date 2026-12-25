// SPDX-License-Identifier: MPL-2.0

//! Pixel access through an open `/dev/fbN` file.
//!
//! Applications can read or write framebuffer memory at byte offsets,
//! or map it into their address space with `mmap`.

use aster_framebuffer::framebuffer::FrameBuffer;
use ostd::mm::HasSize;

use crate::{
    events::IoEvents,
    fs::{
        file::{Mappable, MappableObject, MappedObject, PerOpenFileOps, StatusFlags},
        vfs::{inode::FileOps, path::Path},
    },
    prelude::*,
    process::signal::{PollHandle, Pollable},
    util::ioctl::RawIoctl,
    vm::vmar::{FileMmapRequest, MapHandle},
};

#[derive(Debug)]
pub(super) struct FbHandle {
    pub(super) framebuffer: Arc<FrameBuffer>,
}

impl Pollable for FbHandle {
    fn poll(&self, mask: IoEvents, _poller: Option<&mut PollHandle>) -> IoEvents {
        let events = IoEvents::IN | IoEvents::OUT;
        events & mask
    }
}

impl FileOps for FbHandle {
    fn read_at(
        &self,
        offset: usize,
        writer: &mut VmWriter,
        _status_flags: StatusFlags,
    ) -> Result<usize> {
        if !writer.has_avail() {
            return Ok(0);
        }

        let io_mem = self.framebuffer.io_mem();
        let size = io_mem.size();
        if offset >= size {
            return Ok(0);
        }

        let len = writer.avail().min(size - offset);
        if len == 0 {
            return Ok(0);
        }

        let mut new_writer = writer.clone_exclusive();
        new_writer.limit(len);

        let result = io_mem.read_fallible(offset, &mut new_writer);
        let copied = match result {
            Ok(copied) => copied,
            Err((err, copied)) => {
                if copied > 0 {
                    copied
                } else {
                    return Err(err.into());
                }
            }
        };

        writer.skip(copied);
        Ok(copied)
    }

    fn write_at(
        &self,
        offset: usize,
        reader: &mut VmReader,
        _status_flags: StatusFlags,
    ) -> Result<usize> {
        if !reader.has_remain() {
            return Ok(0);
        }

        let io_mem = self.framebuffer.io_mem();
        let size = io_mem.size();
        if offset >= size {
            return Err(errno!(
                ENOSPC,
                "the write offset is beyond the framebuffer size"
            ));
        }

        let len = reader.remain().min(size - offset);
        if len == 0 {
            return Ok(0);
        }

        let mut new_reader = reader.clone();
        new_reader.limit(len);

        let result = io_mem.write_fallible(offset, &mut new_reader);
        let copied = match result {
            Ok(copied) => copied,
            Err((err, copied)) => {
                if copied > 0 {
                    copied
                } else {
                    return Err(err.into());
                }
            }
        };

        reader.skip(copied);
        Ok(copied)
    }
}

impl PerOpenFileOps for FbHandle {
    fn check_seekable(&self) -> Result<()> {
        Ok(())
    }

    fn is_offset_aware(&self) -> bool {
        true
    }

    fn mappable(&self, _request: FileMmapRequest) -> Result<MappableObject<'_>> {
        Ok(MappableObject::Device(self as &dyn Mappable))
    }

    fn ioctl(&self, _path: &Path, raw_ioctl: RawIoctl) -> Result<i32> {
        self.handle_ioctl(raw_ioctl)
    }
}

impl Mappable for FbHandle {
    fn map(&self, offset: usize, mut handle: MapHandle) -> Result<Box<dyn MappedObject>> {
        let io_mem = self.framebuffer.io_mem();
        let mapped_handle = Box::new(FbMapHandle);

        let io_mem_sliced = if offset >= io_mem.size() {
            return Ok(mapped_handle);
        } else if offset != 0 {
            io_mem.slice(offset..io_mem.size())
        } else {
            io_mem.clone()
        };

        handle.map_iomem(0, io_mem_sliced);

        Ok(mapped_handle)
    }
}

#[derive(Debug)]
struct FbMapHandle;

impl MappedObject for FbMapHandle {
    fn dup_at_offset(&self, _offset: usize) -> Box<dyn MappedObject> {
        Box::new(Self)
    }
}
