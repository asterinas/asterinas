// SPDX-License-Identifier: MPL-2.0

//! RISC-V H-extension CSRs.
//!
//! Control and Status Registers (CSRs) are the registers that control and report the state of a RISC-V hart.
//!
//! The hypervisor extension (H-extension) adds its own set of CSRs, such as `hstatus` and `hgatp`,
//! which are accessed with the same CSR instructions as any other CSR.

use core::arch::asm;

use super::guest_mode::ArchGuestMode;

/// # Safety
///
/// All the CSRs must be defined by the RISC-V hypervisor extension.
macro_rules! unsafe_define_hypervisor_csrs {
    ($($name:ident = $addr:literal),* $(,)?) => {
        $(
            #[doc = concat!("CSR register `", stringify!($name), "`.")]
            #[derive(Clone, Copy)]
            pub(super) struct $name;

            impl $name {
                /// Reads this CSR.
                #[inline]
                pub(super) fn read(_guest_mode: &ArchGuestMode) -> usize {
                    let r: usize;
                    // SAFETY:
                    // 1. This CSR is defined by the hypervisor extension. The CSR exists because
                    //    `_guest_mode` guarantees that the hypervisor extension is detected.
                    // 2. Reading a CSR value does not affect memory safety.
                    unsafe { asm!(concat!("csrr {0}, ", stringify!($addr)), out(reg) r) };
                    r
                }

                /// Writes `value` to this CSR.
                ///
                /// # Safety
                ///
                /// The caller must ensure that the written value preserves all kernel invariants and
                /// does not cause memory safety issues.
                #[inline]
                pub(super) unsafe fn write(value: usize, _guest_mode: &ArchGuestMode) {
                    // SAFETY:
                    // 1. This CSR is defined by the hypervisor extension. The CSR exists because
                    //    `_guest_mode` guarantees that the hypervisor extension is detected.
                    // 2. The safety of the written value is guaranteed by the caller.
                    unsafe { asm!(concat!("csrw ", stringify!($addr), ", {0}"), in(reg) value) };
                }

                /// Atomically swaps `value` into this CSR, returning the old value.
                ///
                /// # Safety
                ///
                /// The caller must ensure that the written value preserves all kernel invariants and
                /// does not cause memory safety issues.
                #[inline]
                pub(super) unsafe fn swap(value: usize, _guest_mode: &ArchGuestMode) -> usize {
                    let old: usize;
                    // SAFETY:
                    // 1. This CSR is defined by the hypervisor extension. The CSR exists because
                    //    `_guest_mode` guarantees that the hypervisor extension is detected.
                    // 2. The safety of the written value is guaranteed by the caller.
                    unsafe {
                        asm!(
                            concat!("csrrw {0}, ", stringify!($addr), ", {1}"),
                            out(reg) old,
                            in(reg) value,
                        )
                    };
                    old
                }
            }
        )*
    };
}

// SAFETY: All the CSRs listed below are defined by the RISC-V hypervisor extension.
unsafe_define_hypervisor_csrs! {
    // VS-level CSRs
    Vsstatus     = 0x200,
    Vsie         = 0x204,
    Vstvec       = 0x205,
    Vsscratch    = 0x240,
    Vsepc        = 0x241,
    Vscause      = 0x242,
    Vstval       = 0x243,
    Vsip         = 0x244,
    Vsatp        = 0x280,
    Vstimecmp    = 0x24D,
    Vstimecmph   = 0x25D,

    // H-level CSRs
    Hstatus      = 0x600,
    Hedeleg      = 0x602,
    Hideleg      = 0x603,
    Hie          = 0x604,
    Htimedelta   = 0x605,
    Hcounteren   = 0x606,
    Hgeie        = 0x607,
    Henvcfg      = 0x60a,
    Htimedeltah  = 0x615,
    Henvcfgh     = 0x61a,
    Htval        = 0x643,
    Hip          = 0x644,
    Hvip         = 0x645,
    Htinst       = 0x64a,
    Hgatp        = 0x680,
    Hgeip        = 0xe12,
}

bitflags::bitflags! {
    /// All bits in the Hstatus register have been defined to satisfy the WPRI bit requirement.
    pub struct HstatusFlags: usize {
        /// VS-mode endianness.
        const VSBE   = 0x1  <<  5;
        /// Guest virtual address.
        const GVA    = 0x1  <<  6;
        /// Supervisor previous virtualization mode.
        const SPV    = 0x1  <<  7;
        /// Supervisor previous virtual privilege.
        const SPVP   = 0x1  <<  8;
        /// Hypervisor user mode.
        const HU     = 0x1  <<  9;
        /// Virtual guest external interrupt number.
        const VGEIN  = 0x3f <<  12;
        /// Virtual trap virtual memory.
        const VTVM   = 0x1  <<  20;
        /// Virtual timeout wait.
        const VTW    = 0x1  <<  21;
        /// Virtual trap SRET.
        const VTSR   = 0x1  <<  22;
        /// VS-mode XLEN.
        const VSXL   = 0x3  <<  32;
        /// Hypervisor user pointer mask mode.
        const HUPMM  = 0x3  <<  48;

        // This type accepts all bit patterns,
        // although only some flags are recognized.
        const _      = !0;
    }
}

bitflags::bitflags! {
    pub(super) struct HenvcfgFlags: usize {
        const FIOM   = 0x1  <<  0;
        const LPE    = 0x1  <<  2;
        const SSE    = 0x1  <<  3;
        const CBIE   = 0x3  <<  4;
        const CBCFE  = 0x1  <<  6;
        const CBZE   = 0x1  <<  7;
        const PMM    = 0x3  <<  32;
        const DTE    = 0x1  <<  59;
        const ADUE   = 0x1  <<  61;
        const PBMTE  = 0x1  <<  62;
        const STCE   = 0x1  <<  63;

        // This type accepts all bit patterns,
        // although only some flags are recognized.
        const _      = !0;
    }
}
