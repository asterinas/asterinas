// SPDX-License-Identifier: MPL-2.0

//! Tracks a thread's performance events across scheduling intervals.
//!
//! # Lock Ordering
//!
//! The context state lock precedes the CPU-local PMU lock.
//! Remote calls are queued and awaited after dropping the state lock
//! and restoring local interrupts.
//! The receiver rechecks the owner before touching hardware.
//! Closing an event never waits on another CPU.

use core::sync::atomic::{AtomicU64, Ordering};

use ostd::{
    cpu::{CpuId, PinCurrentCpu},
    irq::{self, DisabledLocalIrqGuard},
    sync::LocalIrqDisabled,
};

use super::{
    config::{Event, EventConfig},
    record::Record,
    remote,
};
use crate::prelude::*;

/// Number of hardware event slots managed per thread (`CpuCycles` and `Instructions`).
const MAX_THREAD_EVENTS: usize = 2;
/// Limit retries when a remote operation races CPU migration.
const MAX_OWNER_ATTEMPTS: usize = 8;

/// Global monotonically increasing `perf_event` ID generator.
static NEXT_EVENT_ID: AtomicU64 = AtomicU64::new(1);

/// Specifies the event, privilege levels, and activation conditions for thread counting.
#[derive(Clone, Copy, Debug)]
pub(crate) struct EventSpec {
    /// The event and privilege levels to count.
    pub config: EventConfig,
    /// The CPU on which this event may count, or `None` to follow the thread.
    pub cpu: Option<CpuId>,
    /// Leaves the event disabled when attached.
    pub is_initially_disabled: bool,
    /// Enables the event when the target next successfully executes a program.
    pub should_enable_on_exec: bool,
}

/// Identifies an event slot within a [`PerfContext`].
///
/// The event ID distinguishes an attachment from later events that reuse the same slot.
#[derive(Clone, Copy, Debug)]
pub(super) struct Ticket {
    slot: usize,
    id: u64,
}

impl Ticket {
    /// Returns the event's unique identifier.
    pub(super) fn id(self) -> u64 {
        self.id
    }
}

/// Holds the count and timings from one observation of a thread event.
///
/// Timing values are in nanoseconds.
#[derive(Clone, Copy, Debug)]
pub(super) struct Snapshot {
    /// Cumulative event count since creation or the last reset.
    pub(super) count: u64,
    /// Time the event was enabled while the target was scheduled, including time waiting for a counter.
    pub(super) enabled_ns: u64,
    /// Time the event occupied a running hardware counter.
    pub(super) running_ns: u64,
}

/// A request to change the state or accumulated count of a performance event.
#[derive(Clone, Copy, Debug)]
pub(super) enum Operation {
    /// Enables counting when the target is eligible to run.
    Enable,
    /// Stops counting and preserves the accumulated value.
    Disable,
    /// Clears the accumulated count and preserves the timing values.
    Reset,
}

/// Manages a thread's performance events across scheduling intervals.
///
/// The context holds at most one event of each [`Event`] type.
/// It keeps the measurements after thread exit while an event file retains the context.
///
/// Creating, reading, or controlling an event can wait for the target's owner CPU.
/// Call these operations from a task context that can sleep
/// and release any locks the owner CPU needs to complete the operation.
#[derive(Debug)]
pub(crate) struct PerfContext {
    state: SpinLock<State, LocalIrqDisabled>,
}

impl PerfContext {
    /// Creates an empty context for a thread that has yet to be scheduled.
    pub(crate) fn new() -> Self {
        Self {
            state: SpinLock::new(State {
                task: TaskState::OffCpu,
                records: [None, None],
            }),
        }
    }

