// SPDX-License-Identifier: MPL-2.0

use super::{
    csr::{Htinst, Htval, HstatusFlags},
    guest_mode::ArchGuestMode,
};

/// A VM exit that needs handling by the kernel client.
#[expect(missing_docs)]
#[derive(Clone, Copy, Debug, Default)]
pub struct GuestExitInfo {
    pub scause: usize,
    pub stval: usize,
    pub htval: usize,
    pub htinst: usize,
}

/// Reads the exit information from CSRs.
pub(super) fn exit_info(guest_mode: &ArchGuestMode) -> GuestExitInfo {
    GuestExitInfo {
        scause: riscv::register::scause::read().bits(),
        stval: riscv::register::stval::read(),
        htval: Htval::read(guest_mode),
        htinst: Htinst::read(guest_mode),
    }
}

/// Check whether the trap is from guest
pub fn trap_is_from_guest(hstatus: usize) -> bool {
    HstatusFlags::from_bits(hstatus).unwrap().contains(HstatusFlags::SPV)
}
