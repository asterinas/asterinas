// SPDX-License-Identifier: MPL-2.0

//! Device-related APIs.

pub mod io_port;

/// Orders prior device I/O reads before subsequent memory reads.
#[inline]
pub fn fence_after_io_read() {
    // SAFETY: FENCE only orders memory and I/O accesses.
    unsafe { core::arch::asm!("fence i, r", options(nostack)) };
}

/// Orders prior writes to memory before subsequent writes to device I/O.
#[inline]
pub fn fence_before_io_write() {
    // SAFETY: FENCE only orders memory and I/O accesses.
    unsafe { core::arch::asm!("fence w, o", options(nostack)) };
}
