// SPDX-License-Identifier: MPL-2.0

//! Owns the hardware counters used by thread events.
//!
//! Each running interval holds one counter. Dropping it remotely leaves it
//! reserved until the owner CPU drains its queue on a tick or before a new start.

use core::sync::atomic::{AtomicBool, Ordering};

use ostd::{
    arch::pmu::{Counter, Pmu, Privilege},
    cpu::{CpuId, PinCurrentCpu},
    cpu_local,
    irq::{self, DisabledLocalIrqGuard},
    sync::LocalIrqDisabled,
};

use super::config::{CountingScope, Event, EventConfig};
use crate::{arch::pmu as arch_pmu, prelude::*};

cpu_local! {
    static LOCAL: SpinLock<LocalPmu, LocalIrqDisabled> = SpinLock::new(LocalPmu {
        pmu: None,
        retired: Vec::new(),
    });
    static NEEDS_RECLAIM: AtomicBool = AtomicBool::new(false);
}

/// The capabilities and deferred releases of one CPU.
///
/// The event context lock precedes this lock. Other CPUs may query the
/// capabilities and enqueue counters, but only the owner operates its PMU.
struct LocalPmu {
    pmu: Option<Pmu>,
    retired: Vec<Counter>,
}

/// Probes this CPU and reserves space for deferred releases before scheduling starts.
///
/// An unsuccessful probe leaves hardware counting unavailable on this CPU.
pub(super) fn init_on_cpu() -> Result<()> {
    let irq_guard = irq::disable_local();
    let pmu = Pmu::probe(&irq_guard).ok_or_else(|| errno!(EOPNOTSUPP))?;
    let mut retired = Vec::new();
    retired
        .try_reserve_exact(pmu.num_counters())
        .map_err(|_| errno!(ENOMEM))?;
    *LOCAL.get_on_cpu(irq_guard.current_cpu()).lock() = LocalPmu {
        pmu: Some(pmu),
        retired,
    };
    Ok(())
}

/// Checks hardware support on a target CPU without reserving a counter.
pub(crate) fn supports(cpu: CpuId, event: Event) -> bool {
    LOCAL
        .get_on_cpu(cpu)
        .lock()
        .pmu
        .as_ref()
        .is_some_and(|pmu| arch_pmu::supports(pmu, event))
}

/// Stops counters dropped remotely, even if their thread events are already gone.
pub(super) fn reclaim_retired(irq_guard: &DisabledLocalIrqGuard) {
    let cpu = irq_guard.current_cpu();
    let pending = NEEDS_RECLAIM.get_on_cpu(cpu);
    if !pending.load(Ordering::Acquire) {
        return;
    }
    let mut local = LOCAL.get_on_cpu(cpu).lock();
    for counter in local.retired.drain(..) {
        let result = counter.stop(irq_guard);
        debug_assert!(result.is_ok());
    }
    pending.store(false, Ordering::Release);
}

/// Owns a counter until its final reading or an early return.
#[derive(Debug)]
pub(super) struct CounterHandle {
    // Taken exactly once by stop or Drop.
    counter: Option<Counter>,
    width_bits: u8,
}

impl CounterHandle {
    /// Reserves a stopped counter on the current CPU.
    ///
    /// A busy PMU returns `EBUSY` so the event can retry on the next tick.
    pub(super) fn configure(
        config: EventConfig,
        irq_guard: &DisabledLocalIrqGuard,
    ) -> Result<Self> {
        reclaim_retired(irq_guard);
        let local = LOCAL.get_on_cpu(irq_guard.current_cpu()).lock();
        let pmu = local.pmu.as_ref().ok_or_else(|| errno!(EOPNOTSUPP))?;
        let privilege = match config.scope() {
            CountingScope::User => Privilege::User,
            CountingScope::Kernel => Privilege::Os,
            CountingScope::UserAndKernel => Privilege::Both,
        };
        let (counter, width_bits) = arch_pmu::configure(pmu, config.event(), privilege, irq_guard)?;
        Ok(Self {
            counter: Some(counter),
            width_bits,
        })
    }

    /// Returns the width used to compute modular counter deltas.
    pub(super) fn width_bits(&self) -> u8 {
        self.width_bits
    }

    /// Starts the interval and returns its initial hardware reading.
    pub(super) fn start(&self, irq_guard: &DisabledLocalIrqGuard) -> Result<u64> {
        self.counter().start(irq_guard).map_err(Into::into)
    }

    /// Reads the current value without ending the interval.
    pub(super) fn read(&self, irq_guard: &DisabledLocalIrqGuard) -> Result<u64> {
        self.counter().read(irq_guard).map_err(Into::into)
    }

    /// Ends the interval and returns the final reading on the owner CPU.
    ///
    /// On another CPU the release is deferred and the reading is unavailable.
    pub(super) fn stop(mut self, irq_guard: &DisabledLocalIrqGuard) -> Result<u64> {
        let counter = self.counter.take().expect("a live handle owns its counter");
        stop_or_defer(counter, irq_guard)
    }

    fn counter(&self) -> &Counter {
        self.counter
            .as_ref()
            .expect("a live handle owns its counter")
    }
}

impl Drop for CounterHandle {
    fn drop(&mut self) {
        if let Some(counter) = self.counter.take() {
            let _ = stop_or_defer(counter, &irq::disable_local());
        }
    }
}

fn stop_or_defer(counter: Counter, irq_guard: &DisabledLocalIrqGuard) -> Result<u64> {
    counter.stop(irq_guard).map_err(|counter| {
        let cpu = counter.cpu();
        let mut local = LOCAL.get_on_cpu(cpu).lock();
        // Each queued counter still occupies one of the CPU's hardware slots.
        debug_assert!(local.retired.len() < local.retired.capacity());
        local.retired.push(counter);
        NEEDS_RECLAIM.get_on_cpu(cpu).store(true, Ordering::Release);
        errno!(EIO, "PMU counter release deferred to its owner CPU")
    })
}
