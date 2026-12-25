// SPDX-License-Identifier: MPL-2.0

use core::{
    sync::atomic::{self, AtomicBool, AtomicI16, AtomicU8, AtomicU32, Ordering},
    time::Duration,
};

use ostd::timer::Jiffies;

use self::timer_manager::PosixTimerManager;
use super::{
    pid_table::{self, PidTable},
    posix_thread::{AsPosixThread, FIRST_POSIX_TID},
    process_vm::ProcessVmarGuard,
    rlimit::ResourceLimits,
    signal::{
        sig_disposition::SigDispositions,
        sig_num::{AtomicSigNum, SigNum},
        signals::Signal,
    },
    status::ProcessStatus,
    task_set::TaskSet,
};
use crate::{
    events::IoEvents,
    fs::cgroupfs::CgroupNode,
    prelude::*,
    process::{
        UserNamespace, WaitOptions,
        signal::{Pollee, sig_queues::SigQueues},
        status::StopWaitStatus,
    },
    sched::{AtomicNice, Nice},
    thread::{AsThread, Thread},
    time::clocks::ProfClock,
    vm::vmar::Vmar,
};

mod init_proc;
mod job_control;
mod process_group;
mod session;
mod terminal;
mod timer_manager;

use atomic_integer_wrapper::define_atomic_version_of_integer_like_type;
pub(crate) use init_proc::spawn_init_process;
pub(crate) use job_control::JobControl;
use ostd::{
    sync::{RcuOption, RcuOptionReadGuard, WaitQueue},
    task::Task,
};
pub(crate) use process_group::ProcessGroup;
pub(crate) use session::Session;
pub(crate) use terminal::Terminal;

/// Process ID.
pub(crate) type Pid = u32;

/// The PID of the init process.
pub(crate) const INIT_PROCESS_PID: Pid = FIRST_POSIX_TID;

define_atomic_version_of_integer_like_type!(Pid, {
    /// Atomic [`Pid`].
    #[derive(Debug)]
    pub(crate) struct AtomicPid(AtomicU32);
});

/// Process group ID.
pub(crate) type Pgid = u32;
/// Session ID.
pub(crate) type Sid = u32;

/// The process group ID for process group created by [`ProcessGroup::new_bootstrap`].
const BOOTSTRAP_PGID: Pgid = 0;
/// The session ID for the session created by [`Session::new_bootstrap_pair`].
const BOOTSTRAP_SID: Sid = 0;

pub(crate) type ExitCode = u32;

/// The dumpable attribute of a process.
///
/// Controls whether core dumps may be produced for the process and whether
/// another process with matching credentials may access it without
/// `CAP_SYS_PTRACE` (matching Linux's `SUID_DUMP_*` values).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, TryFromInt)]
pub(crate) enum Dumpable {
    /// Not dumpable (`SUID_DUMP_DISABLE`).
    Disable = 0,
    /// Dumpable by the process owner (`SUID_DUMP_USER`).
    User = 1,
    /// Dumpable only as root (`SUID_DUMP_ROOT`).
    Root = 2,
}

impl From<Dumpable> for u8 {
    fn from(dumpable: Dumpable) -> Self {
        dumpable as u8
    }
}

define_atomic_version_of_integer_like_type!(Dumpable, try_from = true, {
    /// Atomic [`Dumpable`].
    #[derive(Debug)]
    pub(super) struct AtomicDumpable(AtomicU8);
});

pub(super) fn init_on_each_cpu() {
    timer_manager::init_on_each_cpu();
}

/// Process stands for a set of threads that shares the same userspace.
pub struct Process {
    // Immutable Part
    pid: Pid,

    vmar: Mutex<Option<Arc<Vmar>>>,
    /// Wait for child status changed
    children_wait_queue: WaitQueue,
    pub(super) pidfile_pollee: Pollee,

