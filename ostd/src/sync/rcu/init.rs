// SPDX-License-Identifier: MPL-2.0

//! Initialization of the RCU mechanism.

use super::RCU_MONITOR;
use crate::{
    bootstrap::{BootstrapStep, Condition},
    cpu::{CPU_COUNT_READY, CPU_FEATURES_ENABLED, local::CPU_LOCAL_READY},
    mm::heap::HEAP_READY,
    sync::rcu::monitor::RcuMonitor,
};

/// The RCU monitor is ready, so RCU-protected objects can be dropped after a grace period.
pub(crate) const RCU_READY: Condition = Condition::global("sync::rcu::RCU_READY");

/// A step that initializes the RCU monitor.
pub(crate) struct InitRcu;

// SAFETY: `run_once` creates a set of CPUs, which is allocated on the heap if there are many CPUs.
// It sets `RCU_MONITOR`, which is never cleared.
unsafe impl BootstrapStep for InitRcu {
    type Output = ();

    const NAME: &'static str = "sync::rcu::InitRcu";
    const REQUIRED_CONDS: &'static [Condition] = &[
        CPU_FEATURES_ENABLED,
        CPU_LOCAL_READY,
        CPU_COUNT_READY,
        HEAP_READY,
    ];
    const WILL_ADD_CONDS: &'static [Condition] = &[RCU_READY];

    unsafe fn run_once(self) {
        RCU_MONITOR.call_once(RcuMonitor::new);
    }
}
