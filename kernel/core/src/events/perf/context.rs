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
    cpu_local,
    irq::{self, DisabledLocalIrqGuard},
    sync::LocalIrqDisabled,
    task::disable_preempt,
};
use spin::Once;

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

/// Tracks the thread's CPU until its first performance event needs a context.
///
/// The scheduler updates only `owner` before attachment. The first opener transfers
/// that state to the context under its lock, including a concurrent switch or exit.
#[derive(Debug)]
pub(crate) struct ThreadPerf {
    owner: AtomicU64,
    context: Once<Arc<PerfContext>>,
}

impl ThreadPerf {
    // All CPU IDs fit in u32. ATTACHED hands ownership to the context permanently.
    const OFF_CPU: u64 = u64::MAX;
    const EXITED: u64 = u64::MAX - 1;
    const ATTACHED: u64 = u64::MAX - 2;

    /// Creates an unscheduled thread's perf state without allocating a context.
    pub(crate) fn new() -> Self {
        Self {
            owner: AtomicU64::new(Self::OFF_CPU),
            context: Once::new(),
        }
    }

    /// Returns the context if an event has been attached.
    pub(super) fn get(&self) -> Option<&PerfContext> {
        self.context.get().map(Arc::as_ref)
    }

    /// Returns the shared context, creating it on the first attachment.
    pub(super) fn context(&self) -> &Arc<PerfContext> {
        let _guard = disable_preempt();
        let context = self.context.call_once(|| Arc::new(PerfContext::new()));
        if self.owner.load(Ordering::Acquire) != Self::ATTACHED {
            let mut state = context.state.lock();
            // Publish only after Once has stored the context. A racing hook either
            // updates the atomic first or waits for this lock and updates the context.
            match self.owner.swap(Self::ATTACHED, Ordering::AcqRel) {
                Self::ATTACHED | Self::OFF_CPU => {}
                Self::EXITED => state.task = TaskState::Exited,
                cpu => state.task = TaskState::OnCpu(CpuId::new(cpu as u32)),
            }
        }
        context
    }

    /// Records the incoming CPU and resumes any attached events.
    pub(crate) fn on_schedule_in(&self, irq_guard: &DisabledLocalIrqGuard) {
        let cpu = u32::from(irq_guard.current_cpu());
        if let Some(context) = self.update_owner(u64::from(cpu)) {
            context.on_schedule_in(irq_guard);
        }
    }

    /// Settles any running counters before the CPU switches threads.
    pub(crate) fn on_schedule_out(&self, irq_guard: &DisabledLocalIrqGuard) {
        if let Some(context) = self.update_owner(Self::OFF_CPU) {
            context.on_schedule_out(irq_guard);
        }
    }

    /// Prevents future attachments and preserves final counts for existing files.
    pub(crate) fn on_exit(&self) {
        let irq_guard = irq::disable_local();
        if let Some(context) = self.update_owner(Self::EXITED) {
            context.on_exit(&irq_guard);
        }
    }

    /// Activates pending events when the target successfully executes a program.
    pub(crate) fn on_exec(&self) {
        if let Some(context) = self.get() {
            context.on_exec();
        }
    }

