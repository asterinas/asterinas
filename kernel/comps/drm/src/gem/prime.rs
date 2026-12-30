// SPDX-License-Identifier: MPL-2.0

//! PRIME sharing of CPU-coherent GEM objects.
//!
//! An exported dma-buf retains the GEM object so another DRM file can
//! create its own handle without duplicating the backing pages.

use alloc::{boxed::Box, sync::Arc};

use aster_core::{
    fs::{
        dma_buf::DmaBuf,
        file::{Mappable, MappedObject},
    },
    prelude::*,
    vm::vmar::MapHandle,
};

use crate::gem::object::DrmGemObject;

#[derive(Debug)]
pub(crate) struct DrmPrimeBuffer {
    storage: Arc<dyn DmaBuf>,
    object: Arc<DrmGemObject>,
}

impl DrmPrimeBuffer {
    pub(crate) fn new(object: Arc<DrmGemObject>) -> Result<Self> {
        let storage = object.export_dma_buf()?;
        Ok(Self { storage, object })
    }

    pub(crate) fn object(&self) -> &Arc<DrmGemObject> {
        &self.object
    }
}

impl DmaBuf for DrmPrimeBuffer {
    fn size(&self) -> usize {
        self.storage.size()
    }
}

impl Mappable for DrmPrimeBuffer {
    fn map(&self, offset: usize, handle: MapHandle) -> Result<Box<dyn MappedObject>> {
        self.storage.map(offset, handle)
    }
}