    // Mutable Part
    /// The threads
    tasks: Mutex<TaskSet>,
    /// Process status
    status: ProcessStatus,
    /// Parent process
    pub(super) parent: ParentProcess,
    /// Children processes
    children: Mutex<Option<BTreeMap<Pid, Arc<Process>>>>,
    /// Process group
    pub(super) process_group: Mutex<Option<Arc<ProcessGroup>>>,
    /// The resource usage statistics of reaped child processes.
    reaped_children_stats: Mutex<ReapedChildrenStats>,
    /// resource limits
    resource_limits: ResourceLimits,
    /// The bound cgroup of the process.
    ///
    /// If this field is `None`, the process is bound to the root cgroup.
    cgroup: RcuOption<Arc<CgroupNode>>,
    /// Scheduling priority nice value
    /// According to POSIX.1, the nice value is a per-process attribute,
    /// the threads in a process should share a nice value.
    nice: AtomicNice,
    /// The adjustment value of the out-of-memory (OOM) killer score.
    // FIXME: Support OOM killer.
    oom_score_adj: AtomicI16,
    /// The dumpable attribute of the process.
    ///
    /// Processes sharing an address space via `CLONE_VM` share dumpability,
    /// ordinary `fork` copies the current value independently, `execve`
    /// detaches into an independent attribute, and exiting clears this to
    /// `None` once the process drops its VMAR.
    dumpable: RcuOption<Arc<AtomicDumpable>>,

    // Child reaper attribute
    /// Whether the process is a child subreaper.
    ///
    /// A subreaper can be considered as a sort of "sub-init".
    /// Instead of letting the init process to reap all orphan zombie processes,
    /// a subreaper can reap orphan zombie processes among its descendants.
    is_child_subreaper: AtomicBool,
    /// Whether the process has a subreaper that will reap it when the
    /// process becomes orphaned.
    ///
    /// If `has_child_subreaper` is true in a `Process`, this attribute should
    /// also be true for all of its descendants.
    pub(super) has_child_subreaper: AtomicBool,

    // Signal
    /// Sig dispositions
    sig_dispositions: Mutex<Arc<Mutex<SigDispositions>>>,
    /// The process-level sigqueue.
    sig_queues: SigQueues,
    /// The signal that the process should receive when parent process exits.
    parent_death_signal: AtomicSigNum,
    /// The signal that should be sent to the parent when this process exits.
    exit_signal: AtomicSigNum,

    // Time
    /// A profiling clock measures the user CPU time and kernel CPU time of the current process.
    prof_clock: Arc<ProfClock>,
    /// A manager that manages timer resources and utilities of the process.
    timer_manager: PosixTimerManager,
    /// Process start time since boot.
    start_time: Jiffies,

    // Namespaces
    /// The user namespace
    user_ns: Mutex<Arc<UserNamespace>>,
}

impl Drop for Process {
    fn drop(&mut self) {
        self.pidfile_pollee.notify(IoEvents::HUP);
    }
}

/// Representing a parent process by holding a weak reference to it and its PID.
///
/// This type caches the value of the PID so that it can be retrieved cheaply.
///
/// The benefit of using `ParentProcess` over `(Mutex<Weak<Process>>, AtomicPid,)` is to
/// enforce the invariant that the cached PID and the weak reference are always kept in sync.
pub(crate) struct ParentProcess {
    process: Mutex<Weak<Process>>,
    pid: AtomicPid,
}

impl ParentProcess {
    pub(crate) fn new(process: Weak<Process>) -> Self {
        let pid = match process.upgrade() {
            Some(process) => process.pid(),
            None => 0,
        };

        Self {
            process: Mutex::new(process),
            pid: AtomicPid::new(pid),
        }
    }

    pub(crate) fn pid(&self) -> Pid {
        self.pid.load(Ordering::Relaxed)
    }

    pub(crate) fn lock(&self) -> ParentProcessGuard<'_> {
        ParentProcessGuard {
            guard: self.process.lock(),
            this: self,
        }
    }
}

pub(crate) struct ParentProcessGuard<'a> {
    guard: MutexGuard<'a, Weak<Process>>,
    this: &'a ParentProcess,
}

impl ParentProcessGuard<'_> {
    pub(crate) fn process(&self) -> &Weak<Process> {
        &self.guard
    }

    /// Update both pid and weak ref.
    pub(crate) fn set_process(&mut self, new_process: &Arc<Process>) {
        self.this.pid.store(new_process.pid(), Ordering::Relaxed);
        *self.guard = Arc::downgrade(new_process);
    }
}

