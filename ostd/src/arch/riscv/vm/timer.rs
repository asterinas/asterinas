// SPDX-License-Identifier: MPL-2.0

use crate::{arch::vm::csr::Vstimecmp, vm::GuestMode};

/// Reads the value of the `Vstimecmp` register.
pub fn read_timer_cmp(guest_mode: &GuestMode) -> usize {
    Vstimecmp::read(guest_mode.arch())
}

/// Writes a value to the `Vstimecmp` register.
pub fn write_timer_cmp(cmp: usize, guest_mode: &GuestMode) {
    // SAFETY: The function only performs write operations on the timer's `cmp` count register;
    // this affects only the guest's timer readings and has no impact on memory safety.
    unsafe { Vstimecmp::write(cmp, guest_mode.arch()) };
}
