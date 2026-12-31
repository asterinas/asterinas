// SPDX-License-Identifier: MPL-2.0

//! Ptrace implementation for POSIX threads.

use core::sync::atomic::{AtomicBool, Ordering};

use ostd::{arch::cpu::context::UserContext, sync::Waiter};

use super::{AsPosixThread, PosixThread};
#[cfg(target_arch = "x86_64")]
use crate::arch::ptrace as arch_ptrace;
use crate::{
    prelude::*,
    process::{
        CloneArgs, CloneFlags, Process, WaitOptions, exit,
        signal::{
            DequeuedSignal, PauseReason,
            c_types::siginfo_t,
            constants::{CLD_TRAPPED, SIGCHLD, SIGKILL, SIGTRAP},
            signals::{kernel::KernelSignal, raw::RawSignal, user::UserSignal},
        },
    },
    thread::{Thread, Tid},
};

mod util;

pub(in crate::process) use util::PtraceEvent;
use util::StopDeliverySignal;
pub(crate) use util::{PtraceContRequest, PtraceOptions, PtraceStopResult, PtraceWaitStatus};

impl PosixThread {
    /// Returns whether this thread is being traced.
    pub(in crate::process) fn is_traced(&self) -> bool {
        self.tracer().is_some()
    }

    /// Returns the tracer of this thread if it is being traced.
    pub(crate) fn tracer(&self) -> Option<Arc<Thread>> {
        self.tracee_status.get().and_then(|status| status.tracer())
    }

    /// Runs `f` with the current tracer while holding the tracee state lock.
    ///
    /// This serializes `f` against concurrent tracer attachment and detachment.
    pub(in crate::process) fn with_tracer(&self, f: impl FnOnce(Option<&Arc<Thread>>)) {
        let status = self.tracee_status.call_once(TraceeStatus::new);
        status.with_tracer(f);
    }

    /// Sets the tracer of this thread.
    ///
    /// # Errors
    ///
    /// Returns `EPERM` if this thread has exited or is already being traced.
    fn set_tracer(&self, tracer: Weak<Thread>, tracee_thread: &Thread) -> Result<()> {
        let status = self.tracee_status.call_once(TraceeStatus::new);
        status.set_tracer(tracer, tracee_thread)
    }

    /// Detaches the tracer of this thread.
    pub(in crate::process) fn detach_tracer(&self) {
        self.detach_tracer_with(|_| {});
    }

    /// Detaches the tracer of this thread with a callback.
    fn detach_tracer_with<F>(&self, detach_callback: F)
    where
        F: FnOnce(&TraceeState),
    {
        if let Some(status) = self.tracee_status.get() {
            status.detach_tracer_with(detach_callback);
            self.wake_signalled_waker();
        }
    }

    /// Stops this thread by ptrace with the given signal if it is currently traced.
    ///
    /// Returns a [`PtraceStopResult`] indicating why this ptrace-stop ended.
    pub(in crate::process) fn ptrace_stop(
        &self,
        signal: DequeuedSignal,
        ctx: &Context,
        user_ctx: &mut UserContext,
    ) -> PtraceStopResult {
        if let Some(status) = self.tracee_status.get() {
            status.ptrace_stop(signal, ctx, user_ctx)
        } else {
            PtraceStopResult::NotTraced(Some(signal))
        }
    }

    /// Stops this thread by ptrace on the `event` if it is currently traced,
    /// and the corresponding option is enabled.
    ///
    /// May block in the event-stop until the tracer continues the stop,
    /// or until a `SIGKILL` interrupts it.
    pub(in crate::process) fn ptrace_may_stop_on(
        &self,
        event: PtraceEvent,
        ctx: &Context,
        user_ctx: &mut UserContext,
    ) {
        if let Some(status) = self.tracee_status.get() {
            status.ptrace_may_stop_on(event, ctx, user_ctx)
        }
    }