impl Process {
    /// Returns the current process.
    ///
    /// It returns `None` if:
    ///  - the function is called in the bootstrap context;
    ///  - or if the current task is not associated with a process.
    pub fn current() -> Option<Arc<Process>> {
        Some(Task::current()?.as_posix_thread()?.process())
    }

    #[expect(clippy::too_many_arguments)]
    pub(super) fn new(
        pid: Pid,
        vmar: Arc<Vmar>,

        resource_limits: ResourceLimits,
        nice: Nice,
        oom_score_adj: i16,
        dumpable: Arc<AtomicDumpable>,
        sig_dispositions: Arc<Mutex<SigDispositions>>,
        user_ns: Arc<UserNamespace>,
    ) -> Arc<Self> {
        Arc::new_cyclic(|process_ref: &Weak<Process>| {
            // SIGCHID does not interrupt pauser. Child process will
            // resume paused parent when doing exit.
            let children_wait_queue = WaitQueue::new();

            let prof_clock = ProfClock::new();
            let timer_manager = PosixTimerManager::new(&prof_clock, process_ref);

            Self {
                pid,
                vmar: Mutex::new(Some(vmar)),
                children_wait_queue,
                pidfile_pollee: Pollee::new(),
                tasks: Mutex::new(TaskSet::new()),
                status: ProcessStatus::default(),
                parent: ParentProcess::new(Weak::new()),
                children: Mutex::new(Some(BTreeMap::new())),
                process_group: Mutex::new(None),
                reaped_children_stats: Mutex::new(ReapedChildrenStats::default()),
                resource_limits,
                cgroup: RcuOption::new(None),
                nice: AtomicNice::new(nice),
                oom_score_adj: AtomicI16::new(oom_score_adj),
                dumpable: RcuOption::new(Some(dumpable)),
                is_child_subreaper: AtomicBool::new(false),
                has_child_subreaper: AtomicBool::new(false),
                sig_dispositions: Mutex::new(sig_dispositions),
                sig_queues: SigQueues::new(),
                parent_death_signal: AtomicSigNum::new_empty(),
                exit_signal: AtomicSigNum::new_empty(),
                prof_clock,
                timer_manager,
                start_time: Jiffies::elapsed(),
                user_ns: Mutex::new(user_ns),
            }
        })
    }

    /// Runs the process.
    pub(super) fn run(&self) {
        let tasks = self.tasks.lock();
        // when run the process, the process should has only one thread
        debug_assert!(tasks.as_slice().len() == 1);
        debug_assert!(!self.status().is_zombie());
        let task = tasks.main().clone();
        // should not hold the lock when run thread
        drop(tasks);
        let thread = task.as_thread().unwrap();
        thread.run();
    }

    // *********** Basic structures ***********

    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Gets the profiling clock of the process.
    pub(crate) fn prof_clock(&self) -> &Arc<ProfClock> {
        &self.prof_clock
    }

    /// Gets the timer resources and utilities of the process.
    pub(crate) fn timer_manager(&self) -> &PosixTimerManager {
        &self.timer_manager
    }

    /// Returns the process start time since boot.
    pub(crate) fn start_time(&self) -> Jiffies {
        self.start_time
    }

    pub(crate) fn tasks(&self) -> &Mutex<TaskSet> {
        &self.tasks
    }

    pub(crate) fn resource_limits(&self) -> &ResourceLimits {
        &self.resource_limits
    }

    pub(crate) fn nice(&self) -> &AtomicNice {
        &self.nice
    }

    pub(crate) fn main_thread(&self) -> Arc<Thread> {
        self.tasks.lock().main().as_thread().unwrap().clone()
    }

    pub(crate) fn oom_score_adj(&self) -> &AtomicI16 {
        &self.oom_score_adj
    }

    /// Returns the dumpable attribute of the process, or `None` once the
    /// process has dropped its address space on exit.
    pub(crate) fn dumpable(&self) -> Option<Dumpable> {
        // Pairs with the release store in `Self::set_dumpable` so an alien
        // accessor observing `Dumpable::User` sees all prior stores (such as
        // user-space memory scrubs performed before re-enabling dumpability).
        self.dumpable
            .read()
            .get()
            .map(|cell| cell.load(Ordering::Acquire))
    }

