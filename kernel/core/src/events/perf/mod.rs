// SPDX-License-Identifier: MPL-2.0

//! Counts hardware performance events for individual threads.
//!
//! A thread's [`PerfContext`] keeps accumulated counts across scheduling intervals.
//! An enabled event uses an OSTD counter while the target runs on an eligible CPU.

mod activity;
mod context;
mod enabled_time;
mod file;
mod observation;
pub(crate) mod policy;
mod record;
mod remote;

use ostd::{
    irq,
    pmu::{self, PmuError},
};

use self::context::{Operation, Snapshot};
pub(crate) use self::{
    context::{EventSpec, PerfContext},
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

/// Converts an OSTD PMU error into its kernel error equivalent.
pub(crate) fn to_error(error: PmuError) -> Error {
    match error {
        PmuError::Unsupported => errno!(EOPNOTSUPP, "no supported hardware PMU"),
        PmuError::UnsupportedEvent => errno!(EOPNOTSUPP, "PMU event is unavailable"),
        PmuError::NoCounter => errno!(EBUSY, "PMU counter resource is occupied"),
        PmuError::WrongCpu | PmuError::InvalidHandle | PmuError::HardwareFault => {
            errno!(EIO, "PMU register or ownership operation failed")
        }
    }
}

fn sync_current() {
    let irq_guard = irq::disable_local();
    pmu::reclaim_retired(&irq_guard);
    remote::service_requests(&irq_guard);
    if activity::has_events()
        && let Some(thread) = Thread::current()
    {
        thread.perf().on_tick(&irq_guard);
    }
}