    /// Stops this thread at a syscall-stop if requested by the tracer.
    ///
    /// Returns a [`PtraceStopResult`] indicating why this ptrace-stop ended.
    pub(crate) fn ptrace_may_stop_on_syscall(
        &self,
        ctx: &Context,
        user_ctx: &mut UserContext,
    ) -> PtraceStopResult {
        if let Some(status) = self.tracee_status.get() {
            status.ptrace_may_stop_on_syscall(ctx, user_ctx)
        } else {
            PtraceStopResult::NotTraced(None)
        }
    }

    /// Returns whether a clone-family ptrace event would be required for `clone_args`.
    pub(in crate::process) fn needs_ptrace_clone_stop(&self, clone_args: &CloneArgs) -> bool {
        self.tracee_status
            .get()
            .is_some_and(|status| status.needs_clone_stop(clone_args))
    }

    /// Returns the ptrace-stop status changes for the `wait` syscall.
    pub(in crate::process) fn wait_ptrace_stopped(
        &self,
        options: WaitOptions,
    ) -> Option<PtraceWaitStatus> {
        self.tracee_status
            .get()
            .and_then(|status| status.wait(options))
    }

    /// Continues this thread from a ptrace-stop.
    ///
    /// # Errors
    ///
    /// Returns `ESRCH` if this thread is not ptrace-stopped.
    pub(crate) fn ptrace_continue(&self, request: PtraceContRequest, ctx: &Context) -> Result<()> {
        let status = self.get_tracee_status()?;

        status.resume(request, ctx)?;
        self.wake_signalled_waker();

        Ok(())
    }

    /// Gets the general-purpose registers of this thread for ptrace.
    ///
    /// # Errors
    ///
    /// Returns `ESRCH` if this thread is not ptrace-stopped.
    #[cfg(target_arch = "x86_64")]
    pub(crate) fn ptrace_get_regs(&self) -> Result<arch_ptrace::CUserRegsStruct> {
        let status = self.get_tracee_status()?;
        status.get_regs()
    }

    /// Sets the general-purpose registers of this thread for ptrace.
    ///
    /// # Errors
    ///
    /// Returns `ESRCH` if this thread is not ptrace-stopped.
    #[cfg(target_arch = "x86_64")]
    pub(crate) fn ptrace_set_regs(&self, regs: arch_ptrace::CUserRegsStruct) -> Result<()> {
        let status = self.get_tracee_status()?;
        status.set_regs(regs)
    }

    /// Gets a register set prefix of this thread for ptrace.
    ///
    /// # Errors
    ///
    /// Returns `ESRCH` if this thread is not ptrace-stopped.
    #[cfg(target_arch = "x86_64")]
    pub(crate) fn ptrace_get_regset(
        &self,
        regset: arch_ptrace::Regset,
        writer: &mut VmWriter,
    ) -> Result<()> {
        let status = self.get_tracee_status()?;
        status.get_regset(regset, writer)
    }

    /// Sets a register set prefix of this thread for ptrace.
    ///
    /// # Errors
    ///
    /// Returns `ESRCH` if this thread is not ptrace-stopped.
    #[cfg(target_arch = "x86_64")]
    pub(crate) fn ptrace_set_regset(
        &self,
        regset: arch_ptrace::Regset,
        reader: &mut VmReader,
    ) -> Result<()> {
        let status = self.get_tracee_status()?;
        status.set_regset(regset, reader)
    }

    /// Reads one word in the tracee's USER area.
    ///
    /// # Errors
    ///
    /// Returns `ESRCH` if this thread is not ptrace-stopped.
    #[cfg(target_arch = "x86_64")]
    pub(crate) fn ptrace_peek_user(&self, offset: usize) -> Result<usize> {
        let status = self.get_tracee_status()?;
        status.peek_user(offset)
    }

    /// Writes one word in the tracee's USER area.
    ///
    /// # Errors
    ///
    /// Returns `ESRCH` if this thread is not ptrace-stopped.
    #[cfg(target_arch = "x86_64")]
    pub(crate) fn ptrace_poke_user(&self, offset: usize, value: usize) -> Result<()> {
        let status = self.get_tracee_status()?;
        status.poke_user(offset, value)
    }