    /// Sets the dumpable attribute of the process.
    ///
    /// Processes that share an address space via `CLONE_VM` observe the update
    /// immediately.
    pub(crate) fn set_dumpable(&self, dumpable: Dumpable) {
        // Mutate the shared `Arc<AtomicDumpable>` in place with release ordering
        // so prior user-space memory scrubs complete before `Dumpable::User`
        // becomes visible on weakly-ordered architectures.
        if let Some(cell) = self.dumpable.read().get() {
            cell.store(dumpable, Ordering::Release);
        }
    }

    /// Shares the process's dumpable attribute with a `CLONE_VM` child process.
    pub(super) fn share_dumpable(&self) -> Arc<AtomicDumpable> {
        self.dumpable.read().get().map_or_else(
            || Arc::new(AtomicDumpable::new(Dumpable::User)),
            |cell| Arc::clone(&cell),
        )
    }

    /// Snapshots the process's dumpable attribute for a newly forked child process.
    pub(super) fn fork_dumpable(&self) -> Arc<AtomicDumpable> {
        Arc::new(AtomicDumpable::new(
            self.dumpable().unwrap_or(Dumpable::User),
        ))
    }

    /// Clears dumpability to [`Dumpable::Disable`] before committing a credential change.
    pub(super) fn clear_dumpable_for_cred_change(&self) {
        // The release fence pairs with the acquire fence in
        // `CapabilityLsm::on_alien_access` so that a concurrent reader observing
        // the updated credentials cannot observe a stale dumpable state (see
        // `prctl(2)` and `ptrace(2)`).
        if let Some(cell) = self.dumpable.read().get() {
            cell.store(Dumpable::Disable, Ordering::Relaxed);
        }
        atomic::fence(Ordering::Release);
    }

    /// Detaches and resets the process's dumpable attribute during `execve`.
    ///
    /// Any parent or sibling process that previously shared an address space
    /// via `CLONE_VM` keeps its own dumpable attribute unchanged.
    pub(super) fn reset_dumpable_for_exec(&self, dumpable: Dumpable) {
        // Allocate a fresh `Arc<AtomicDumpable>` so `execve` never mutates a
        // parent or sibling process's shared cell.
        self.dumpable
            .update(Some(Arc::new(AtomicDumpable::new(dumpable))));
    }

    /// Detaches the process's dumpable attribute when its address space is dropped on exit.
    ///
    /// Any live sibling sharing the address space via `CLONE_VM` keeps its own
    /// dumpable attribute unchanged.
    pub(super) fn detach_dumpable_on_exit(&self) {
        // Clearing the `RcuOption` detaches this exiting process without
        // mutating any live `CLONE_VM` sibling's shared `Arc<AtomicDumpable>`.
        self.dumpable.update(None);
    }

    // *********** Parent and child ***********

    pub(crate) fn parent(&self) -> &ParentProcess {
        &self.parent
    }

    pub(crate) fn is_init_process(&self) -> bool {
        self.parent.pid() == 0
    }

    pub(super) fn children(&self) -> &Mutex<Option<BTreeMap<Pid, Arc<Process>>>> {
        &self.children
    }

    pub(crate) fn children_wait_queue(&self) -> &WaitQueue {
        &self.children_wait_queue
    }

    pub(crate) fn reaped_children_stats(&self) -> &Mutex<ReapedChildrenStats> {
        &self.reaped_children_stats
    }

    // *********** Process group & Session ***********

    /// Returns the process group ID of the process.
    //
    // FIXME: If we call this method on a non-current process without holding the PID table
    // lock, it may return zero if the process is reaped at the same time.
    pub(crate) fn pgid(&self) -> Pgid {
        self.process_group
            .lock()
            .as_ref()
            .map_or(0, |group| group.pgid())
    }

    /// Returns the session ID of the process.
    //
    // FIXME: If we call this method on a non-current process without holding the PID table
    // lock, it may return zero if the process is reaped at the same time.
    pub(crate) fn sid(&self) -> Sid {
        self.process_group
            .lock()
            .as_ref()
            .map_or(0, |group| group.session().sid())
    }

    /// Returns the controlling terminal of the process, if any.
    pub(crate) fn terminal(&self) -> Option<Arc<dyn Terminal>> {
        self.process_group
            .lock()
            .as_ref()
            .and_then(|group| group.session().lock().terminal().cloned())
    }

