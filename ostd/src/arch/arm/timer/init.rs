// SPDX-License-Identifier: MPL-2.0

//! Initialization of the timer.

use core::{arch::asm, sync::atomic::Ordering};

use super::{COUNTER_STEP, COUNTER_VAL, TIMER_IRQ, set_next_timer, timer_callback};
use crate::{
    arch::{
        boot::DEVICE_TREE,
        irq::{IRQ_CHIP, InterruptSourceInFdt},
        read_tsc, tsc_freq,
    },
    boot::EARLY_BOOT_INFO_READY,
    bootstrap::{BootstrapStep, Condition},
    cpu::{CPU_FEATURES_ENABLED, local::CPU_LOCAL_READY},
    irq::{IRQ_CHIP_READY, IrqLine, LOCAL_IRQ_ENABLED},
    mm::{heap::HEAP_READY, kspace::KERNEL_PAGE_TABLE_ACTIVE},
    timer::{LOCAL_TIMER_STARTED, TIMER_FREQ, TIMER_READY},
};

/// A step that initializes the timer on the BSP.
pub(in crate::arch) struct InitTimerOnBsp;

// SAFETY:
// 1. `run_once` maps the timer interrupt found in the device tree to an IRQ line.
//    It starts the timer, so IRQs must be disabled.
// 2. The timer is never stopped after it is started.
unsafe impl BootstrapStep for InitTimerOnBsp {
    type Output = ();

    const NAME: &'static str = "arch::timer::InitTimerOnBsp";
    const REQUIRED_CONDS: &'static [Condition] = &[
        EARLY_BOOT_INFO_READY,
        CPU_FEATURES_ENABLED,
        CPU_LOCAL_READY,
        HEAP_READY,
        KERNEL_PAGE_TABLE_ACTIVE,
        IRQ_CHIP_READY,
    ];
    const CONFLICTING_CONDS: &'static [Condition] = &[LOCAL_IRQ_ENABLED];
    const WILL_ADD_CONDS: &'static [Condition] = &[TIMER_READY, LOCAL_TIMER_STARTED];

    unsafe fn run_once(self) {
        if let Err(err) = init_impl() {
            crate::error!("Failed to initialize timer, error: {:?}", err);
        }
    }
}

/// A step that initializes the timer on this AP.
///
/// This is not implemented yet because SMP is not supported.
pub(in crate::arch) struct InitTimerOnAp;

// SAFETY: `run_once` never returns.
unsafe impl BootstrapStep for InitTimerOnAp {
    type Output = ();

    const NAME: &'static str = "arch::timer::InitTimerOnAp";
    const REQUIRED_CONDS: &'static [Condition] = &[TIMER_READY];
    const WILL_ADD_CONDS: &'static [Condition] = &[LOCAL_TIMER_STARTED];

    unsafe fn run_once(self) {
        unimplemented!()
    }
}

#[derive(Debug)]
enum InitError {
    NotPresent,
    NoIrqChip,
    NoInterruptParent,
    InvalidInterrupts,
    IrqLineAlloc,
    IrqLineMap,
}

fn init_impl() -> Result<(), InitError> {
    // Reference: <https://www.kernel.org/doc/Documentation/devicetree/bindings/timer/arm%2Carch_timer.txt>
    const FDT_COMPATIBLE: &[&str; 2] = &["arm,armv8-timer", "arm,armv7-timer"];

    let device_tree = DEVICE_TREE.get().unwrap();

    let timer = device_tree
        .find_compatible(FDT_COMPATIBLE)
        .ok_or(InitError::NotPresent)?;

    // FIXME: We need to find the "interrupt-parent" property for the nearest ancestor. However,
    // there are no APIs to iterate ancestors. This workaround uses the "interrupt-parent" property
    // of the root node.
    let intr_parent = if let Some(root) = device_tree.find_node("/")
        && let Some(parent) = root.property("interrupt-parent")
        && let Some(intr_parent) = parent.as_usize()
    {
        intr_parent as u32
    } else {
        return Err(InitError::NoInterruptParent);
    };
    let intr_args = if let Some(intrs) = timer.property("interrupts")
        && let mut iter = intrs
            .value
            .as_chunks::<{ size_of::<u32>() }>()
            .0
            .iter()
            .map(|chunk| u32::from_be_bytes(*chunk))
        // "Interrupt list for secure, non-secure, virtual and hypervisor timers, in that order."
        // Some timers may be missing, so we will stop once we find the one we need.
        && let Ok(_secure) = iter.next_chunk::<3>()
        && let Ok(_non_secure) = iter.next_chunk::<3>()
        && let Ok(_virtual) = iter.next_chunk::<3>()
    {
        _virtual
    } else {
        return Err(InitError::InvalidInterrupts);
    };

    let irq_line = IrqLine::alloc().map_err(|_| InitError::IrqLineAlloc)?;
    let mut mapped_irq_line = IRQ_CHIP
        .get()
        .ok_or(InitError::NoIrqChip)?
        .map_fdt_pin_to(
            InterruptSourceInFdt {
                interrupt_parent: intr_parent,
                arguments: intr_args,
            },
            irq_line,
        )
        .map_err(|_| InitError::IrqLineMap)?;
    mapped_irq_line.on_active(timer_callback);
    TIMER_IRQ.call_once(|| mapped_irq_line);

    COUNTER_STEP.store((tsc_freq() / TIMER_FREQ) as usize, Ordering::Relaxed);
    COUNTER_VAL.store(read_tsc() as usize);

    // SAFETY: It is safe to enable timer interrupts because their handler is registered above.
    // They will not arrive until local IRQs are enabled.
    unsafe {
        asm!(
            // IMASK,  bit [1]:  0 - Timer interrupt is not masked.
            // ENABLE, bit [0]:  1 - Timer enabled.
            "mov {tmp}, #1",
            "msr cntv_ctl_el0, {tmp}",
            tmp = out(reg) _,
        );
    }

    set_next_timer();

    Ok(())
}