    /// Attaches an event to the thread and returns its ticket.
    ///
    /// An eligible event can start immediately if the thread is already running.
    ///
    /// Returns `ESRCH` if the target has exited,
    /// `EBUSY` if an open event of the same type already occupies the slot,
    /// or `ENOSPC` if event IDs are exhausted.
    /// Errors configuring the counter or reaching the owner CPU are propagated.
    pub(super) fn create(self: &Arc<Self>, spec: EventSpec) -> Result<Ticket> {
        let id = NEXT_EVENT_ID
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
                cur.checked_add(1)
            })
            .map_err(|_| errno!(ENOSPC, "PMU event ID space exhausted"))?;

        let slot = match spec.config.event() {
            Event::CpuCycles => 0,
            Event::Instructions => 1,
        };
        let mut record = Box::new(Record::new(spec, id));
        self.on_owner(move |state, irq_guard| {
            if state.task == TaskState::Exited {
                return Err(errno!(ESRCH, "the target thread has exited"));
            }
            if let Some(mut closed) = state.records[slot].take_if(|record| record.is_closed()) {
                closed.stop(read_now_ns(), irq_guard);
            }
            if state.records[slot].is_some() {
                return Err(errno!(
                    EBUSY,
                    "one event of each type per thread is supported"
                ));
            }
            if state.task.owner().is_some() {
                record.sync_on_cpu(read_now_ns(), irq_guard)?;
            }
            state.records[slot] = Some(record);
            Ok(Ticket { slot, id })
        })
    }

    /// Returns a snapshot of the requested event.
    ///
    /// An event with a live counter is sampled on its owner CPU.
    /// If the thread is off CPU or has exited, the snapshot uses the accumulated values.
    ///
    /// Returns `EBADF` for a closed or stale event, and propagates counter failures.
    pub(super) fn read(self: &Arc<Self>, ticket: Ticket) -> Result<Snapshot> {
        self.on_owner(move |state, irq_guard| {
            let task_active = state.task.owner().is_some();
            Self::record_mut(state, ticket)?.read(read_now_ns(), task_active, irq_guard)
        })
    }

    /// Applies a control operation to the event identified by `ticket`.
    ///
    /// A control operation that accesses a live counter runs on its owner CPU.
    /// Returns `EBADF` for a closed or stale event.
    /// Returns `ESRCH` when enabling an event after its target exits.
    pub(super) fn control(self: &Arc<Self>, ticket: Ticket, operation: Operation) -> Result<()> {
        self.on_owner(move |state, irq_guard| {
            let task = state.task;
            let record = Self::record_mut(state, ticket)?;
            if task == TaskState::Exited && matches!(operation, Operation::Enable) {
                return Err(errno!(ESRCH, "the target thread has exited"));
            }
            record.control(operation, task.owner().is_some(), read_now_ns(), irq_guard)
        })
    }

    /// Closes the event identified by `ticket`.
    ///
    /// A record without a live counter is removed immediately.
    /// The owner CPU releases any live counter the next time it processes the closed event.
    /// A stale ticket has no effect.
    pub(super) fn close(&self, ticket: Ticket) {
        let mut state = self.state.lock();
        let Ok(record) = Self::record_mut(&mut state, ticket) else {
            return;
        };
        record.close();
        if record.can_remove() {
            state.records[ticket.slot] = None;
        }
    }

    /// Settles the thread's measurements and releases its live counters.
    ///
    /// Call this on the outgoing thread's CPU before switching away from it.
    pub(crate) fn on_schedule_out(&self, irq_guard: &DisabledLocalIrqGuard) {
        let mut state = self.state.lock();
        if state.records.iter().any(Option::is_some) {
            let now_ns = read_now_ns();
            for slot in &mut state.records {
                if let Some(record) = slot.as_mut() {
                    record.on_schedule_out(now_ns, irq_guard);
                    if record.can_remove() {
                        *slot = None;
                    }
                }
            }
        }
        if state.task != TaskState::Exited {
            state.task = TaskState::OffCpu;
        }
    }

    /// Makes the current CPU responsible for running this thread's counters.
    ///
    /// Call after switching to the thread.
    /// Enabled events eligible for this CPU try to acquire a counter and resume counting.
    pub(crate) fn on_schedule_in(&self, irq_guard: &DisabledLocalIrqGuard) {
        let mut state = self.state.lock();
        if state.task != TaskState::Exited {
            state.task = TaskState::OnCpu(irq_guard.current_cpu());
            Self::sync(&mut state, irq_guard);
        }
    }

    /// Updates the current thread's events during a timer tick.
    ///
    /// The owning CPU samples running counters, retries busy allocations,
    /// and releases counters for closed events.
    pub(super) fn on_tick(&self, irq_guard: &DisabledLocalIrqGuard) {
        let mut state = self.state.lock();
        if state.task.owner() == Some(irq_guard.current_cpu()) {
            Self::sync(&mut state, irq_guard);
        }
    }

    /// Stops counting and settles the thread's measurements at exit.
    ///
    /// Call on the exiting thread.
    pub(crate) fn on_exit(&self) {
        let irq_guard = irq::disable_local();
        let mut state = self.state.lock();
        state.task = TaskState::Exited;
        if !state.records.iter().any(Option::is_some) {
            return;
        }
        let now_ns = read_now_ns();
        for record in state.records.iter_mut().flatten() {
            record.on_exit(now_ns, &irq_guard);
        }
    }

    /// Enables events waiting for a successful `execve`.
    ///
    /// Call on the target thread after the new program image is installed.
    /// Already enabled events keep their accumulated measurements across exec.
    pub(crate) fn on_exec(&self) {
        let irq_guard = irq::disable_local();
        let mut state = self.state.lock();
        if !state.records.iter().any(Option::is_some) {
            return;
        }
        for record in state.records.iter_mut().flatten() {
            record.on_exec();
        }
        if state.task.owner() == Some(irq_guard.current_cpu()) {
            Self::sync(&mut state, &irq_guard);
        }
    }

    fn on_owner<T: Send + 'static, F>(self: &Arc<Self>, mut operation: F) -> Result<T>
    where
        F: FnOnce(&mut State, &DisabledLocalIrqGuard) -> Result<T> + Send + 'static,
    {
        for _ in 0..MAX_OWNER_ATTEMPTS {
            let cpu = {
                let irq_guard = irq::disable_local();
                let mut state = self.state.lock();
                match state.task.owner() {
                    Some(cpu) if cpu != irq_guard.current_cpu() => cpu,
                    _ => return operation(&mut state, &irq_guard),
                }
            };
            let context = self.clone();
            match remote::call_on_cpu(cpu, move || {
                let irq_guard = irq::disable_local();
                let mut state = context.state.lock();
                // A scheduled-out context has no live hardware to sample.
                // Retry only when ownership moved to a different CPU.
                if state.task.owner().is_some_and(|owner| owner != cpu) {
                    Err(operation)
                } else {
                    Ok(operation(&mut state, &irq_guard))
                }
            })? {
                Ok(result) => return result,
                Err(retry) => operation = retry,
            }
        }
        Err(errno!(EAGAIN, "the PMU target kept migrating between CPUs"))
    }

    fn record_mut(state: &mut State, ticket: Ticket) -> Result<&mut Record> {
        state
            .records
            .get_mut(ticket.slot)
            .and_then(Option::as_deref_mut)
            .filter(|record| record.id() == ticket.id && !record.is_closed())
            .ok_or_else(|| errno!(EBADF, "the PMU event no longer exists"))
    }

    fn sync(state: &mut State, irq_guard: &DisabledLocalIrqGuard) {
        if !state.records.iter().any(Option::is_some) {
            return;
        }
        let now_ns = read_now_ns();
        for slot in &mut state.records {
            if let Some(record) = slot.as_mut() {
                // A retired counter can be occupied until its next cleanup retry.
                let _ = record.sync_on_cpu(now_ns, irq_guard);
                if record.can_remove() {
                    *slot = None;
                }
            }
        }
    }
}

#[derive(Debug)]
struct State {
    task: TaskState,
    records: [Option<Box<Record>>; MAX_THREAD_EVENTS],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TaskState {
    OffCpu,
    OnCpu(CpuId),
    Exited,
}

impl TaskState {
    fn owner(self) -> Option<CpuId> {
        match self {
            Self::OnCpu(cpu) => Some(cpu),
            Self::OffCpu | Self::Exited => None,
        }
    }
}

fn read_now_ns() -> u64 {
    aster_time::read_monotonic_time()
        .as_nanos()
        .min(u128::from(u64::MAX)) as u64
}