    /// Moves the process to the new session.
    ///
    /// This method will create a new process group in a new session, move the process to the new
    /// session, and return the session ID (which is equal to the process ID and the process group
    /// ID).
    ///
    /// # Errors
    ///
    /// This method will return `EPERM` if an existing process group has the same identifier as the
    /// process ID. This means that the process is or was a process group leader and that the
    /// process group is still alive.
    pub(crate) fn to_new_session(self: &Arc<Self>) -> Result<Sid> {
        // Lock order: PID table -> group of process -> group inner -> session inner
        let mut pid_table = pid_table::pid_table_mut();

        if pid_table.contains_process_group(&self.pid) {
            return Err(errno!(
                EPERM,
                "a process group leader cannot be moved to a new session"
            ));
        }

        let mut process_group_mut = self.process_group.lock();

        self.clear_old_group_and_session(&mut process_group_mut, &mut pid_table);

        Ok(self.set_new_session(&mut process_group_mut, &mut pid_table))
    }

    pub(super) fn clear_old_group_and_session(
        &self,
        process_group_mut: &mut MutexGuard<Option<Arc<ProcessGroup>>>,
        pid_table: &mut PidTable,
    ) {
        let process_group = process_group_mut.take().unwrap();
        let mut process_group_inner = process_group.lock();
        let session = process_group.session();
        let mut session_inner = session.lock();

        // Remove the process from the process group.
        process_group_inner.remove_process(&self.pid);
        if process_group_inner.is_empty() {
            pid_table.remove_process_group(process_group.pgid());

            // Remove the process group from the session.
            session_inner.remove_process_group(&process_group.pgid());
            if session_inner.is_empty() {
                pid_table.remove_session(session.sid());
            }
        }
    }

    fn set_new_session(
        self: &Arc<Self>,
        process_group_mut: &mut MutexGuard<Option<Arc<ProcessGroup>>>,
        pid_table: &mut PidTable,
    ) -> Sid {
        let (session, process_group) = Session::new_pair(self);
        let sid = session.sid();

        // Insert the new session and the new process group to the global table.
        pid_table.insert_session(session.sid(), &session);
        pid_table.insert_process_group(process_group.pgid(), &process_group);
        **process_group_mut = Some(process_group);

        sid
    }

    /// Moves the process itself or its child process to another process group.
    ///
    /// The process to be moved is specified with the process ID `pid`; `self` is used only for
    /// permission checking purposes (see the Errors section below), which is typically
    /// `current!()` when implementing system calls.
    ///
    /// If `pgid` is equal to the process ID, a new process group with the given PGID will be
    /// created (if it does not already exist). Then, the process will be moved to the process
    /// group with the given PGID, if the process group exists and belongs to the same session as
    /// the given process.
    ///
    /// # Errors
    ///
    /// This method will return `ESRCH` in following cases:
    ///  * The process specified by `pid` does not exist;
    ///  * The process specified by `pid` is neither `self` or a child process of `self`.
    ///
    /// This method will return `EPERM` in following cases:
    ///  * The process is not in the same session as `self`;
    ///  * The process is a session leader, but the given PGID is not the process's PID/PGID;
    ///  * The process group already exists, but the group does not belong to the same session;
    ///  * The process group does not exist, but `pgid` is not equal to the process ID.
    pub(crate) fn move_process_to_group(&self, pid: Pid, pgid: Pgid) -> Result<()> {
        // Lock order: PID table -> group of process -> group inner -> session inner
        let mut pid_table = pid_table::pid_table_mut();

        let process = pid_table
            .get_process(pid)
            .ok_or_else(|| errno!(ESRCH, "the process to set the PGID does not exist"))?;

        let current_session = if self.pid == process.pid() {
            // There is no need to check if the session is the same in this case.
            None
        } else if self.pid == process.parent().pid() {
            // FIXME: If the child process has called `execve`, we should fail with `EACCESS`.

            // Immediately release the `self.process_group` lock to avoid deadlocks. Race
            // conditions don't matter because this is used for comparison purposes only.
            Some(
                self.process_group
                    .lock()
                    .as_ref()
                    .unwrap()
                    .session()
                    .clone(),
            )
        } else {
            return Err(errno!(
                ESRCH,
                "the process to set the PGID is neither the current process nor its child process"
            ));
        };

        if let Some(new_process_group) = pid_table.get_process_group(&pgid) {
            process.to_existing_group(current_session, &mut pid_table, new_process_group)
        } else if pgid == process.pid() {
            process.to_new_group(current_session, &mut pid_table)
        } else {
            Err(errno!(EPERM, "the new process group does not exist"))
        }
    }

