// SPDX-License-Identifier: MPL-2.0

use alloc::collections::btree_map::Values;

use super::{BOOTSTRAP_PGID, BOOTSTRAP_SID, Pgid, Pid, Process, Session};
use crate::{
    prelude::*,
    process::{pid_table::PidTable, signal::signals::Signal},
};

/// A process group.
///
/// A process group represents a set of processes,
/// which has a unique identifier PGID (i.e., [`Pgid`]).
pub(crate) struct ProcessGroup {
    pgid: Pgid,
    session: Arc<Session>,
    inner: Mutex<Inner>,
}

struct Inner {
    processes: BTreeMap<Pid, Weak<Process>>,
}

impl ProcessGroup {
    /// Creates a new process group with one process.
    ///
    /// The PGID is the same as the process ID, which means that the process will become the leader
    /// process of the new process group.
    ///
    /// The caller needs to ensure that the process does not belong to other process group.
    pub(super) fn new(process: &Arc<Process>, session: Arc<Session>) -> Arc<Self> {
        Self::new_with(process.pid(), process, session)
    }

    /// Creates the bootstrap process group for the init process.
    ///
    /// The caller needs to ensure that the process is the init process,
    /// the process does not belong to other process group, and
    /// the session is the bootstrap session.
    pub(super) fn new_bootstrap(process: &Arc<Process>, session: Arc<Session>) -> Arc<Self> {
        debug_assert!(process.is_init_process());
        debug_assert_eq!(session.sid(), BOOTSTRAP_SID);

        Self::new_with(BOOTSTRAP_PGID, process, session)
    }

    fn new_with(pgid: Pgid, process: &Arc<Process>, session: Arc<Session>) -> Arc<Self> {
        let inner = {
            let mut processes = BTreeMap::new();
            processes.insert(process.pid(), Arc::downgrade(process));
            Inner { processes }
        };

        Arc::new(ProcessGroup {
            pgid,
            session,
            inner: Mutex::new(inner),
        })
    }

    /// Returns the process group identifier.
    pub(crate) fn pgid(&self) -> Pgid {
        self.pgid
    }

    /// Returns the session to which the process group belongs.
    pub(crate) fn session(&self) -> &Arc<Session> {
        &self.session
    }

    /// Returns whether the process group is orphaned.
    ///
    /// A group is orphaned if no live member has a parent outside the group
    /// but in the same session (POSIX.1-2024, XBD 3.247).
    pub(super) fn is_orphaned(&self, pid_table: &PidTable) -> bool {
        // The PID table lock stabilizes membership, parent links and zombie
        // status until the stop is recorded. Release the group lock before
        // querying parent sessions to respect the lock order of setpgid().
        let outside_parents: Vec<_> = {
            let inner = self.inner.lock();
            inner
                .processes
                .values()
                .filter_map(Weak::upgrade)
                .filter(|member| !member.status().is_zombie())
                .map(|member| member.parent().pid())
                .filter(|pid| !inner.processes.contains_key(pid))
                .collect()
        };

        !outside_parents
            .into_iter()
            .filter_map(|pid| pid_table.get_process(pid))
            .any(|parent| parent.sid() == self.session.sid())
    }

    /// Acquires a lock on the process group.
    pub(crate) fn lock(&self) -> ProcessGroupGuard<'_> {
        ProcessGroupGuard {
            inner: self.inner.lock(),
        }
    }

    /// Broadcasts the signal to all processes in the process group.
    ///
    /// This method should only be used to broadcast fault signals and kernel signals.
    //
    // TODO: Do some checks to forbid user signals.
    pub(crate) fn broadcast_signal(&self, signal: impl Signal + Clone + 'static) {
        for process in self
            .inner
            .lock()
            .processes
            .values()
            .filter_map(Weak::upgrade)
        {
            process.enqueue_signal(Box::new(signal.clone()));
        }
    }
}

/// A scoped lock guard for a process group.
///
/// It provides some public methods to prevent the exposure of the inner type.
#[clippy::has_significant_drop]
#[must_use]
pub(crate) struct ProcessGroupGuard<'a> {
    inner: MutexGuard<'a, Inner>,
}

impl ProcessGroupGuard<'_> {
    /// Returns an iterator over the processes in the process group.
    pub(crate) fn iter(&self) -> ProcessGroupIter<'_> {
        ProcessGroupIter {
            inner: self.inner.processes.values(),
        }
    }

    /// Inserts a process into the process group.
    ///
    /// The caller needs to ensure that the process didn't previously belong to the process group,
    /// but now does.
    pub(in crate::process) fn insert_process(&mut self, process: &Arc<Process>) {
        let old_process = self
            .inner
            .processes
            .insert(process.pid(), Arc::downgrade(process));
        debug_assert!(old_process.is_none());
    }

    /// Removes a process from the process group.
    ///
    /// The caller needs to ensure that the process previously belonged to the process group, but
    /// now doesn't.
    pub(in crate::process) fn remove_process(&mut self, pid: &Pid) {
        let process = self.inner.processes.remove(pid);
        debug_assert!(process.is_some());
    }

    /// Returns whether the process group is empty.
    pub(in crate::process) fn is_empty(&self) -> bool {
        self.inner.processes.is_empty()
    }
}

/// An iterator over the processes of the process group.
pub(crate) struct ProcessGroupIter<'a> {
    inner: Values<'a, Pid, Weak<Process>>,
}

impl<'a> Iterator for ProcessGroupIter<'a> {
    type Item = Arc<Process>;

    fn next(&mut self) -> Option<Self::Item> {
        self.inner.by_ref().find_map(Weak::upgrade)
    }
}