    /// Reads one word from the tracee's memory.
    ///
    /// # Errors
    ///
    /// Returns `ESRCH` if this thread is not ptrace-stopped.
    pub(crate) fn ptrace_peek_data(&self, addr: usize) -> Result<usize> {
        let status = self.get_tracee_status()?;
        status.peek_data(self.weak_process(), addr)
    }

    /// Writes one word to the tracee's memory.
    ///
    /// # Errors
    ///
    /// Returns `ESRCH` if this thread is not ptrace-stopped.
    pub(crate) fn ptrace_poke_data(&self, addr: usize, value: usize) -> Result<()> {
        let status = self.get_tracee_status()?;
        status.poke_data(self.weak_process(), addr, value)
    }

    /// Sets ptrace options for this thread.
    ///
    /// # Errors
    ///
    /// Returns `ESRCH` if this thread is not ptrace-stopped.
    pub(crate) fn ptrace_set_options(&self, options: PtraceOptions) -> Result<()> {
        let status = self.get_tracee_status()?;
        status.set_options(options)
    }

    /// Gets the event of the last ptrace-stop,
    /// if it is a ptrace-event-stop.
    ///
    /// # Errors
    ///
    /// Returns `ESRCH` if this thread is not ptrace-stopped.
    pub(crate) fn ptrace_get_event(&self) -> Result<Option<PtraceEvent>> {
        let status = self.get_tracee_status()?;
        status.get_event()
    }

    /// Gets the signal info of this thread for ptrace.
    ///
    /// # Errors
    ///
    /// Returns `ESRCH` if this thread is not ptrace-stopped.
    pub(crate) fn ptrace_get_siginfo(&self) -> Result<siginfo_t> {
        let status = self.get_tracee_status()?;
        status.get_siginfo()
    }

    /// Returns the tracee status of this thread if it has ever been traced.
    ///
    /// # Errors
    ///
    /// Returns `ESRCH` if this thread has never been traced.
    fn get_tracee_status(&self) -> Result<&TraceeStatus> {
        self.tracee_status
            .get()
            .ok_or_else(|| errno!(ESRCH, "the thread has never been traced"))
    }
}

impl PosixThread {
    /// Attaches this tracer to the given tracee.
    ///
    /// # Errors
    ///
    /// Returns `EPERM` if the tracee has already exited or is already being traced.
    ///
    /// # Panics
    ///
    /// Panics if `tracer_thread` and `self` do not point to the same thread,
    /// or if `tracee_thread` is not a POSIX thread.
    pub(crate) fn attach_to(
        &self,
        tracer_thread: &Arc<Thread>,
        tracee_thread: Arc<Thread>,
    ) -> Result<()> {
        debug_assert!(core::ptr::eq(
            tracer_thread.as_posix_thread().unwrap(),
            self
        ));

        let tracees = self.tracees.call_once(|| Mutex::new(BTreeMap::new()));

        // Lock order: PID table (if held) -> tracer.tracees -> tracee.tracee_status
        let mut tracees = tracees.lock();
        if tracer_thread.is_exited() {
            // Pretend that the tracer immediately detaches the tracee,
            // if the tracer has already exited.
            // Reference: <https://elixir.bootlin.com/linux/v6.16.5/source/kernel/ptrace.c#L496-L498>
            return Ok(());
        }

        let tracee = tracee_thread.as_posix_thread().unwrap();
        let process = tracee.process();
        tracee.set_tracer(Arc::downgrade(tracer_thread), &tracee_thread)?;

        tracees.insert(
            tracee.tid(),
            Tracee {
                thread: tracee_thread,
                process,
            },
        );

        Ok(())
    }

    /// Returns the tracee map of this thread if it is a tracer.
    pub(in crate::process) fn tracees(&self) -> Option<&Mutex<BTreeMap<Tid, Tracee>>> {
        self.tracees.get()
    }

    /// Returns the tracee with the given tid, if it is being traced by this thread.
    ///
    /// # Errors
    ///
    /// Returns `ESRCH` if there is no tracee with the given tid.
    pub(crate) fn get_tracee(&self, tid: Tid) -> Result<Arc<Thread>> {
        self.tracees()
            .and_then(|tracees| tracees.lock().get(&tid).map(|tracee| tracee.thread.clone()))
            .ok_or_else(|| errno!(ESRCH, "no such tracee"))
    }

