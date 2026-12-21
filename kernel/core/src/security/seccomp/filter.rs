// SPDX-License-Identifier: MPL-2.0

#[cfg(ktest)]
mod cache_test;

use core::sync::atomic::{AtomicU32, Ordering};

use super::{
    abi::{
        MODE_FILTER, MODE_STRICT, RET_ACTION_FULL, RET_ALLOW, RET_DATA, RET_ERRNO, RET_KILL_THREAD,
        RET_LOG, RET_TRACE, RET_TRAP, RET_USER_NOTIF, SeccompData, SockFilter,
    },
    cbpf::{AllowCache, VerifiedProgram},
    listener::{Listener, UserNotification},
};
use crate::prelude::*;

// Linux's seccomp_attach_filter() charges four extra instructions per old filter:
// <https://github.com/torvalds/linux/blob/v6.18/kernel/seccomp.c>.
const MAX_INSNS_PER_PATH: usize = 32768;
const PREVIOUS_FILTER_PENALTY: usize = 4;
const MAX_ERRNO: u32 = 4095;
// Linux uses this internal mode after a fatal seccomp decision.
const MODE_DEAD: u32 = MODE_FILTER + 1;

/// The effective seccomp policy of one thread.
#[derive(Clone, Default)]
pub(crate) struct SeccompState {
    policy: Policy,
}

/// The policy and its lock-free mode checks on syscall and user entry.
pub(crate) struct ThreadSeccompState {
    entry_mode: AtomicU32,
    policy: Mutex<AttachedPolicy>,
}

impl ThreadSeccompState {
    pub(crate) fn new(state: SeccompState) -> Self {
        Self {
            entry_mode: AtomicU32::new(state.entry_mode()),
            policy: Mutex::new(AttachedPolicy::new(state)),
        }
    }

    /// A disabled read is the syscall's policy snapshot. If TSYNC publishes a
    /// filter concurrently, this call may precede it just like a locked snapshot.
    /// Once enabled, always take the lock to see the current chain head.
    pub(crate) fn is_enabled(&self) -> bool {
        self.entry_mode.load(Ordering::Acquire) != 0
    }

    #[cfg(target_arch = "x86_64")]
    pub(crate) fn is_strict(&self) -> bool {
        self.entry_mode.load(Ordering::Acquire) == MODE_STRICT
    }

    pub(crate) fn snapshot(&self) -> SeccompState {
        self.policy.lock().state.clone()
    }

    pub(crate) fn status(&self) -> (u32, usize) {
        let policy = self.policy.lock();
        (policy.state.mode(), policy.state.filter_count())
    }

    pub(crate) fn replace(&self, state: SeccompState) {
        // Attach before detaching so a retained listener never loses its last user.
        let next = AttachedPolicy::new(state);
        let previous = {
            let mut policy = self.policy.lock();
            let previous = core::mem::replace(&mut *policy, next);
            // Publish under the same lock so competing updates cannot reorder.
            self.entry_mode
                .store(policy.state.entry_mode(), Ordering::Release);
            previous
        };
        drop(previous);
    }

    pub(crate) fn mark_dead(&self) {
        let mut policy = self.policy.lock();
        policy.state.mark_dead();
        self.entry_mode
            .store(policy.state.entry_mode(), Ordering::Release);
    }
}

/// A thread attachment counts as a listener user, unlike an evaluation snapshot.
struct AttachedPolicy {
    state: SeccompState,
}

impl AttachedPolicy {
    fn new(state: SeccompState) -> Self {
        if let Some(listener) = state.latest_listener() {
            listener.attach_thread();
        }
        Self { state }
    }
}

impl Drop for AttachedPolicy {
    fn drop(&mut self) {
        if let Some(listener) = self.state.latest_listener() {
            listener.detach_thread();
        }
    }
}

#[derive(Clone, Default)]
enum Policy {
    #[default]
    Disabled,
    Strict,
    Filter(Arc<FilterNode>),
    Dead(Option<Arc<FilterNode>>),
    Exited {
        mode: u32,
        filter_count: usize,
    },
}

/// A verified program paired with its own proof before taking process locks.
pub(super) struct PreparedFilter {
    program: VerifiedProgram,
    allow_cache: AllowCache,
}

impl PreparedFilter {
    pub(super) fn new(raw: Vec<SockFilter>) -> Result<Self> {
        let program = VerifiedProgram::new(raw)?;
        let allow_cache = AllowCache::new(&program);
        Ok(Self {
            program,
            allow_cache,
        })
    }
}

struct FilterNode {
    program: VerifiedProgram,
    // Covers the entire immutable chain reachable from this node.
    allow_cache: AllowCache,
    previous: Option<Arc<FilterNode>>,
    path_insns: usize,
    logging: FilterLogging,
    listener: Option<Arc<Listener>>,
    latest_listener: Option<Arc<Listener>>,
}

