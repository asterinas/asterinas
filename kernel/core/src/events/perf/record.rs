// SPDX-License-Identifier: MPL-2.0

//! Accounts for one thread event across hardware counter allocations.

use ostd::{
    cpu::{CpuId, PinCurrentCpu},
    irq::DisabledLocalIrqGuard,
};

use super::{
    EventSpec, Operation, Snapshot, config::EventConfig, enabled_time::ActiveTime, observation,
    pmu::CounterHandle,
};
use crate::prelude::*;

/// Holds the configuration and accumulated measurements of one thread event.
///
/// A live event owns a hardware counter only during an eligible scheduling interval.
/// After the counter is released, the record retains the accumulated measurements.
#[derive(Debug)]
pub(super) struct Record {
    id: u64,
    config: EventConfig,
    cpu: Option<CpuId>,
    flags: EventFlags,
    fault: Option<Error>,
    base: CountAndTime,
    enabled_time: ActiveTime,
    live: Option<RunningSegment>,
}

impl Record {
    /// Creates a record without allocating a hardware counter.
    pub(super) fn new(spec: EventSpec, id: u64) -> Self {
        let mut flags = EventFlags::empty();
        flags.set(EventFlags::ENABLED, !spec.is_initially_disabled);
        flags.set(EventFlags::ENABLE_ON_EXEC, spec.should_enable_on_exec);

        Self {
            id,
            config: spec.config,
            cpu: spec.cpu,
            flags,
            fault: None,
            base: CountAndTime::default(),
            enabled_time: ActiveTime::default(),
            live: None,
        }
    }

    pub(super) fn id(&self) -> u64 {
        self.id
    }

    /// Returns whether a snapshot needs a read on the counter's CPU.
    pub(super) fn has_live_counter(&self) -> bool {
        self.live.is_some()
    }

    /// Returns this event's next timer deadline on the scheduled CPU.
    ///
    /// An eligible event waiting for a free counter retries at the next tick.
    pub(super) fn next_sample_ns(&self, cpu: CpuId) -> Option<u64> {
        self.eligible(cpu).then(|| {
            self.live
                .as_ref()
                .map_or(0, |segment| segment.observation.next_sample_ns())
        })
    }

    fn eligible(&self, cpu: CpuId) -> bool {
        self.flags.contains(EventFlags::ENABLED)
            && self.fault.is_none()
            && self.cpu.is_none_or(|target| target == cpu)
    }

    /// Enables an open event if it was waiting for a successful exec.
    ///
    /// Consumes the enable-on-exec request so later execs do not repeat it.
    pub(super) fn on_exec(&mut self) {
        if self.flags.contains(EventFlags::ENABLE_ON_EXEC) {
            self.flags.remove(EventFlags::ENABLE_ON_EXEC);
            self.flags.insert(EventFlags::ENABLED);
        }
    }

    /// Settles the outgoing interval and releases its counter.
    ///
    /// The event's enabled state is preserved for the next scheduling interval.
    pub(super) fn on_schedule_out(&mut self, now_ns: u64, irq_guard: &DisabledLocalIrqGuard) {
        self.update_enabled(now_ns, false);
        self.stop(now_ns, irq_guard);
    }

    /// Disables the event and settles any live interval at thread exit.
    pub(super) fn on_exit(&mut self, now_ns: u64, irq_guard: &DisabledLocalIrqGuard) {
        self.disable(now_ns);
        self.stop(now_ns, irq_guard);
    }

    /// Accounts for the current interval and returns the event's measurements.
    ///
    /// `task_active` indicates that the target is scheduled.
    /// If the event has a live counter, call on the owner CPU to sample it.
    /// Returns an error if the count or timing values could not be computed reliably.
    pub(super) fn read(
        &mut self,
        now_ns: u64,
        task_active: bool,
        irq_guard: &DisabledLocalIrqGuard,
    ) -> Result<Snapshot> {
        self.update_enabled(now_ns, task_active);
        self.sample(now_ns, irq_guard);
        self.snapshot()
    }