    /// Clears all tracees of this tracer on exit.
    pub(in crate::process) fn clear_tracees(&self) {
        let Some(tracees) = self.tracees() else {
            return;
        };

        let tracer_process = self.weak_process().upgrade();
        let tracees = core::mem::take(&mut *tracees.lock());
        for Tracee { thread, process } in tracees.into_values() {
            let tracee = thread.as_posix_thread().unwrap();
            let mut is_zombie = false;
            let mut needs_kill = false;
            tracee.detach_tracer_with(|state| {
                needs_kill = state.options.contains(PtraceOptions::PTRACE_O_EXITKILL);
                is_zombie = process.status().is_zombie();
            });

            if is_zombie && Arc::ptr_eq(&process.main_thread(), &thread) {
                if let Some(parent) = tracer_process.as_ref()
                    && process.parent().pid() == parent.pid()
                {
                    // `exit_process` already sent the child-death signal to the parent
                    // because the tracer was in the parent process; just wake any
                    // sibling waiters now that the tracee is detached.
                    parent.children_wait_queue().wake_all();
                } else {
                    exit::send_child_death_signal(&process);
                }
            }
            if needs_kill {
                tracee.enqueue_signal(Box::new(KernelSignal::new(SIGKILL)));
            }
        }
    }
}

/// A tracee entry tracked by a tracer.
///
/// Holds a strong reference to the tracee's [`Process`] so an exited non-leader
/// tracee remains waitable even if its real parent reaps the process first.
pub(in crate::process) struct Tracee {
    pub(in crate::process) thread: Arc<Thread>,
    pub(in crate::process) process: Arc<Process>,
}

pub(super) struct TraceeStatus {
    is_stopped: AtomicBool,
    state: Mutex<TraceeState>,
}

impl TraceeStatus {
    pub(super) fn new() -> Self {
        Self {
            is_stopped: AtomicBool::new(false),
            state: Mutex::new(TraceeState::new()),
        }
    }

    fn tracer(&self) -> Option<Arc<Thread>> {
        self.state.lock().tracer()
    }

    fn with_tracer(&self, f: impl FnOnce(Option<&Arc<Thread>>)) {
        let state = self.state.lock();
        let tracer = state.tracer();
        f(tracer.as_ref());
    }

    fn set_tracer(&self, tracer: Weak<Thread>, tracee_thread: &Thread) -> Result<()> {
        let mut state = self.state.lock();
        if tracee_thread.is_exited() {
            return Err(errno!(EPERM, "the tracee has exited"));
        }
        if state.tracer().is_some() {
            return Err(errno!(EPERM, "the thread is already being traced"));
        }
        state.tracer = tracer;

        Ok(())
    }

    fn detach_tracer_with<F>(&self, detach_callback: F)
    where
        F: FnOnce(&TraceeState),
    {
        // Hold the lock first to avoid race conditions.
        let mut state = self.state.lock();

        detach_callback(&state);
        state.tracer = Weak::new();
        state.options = PtraceOptions::empty();
        #[cfg(target_arch = "x86_64")]
        {
            if let Some(arch_state) = state.arch_state.as_mut() {
                arch_state.disable_single_step();
            }
        }
        state.is_tracing_syscall = false;
        self.is_stopped.store(false, Ordering::Relaxed);
    }

    fn ptrace_stop(
        &self,
        signal: DequeuedSignal,
        ctx: &Context,
        user_ctx: &mut UserContext,
    ) -> PtraceStopResult {
        #[cfg(not(target_arch = "x86_64"))]
        let _ = user_ctx;

        // Hold the lock first to avoid race conditions.
        let state = self.state.lock();

        let Some(tracer) = state.tracer() else {
            return PtraceStopResult::NotTraced(Some(signal));
        };

        let wait_status = PtraceWaitStatus::from_signal(signal.signal().num());

        self.do_ptrace_stop(state, tracer, signal, wait_status, None, ctx, user_ctx)
    }