    /// Moves the process to an existing group.
    fn to_existing_group(
        self: &Arc<Self>,
        current_session: Option<Arc<Session>>,
        pid_table: &mut PidTable,
        new_process_group: Arc<ProcessGroup>,
    ) -> Result<()> {
        let mut process_group_mut = self.process_group.lock();

        let process_group = process_group_mut.as_ref().unwrap();
        let session = process_group.session();

        if session.sid() == self.pid {
            return Err(errno!(
                EPERM,
                "a session leader cannot be moved to a new process group"
            ));
        }
        if !Arc::ptr_eq(session, new_process_group.session()) {
            return Err(errno!(
                EPERM,
                "the new process group does not belong to the same session"
            ));
        }
        if current_session
            .as_ref()
            .is_some_and(|current| !Arc::ptr_eq(current, session))
        {
            return Err(errno!(EPERM, "the process belongs to a different session"));
        }

        // Lock order: group with a smaller PGID -> group with a larger PGID
        let (mut process_group_inner, mut new_group_inner) =
            match process_group.pgid().cmp(&new_process_group.pgid()) {
                core::cmp::Ordering::Less => {
                    let process_group_inner = process_group.lock();
                    let new_group_inner = new_process_group.lock();
                    (process_group_inner, new_group_inner)
                }
                core::cmp::Ordering::Greater => {
                    let new_group_inner = new_process_group.lock();
                    let process_group_inner = process_group.lock();
                    (process_group_inner, new_group_inner)
                }
                core::cmp::Ordering::Equal => return Ok(()),
            };

        // Remove the process from the old process group
        let mut session_inner = session.lock();
        process_group_inner.remove_process(&self.pid);
        if process_group_inner.is_empty() {
            pid_table.remove_process_group(process_group.pgid());
            session_inner.remove_process_group(&process_group.pgid());
        }
        drop(session_inner);
        drop(process_group_inner);

        // Insert the process to the new process group
        new_group_inner.insert_process(self);
        drop(new_group_inner);
        *process_group_mut = Some(new_process_group);

        Ok(())
    }

    /// Creates a new process group and moves the process to the group.
    fn to_new_group(
        self: &Arc<Self>,
        current_session: Option<Arc<Session>>,
        pid_table: &mut PidTable,
    ) -> Result<()> {
        let mut process_group_mut = self.process_group.lock();

        let process_group = process_group_mut.as_ref().unwrap();
        let session = process_group.session();

        if current_session
            .as_ref()
            .is_some_and(|current| !Arc::ptr_eq(current, session))
        {
            return Err(errno!(EPERM, "the process belongs to a different session"));
        }
        if process_group.pgid() == self.pid {
            // We'll hit this if the process is a session leader. There is no need to check below.
            return Ok(());
        }

        // Remove the process from the old process group
        let mut process_group_inner = process_group.lock();
        let mut session_inner = session.lock();
        process_group_inner.remove_process(&self.pid);
        if process_group_inner.is_empty() {
            pid_table.remove_process_group(process_group.pgid());
            session_inner.remove_process_group(&process_group.pgid());
        }
        drop(session_inner);
        drop(process_group_inner);

        // Create a new process group and insert the process to it
        let new_process_group = ProcessGroup::new(self, session.clone());
        pid_table.insert_process_group(new_process_group.pgid(), &new_process_group);
        session.lock().insert_process_group(&new_process_group);
        *process_group_mut = Some(new_process_group);

        Ok(())
    }

    // ************** Virtual Memory *************

