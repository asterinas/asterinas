// SPDX-License-Identifier: MPL-2.0

//! Inter-processor interrupts.

use spin::Once;

pub(in crate::arch) use self::init::{InitIpiOnAp, InitIpiOnBsp, SOFTWARE_IRQ_UNMASKED};
use crate::{cpu::PinCurrentCpu, error::Error, irq::IrqLine, prelude::Result};

/// Hardware-specific, architecture-dependent CPU ID.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct HwCpuId(u32);

impl HwCpuId {
    pub(crate) fn read_current(_guard: &dyn PinCurrentCpu) -> Self {
        // No races because of `_guard`.
        Self(crate::arch::boot::smp::get_current_hart_id())
    }
}

pub(in crate::arch) static IPI_IRQ: Once<IrqLine> = Once::new();

/// Sends a general inter-processor interrupt (IPI) to the specified CPU.
pub(crate) fn send_ipi(hw_cpu_id: HwCpuId, _guard: &dyn PinCurrentCpu) -> Result<()> {
    const XLEN: usize = usize::BITS as usize;
    const XLEN_MASK: usize = XLEN - 1;

    let hart_id = hw_cpu_id.0 as usize;
    let hart_mask_base = hart_id & !XLEN_MASK;
    let hart_mask = 1 << (hart_id & XLEN_MASK);

    let ret = sbi_rt::send_ipi(sbi_rt::HartMask::from_mask_base(hart_mask, hart_mask_base));

    if ret.error == 0 {
        crate::debug!("Successfully sent IPI to hart {}", hw_cpu_id.0);
        Ok(())
    } else {
        crate::error!(
            "Failed to send IPI to hart {}: error code {}",
            hw_cpu_id.0,
            ret.error
        );
        Err(Error::IoError)
    }
}

mod init {
    use super::IPI_IRQ;
    use crate::{
        bootstrap::{BootstrapStep, Condition},
        cpu::{CPU_FEATURES_ENABLED, local::CPU_LOCAL_READY},
        irq::{IrqLine, TRAP_HANDLING_READY},
        mm::heap::HEAP_READY,
        smp::IPI_LINE_READY,
    };

    /// Software interrupts are unmasked on the current CPU.
    pub(in crate::arch) const SOFTWARE_IRQ_UNMASKED: Condition =
        Condition::per_cpu("arch::irq::ipi::SOFTWARE_IRQ_UNMASKED");

    /// A step that initializes the global IPI-related state and local state on the BSP.
    pub(in crate::arch) struct InitIpiOnBsp;

    // SAFETY:
    // 1. `run_once` allocates an IRQ line, which needs the heap.
    //    It unmasks software interrupts after IPIs can be handled.
    // 2. It sets `IPI_IRQ`, which is never cleared.
    unsafe impl BootstrapStep for InitIpiOnBsp {
        type Output = ();

        const NAME: &'static str = "arch::irq::ipi::InitIpiOnBsp";
        const REQUIRED_CONDS: &'static [Condition] = &[
            CPU_FEATURES_ENABLED,
            CPU_LOCAL_READY,
            HEAP_READY,
            TRAP_HANDLING_READY,
        ];
        const WILL_ADD_CONDS: &'static [Condition] = &[IPI_LINE_READY, SOFTWARE_IRQ_UNMASKED];

        unsafe fn run_once(self) {
            let mut irq = IrqLine::alloc().unwrap();
            // SAFETY: This will be called upon an inter-processor interrupt.
            irq.on_active(|f| unsafe { crate::smp::do_inter_processor_call(f) });
            IPI_IRQ.call_once(|| irq);

            // SAFETY: Enabling the software interrupts is safe here because the trap handler
            // is ready and `IPI_IRQ` is set above. And it has no side-effects.
            unsafe { riscv::register::sie::set_ssoft() };
        }
    }

    /// A step that initializes the IPI-related state on this AP.
    pub(in crate::arch) struct InitIpiOnAp;

    // SAFETY: `run_once` unmasks software interrupts, so the trap handler and `IPI_IRQ` must be ready.
    unsafe impl BootstrapStep for InitIpiOnAp {
        type Output = ();

        const NAME: &'static str = "arch::irq::ipi::InitIpiOnAp";
        const REQUIRED_CONDS: &'static [Condition] = &[TRAP_HANDLING_READY, IPI_LINE_READY];
        const WILL_ADD_CONDS: &'static [Condition] = &[SOFTWARE_IRQ_UNMASKED];

        unsafe fn run_once(self) {
            // SAFETY: Enabling the software interrupts is safe here due to the same
            // reasons mentioned in `InitIpiOnBsp`.
            unsafe { riscv::register::sie::set_ssoft() };
        }
    }
}
