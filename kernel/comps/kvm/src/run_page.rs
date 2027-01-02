// SPDX-License-Identifier: MPL-2.0

use alloc::boxed::Box;

use aster_core::{
    fs::file::{Mappable, MappedObject},
    prelude::*,
    vm::{
        page_cache::{VmoCommitError, VmoHandle, VmoMapMode, VmoOptions},
        vmar::MapHandle,
    },
};
use ostd::mm::{VmReader, VmWriter};
use ostd_pod::Pod;

pub(crate) struct KvmRunPage {
    run_page: VmoHandle,
}

impl KvmRunPage {
    pub(crate) fn new(size: usize) -> Result<Self> {
        Ok(Self {
            run_page: VmoOptions::new(size).alloc()?,
        })
    }

    pub(super) fn read_run_val<T: Pod>(&self, offset: usize) -> Result<T> {
        let mut value = T::new_zeroed();
        let mut writer = VmWriter::from(value.as_mut_bytes()).to_fallible();
        self.run_page.read(offset, &mut writer, None)?;
        Ok(value)
    }

    #[expect(dead_code)]
    pub(super) fn read_run_bytes(&self, offset: usize, buffer: &mut [u8]) -> Result<()> {
        let mut writer = VmWriter::from(buffer).to_fallible();
        self.run_page.read(offset, &mut writer, None)
    }

    pub(super) fn write_run_val<T: Pod>(&self, offset: usize, value: &T) -> Result<()> {
        let mut reader = VmReader::from(value.as_bytes()).to_fallible();
        self.run_page.write(offset, &mut reader)
    }

    pub(super) fn write_run_bytes(&self, offset: usize, buffer: &[u8]) -> Result<()> {
        let mut reader = VmReader::from(buffer).to_fallible();
        self.run_page.write(offset, &mut reader)
    }
}

impl Mappable for KvmRunPage {
    fn map(&self, offset: usize, handle: MapHandle) -> Result<Box<dyn MappedObject>> {
        let size = self.run_page.size();
        if offset > size || handle.size() > size - offset {
            return Err(errno!(EINVAL, "mapping exceeds the run page"));
        }

        Ok(Box::new(MappedRunPage {
            run_page: self.run_page.clone_handle(),
            offset,
        }))
    }
}

#[derive(Debug)]
struct MappedRunPage {
    run_page: VmoHandle,
    offset: usize,
}

impl MappedObject for MappedRunPage {
    fn dup_at_offset(&self, offset: usize) -> Box<dyn MappedObject> {
        Box::new(Self {
            run_page: self.run_page.clone_handle(),
            offset: self.offset + offset,
        })
    }

    fn handle_page_fault(&self, offset: usize, mut handle: MapHandle) -> Result<()> {
        let map_mode = VmoMapMode::SharedWrite;
        let page = loop {
            match self
                .run_page
                .try_commit_page(self.offset + offset, map_mode)
            {
                Ok((page, _)) => break page,
                Err(VmoCommitError::NeedIo { index }) => {
                    self.run_page.commit_on(index, map_mode)?;
                }
                Err(VmoCommitError::Err(err)) => return Err(err),
            }
        };
        handle.map_frame(offset, page.into());
        Ok(())
    }
}