    fn ptrace_may_stop_on(&self, event: PtraceEvent, ctx: &Context, user_ctx: &mut UserContext) {
        // Hold the lock first to avoid race conditions.
        let state = self.state.lock();

        let Some(tracer) = state.tracer() else {
            return;
        };

        if !state.options.contains(event.option()) {
            // If the PTRACE_O_TRACEEXEC option is not in effect, all successful
            // calls to execve(2) by the traced process will cause it to be sent
            // a SIGTRAP signal, giving the parent a chance to gain control
            // before the new program begins execution.
            //
            // Reference: <https://man7.org/linux/man-pages/man2/ptrace.2.html>
            if matches!(&event, PtraceEvent::Exec(_)) {
                ctx.posix_thread
                    .enqueue_signal(Box::new(UserSignal::new_kill(SIGTRAP, ctx)));
            }
            return;
        }

        let siginfo = event.siginfo(ctx);
        let signal = Box::new(RawSignal::new(siginfo));
        let signal = DequeuedSignal::FromThread(signal);
        let wait_status = PtraceWaitStatus::from_event(&event);

        self.do_ptrace_stop(
            state,
            tracer,
            signal,
            wait_status,
            Some(event),
            ctx,
            user_ctx,
        );
    }

    fn ptrace_may_stop_on_syscall(
        &self,
        ctx: &Context,
        user_ctx: &mut UserContext,
    ) -> PtraceStopResult {
        let state = self.state.lock();

        let Some(tracer) = state.tracer() else {
            return PtraceStopResult::NotTraced(None);
        };
        if !state.is_tracing_syscall {
            return PtraceStopResult::NotTraced(None);
        }

        let siginfo = util::syscall_stop_siginfo(&state.options, ctx);
        let signal = Box::new(RawSignal::new(siginfo));
        let signal = DequeuedSignal::FromThread(signal);
        let wait_status = PtraceWaitStatus::from_syscall(&state.options);

        self.do_ptrace_stop(state, tracer, signal, wait_status, None, ctx, user_ctx)
    }

    #[expect(clippy::too_many_arguments)]
    fn do_ptrace_stop(
        &self,
        mut state: MutexGuard<'_, TraceeState>,
        tracer: Arc<Thread>,
        signal: DequeuedSignal,
        wait_status: PtraceWaitStatus,
        event: Option<PtraceEvent>,
        ctx: &Context,
        user_ctx: &mut UserContext,
    ) -> PtraceStopResult {
        #[cfg(not(target_arch = "x86_64"))]
        let _ = user_ctx;

        debug_assert!(!self.is_ptrace_stopped());

        state.signal.stop(signal, wait_status);
        state.event = event;
        #[cfg(target_arch = "x86_64")]
        {
            state.arch_state = Some(arch_ptrace::PtraceState::new(
                user_ctx,
                ctx.thread_local.supp_user_context(),
                ctx.thread_local.orig_syscall_ret(),
            ));
        }
        self.is_stopped.store(true, Ordering::Relaxed);
        drop(state);

        let tracer = tracer.as_posix_thread().unwrap();
        tracer.enqueue_signal(Box::new(RawSignal::new({
            let mut siginfo = siginfo_t::new(SIGCHLD, CLD_TRAPPED);
            siginfo.set_pid_uid_by(ctx);
            siginfo
        })));
        if let Some(process) = tracer.weak_process().upgrade() {
            process.children_wait_queue().wake_all();
        }

        let waiter = Waiter::new_pair().0;
        if waiter
            .pause_until_by(
                || (!self.is_ptrace_stopped()).then_some(()),
                PauseReason::StopByPtrace,
            )
            .is_err()
        {
            // A `SIGKILL` interrupts this ptrace-stop.
            let mut state = self.state.lock();
            state.signal.clear();
            state.event = None;
            #[cfg(target_arch = "x86_64")]
            {
                state.arch_state = None;
            }
            state.is_tracing_syscall = false;
            self.is_stopped.store(false, Ordering::Relaxed);
            return PtraceStopResult::Interrupted;
        };

        let mut state = self.state.lock();
        let signal = state.signal.clear();
        state.event = None;

        #[cfg(target_arch = "x86_64")]
        {
            let arch_state = state.arch_state.take().unwrap();
            ctx.thread_local
                .set_orig_syscall_ret(arch_state.orig_syscall_ret());
            arch_state.restore(user_ctx, ctx.thread_local.supp_user_context());
        }

        PtraceStopResult::Continued(signal)
    }

