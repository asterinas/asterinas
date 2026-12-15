// SPDX-License-Identifier: MPL-2.0

//! Hardware virtualization support for RISC-V.

mod context;
mod csr;
mod exit;
pub(crate) mod guest_mode;
mod irq;
pub(crate) mod memory;
mod timer;

pub use context::{
    GuestContext, VcpuArchState, VcpuConfig, VcpuCsrs, VcpuRegs, VcpuStatus, VcpuSuppState,
};
pub use csr::HstatusFlags;
pub use exit::GuestExitInfo;
pub use irq::{
    CAUSE_IRQ_FLAG, IRQ_LOCAL_MASK, InterruptCauses, VSIP_TO_HVIP_SHIFT, VSIP_VALID_MASK,
    read_irq_hvip, read_irq_vsie, write_irq_hvip, write_irq_vsie,
};
pub use memory::{HGATP_MODE_48, HGATP_MODE_SHIFT};
pub use timer::{read_timer_cmp, write_timer_cmp};

/// Configure the settings for the current CPU,
/// specifying which guest traps are to be returned to the host for handling.
pub fn set_guest_trap_for_cpu() {
    let guest_mode = guest_mode::ArchGuestMode::new().unwrap();
    // Guest should access only the time counter directly.
    // Everything else should trap.
    unsafe { csr::Hcounteren::write(0x02, &guest_mode) }
}
