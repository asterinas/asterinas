// SPDX-License-Identifier: MPL-2.0

//! Inter-processor interrupts.

use spin::Once;

pub(in crate::arch) use self::init::InitIpi;
use crate::{cpu::PinCurrentCpu, irq::IrqLine, prelude::Result};

/// Hardware-specific, architecture-dependent CPU ID.
///
/// This is the Local APIC ID in the x86_64 architecture.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct HwCpuId(u32);

impl HwCpuId {
    pub(crate) fn read_current(guard: &dyn PinCurrentCpu) -> Self {
        use crate::arch::kernel::apic;

        let apic = apic::get_or_init(guard);
        Self(apic.id())
    }
}

static IPI_IRQ: Once<IrqLine> = Once::new();

/// Sends a general inter-processor interrupt (IPI) to the specified CPU.
pub(crate) fn send_ipi(hw_cpu_id: HwCpuId, guard: &dyn PinCurrentCpu) -> Result<()> {
    use crate::arch::kernel::apic::{self, Icr};

    let irq_num = IPI_IRQ.get().unwrap().num();

    let icr = Icr::new(
        apic::ApicId::from(hw_cpu_id.0),
        apic::DestinationShorthand::NoShorthand,
        apic::TriggerMode::Edge,
        apic::Level::Assert,
        apic::DeliveryStatus::Idle,
        apic::DestinationMode::Physical,
        apic::DeliveryMode::Fixed,
        irq_num,
    );

    let apic = apic::get_or_init(guard);
    // SAFETY: This is a fixed interrupt. Its vector is that of an allocated IRQ line, which all CPUs
    // can handle: if the destination CPU has not enabled IRQs, the interrupt will stay pending.
    unsafe { apic.send_ipi(icr) };

    Ok(())
}

mod init {
    use super::IPI_IRQ;
    use crate::{
        bootstrap::{BootstrapStep, Condition},
        cpu::{CPU_FEATURES_ENABLED, local::CPU_LOCAL_READY},
        irq::IrqLine,
        mm::heap::HEAP_READY,
        smp::{self, IPI_LINE_READY},
    };

    /// A step that initializes global IPI state.
    pub(in crate::arch) struct InitIpi;

    // SAFETY: `run_once` allocates an IRQ line, which needs the heap.
    // It sets `IPI_IRQ`, which is never cleared.
    unsafe impl BootstrapStep for InitIpi {
        type Output = ();

        const NAME: &'static str = "arch::irq::ipi::InitIpi";
        const REQUIRED_CONDS: &'static [Condition] =
            &[CPU_FEATURES_ENABLED, CPU_LOCAL_READY, HEAP_READY];
        const WILL_ADD_CONDS: &'static [Condition] = &[IPI_LINE_READY];

        unsafe fn run_once(self) {
            let mut irq = IrqLine::alloc().unwrap();
            // SAFETY: This will be called upon an inter-processor interrupt.
            irq.on_active(|f| unsafe { smp::do_inter_processor_call(f) });
            IPI_IRQ.call_once(|| irq);
        }
    }
}