    pub(crate) fn lock_vmar(&self) -> ProcessVmarGuard<'_> {
        ProcessVmarGuard::new(self.vmar.lock())
    }

    // ****************** Signal ******************

    pub(crate) fn sig_dispositions(&self) -> &Mutex<Arc<Mutex<SigDispositions>>> {
        &self.sig_dispositions
    }

    pub(super) fn sig_queues(&self) -> &SigQueues {
        &self.sig_queues
    }

    /// Enqueues a process-directed signal.
    ///
    /// This method does not perform permission checks on user signals.
    /// Therefore, unless the caller can ensure that there are no permission issues,
    /// this method should be used to enqueue kernel signals or fault signals.
    pub(crate) fn enqueue_signal(&self, signal: Box<dyn Signal>) {
        if self.status.is_zombie() {
            return;
        }

        self.sig_queues.enqueue(signal);

        for task in self.tasks.lock().as_slice() {
            let posix_thread = task.as_posix_thread().unwrap();
            // FIXME: This behavior differs a bit from Linux.
            // Linux wakes up a single thread that neither blocks the signal
            // nor already has the same pending signal;
            // for simplicity we wake up all threads.
            // Reference: <https://elixir.bootlin.com/linux/v6.17/source/kernel/signal.c#L969>.
            posix_thread.wake_signalled_waker();
        }
    }

    /// Clears the parent death signal.
    pub(crate) fn clear_parent_death_signal(&self) {
        self.parent_death_signal.clear();
    }

    /// Sets the parent death signal as `signum`.
    pub(crate) fn set_parent_death_signal(&self, sig_num: SigNum) {
        self.parent_death_signal.set(sig_num);
    }

    /// Returns the parent death signal.
    ///
    /// The parent death signal is the signal will be sent to child processes
    /// when the process exits.
    pub(crate) fn parent_death_signal(&self) -> Option<SigNum> {
        self.parent_death_signal.as_sig_num()
    }

    pub(crate) fn set_exit_signal(&self, sig_num: SigNum) {
        self.exit_signal.set(sig_num);
    }

    pub(crate) fn exit_signal(&self) -> Option<SigNum> {
        self.exit_signal.as_sig_num()
    }

    // ******************* Status ********************

    /// Returns a reference to the process status.
    pub(crate) fn status(&self) -> &ProcessStatus {
        &self.status
    }

    /// Stops the process.
    pub(crate) fn stop(&self, sig_num: SigNum) {
        if self.status.stop_status().stop(sig_num) {
            self.wake_up_parent();
        }
    }

    /// Resumes the stopped process.
    pub(crate) fn resume(&self) {
        if self.status.stop_status().resume() {
            self.wake_up_parent();

            // Note that the resume function is called by the thread which deals with SIGCONT,
            // since SIGCONT is handled by any thread in this process, we need to wake
            // up other stopped threads in the same process.
            for task in self.tasks.lock().as_slice() {
                let posix_thread = task.as_posix_thread().unwrap();
                posix_thread.wake_signalled_waker();
            }
        }
    }

    /// Returns whether the process is stopped.
    pub(crate) fn is_stopped(&self) -> bool {
        self.status.stop_status().is_stopped()
    }

    /// Gets and clears the stop status changes for the `wait` syscall.
    pub(super) fn wait_stopped_or_continued(&self, options: WaitOptions) -> Option<StopWaitStatus> {
        self.status.stop_status().wait(options)
    }

    fn wake_up_parent(&self) {
        let parent_guard = self.parent.lock();
        let parent = parent_guard.process().upgrade().unwrap();
        parent.children_wait_queue.wake_all();
    }

    // ******************* Subreaper ********************

    /// Sets the child subreaper attribute of the current process.
    ///
    /// # Panics
    ///
    /// This method may panic if the process is a zombie process.
    pub(crate) fn set_child_subreaper(&self) {
        self.is_child_subreaper.store(true, Ordering::Relaxed);
        let has_child_subreaper = self.has_child_subreaper.fetch_or(true, Ordering::Release);
        if !has_child_subreaper {
            self.propagate_has_child_subreaper();
        }
    }

    /// Unsets the child subreaper attribute of the current process.
    pub(crate) fn unset_child_subreaper(&self) {
        self.is_child_subreaper.store(false, Ordering::Relaxed);
    }

    /// Returns whether this process is a child subreaper.
    pub(crate) fn is_child_subreaper(&self) -> bool {
        self.is_child_subreaper.load(Ordering::Relaxed)
    }

    /// Sets all descendants of the current process as having child subreaper.
    fn propagate_has_child_subreaper(&self) {
        let mut process_queue = VecDeque::new();
        let children = self.children().lock();
        for child_process in children.as_ref().unwrap().values() {
            let has_child_subreaper = child_process
                .has_child_subreaper
                .fetch_or(true, Ordering::Release);
            if !has_child_subreaper {
                process_queue.push_back(child_process.clone());
            }
        }

        while let Some(process) = process_queue.pop_front() {
            let children = process.children().lock();
            let Some(children_ref) = children.as_ref() else {
                // The process is exiting group at the same time.
                continue;
            };
            for child_process in children_ref.values() {
                let has_child_subreaper = child_process
                    .has_child_subreaper
                    .fetch_or(true, Ordering::Release);
                if !has_child_subreaper {
                    process_queue.push_back(child_process.clone());
                }
            }
        }
    }

    pub(crate) fn user_ns(&self) -> &Mutex<Arc<UserNamespace>> {
        &self.user_ns
    }

    // ******************* cgroup ********************

    /// Returns a RCU read guard to the cgroup of the process.
    ///
    /// The returned cgroup is not a stable snapshot. It may be changed by other threads
    /// and encounter race conditions. Users can use [`CgroupMembership`] to obtain
    /// a lock to prevent the cgroup from being changed.
    ///
    /// [`CgroupMembership`]: crate::fs::cgroupfs::CgroupMembership
    pub(crate) fn cgroup(&self) -> RcuOptionReadGuard<'_, Arc<CgroupNode>> {
        self.cgroup.read()
    }

    /// Sets the cgroup for this process.
    ///
    /// Note: This function should only be called within the cgroup module.
    /// Arbitrary calls may likely cause race conditions.
    #[doc(hidden)]
    pub(crate) fn set_cgroup(&self, cgroup: Option<Arc<CgroupNode>>) {
        self.cgroup.update(cgroup);
    }
}

