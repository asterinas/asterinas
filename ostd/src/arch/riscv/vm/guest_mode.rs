// SPDX-License-Identifier: MPL-2.0

use super::{GuestContext, GuestExitInfo};
use crate::{
    Error,
    arch::cpu::extension::{IsaExtensions, has_extensions},
    prelude::*,
    vm::{GuestModeHooks, GuestPhysMemSpace},
};

/// An execution object that ensures the existence of the hypervisor extension.
pub(crate) struct ArchGuestMode {}

impl ArchGuestMode {
    /// Creates a guest execution object without entering a guest.
    pub(crate) fn new() -> Result<Self> {
        if !has_extensions(IsaExtensions::H) {
            return Err(Error::NotEnoughResources);
        }
        Ok(Self {})
    }

    /// Attempts one guest entry and returns an exit that needs higher-level handling.
    ///
    /// Returns `None` for an internally handled exit, with local IRQs enabled.
    ///
    /// # Panics
    ///
    /// Local IRQs must be enabled.
    pub(crate) fn execute_once<H: GuestModeHooks + ?Sized>(
        &self,
        _context: &mut GuestContext,
        guest_mem: &GuestPhysMemSpace,
        _hooks: &H,
    ) -> Result<Option<GuestExitInfo>> {
        let _root_paddr = guest_mem.root_paddr();
        Ok(Some(GuestExitInfo::default()))
    }
}
