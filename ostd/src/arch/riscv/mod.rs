// SPDX-License-Identifier: MPL-2.0

//! Platform-specific code for the RISC-V platform.

#![expect(dead_code)]

pub mod boot;
pub mod cpu;
pub mod device;
pub(crate) mod io;
pub(crate) mod iommu;
pub mod irq;
pub(crate) mod mm;
pub mod power;
pub(crate) mod serial;
pub(crate) mod task;
mod timer;
pub mod trap;
pub mod vm;

use self::{
    irq::{
        chip::{EXTERNAL_IRQ_UNMASKED, InitIrqChipOnAp, InitIrqChipOnBsp},
        ipi::{InitIpiOnAp, InitIpiOnBsp, SOFTWARE_IRQ_UNMASKED},
    },
    timer::{InitTimerOnAp, InitTimerOnBsp},
};
use crate::{
    boot::smp::BootAllAps,
    bootstrap::{BootstrapCtx, Condition, History},
    io::{CreateIoMemAllocatorBuilder, InitIoAllocators},
    smp::IPI_LINE_READY,
};

#[cfg(feature = "cvm_guest")]
pub(crate) fn init_cvm_guest() {
    // Unimplemented, no-op
}

/// The architecture-specific part of [`crate::boot::init::AP_INHERITED_CONDS`].
pub(crate) const AP_INHERITED_CONDS: &[Condition] = &[IPI_LINE_READY];

/// The architecture-specific part of `boot::init::ULTIMATE_GLOBAL_CONDS`.
pub(crate) const ULTIMATE_GLOBAL_CONDS: &[Condition] = &[];

/// The architecture-specific part of `boot::init::ULTIMATE_PER_CPU_CONDS`.
pub(crate) const ULTIMATE_PER_CPU_CONDS: &[Condition] =
    &[EXTERNAL_IRQ_UNMASKED, SOFTWARE_IRQ_UNMASKED];

/// Initializes the architecture-specific part of OSTD on the bootstrapping processor.
pub(crate) fn late_init_on_bsp<H: History>(ctx: BootstrapCtx<H>) -> BootstrapCtx<impl History> {
    let (io_mem_builder, ctx) = ctx.run_once_with_output(CreateIoMemAllocatorBuilder);
    let (io_mem_builder, ctx) = ctx.run_once_with_output(InitIrqChipOnBsp { io_mem_builder });
    ctx.run_once(InitIpiOnBsp)
        .run_once(InitTimerOnBsp)
        .run_once(BootAllAps)
        .run_once(InitIoAllocators { io_mem_builder })
}

/// Initializes the architecture-specific part of OSTD on an application processor.
///
/// On RISC-V, Application Processors (APs) are harts that are not the
/// bootstrapping hart.
pub(crate) fn init_on_ap<H: History>(ctx: BootstrapCtx<H>) -> BootstrapCtx<impl History> {
    ctx.run_once(InitIrqChipOnAp)
        .run_once(InitIpiOnAp)
        .run_once(InitTimerOnAp)
}

/// Returns the frequency of TSC. The unit is Hz.
pub fn tsc_freq() -> u64 {
    timer::get_timebase_freq()
}

/// Reads the current value of the processor's time-stamp counter (TSC).
pub fn read_tsc() -> u64 {
    riscv::register::time::read64()
}

/// Reads a hardware generated 64-bit random value.
///
/// Returns `None` if no random value was generated.
///
/// This implementation uses the RISC-V Entropy Source Extension (Zkr) which
/// provides access to a physical entropy source via the `seed` CSR.
///
/// Reference:
/// - "RISC-V Cryptography Extensions Volume I: Scalar & Entropy Source Instructions"
///   - <https://docs.riscv.org/reference/isa/extensions/crypto-scalar/_attachments/riscv-crypto-spec-scalar.pdf>
///   - Section 2.9: Zkr - Entropy Source Extension
///   - Section 4.1: The `seed` CSR
pub fn read_random() -> Option<u64> {
    use cpu::extension::{IsaExtensions, has_extensions};

    // Check if the Zkr (Entropy Source) extension is available.
    if !has_extensions(IsaExtensions::ZKR) {
        return None;
    }

    const RETRY_LIMIT: usize = 10;

    const OPST_SHIFT: usize = 30;
    const OPST_MASK: usize = 0b11 << OPST_SHIFT;
    const ENTROPY_MASK: usize = 0xFFFF;

    const OPST_ES16: usize = 0b10; // Status indicating entropy is available
    const OPST_WAIT: usize = 0b01; // Status indicating entropy source is busy (waiting)
    const OPST_BIST: usize = 0b00; // Status indicating entropy source is in self-test
    const OPST_DEAD: usize = 0b11; // Status indicating entropy source has failed

    // Read 16-bit entropy from hardware.
    let read_entropy = || -> Option<u16> {
        for _ in 0..RETRY_LIMIT {
            let seed_val: usize;
            // SAFETY: We've checked that the Zkr extension is available.
            // Therefore, this is a valid instruction to access the `seed` CSR.
            unsafe {
                // The Zkr spec requires using `csrrw` to access `seed` CSR,
                // which signals polling and flushing. See the spec for more
                // information.
                core::arch::asm!(
                    "csrrw {0}, seed, zero",
                    out(reg) seed_val,
                    options(nomem, nostack)
                );
            }

            // Extract status bits (bits 31:30).
            let status = (seed_val & OPST_MASK) >> OPST_SHIFT;

            if status == OPST_ES16 {
                // Entropy is available: extract 16 bits (bits 15:0).
                return Some((seed_val & ENTROPY_MASK) as u16);
            } else if status == OPST_DEAD {
                // Entropy source failed permanently.
                return None;
            } else if status == OPST_WAIT || status == OPST_BIST {
                // Entropy source busy or running self-test: retry.
                core::hint::spin_loop();
            }
        }
        None
    };

    // Collect 4 chunks of 16-bit entropy to form a 64-bit random value.
    let result = (read_entropy()? as u64)
        | ((read_entropy()? as u64) << 16)
        | ((read_entropy()? as u64) << 32)
        | ((read_entropy()? as u64) << 48);

    Some(result)
}

pub(crate) fn enable_cpu_features() {
    cpu::extension::init();
}
