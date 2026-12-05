// SPDX-License-Identifier: MPL-2.0

//! CPU-local PMU resources for counting CPU cycles and retired instructions.
//!
//! This module is available on x86-64. Use [`capabilities`] to check whether
//! a particular CPU exposes a supported PMU after initialization.
//!
//! A [`CounterHandle`] represents one exclusive hardware counter allocation on
//! a specific CPU.
//! All hardware register operations require a [`DisabledLocalIrqGuard`] on the owning CPU.
//! Dropping a handle retires the allocation on its owner CPU. A remote drop
//! leaves cleanup to the owner CPU timer or its next allocation.
//!
//! Counter operations return raw register values. Callers own accumulation and
//! per-task attribution, and must stop and release active handles before moving
//! a measured task across CPUs.

mod local;
mod types;

pub use types::{BackendKind, CountingScope, Event, EventConfig, PmuCaps, PmuError, Result};

use self::local::{
    LOCAL, Record, collect_locked, collect_retired, refresh_collection_state, with_record,
};
use crate::{
    arch::pmu as backend,
    cpu::{CpuId, PinCurrentCpu},
    irq::{self, DisabledLocalIrqGuard},
};

/// The number of logical event slots managed per CPU.
const MAX_EVENTS: usize = 2;

/// An exclusive CPU-local hardware counter allocation.
#[must_use]
#[derive(Debug)]
pub struct CounterHandle {
    cpu: CpuId,
    slot: usize,
    generation: u64,
}

/// Initializes and caches the PMU capabilities of the current CPU.
pub fn init_on_cpu() -> Result<PmuCaps> {
    let irq_guard = irq::disable_local();
    let local = LOCAL.get_on_cpu(irq_guard.current_cpu());
    if let Some(caps) = local.lock().caps.as_ref() {
        return caps
            .as_ref()
            .map(backend::Caps::summary)
            .map_err(|&err| err);
    }

    // Only the owner CPU initializes its PMU. The IRQ guard serializes
    // initialization while remote capability lookups still see `None`.
    let detected = backend::probe(&irq_guard);
    let caps = detected
        .as_ref()
        .map(backend::Caps::summary)
        .map_err(|&err| err);
    local.lock().caps = Some(detected);
    if caps.is_ok() {
        crate::timer::register_callback_on_cpu(collect_retired);
    }
    caps
}

/// Returns the cached PMU capabilities of `cpu` without cross-CPU register access.
pub fn capabilities(cpu: CpuId) -> Result<PmuCaps> {
    LOCAL
        .get_on_cpu(cpu)
        .lock()
        .capabilities()
        .map(|caps| caps.summary())
}

/// Allocates and configures a stopped hardware counter on the current CPU.
///
/// Each CPU has one managed allocation slot for cycles and one for instructions.
/// A stopped handle reserves its slot until it is released.
pub fn configure(config: EventConfig, irq_guard: &DisabledLocalIrqGuard) -> Result<CounterHandle> {
    let cpu = irq_guard.current_cpu();
    let mut local = LOCAL.get_on_cpu(cpu).lock();
    collect_locked(&mut local, irq_guard);
    let caps = local.capabilities()?;

    let slot = match config.event() {
        Event::CpuCycles => 0,
        Event::Instructions => 1,
    };
    if local.records[slot].is_some() {
        return Err(PmuError::NoCounter);
    }

    let generation = local.generations[slot]
        .checked_add(1)
        .ok_or(PmuError::NoCounter)?;
    let used = local
        .records
        .each_ref()
        .map(|record| record.as_ref().map(|record| record.token.index()));

    let token = backend::configure(config, caps, &used, irq_guard)?;
    local.generations[slot] = generation;
    local.records[slot] = Some(Record {
        generation,
        token,
        is_running: false,
        is_retired: false,
    });

    Ok(CounterHandle {
        cpu,
        slot,
        generation,
    })
}

/// Starts or resumes a stopped counter on the current CPU.
///
/// Returns the raw value just before enabling the counter. If the counter is
/// already running, returns its current raw value without reprogramming it.
pub fn start(handle: &CounterHandle, irq_guard: &DisabledLocalIrqGuard) -> Result<u64> {
    with_record(handle, irq_guard, |record| {
        if record.is_running {
            return record.token.read(irq_guard);
        }

        let initial_raw = record.token.start(irq_guard);
        record.is_running = true;
        initial_raw
    })
}

/// Reads the raw value of a reserved counter on the current CPU.
///
/// A counter can be read while running or stopped. The count is in the low
/// bits, at the hardware width reported by [`counter_width`].
pub fn read(handle: &CounterHandle, irq_guard: &DisabledLocalIrqGuard) -> Result<u64> {
    with_record(handle, irq_guard, |record| record.token.read(irq_guard))
}

/// Stops the hardware counter and returns its raw value after stopping.
///
/// If the counter is already stopped, reads it without reprogramming it.
pub fn stop(handle: &CounterHandle, irq_guard: &DisabledLocalIrqGuard) -> Result<u64> {
    with_record(handle, irq_guard, |record| {
        if !record.is_running {
            return record.token.read(irq_guard);
        }
        let raw = record.token.stop(irq_guard);
        record.is_running = false;
        raw
    })
}

/// Releases a counter allocation on the current CPU, stopping it first if needed.
///
/// The handle is consumed. If called on another CPU, returns [`PmuError::WrongCpu`]
/// and defers release to the owner CPU.
pub fn release(handle: CounterHandle, irq_guard: &DisabledLocalIrqGuard) -> Result<()> {
    if irq_guard.current_cpu() != handle.cpu {
        return Err(PmuError::WrongCpu);
    }

    let mut local = LOCAL.get_on_cpu(handle.cpu).lock();
    let record = local.records[handle.slot]
        .as_ref()
        .ok_or(PmuError::InvalidHandle)?;
    if record.generation != handle.generation {
        return Err(PmuError::InvalidHandle);
    }

    record.token.release(irq_guard);
    local.records[handle.slot] = None;
    refresh_collection_state(&local, handle.cpu);
    // The record is gone, so Drop would only acquire LOCAL again.
    core::mem::forget(handle);
    Ok(())
}

/// Returns the hardware bit width of a valid counter allocation.
pub fn counter_width(handle: &CounterHandle, irq_guard: &DisabledLocalIrqGuard) -> Result<u8> {
    with_record(handle, irq_guard, |record| record.token.width_bits())
}

impl Drop for CounterHandle {
    fn drop(&mut self) {
        let irq_guard = irq::disable_local();
        {
            let mut local = LOCAL.get_on_cpu(self.cpu).lock();
            let Some(record) = local.records[self.slot].as_mut() else {
                return;
            };
            if record.generation != self.generation {
                return;
            }
            record.is_retired = true;
            if self.cpu == irq_guard.current_cpu() {
                collect_locked(&mut local, &irq_guard);
            } else {
                refresh_collection_state(&local, self.cpu);
            }
        }
        // Never wait in Drop: it can execute under a file-table lock or with IRQs disabled.
        // The owner CPU's timer or its next allocation handles a remote drop.
    }
}
