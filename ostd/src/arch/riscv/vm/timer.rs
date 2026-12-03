// SPDX-License-Identifier: MPL-2.0

use super::guest_mode::ArchGuestMode;
use crate::arch::vm::csr::Vstimecmp;

/// Reads the value of the `Vstimecmp` register.
///
/// TODO: Remove `#[expect(private_interfaces)]` and change to `guest_mode: &GuestMode`
#[expect(private_interfaces)]
pub fn read_timer_cmp(guest_mode: &ArchGuestMode) -> usize {
    Vstimecmp::read(guest_mode)
}

/// Writes a value to the `Vstimecmp` register.
///
/// TODO: Remove `#[expect(private_interfaces)]` and change to `guest_mode: &GuestMode`
#[expect(private_interfaces)]
pub fn write_timer_cmp(cmp: usize, guest_mode: &ArchGuestMode) {
    // SAFETY: The function only performs write operations on the timer's `cmp` count register;
    // this affects only the guest's timer readings and has no impact on memory safety.
    unsafe { Vstimecmp::write(cmp, guest_mode) };
}