    fn update_owner(&self, next: u64) -> Option<&PerfContext> {
        let result = self
            .owner
            .try_update(Ordering::AcqRel, Ordering::Acquire, |owner| {
                (owner != Self::ATTACHED && owner != Self::EXITED).then_some(next)
            });
        match result {
            Err(Self::ATTACHED) => self.get(),
            _ => None,
        }
    }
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
pub(super) struct PerfContext {
    state: SpinLock<State, LocalIrqDisabled>,
}

impl PerfContext {
    fn new() -> Self {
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
        self.with_state(
            |_| false,
            move |state, irq_guard| {
                if state.task == TaskState::Exited {
                    return Err(errno!(ESRCH, "the target thread has exited"));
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
            },
        )
    }

    /// Returns a snapshot of the requested event.
    ///
    /// An event with a live counter is sampled on its owner CPU.
    /// Without a live counter the caller reads the accumulated values under the context lock.
    ///
    /// Returns `EBADF` for a closed or stale event, and propagates counter failures.
    pub(super) fn read(self: &Arc<Self>, ticket: Ticket) -> Result<Snapshot> {
        self.with_state(
            |state| {
                state.records[ticket.slot]
                    .as_ref()
                    .is_none_or(|record| !record.has_live_counter())
            },
            move |state, irq_guard| {
                let task_active = state.task.owner().is_some();
                Self::record_mut(state, ticket)?.read(read_now_ns(), task_active, irq_guard)
            },
        )
    }

    /// Applies a control operation to the event identified by `ticket`.
    ///
    /// A control operation that accesses a live counter runs on its owner CPU.
    /// Returns `EBADF` for a closed or stale event.
    /// Returns `ESRCH` when enabling an event after its target exits.
    pub(super) fn control(self: &Arc<Self>, ticket: Ticket, operation: Operation) -> Result<()> {
        self.with_state(
            |_| false,
            move |state, irq_guard| {
                let task = state.task;
                let record = Self::record_mut(state, ticket)?;
                if task == TaskState::Exited && matches!(operation, Operation::Enable) {
                    return Err(errno!(ESRCH, "the target thread has exited"));
                }
                record.control(operation, task.owner().is_some(), read_now_ns(), irq_guard)
            },
        )
    }

    /// Closes the event identified by `ticket`.
    ///
    /// Dropping the record releases its local counter or queues it on the owner CPU.
    /// A stale ticket has no effect.
    pub(super) fn close(&self, ticket: Ticket) {
        let mut state = self.state.lock();
        if Self::record_mut(&mut state, ticket).is_ok() {
            state.records[ticket.slot] = None;
            state.update_timer();
        }
    }

    fn on_schedule_out(&self, irq_guard: &DisabledLocalIrqGuard) {
        let mut state = self.state.lock();
        if state.task == TaskState::Exited {
            return;
        }
        if state.records.iter().any(Option::is_some) {
            let now_ns = read_now_ns();
            for record in state.records.iter_mut().flatten() {
                record.on_schedule_out(now_ns, irq_guard);
            }
        }
        state.task = TaskState::OffCpu;
        NEXT_SAMPLE_NS
            .get_on_cpu(irq_guard.current_cpu())
            .store(NO_SAMPLE, Ordering::Release);
    }

    fn on_schedule_in(&self, irq_guard: &DisabledLocalIrqGuard) {
        let mut state = self.state.lock();
        if state.task != TaskState::Exited {
            state.task = TaskState::OnCpu(irq_guard.current_cpu());
            Self::sync(&mut state, irq_guard);
        }
    }

    /// Samples due counters and retries reservations that were busy.
    pub(super) fn on_tick(&self, irq_guard: &DisabledLocalIrqGuard) {
        let mut state = self.state.lock();
        if state.task.owner() == Some(irq_guard.current_cpu()) {
            Self::sync(&mut state, irq_guard);
        }
    }

    fn on_exit(&self, irq_guard: &DisabledLocalIrqGuard) {
        let mut state = self.state.lock();
        state.task = TaskState::Exited;
        NEXT_SAMPLE_NS
            .get_on_cpu(irq_guard.current_cpu())
            .store(NO_SAMPLE, Ordering::Release);
        let now_ns = read_now_ns();
        for record in state.records.iter_mut().flatten() {
            record.on_exit(now_ns, irq_guard);
        }
    }

    fn on_exec(&self) {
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

    /// Runs an operation with the state locked, forwarding hardware work to the owner.
    ///
    /// Check for a local snapshot under the same lock as the read so a concurrent
    /// enable cannot turn it into a remote register access.
    fn with_state<T: Send + 'static, F>(
        self: &Arc<Self>,
        can_run_locally: impl Fn(&State) -> bool,
        operation: F,
    ) -> Result<T>
    where
        F: FnOnce(&mut State, &DisabledLocalIrqGuard) -> Result<T> + Send + 'static,
    {
        let mut operation = move |state: &mut State, irq_guard: &DisabledLocalIrqGuard| {
            let result = operation(state, irq_guard);
            state.update_timer();
            result
        };
        for _ in 0..MAX_OWNER_ATTEMPTS {
            let cpu = {
                let irq_guard = irq::disable_local();
                let mut state = self.state.lock();
                match state.task.owner() {
                    Some(cpu) if cpu != irq_guard.current_cpu() && !can_run_locally(&state) => cpu,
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
            .filter(|record| record.id() == ticket.id)
            .ok_or_else(|| errno!(EBADF, "the PMU event no longer exists"))
    }

    fn sync(state: &mut State, irq_guard: &DisabledLocalIrqGuard) {
        if !state.records.iter().any(Option::is_some) {
            return;
        }
        let now_ns = read_now_ns();
        for record in state.records.iter_mut().flatten() {
            // Busy counters are retried on a later tick. Other faults stay in the record.
            let _ = record.sync_on_cpu(now_ns, irq_guard);
        }
        state.update_timer();
    }
}

const NO_SAMPLE: u64 = u64::MAX;

cpu_local! {
    static NEXT_SAMPLE_NS: AtomicU64 = AtomicU64::new(NO_SAMPLE);
}

/// Checks the current CPU's deadline before looking up a thread or taking its lock.
pub(super) fn sample_due(irq_guard: &DisabledLocalIrqGuard) -> bool {
    let next = NEXT_SAMPLE_NS
        .get_on_cpu(irq_guard.current_cpu())
        .load(Ordering::Acquire);
    next != NO_SAMPLE && read_now_ns() >= next
}

#[derive(Debug)]
struct State {
    task: TaskState,
    records: [Option<Box<Record>>; MAX_THREAD_EVENTS],
}

impl State {
    /// Publishes the earliest sample or allocation retry for the scheduled thread.
    fn update_timer(&self) {
        let Some(cpu) = self.task.owner() else { return };
        let next = self
            .records
            .iter()
            .flatten()
            .filter_map(|record| record.next_sample_ns(cpu))
            .min()
            .unwrap_or(NO_SAMPLE);
        NEXT_SAMPLE_NS
            .get_on_cpu(cpu)
            .store(next, Ordering::Release);
    }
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