/// Whether the filter requests logging of its non-ALLOW decisions.
#[derive(Clone, Copy, Default, PartialEq)]
pub(super) enum FilterLogging {
    #[default]
    Default,
    Requested,
}

/// A syscall disposition and the optional action selected for logging.
pub(crate) struct SeccompEvaluation {
    decision: SeccompDecision,
    pub(super) logged_action: Option<u32>,
}

impl SeccompEvaluation {
    const ALLOW: Self = Self {
        decision: SeccompDecision::Allow,
        logged_action: None,
    };

    pub(crate) fn decision(&self) -> &SeccompDecision {
        &self.decision
    }

    /// Emits the selected seccomp audit record, if any.
    pub(crate) fn log(&self, ctx: &Context, data: &SeccompData) {
        if let Some(action) = self.logged_action {
            ostd::audit!(
                "pid={} tid={} syscall={} arch={:#x} ip={:#x} action={:#x}",
                ctx.process.pid(),
                ctx.posix_thread.tid(),
                data.syscall_number(),
                data.arch(),
                data.instruction_pointer(),
                action,
            );
        }
    }
}

/// A syscall disposition after merging every installed filter.
pub(crate) enum SeccompDecision {
    Allow,
    Errno(u32),
    Trap(u32),
    Trace(u32),
    UserNotification(UserNotification),
    KillThread,
    KillProcess,
    StrictViolation,
}

impl SeccompState {
    // Exited threads retain their last mode for procfs, but must never bypass
    // the termination check in evaluate(), even if that mode was disabled.
    fn entry_mode(&self) -> u32 {
        if self.is_terminated() {
            MODE_DEAD
        } else {
            self.mode()
        }
    }

    pub(crate) fn mode(&self) -> u32 {
        match self.policy {
            Policy::Disabled => 0,
            Policy::Strict => MODE_STRICT,
            Policy::Filter(_) => MODE_FILTER,
            Policy::Dead(_) => MODE_DEAD,
            Policy::Exited { mode, .. } => mode,
        }
    }

    /// Returns the filter count, retaining the last count after thread exit.
    pub(super) fn filter_count(&self) -> usize {
        if let Policy::Exited { filter_count, .. } = self.policy {
            return filter_count;
        }
        let mut count = 0;
        let mut node = self.head();
        while let Some(filter) = node {
            count += 1;
            node = filter.previous.as_ref();
        }
        count
    }

    /// Returns the status retained after thread exit without keeping its filters alive.
    pub(crate) fn exited(&self) -> Self {
        Self {
            policy: Policy::Exited {
                mode: self.mode(),
                filter_count: self.filter_count(),
            },
        }
    }

    /// Prevents further syscalls after a fatal seccomp decision.
    pub(crate) fn mark_dead(&mut self) {
        self.policy = match &self.policy {
            Policy::Strict => Policy::Dead(None),
            Policy::Filter(head) => Policy::Dead(Some(head.clone())),
            _ => return,
        };
    }

    fn is_terminated(&self) -> bool {
        matches!(self.policy, Policy::Dead(_) | Policy::Exited { .. })
    }

    pub(crate) fn is_strict(&self) -> bool {
        matches!(self.policy, Policy::Strict)
    }

    pub(super) fn to_strict(&self) -> Result<Self> {
        if self.is_terminated() {
            return_errno_with_message!(Errno::EINVAL, "cannot change a terminated seccomp policy");
        }
        if !matches!(self.policy, Policy::Disabled | Policy::Strict) {
            return_errno_with_message!(
                Errno::EINVAL,
                "cannot change seccomp filter mode to strict"
            );
        }
        Ok(Self {
            policy: Policy::Strict,
        })
    }

    fn head(&self) -> Option<&Arc<FilterNode>> {
        match &self.policy {
            Policy::Filter(head) => Some(head),
            Policy::Dead(head) => head.as_ref(),
            _ => None,
        }
    }

    /// Checks whether this policy can receive a TSYNC update from `source`.
    ///
    /// A disabled target can receive the update. A filtered target must share
    /// a chain suffix with `source` starting at the target's current head.
    /// Strict and terminated policies are ineligible.
    pub(super) fn can_sync_from(&self, source: &Self) -> bool {
        if self.is_strict() || source.is_strict() || self.is_terminated() || source.is_terminated()
        {
            return false;
        }
        let Some(head) = self.head() else {
            return true;
        };
        let mut node = source.head();
        while let Some(filter) = node {
            if Arc::ptr_eq(head, filter) {
                return true;
            }
            node = filter.previous.as_ref();
        }
        false
    }

    fn latest_listener(&self) -> Option<&Arc<Listener>> {
        self.head()?.latest_listener.as_ref()
    }

    #[cfg(ktest)]
    pub(super) fn append(&self, filter: PreparedFilter, logging: FilterLogging) -> Result<Self> {
        self.append_with_listener(filter, logging, None)
    }

