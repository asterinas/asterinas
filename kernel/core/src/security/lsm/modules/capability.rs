// SPDX-License-Identifier: MPL-2.0

use core::sync::atomic::{self, Ordering};

use super::super::{
    LsmFlags, LsmModule,
    hooks::{AlienAccessContext, CapableContext, LsmAlienAccessHook, LsmCapabilityHook},
};
use crate::{
    prelude::*,
    process::{
        Dumpable, UserNamespace,
        credentials::capabilities::CapSet,
        posix_thread::{
            PosixThread,
            alien_access::{AlienAccessKind, CredsSource},
        },
    },
};

pub(super) static CAPABILITY_LSM: CapabilityLsm = CapabilityLsm;

/// Capability-based authorization checks for built-in kernel operations.
pub(super) struct CapabilityLsm;

impl LsmModule for CapabilityLsm {
    fn name(&self) -> &'static str {
        "capability"
    }

    fn flags(&self) -> LsmFlags {
        LsmFlags::empty()
    }
}

impl LsmCapabilityHook for CapabilityLsm {
    fn on_capable(&self, context: &CapableContext) -> Result<()> {
        // Since creating new user namespaces is not supported at the moment,
        // there is effectively only one user namespace in the entire system.
        // Therefore, the thread has a single set of capabilities used for permission checks.
        // FIXME: Once support for creating new user namespaces is added,
        // we should verify the thread's capabilities within the relevant user namespace.
        if context
            .posix_thread()
            .credentials()
            .effective_capset()
            .contains(context.required_cap())
        {
            return Ok(());
        }

        Err(errno!(
            EPERM,
            "the thread does not have the required capability"
        ))
    }
}

impl LsmAlienAccessHook for CapabilityLsm {
    fn on_alien_access(&self, context: &AlienAccessContext) -> Result<()> {
        let accessor_cred = context.accessor().credentials();
        let (caller_uid, caller_gid, caller_caps) = match context.mode().creds() {
            CredsSource::FsCreds => (
                accessor_cred.fsuid(),
                accessor_cred.fsgid(),
                accessor_cred.effective_capset(),
            ),
            CredsSource::RealCreds => (
                accessor_cred.ruid(),
                accessor_cred.rgid(),
                accessor_cred.permitted_capset(),
            ),
        };

        let target_process = context.target().process();
        let target_cred = context.target().credentials();
        let target_user_ns = target_process.user_ns().lock().clone();
        let target_permitted = target_cred.permitted_capset();

        let is_allowed = match context.mode().kind() {
            // Self-requested tracing (`PTRACE_TRACEME`) authorizes the parent via
            // same-user-namespace capability containment without requiring
            // matching UIDs/GIDs or user dumpability (see `ptrace(2)` and
            // `capabilities(7)`).
            AlienAccessKind::TraceMe => has_capability_containment(
                context.accessor(),
                caller_caps,
                target_permitted,
                &target_user_ns,
            ),
            AlienAccessKind::Read | AlienAccessKind::Attach => {
                // Check UID/GID ownership, dumpability, and same-user-namespace
                // capability containment per Linux ptrace access rules (see
                // `ptrace(2)`, `prctl(2)`, and `capabilities(7)`).
                let caller_is_same = caller_uid == target_cred.euid()
                    && caller_uid == target_cred.suid()
                    && caller_uid == target_cred.ruid()
                    && caller_gid == target_cred.egid()
                    && caller_gid == target_cred.sgid()
                    && caller_gid == target_cred.rgid();

                // Pairs with the release fences in `Process::clear_dumpable_for_cred_change()`
                // and `execve`'s `apply_exec_cred` so that observing updated target
                // credentials cannot be paired with a stale dumpable state.
                atomic::fence(Ordering::Acquire);

                // Per Linux `ptrace(2)` behavior for exiting processes, a target that
                // has already dropped its address space on exit (`None`) skips only the
                // dumpability requirement while UID/GID and capability containment still
                // apply, without reacquiring the VMAR lock.
                let is_dumpable = target_process
                    .dumpable()
                    .is_none_or(|dumpable| dumpable == Dumpable::User);

                caller_is_same
                    && is_dumpable
                    && has_capability_containment(
                        context.accessor(),
                        caller_caps,
                        target_permitted,
                        &target_user_ns,
                    )
            }
        };

        if is_allowed {
            return Ok(());
        }

        if self
            .on_capable(&CapableContext::new(
                target_user_ns.as_ref(),
                context.accessor(),
                CapSet::SYS_PTRACE,
            ))
            .is_ok()
        {
            return Ok(());
        }

        Err(errno!(
            EPERM,
            "the calling process does not have the required permissions"
        ))
    }
}

/// Returns whether `accessor` shares `target_user_ns` and its `caller_caps`
/// cover `target_permitted`.
fn has_capability_containment(
    accessor: &PosixThread,
    caller_caps: CapSet,
    target_permitted: CapSet,
    target_user_ns: &Arc<UserNamespace>,
) -> bool {
    caller_caps.contains(target_permitted)
        && Arc::ptr_eq(&accessor.process().user_ns().lock(), target_user_ns)
}
