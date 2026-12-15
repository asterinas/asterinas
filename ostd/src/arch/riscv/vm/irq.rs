// SPDX-License-Identifier: MPL-2.0

use crate::{
    arch::vm::csr::{Hvip, Vsie},
    vm::GuestMode,
};

/// A flag indicating whether an interruption has occurred(from host).
pub const CAUSE_IRQ_FLAG: usize = 0x1 << 63;
/// The irq mask of SIP.
pub const IRQ_LOCAL_MASK: usize = 0x3FFF;

/// The shift from VSIP to HVIP.
pub const VSIP_TO_HVIP_SHIFT: usize =
    InterruptCauses::VsSoft as usize - InterruptCauses::SSoft as usize;
/// A mask for VSIP that retains only the valid bits
pub const VSIP_VALID_MASK: usize = (1 << InterruptCauses::SSoft as usize)
    | (1 << InterruptCauses::STimer as usize)
    | (1 << InterruptCauses::SExt as usize)
    | (1 << InterruptCauses::PmuOvf as usize);

/// Source of an interrupt that occurs while a guest is running.
pub enum InterruptCauses {
    /// Supervisor software interrupt.
    SSoft = 1,
    /// Virtual Supervisor software interrupt.
    VsSoft = 2,
    /// Machine software interrupt.
    MSoft = 3,
    /// Supervisor timer interrupt.
    STimer = 5,
    /// Virtual Supervisor timer interrupt.
    VsTimer = 6,
    /// Machine timer interrupt.
    MTimer = 7,
    /// Supervisor external interrupt.
    SExt = 9,
    /// Virtual Supervisor external interrupt.
    VsExt = 10,
    /// Machine external interrupt.
    MExt = 11,
    /// Supervisor guest external interrupt.
    SGext = 12,
    /// Performance Monitoring Unit overflow.
    PmuOvf = 13,
}

/// Reads the value of the `Vsie` register.
pub fn read_irq_vsie(guest_mode: &GuestMode) -> usize {
    Vsie::read(guest_mode.arch())
}

/// Writes a value to the `Vsie` register.
pub fn write_irq_vsie(sie: usize, guest_mode: &GuestMode) {
    // SAFETY: This function only updates the guest's interrupt state;
    // updating the value of the VSIE register does not affect memory safety.
    unsafe { Vsie::write(sie, guest_mode.arch()) };
}

/// Reads the value of the `Hvip` register.
pub fn read_irq_hvip(guest_mode: &GuestMode) -> usize {
    Hvip::read(guest_mode.arch())
}

/// Writes a value to the `Hvip` register.
pub fn write_irq_hvip(hvip: usize, guest_mode: &GuestMode) {
    // SAFETY: This function is used by the host to inject interrupts into the guest;
    // updating the value of the HVIP register does not affect memory safety.
    unsafe { Hvip::write(hvip, guest_mode.arch()) };
}