/// Enqueues a process-directed kernel signal asynchronously.
///
/// This is the asynchronous version of [`Process::enqueue_signal`]. By asynchronous, this method
/// submits a work item and returns, so this method doesn't sleep and can be used in atomic mode.
pub(crate) fn enqueue_signal_async(process: Weak<Process>, signum: SigNum) {
    enqueue_signal_async_if(process, signum, |_| true);
}

/// Enqueues a process-directed kernel signal asynchronously if `can_send_fn` permits it.
pub(crate) fn enqueue_signal_async_if<F>(process: Weak<Process>, signum: SigNum, can_send_fn: F)
where
    F: Fn(&Process) -> bool + Send + Sync + 'static,
{
    use super::signal::signals::kernel::KernelSignal;
    use crate::thread::work_queue;

    work_queue::submit_work_func(
        move || {
            let Some(process) = process.upgrade() else {
                return;
            };
            if !can_send_fn(&process) {
                return;
            }
            process.enqueue_signal(Box::new(KernelSignal::new(signum)));
        },
        work_queue::WorkPriority::High,
    );
}

/// Broadcasts a process-directed kernel signal asynchronously.
///
/// This is the asynchronous version of [`ProcessGroup::broadcast_signal`]. By asynchronous, this
/// method submits a work item and returns, so this method doesn't sleep and can be used in atomic
/// mode.
pub(crate) fn broadcast_signal_async(process_group: Weak<ProcessGroup>, signum: SigNum) {
    use super::signal::signals::kernel::KernelSignal;
    use crate::thread::work_queue;

    work_queue::submit_work_func(
        move || {
            if let Some(process_group) = process_group.upgrade() {
                process_group.broadcast_signal(KernelSignal::new(signum));
            }
        },
        work_queue::WorkPriority::High,
    );
}

/// The resource usage statistics of child processes that have terminated and
/// been reaped by the parent.
///
/// These statistics include the resources consumed by grandchildren and more
/// distant descendants, if all intermediate child processes have waited on
/// their own terminated children.
#[derive(Default)]
pub(crate) struct ReapedChildrenStats {
    user_time: Duration,
    kernel_time: Duration,
}

impl ReapedChildrenStats {
    pub(crate) fn add(&mut self, utime: Duration, stime: Duration) {
        self.user_time += utime;
        self.kernel_time += stime;
    }

    pub(crate) fn get(&self) -> (Duration, Duration) {
        (self.user_time, self.kernel_time)
    }
}