    /// Enables, disables, or resets the event.
    ///
    /// A running target may acquire or release a counter during the operation.
    /// Resetting clears the count and preserves timing values.
    /// Returns any recorded fault or an error from updating the event.
    pub(super) fn control(
        &mut self,
        operation: Operation,
        task_active: bool,
        now_ns: u64,
        irq_guard: &DisabledLocalIrqGuard,
    ) -> Result<()> {
        match operation {
            Operation::Disable => self.on_exit(now_ns, irq_guard),
            Operation::Enable => {
                self.check_fault()?;
                let was_enabled = self.flags.contains(EventFlags::ENABLED);
                self.flags.insert(EventFlags::ENABLED);
                if task_active && let Err(error) = self.sync_on_cpu(now_ns, irq_guard) {
                    if !was_enabled {
                        self.disable(now_ns);
                    }
                    return Err(error);
                }
            }
            Operation::Reset => self.reset(now_ns, irq_guard)?,
        }
        self.check_fault()
    }

    /// Updates the event for a target running on the current CPU.
    ///
    /// An enabled event starts or samples a counter on a CPU matching its filter.
    /// Otherwise, it releases the counter.
    /// A busy counter can be retried on a later tick. Other errors prevent a restart.
    pub(super) fn sync_on_cpu(
        &mut self,
        now_ns: u64,
        irq_guard: &DisabledLocalIrqGuard,
    ) -> Result<()> {
        self.update_enabled(now_ns, true);
        if !self.eligible(irq_guard.current_cpu()) {
            self.stop(now_ns, irq_guard);
        } else if let Some(segment) = &self.live {
            if now_ns >= segment.observation.next_sample_ns() {
                self.sample(now_ns, irq_guard);
            }
        } else if let Err(error) = self.start(now_ns, irq_guard) {
            if error.error() != Errno::EBUSY {
                self.fault = Some(error);
            }
            return Err(error);
        }
        self.check_fault()
    }

    /// Settles the live interval and releases its hardware counter.
    ///
    /// Call on the owner CPU if the counter exists.
    /// Any error is stored on the record and reported by later reads.
    fn stop(&mut self, now_ns: u64, irq_guard: &DisabledLocalIrqGuard) {
        let Some(RunningSegment {
            handle,
            mut observation,
        }) = self.live.take()
        else {
            return;
        };
        let interval = observation.check_interval(now_ns);
        let settled = interval.and(handle.stop(irq_guard)).and_then(|raw| {
            observation.accumulate(raw, now_ns)?;
            observation.add_to(self.base)
        });
        match settled {
            Ok(base) => self.base = base,
            Err(err) => {
                self.fault.get_or_insert(err);
            }
        }
    }

    fn disable(&mut self, now_ns: u64) {
        self.update_enabled(now_ns, false);
        self.flags.remove(EventFlags::ENABLED);
    }

    fn update_enabled(&mut self, now_ns: u64, task_active: bool) {
        // A CPU filter can stop counting while the event remains enabled.
        let active = task_active && self.flags.contains(EventFlags::ENABLED);
        if self.enabled_time.update(now_ns, active).is_none() {
            self.fault.get_or_insert(errno!(EOVERFLOW));
        }
    }

    fn reset(&mut self, now_ns: u64, irq_guard: &DisabledLocalIrqGuard) -> Result<()> {
        self.check_fault()?;
        self.sample(now_ns, irq_guard);
        self.check_fault()?;
        // RESET affects the count, not the enabled or running times.
        self.base.count = 0;
        if let Some(segment) = self.live.as_mut() {
            segment.observation.count_at_reset = segment.observation.total;
        }
        Ok(())
    }

