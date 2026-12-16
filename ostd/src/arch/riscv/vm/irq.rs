// SPDX-License-Identifier: MPL-2.0

use crate::{
    arch::vm::csr::{Hvip, Vsie},
    vm::GuestMode,
};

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
