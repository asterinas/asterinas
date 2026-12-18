// SPDX-License-Identifier: MPL-2.0

//! Access policy for thread performance events.
//!
//! The counting scope and access to the target process have separate checks.

use core::sync::atomic::{AtomicI32, Ordering};

use super::config::EventConfig;
use crate::{
    prelude::*,
    process::{
        Process, UserNamespace,
        credentials::capabilities::CapSet,
        posix_thread::{AsPosixThread, PosixThread},
    },
    security::lsm::hooks as lsm_hooks,
};

const USER_ONLY: i32 = 2;
const PRIVILEGED_ONLY: i32 = 3;

// This setting applies when opening an event. Using an open event in another
// process still requires system-wide perf privileges.
static PERF_EVENT_PARANOID: AtomicI32 = AtomicI32::new(PRIVILEGED_ONLY);

/// Returns the current value of `kernel.perf_event_paranoid`.
pub(crate) fn paranoid() -> i32 {
    PERF_EVENT_PARANOID.load(Ordering::Relaxed)
}

/// Sets `kernel.perf_event_paranoid` for subsequent open requests.
///
/// The calling thread needs `CAP_SYS_ADMIN` in the initial user namespace.
pub(crate) fn set_paranoid(level: i32) -> Result<()> {
    let caller = current_thread!();
    let caller = caller
        .as_posix_thread()
        .ok_or_else(|| errno!(EPERM, "a userspace administrator is required"))?;
    lsm_hooks::on_capable(lsm_hooks::CapableContext::new(
        UserNamespace::get_init_singleton().as_ref(),
        caller,
        CapSet::SYS_ADMIN,
    ))?;

    PERF_EVENT_PARANOID.store(level, Ordering::Relaxed);
    Ok(())
}

/// Checks whether `perf_event_paranoid` permits the requested counting scope.
///
/// A level of 3 or higher requires `CAP_PERFMON` or `CAP_SYS_ADMIN`
/// in the initial user namespace for any event.
/// Level 2 requires either capability for events that include kernel execution.
///
/// The caller checks access to the target separately with [`check_target_access`].
pub(crate) fn check_open(config: &EventConfig, caller: &PosixThread) -> Result<()> {
    let level = paranoid();
    let requires_privilege =
        level >= PRIVILEGED_ONLY || (level >= USER_ONLY && config.is_kernel_counted());
    if !requires_privilege || has_system_perf_access(caller) {
        return Ok(());
    }

    if level >= PRIVILEGED_ONLY {
        return Err(errno!(EPERM, "CAP_PERFMON or CAP_SYS_ADMIN is required"));
    }
    Err(errno!(
        EACCES,
        "kernel-mode counting requires CAP_PERFMON or CAP_SYS_ADMIN"
    ))
}

/// Checks whether the caller can monitor a thread in the target process.
///
/// Across processes, opening, reading, and controlling events require
/// `CAP_PERFMON` or `CAP_SYS_ADMIN` in the initial user namespace.
/// This includes inherited or transferred event files.
pub(crate) fn check_target_access(caller: &PosixThread, target: &Weak<Process>) -> Result<()> {
    if Weak::ptr_eq(caller.weak_process(), target) || has_system_perf_access(caller) {
        return Ok(());
    }
    Err(errno!(
        EACCES,
        "cross-process perf access requires CAP_PERFMON or CAP_SYS_ADMIN"
    ))
}

fn has_system_perf_access(caller: &PosixThread) -> bool {
    // The PMU counts hardware activity across protection domains.
    let init_user_ns = UserNamespace::get_init_singleton();
    let is_capable_fn = |cap| {
        lsm_hooks::on_capable(lsm_hooks::CapableContext::new(
            init_user_ns.as_ref(),
            caller,
            cap,
        ))
        .is_ok()
    };
    is_capable_fn(CapSet::PERFMON) || is_capable_fn(CapSet::SYS_ADMIN)
}