    pub(super) fn append_with_listener(
        &self,
        filter: PreparedFilter,
        logging: FilterLogging,
        listener: Option<Arc<Listener>>,
    ) -> Result<Self> {
        if self.is_terminated() {
            return_errno_with_message!(Errno::EINVAL, "cannot change a terminated seccomp policy");
        }
        if self.is_strict() {
            return_errno_with_message!(
                Errno::EINVAL,
                "cannot change strict seccomp mode to filter"
            );
        }
        // A previous listener must close permanently before this chain can
        // acquire a new one. Only the most recent listener can still be open.
        let previous_listener = self.latest_listener();
        if listener.is_some() && previous_listener.is_some_and(|listener| listener.is_open()) {
            return_errno_with_message!(Errno::EBUSY, "a seccomp listener is already attached");
        }
        let PreparedFilter {
            program,
            mut allow_cache,
        } = filter;
        let path_insns = program.len()
            + self
                .head()
                .map_or(0, |head| head.path_insns + PREVIOUS_FILTER_PENALTY);
        if path_insns > MAX_INSNS_PER_PATH {
            return_errno_with_message!(Errno::ENOMEM, "seccomp filter chain is too long");
        }

        // Combine with the current head under the task-set lock. Inherited
        // heads and in-flight snapshots keep their original bits.
        if let Some(previous) = self.head() {
            allow_cache.intersect(&previous.allow_cache);
        }
        let latest_listener = listener.as_ref().or(previous_listener).cloned();
        let head = Arc::try_new(FilterNode {
            program,
            allow_cache,
            previous: self.head().cloned(),
            path_insns,
            logging,
            listener,
            latest_listener,
        })
        .map_err(|_| Error::with_message(Errno::ENOMEM, "cannot allocate seccomp filter"))?;

        Ok(Self {
            policy: Policy::Filter(head),
        })
    }

    pub(crate) fn evaluate(&self, data: &SeccompData) -> SeccompEvaluation {
        match &self.policy {
            Policy::Dead(_) | Policy::Exited { .. } => SeccompEvaluation {
                decision: SeccompDecision::KillProcess,
                logged_action: None,
            },
            Policy::Strict if !crate::syscall::strict_seccomp_allows(data.syscall_number()) => {
                SeccompEvaluation {
                    decision: SeccompDecision::StrictViolation,
                    logged_action: Some(RET_KILL_THREAD),
                }
            }
            Policy::Disabled | Policy::Strict => SeccompEvaluation::ALLOW,
            Policy::Filter(head) if head.allow_cache.allows(data) => SeccompEvaluation::ALLOW,
            Policy::Filter(head) => head.evaluate_chain(data),
        }
    }
}

impl FilterNode {
    fn evaluate_chain(&self, data: &SeccompData) -> SeccompEvaluation {
        let mut winner = (RET_ALLOW, None);
        let mut node = Some(self);
        while let Some(filter) = node {
            let current = filter.program.run(data);
            // Linux compares signed actions so KILL_PROCESS precedes KILL_THREAD.
            // Strict inequality retains the newest filter's data on a tie.
            if ((current & RET_ACTION_FULL) as i32) < ((winner.0 & RET_ACTION_FULL) as i32) {
                winner = (current, Some(filter));
            }
            node = filter.previous.as_deref();
        }

        let (result, winning_filter) = winner;
        let action = result & RET_ACTION_FULL;
        // Match Linux's default actions_logged policy. This uses the kernel
        // logger, not the Linux audit transport; no task audit rules apply.
        let requested_log = winning_filter
            .is_some_and(|filter| filter.logging == FilterLogging::Requested)
            .then_some(action);
        let (decision, logged_action) = match action {
            RET_ALLOW => return SeccompEvaluation::ALLOW,
            RET_LOG => (SeccompDecision::Allow, Some(action)),
            RET_ERRNO => (
                SeccompDecision::Errno((result & RET_DATA).min(MAX_ERRNO)),
                requested_log,
            ),
            RET_TRAP => (SeccompDecision::Trap(result & RET_DATA), requested_log),
            RET_TRACE => (SeccompDecision::Trace(result & RET_DATA), requested_log),
            RET_USER_NOTIF => (
                SeccompDecision::UserNotification(UserNotification(
                    winning_filter.and_then(|filter| filter.listener.clone()),
                )),
                requested_log,
            ),
            RET_KILL_THREAD => (SeccompDecision::KillThread, Some(action)),
            // Unknown actions kill the process and retain the original action in the log.
            _ => (SeccompDecision::KillProcess, Some(action)),
        };
        SeccompEvaluation {
            decision,
            logged_action,
        }
    }
}

impl Drop for FilterNode {
    fn drop(&mut self) {
        // A valid chain can contain thousands of one-instruction programs.
        // Release its unique tail iteratively instead of recursing on the kernel stack.
        let mut previous = self.previous.take();
        while let Some(node) = previous {
            match Arc::into_inner(node) {
                Some(mut node) => previous = node.previous.take(),
                None => break,
            }
        }
    }
}
