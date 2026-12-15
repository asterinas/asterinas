// SPDX-License-Identifier: MPL-2.0

use crate::{
    Error,
    arch::cpu::extension::{IsaExtensions, has_extensions},
    mm::{Frame, frame::meta::AnyFrameMeta},
    prelude::*,
    smp::PendingIpis,
    sync::RcuDrop,
};

mod gstage;

pub(super) use gstage::PAGE_SIZE;
pub(crate) use gstage::{PageTableEntry, PagingConsts};

/// The shift of `MODE` in HGATP.
pub const HGATP_MODE_SHIFT: usize = 60;
pub(super) const HGATP_MODE_LEVEL_48: usize = 0x9;
/// The Sv48*4 MODE for HGATP.
pub const HGATP_MODE_48: usize = HGATP_MODE_LEVEL_48 << HGATP_MODE_SHIFT;
pub(super) const HGATP_PPN: usize = 0xFFFFFFFFFFF;

/// Architecture-specific state of a guest physical memory space.
pub(crate) struct ArchGuestPhysMemSpace {}

impl ArchGuestPhysMemSpace {
    /// Creates the architecture-specific state of a guest physical memory space.
    pub(crate) fn new() -> Result<Self> {
        if !has_extensions(IsaExtensions::H) {
            return Err(Error::NotEnoughResources);
        }
        Ok(Self {})
    }

    /// Invalidates guest translations and retains the frames until every CPU has flushed.
    pub(crate) fn invalidate(&self, _frames: &[RcuDrop<Frame<dyn AnyFrameMeta>>]) -> PendingIpis {
        // TODO
        // Currently, RISC-V only supports a single core with a single vCPU;
        // therefore, this issue does not need to be considered for the time being.
        PendingIpis::new_empty()
    }
}