    fn needs_clone_stop(&self, clone_args: &CloneArgs) -> bool {
        let state = self.state.lock();
        if state.tracer().is_none() {
            return false;
        }
        let options = state.options;

        if clone_args.flags.contains(CloneFlags::CLONE_VFORK) {
            return options.contains(PtraceOptions::PTRACE_O_TRACEVFORK)
                || options.contains(PtraceOptions::PTRACE_O_TRACEVFORKDONE);
        }

        if clone_args.exit_signal == Some(SIGCHLD) {
            return options.contains(PtraceOptions::PTRACE_O_TRACEFORK);
        }

        options.contains(PtraceOptions::PTRACE_O_TRACECLONE)
    }

    fn is_ptrace_stopped(&self) -> bool {
        self.is_stopped.load(Ordering::Relaxed)
    }

    fn check_ptrace_stopped(&self, _state_guard: &MutexGuard<'_, TraceeState>) -> Result<()> {
        if self.is_ptrace_stopped() {
            Ok(())
        } else {
            Err(errno!(ESRCH, "the thread is not ptrace-stopped"))
        }
    }

    fn wait(&self, options: WaitOptions) -> Option<PtraceWaitStatus> {
        // Hold the lock first to avoid race conditions.
        let mut state = self.state.lock();

        // Avoid the race with `detach_tracer` or `resume` in between.
        if !self.is_ptrace_stopped() {
            return None;
        }

        state.signal.wait(options)
    }

    fn resume(&self, request: PtraceContRequest, ctx: &Context) -> Result<()> {
        // Hold the lock first to avoid race conditions.
        let mut state = self.state.lock();
        self.check_ptrace_stopped(&state)?;

        if let Some(sig_num) = request.sig_num() {
            let signal = Box::new(UserSignal::new_kill(sig_num, ctx));
            state.signal.inject(signal);
        } else {
            state.signal.clear();
        }

        #[cfg(target_arch = "x86_64")]
        {
            let arch_state = state.arch_state.as_mut().unwrap();
            if matches!(request, PtraceContRequest::SingleStep(_)) {
                arch_state.enable_single_step();
            } else {
                arch_state.disable_single_step();
            }
        }

        state.is_tracing_syscall = matches!(request, PtraceContRequest::Syscall(_));

        self.is_stopped.store(false, Ordering::Relaxed);

        Ok(())
    }

    #[cfg(target_arch = "x86_64")]
    fn get_regs(&self) -> Result<arch_ptrace::CUserRegsStruct> {
        // Hold the lock first to avoid race conditions.
        let state = self.state.lock();
        self.check_ptrace_stopped(&state)?;

        Ok(state.arch_state.as_ref().unwrap().get_user_regs())
    }

    #[cfg(target_arch = "x86_64")]
    fn set_regs(&self, regs: arch_ptrace::CUserRegsStruct) -> Result<()> {
        // Hold the lock first to avoid race conditions.
        let mut state = self.state.lock();
        self.check_ptrace_stopped(&state)?;

        state.arch_state.as_mut().unwrap().set_user_regs(regs)
    }

    #[cfg(target_arch = "x86_64")]
    fn get_regset(&self, regset: arch_ptrace::Regset, writer: &mut VmWriter) -> Result<()> {
        let state = self.state.lock();
        self.check_ptrace_stopped(&state)?;

        state
            .arch_state
            .as_ref()
            .unwrap()
            .get_regset(regset, writer)
    }

    #[cfg(target_arch = "x86_64")]
    fn set_regset(&self, regset: arch_ptrace::Regset, reader: &mut VmReader) -> Result<()> {
        let mut state = self.state.lock();
        self.check_ptrace_stopped(&state)?;

        state
            .arch_state
            .as_mut()
            .unwrap()
            .set_regset(regset, reader)
    }

