// SPDX-License-Identifier: MPL-2.0

use super::{GuestContext, GuestExitInfo, VcpuArchState, exit::exit_info};
use crate::{
    Error,
    arch::cpu::extension::{IsaExtensions, has_extensions},
    prelude::*,
    vm::{GuestModeHooks, GuestPhysMemSpace},
};
use super::csr::Hgatp;
use super::memory::PAGE_SIZE;
use super::types::{HGATP_MODE_LEVEL_48, HGATP_MODE_SHIFT, HGATP_PPN};

use crate::irq::{disable_local, DisabledLocalIrqGuard};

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
        context: &mut GuestContext,
        guest_mem: &GuestPhysMemSpace,
        hooks: &H,
    ) -> Result<Option<GuestExitInfo>> {
        let guard = disable_local();
        let arch = context.arch_mut();

        let root_paddr = guest_mem.root_paddr();
        self.update_hgatp(root_paddr);

        hooks.pre_guest_run(arch, &guard);

        // SAFETY: All operations requiring software intervention have been ensured to be complete;
        // the function reads the memory values ​​and stores them into the actual registers, 
        // after which all subsequent steps are carried out automatically by the hardware.
        unsafe {
            __riscv_switch_to_guest(arch as *mut _);
        }
        let info = exit_info(self);

        hooks.post_guest_run(arch, &guard);

        drop(guard);

        Ok(Some(info))
    }

    fn update_hgatp(&self, pgd_paddr: u64) {
        let mut hgatp = HGATP_MODE_LEVEL_48 << HGATP_MODE_SHIFT;
        hgatp |= pgd_paddr as usize >> PAGE_SIZE.trailing_zeros() & HGATP_PPN;
        // SAFETY: Ensure that all page table operations—including those for page faults
        // have been completed at the time of the call.
        unsafe { Hgatp::write(hgatp, self); }
    }
}

unsafe extern "C" {
    unsafe fn __riscv_switch_to_guest(vcpu: *mut VcpuArchState);
}
