// SPDX-License-Identifier: MPL-2.0

//! Manages the hardware counters on each logical x86 CPU.
//!
//! The CPU or hypervisor must expose the registers for the PMU capabilities it advertises.
//! Hardware operations use a local IRQ guard on the CPU that owns the counter.

mod counter;
mod types;

use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use self::counter::{Caps, Token};
pub use self::types::{BackendKind, CountingScope, Event, EventConfig, PmuCaps, PmuError, Result};
use crate::{
    cpu::{CpuId, PinCurrentCpu},
    cpu_local,
    irq::{self, DisabledLocalIrqGuard},
    sync::{LocalIrqDisabled, SpinLock},
};

cpu_local! {
    static LOCAL: SpinLock<LocalPmu, LocalIrqDisabled> = SpinLock::new(LocalPmu {
        caps: None,
        allocations: Vec::new(),
    });
    static NEEDS_RECLAIM: AtomicBool = AtomicBool::new(false);
}

/// Owns an exclusive physical counter allocation on one logical CPU.
///
/// Release it on its owner CPU. Dropping it on another CPU leaves the counter
/// reserved until the owner reclaims it.
#[must_use]
#[derive(Debug)]
pub struct CounterHandle {
    cpu: CpuId,
    counter: u64,
}

/// Initializes and caches the PMU capabilities of the current CPU.
///
/// Returns the detected capabilities or an error. Later calls reuse the cached result.
pub fn init_on_cpu() -> Result<PmuCaps> {
    let irq_guard = irq::disable_local();
    let local = LOCAL.get_on_cpu(irq_guard.current_cpu());
    if let Some(caps) = local.lock().caps.as_ref() {
        return caps.as_ref().map(Caps::summary).map_err(|&error| error);
    }

    // Reserve space for all physical counters before using the allocation table
    // in scheduler context.
    let mut allocations = Vec::new();
    let detected = counter::probe(&irq_guard).and_then(|caps| {
        allocations
            .try_reserve_exact(caps.summary().counters())
            .map_err(|_| PmuError::NoCounter)?;
        Ok(caps)
    });
    let mut local = local.lock();
    local.caps = Some(detected);
    local.allocations = allocations;
    local.capabilities().map(Caps::summary)
}

/// Returns the cached PMU capability summary for `cpu`.
///
/// May be called from any CPU. Returns an error if initialization failed or has not run.
pub fn capabilities(cpu: CpuId) -> Result<PmuCaps> {
    LOCAL
        .get_on_cpu(cpu)
        .lock()
        .capabilities()
        .map(Caps::summary)
}

/// Configures an available physical counter on the current CPU.
///
/// Initialize the PMU first. The returned counter is stopped and remains reserved
/// until released. Returns an error if the event or a compatible counter is unavailable.
pub fn configure(config: EventConfig, irq_guard: &DisabledLocalIrqGuard) -> Result<CounterHandle> {
    let cpu = irq_guard.current_cpu();
    let mut local = LOCAL.get_on_cpu(cpu).lock();
    if NEEDS_RECLAIM.get_on_cpu(cpu).load(Ordering::Relaxed) {
        local.reclaim_retired(irq_guard);
    }
    let used = local
        .allocations
        .iter()
        .fold(0, |used, allocation| used | allocation.token.mask());
    let token = counter::configure(config, local.capabilities()?, used, irq_guard)?;
    let handle = CounterHandle {
        cpu,
        counter: token.mask(),
    };
    debug_assert!(local.allocations.len() < local.allocations.capacity());
    local.allocations.push(Allocation {
        token,
        is_running: false,
        is_retired: false,
    });
    Ok(handle)
}

/// Starts counting on the handle's owner CPU.
///
/// Returns the baseline before starting, or the current raw count if already running.
pub fn start(handle: &CounterHandle, irq_guard: &DisabledLocalIrqGuard) -> Result<u64> {
    handle.with_allocation(irq_guard, |allocation| {
        if allocation.is_running {
            return allocation.token.read(irq_guard);
        }
        let raw = allocation.token.start(irq_guard);
        allocation.is_running = true;
        raw
    })
}

/// Reads the raw count on the handle's owner CPU.
///
/// The valid bits are given by [`counter_width`]. The counter may be stopped or running.
pub fn read(handle: &CounterHandle, irq_guard: &DisabledLocalIrqGuard) -> Result<u64> {
    handle.with_allocation(irq_guard, |allocation| allocation.token.read(irq_guard))
}