    #[cfg(target_arch = "x86_64")]
    fn peek_user(&self, offset: usize) -> Result<usize> {
        // Hold the lock first to avoid race conditions.
        let state = self.state.lock();
        self.check_ptrace_stopped(&state)?;
        state.arch_state.as_ref().unwrap().peek_user(offset)
    }

    #[cfg(target_arch = "x86_64")]
    fn poke_user(&self, offset: usize, value: usize) -> Result<()> {
        // Hold the lock first to avoid race conditions.
        let mut state = self.state.lock();
        self.check_ptrace_stopped(&state)?;
        state.arch_state.as_mut().unwrap().poke_user(offset, value)
    }

    fn peek_data(&self, process: &Weak<Process>, addr: usize) -> Result<usize> {
        // Hold the lock first to avoid race conditions.
        let state = self.state.lock();
        self.check_ptrace_stopped(&state)?;

        let process = process.upgrade().unwrap();
        let vmar_guard = process.lock_vmar();
        let Some(vmar) = vmar_guard.as_ref() else {
            return Err(errno!(EIO, "the process has exited"));
        };

        let mut value = [0u8; size_of::<usize>()];
        let mut writer = VmWriter::from(value.as_mut_slice()).to_fallible();
        match vmar.read_alien(addr, &mut writer) {
            Ok(bytes) if bytes == value.len() => Ok(usize::from_ne_bytes(value)),
            _ => Err(errno!(EIO, "failed to read tracee memory")),
        }
    }

    fn poke_data(&self, process: &Weak<Process>, addr: usize, value: usize) -> Result<()> {
        // Hold the lock first to avoid race conditions.
        let state = self.state.lock();
        self.check_ptrace_stopped(&state)?;

        let process = process.upgrade().unwrap();
        let vmar_guard = process.lock_vmar();
        let Some(vmar) = vmar_guard.as_ref() else {
            return Err(errno!(EIO, "the process has exited"));
        };

        let value = value.to_ne_bytes();
        let mut reader = VmReader::from(value.as_slice()).to_fallible();
        match vmar.write_alien(addr, &mut reader) {
            Ok(bytes) if bytes == value.len() => Ok(()),
            _ => Err(errno!(EIO, "failed to write tracee memory")),
        }
    }

    fn set_options(&self, options: PtraceOptions) -> Result<()> {
        // Hold the lock first to avoid race conditions.
        let mut state = self.state.lock();
        self.check_ptrace_stopped(&state)?;

        state.options = options;
        Ok(())
    }

    fn get_event(&self) -> Result<Option<PtraceEvent>> {
        // Hold the lock first to avoid race conditions.
        let state = self.state.lock();
        self.check_ptrace_stopped(&state)?;

        Ok(state.event.clone())
    }

    fn get_siginfo(&self) -> Result<siginfo_t> {
        // Hold the lock first to avoid race conditions.
        let state = self.state.lock();
        self.check_ptrace_stopped(&state)?;

        Ok(state.signal.get().unwrap().to_info())
    }
}

struct TraceeState {
    tracer: Weak<Thread>,
    /// The signal associated with the current ptrace-stop and later signal delivery.
    signal: StopDeliverySignal,
    /// The event associated with the current ptrace-event-stop.
    event: Option<PtraceEvent>,
    /// The configured ptrace options.
    options: PtraceOptions,
    /// Whether the tracee should stop at the next syscall enter or exit.
    is_tracing_syscall: bool,
    /// Architecture-specific register state captured at the current ptrace-stop.
    #[cfg(target_arch = "x86_64")]
    arch_state: Option<arch_ptrace::PtraceState>,
}

impl TraceeState {
    fn new() -> Self {
        Self {
            tracer: Weak::new(),
            signal: StopDeliverySignal::default(),
            event: None,
            options: PtraceOptions::empty(),
            is_tracing_syscall: false,
            #[cfg(target_arch = "x86_64")]
            arch_state: None,
        }
    }

    fn tracer(&self) -> Option<Arc<Thread>> {
        self.tracer.upgrade()
    }
}
