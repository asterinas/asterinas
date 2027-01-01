// SPDX-License-Identifier: MPL-2.0

//! Counts hardware performance events for individual threads.
//!
//! A thread's [`context::PerfContext`] keeps accumulated counts across scheduling intervals.
//! An enabled event holds a hardware counter while the target runs on an eligible CPU.

pub(crate) mod config;
mod context;
mod enabled_time;
mod file;
mod observation;
pub(crate) mod pmu;
pub(crate) mod policy;
mod record;
mod remote;

use ostd::irq;

use self::context::{Operation, Snapshot};
pub(crate) use self::{
    context::{EventSpec, ThreadPerf},
    file::{PerfEventFile, ReadFormat},
};
use crate::{prelude::*, thread::Thread};

/// Initializes performance counting on the current CPU.
///
/// Call once on each CPU during kernel initialization.
/// This probes the local PMU and registers a timer callback to reclaim retired counters,
/// service remote requests, and sample events belonging to the current thread.
pub(crate) fn init_on_cpu() {
    if let Err(error) = pmu::init_on_cpu() {
        debug!("CPU-local PMU initialization skipped: {error:?}");
    }
    remote::init_on_cpu();
    ostd::timer::register_callback_on_cpu(sync_current);
}

fn sync_current() {
    let irq_guard = irq::disable_local();
    pmu::reclaim_retired(&irq_guard);
    remote::service_requests(&irq_guard);
    if context::sample_due(&irq_guard)
        && let Some(thread) = Thread::current()
        && let Some(context) = thread.perf().get()
    {
        context.on_tick(&irq_guard);
    }
}