/// Stops counting on the handle's owner CPU and returns the raw count.
///
/// Retains the allocation. An already stopped counter returns its current raw count.
pub fn stop(handle: &CounterHandle, irq_guard: &DisabledLocalIrqGuard) -> Result<u64> {
    handle.with_allocation(irq_guard, |allocation| {
        if !allocation.is_running {
            return allocation.token.read(irq_guard);
        }
        let raw = allocation.token.stop(irq_guard);
        allocation.is_running = false;
        raw
    })
}

/// Stops a counter and frees its allocation on the handle's owner CPU.
///
/// Consumes the handle. Calling from another CPU returns [`PmuError::WrongCpu`]
/// and defers hardware cleanup to the owner.
pub fn release(handle: CounterHandle, irq_guard: &DisabledLocalIrqGuard) -> Result<()> {
    handle.check_cpu(irq_guard)?;
    LOCAL
        .get_on_cpu(handle.cpu)
        .lock()
        .release(handle.counter, irq_guard)?;
    // The allocation has already been released.
    core::mem::forget(handle);
    Ok(())
}

/// Returns the bit width of the hardware counter on the handle's owner CPU.
pub fn counter_width(handle: &CounterHandle, irq_guard: &DisabledLocalIrqGuard) -> Result<u8> {
    handle.with_allocation(irq_guard, |allocation| allocation.token.width_bits())
}

/// Releases counters whose handles were dropped on a different CPU.
///
/// The caller runs this on the owning CPU, for example from its PMU maintenance callback.
pub fn reclaim_retired(irq_guard: &DisabledLocalIrqGuard) {
    let cpu = irq_guard.current_cpu();
    if NEEDS_RECLAIM.get_on_cpu(cpu).load(Ordering::Acquire) {
        LOCAL.get_on_cpu(cpu).lock().reclaim_retired(irq_guard);
    }
}

impl CounterHandle {
    fn check_cpu(&self, irq_guard: &DisabledLocalIrqGuard) -> Result<()> {
        if self.cpu == irq_guard.current_cpu() {
            Ok(())
        } else {
            Err(PmuError::WrongCpu)
        }
    }

    fn with_allocation<T>(
        &self,
        irq_guard: &DisabledLocalIrqGuard,
        operation: impl FnOnce(&mut Allocation) -> T,
    ) -> Result<T> {
        self.check_cpu(irq_guard)?;
        let mut local = LOCAL.get_on_cpu(self.cpu).lock();
        let index = local.allocation_index(self.counter)?;
        Ok(operation(&mut local.allocations[index]))
    }
}

impl Drop for CounterHandle {
    fn drop(&mut self) {
        let irq_guard = irq::disable_local();
        let mut local = LOCAL.get_on_cpu(self.cpu).lock();
        if self.cpu == irq_guard.current_cpu() {
            let result = local.release(self.counter, &irq_guard);
            debug_assert!(result.is_ok());
        } else if let Ok(index) = local.allocation_index(self.counter) {
            local.allocations[index].is_retired = true;
            NEEDS_RECLAIM
                .get_on_cpu(self.cpu)
                .store(true, Ordering::Release);
        }
    }
}

/// Cached capabilities and exclusive physical reservations for one CPU.
///
/// The kernel event lock, if held, precedes `LOCAL`. Only the owner CPU operates
/// the hardware, and a remote drop only marks the reservation for release.
struct LocalPmu {
    caps: Option<Result<Caps>>,
    allocations: Vec<Allocation>,
}

impl LocalPmu {
    fn capabilities(&self) -> Result<&Caps> {
        self.caps
            .as_ref()
            .ok_or(PmuError::Unsupported)?
            .as_ref()
            .map_err(|&error| error)
    }

    fn allocation_index(&self, counter: u64) -> Result<usize> {
        self.allocations
            .iter()
            .position(|allocation| allocation.token.mask() == counter && !allocation.is_retired)
            .ok_or(PmuError::InvalidHandle)
    }

    fn release(&mut self, counter: u64, irq_guard: &DisabledLocalIrqGuard) -> Result<()> {
        let index = self.allocation_index(counter)?;
        self.allocations[index].token.release(irq_guard);
        self.allocations.swap_remove(index);
        Ok(())
    }

    fn reclaim_retired(&mut self, irq_guard: &DisabledLocalIrqGuard) {
        self.allocations.retain(|allocation| {
            if allocation.is_retired {
                allocation.token.release(irq_guard);
            }
            !allocation.is_retired
        });
        NEEDS_RECLAIM
            .get_on_cpu(irq_guard.current_cpu())
            .store(false, Ordering::Release);
    }
}

struct Allocation {
    token: Token,
    is_running: bool,
    is_retired: bool,
}