    /// Starts a new interval with the counter's pre-enable value as its baseline.
    fn start(&mut self, now_ns: u64, irq_guard: &DisabledLocalIrqGuard) -> Result<()> {
        let handle = CounterHandle::configure(self.config, irq_guard)?;
        let width_bits = handle.width_bits();
        if !observation::supports_width(width_bits) {
            return Err(errno!(EOVERFLOW));
        }
        let initial_raw = handle.start(irq_guard)?;
        self.live = Some(RunningSegment {
            handle,
            observation: Interval {
                width_bits,
                since_ns: now_ns,
                last_observed_ns: now_ns,
                last_raw: initial_raw,
                total: 0,
                count_at_reset: 0,
            },
        });
        Ok(())
    }

    fn sample(&mut self, now_ns: u64, irq_guard: &DisabledLocalIrqGuard) {
        let Some(segment) = self.live.as_mut() else {
            return;
        };
        if let Err(err) = segment
            .observation
            .check_interval(now_ns)
            .and_then(|()| segment.handle.read(irq_guard))
            .and_then(|raw| segment.observation.accumulate(raw, now_ns))
        {
            self.fault.get_or_insert(err);
            self.stop(now_ns, irq_guard);
        }
    }

    fn snapshot(&self) -> Result<Snapshot> {
        self.check_fault()?;
        let values = match self.live.as_ref() {
            Some(segment) => segment.observation.add_to(self.base)?,
            None => self.base,
        };

        Ok(Snapshot {
            count: values.count,
            enabled_ns: self.enabled_time.total(),
            running_ns: values.running_ns,
        })
    }

    fn check_fault(&self) -> Result<()> {
        self.fault.map_or(Ok(()), Err)
    }
}

bitflags! {
    /// Logical event state, tracked separately from hardware counter ownership.
    #[derive(Debug)]
    struct EventFlags: u8 {
        const ENABLED = 1 << 0;
        const ENABLE_ON_EXEC = 1 << 1;
    }
}

/// Event count and hardware running time measured at the same accounting point.
///
/// Schedule-out commits these values together after both have been computed.
/// Resetting the event count preserves its running time.
#[derive(Clone, Copy, Debug, Default)]
struct CountAndTime {
    count: u64,
    running_ns: u64,
}

/// Holds the counter and observations for the event's current running interval.
#[derive(Debug)]
struct RunningSegment {
    handle: CounterHandle,
    observation: Interval,
}

/// Measurements from a single uninterrupted counter allocation.
#[derive(Debug)]
struct Interval {
    width_bits: u8,
    since_ns: u64,
    last_observed_ns: u64,
    last_raw: u64,
    total: u64,
    count_at_reset: u64,
}

impl Interval {
    fn next_sample_ns(&self) -> u64 {
        observation::next_sample_ns(self.width_bits, self.last_observed_ns)
    }

    fn check_interval(&self, now_ns: u64) -> Result<()> {
        if observation::interval_is_safe(self.width_bits, self.last_observed_ns, now_ns) {
            Ok(())
        } else {
            Err(errno!(EOVERFLOW))
        }
    }

    fn accumulate(&mut self, raw: u64, now_ns: u64) -> Result<()> {
        self.total = observation::accumulate(self.total, self.last_raw, raw, self.width_bits)
            .ok_or_else(|| errno!(EOVERFLOW))?;
        self.last_raw = raw;
        self.last_observed_ns = now_ns;
        Ok(())
    }

    fn add_to(&self, base: CountAndTime) -> Result<CountAndTime> {
        let count = self
            .total
            .checked_sub(self.count_at_reset)
            .and_then(|delta| base.count.checked_add(delta))
            .ok_or_else(|| errno!(EOVERFLOW))?;
        let running_ns = self
            .last_observed_ns
            .checked_sub(self.since_ns)
            .and_then(|delta| base.running_ns.checked_add(delta))
            .ok_or_else(|| errno!(EOVERFLOW))?;
        Ok(CountAndTime { count, running_ns })
    }
}
