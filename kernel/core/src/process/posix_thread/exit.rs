// SPDX-License-Identifier: MPL-2.0

use core::sync::atomic::{self, Ordering};

use ostd::{arch::cpu::context::UserContext, mm::VmIo, task::Task};

use super::{
    AsPosixThread, ThreadLocal,
    futex::{FutexVisibility, futex_wake},
    ptrace::PtraceEvent,
    robust_list,
};
use crate::{
    context::current_userspace,
    prelude::*,
    process::{
        TermStatus,
        exit::{drop_after, exit_process},
        pid_table,
        signal::{constants::SIGKILL, signals::kernel::KernelSignal},
        task_set::TaskSet,
    },
    thread::AsThread,
};

/// Exits the current POSIX thread.
///
/// # Panics
///
/// If the current thread is not a POSIX thread, this method will panic.
pub(crate) fn do_exit(term_status: TermStatus, ctx: &Context, user_ctx: &mut UserContext) {
    exit_internal(term_status, false, ctx, user_ctx);
}

/// Kills all threads and exits the current POSIX process.
///
/// # Panics
///
/// If the current thread is not a POSIX thread, this method will panic.
pub(crate) fn do_exit_group(term_status: TermStatus, ctx: &Context, user_ctx: &mut UserContext) {
    exit_internal(term_status, true, ctx, user_ctx);
}

/// Exits the current POSIX thread or process.
//
// A mutable reference to `user_ctx` is needed because exiting a traced thread
// may trigger a "exit" ptrace-event-stop, which snapshots the current user
// register state and may later restore tracer-updated registers.
fn exit_internal(
    term_status: TermStatus,
    is_exiting_group: bool,
    ctx: &Context,
    user_ctx: &mut UserContext,
) {
    let exit_code = term_status.as_u32();
    ctx.posix_thread
        .ptrace_may_stop_on(PtraceEvent::Exit(exit_code), ctx, user_ctx);

    let current_task = Task::current().unwrap();
    let current_thread = current_task.as_thread().unwrap();
    let posix_thread = current_thread.as_posix_thread().unwrap();
    let thread_local = current_task.as_thread_local().unwrap();
    let posix_process = posix_thread.process();

    {
        let mut tasks = posix_process.tasks().lock();
        let has_exited_group = tasks.has_exited_group();
        let in_evecve = tasks.in_execve();

        if is_exiting_group && !has_exited_group && !in_evecve {
            sigkill_other_threads(&current_task, &tasks);
            tasks.set_exited_group();
        }

        // According to Linux's behavior, the last thread's exit code will become the process's
        // exit code, so here we should just overwrite the old value (if any).
        if !has_exited_group && !in_evecve {
            posix_process.status().set_exit_code(exit_code);
        }

        posix_thread.set_exit_code(exit_code);

        // We should only change the thread status when running as the thread, so no race
        // conditions can occur in between.
        if current_thread.is_exited() {
            return;
        }
        current_thread.exit();
    }

    // This is put after `current_thread.exit()`,
    // so `attach_tracee` will observe that the tracer has exited while
    // holding the `tracees` lock, and can not race with `clear_tracees`.
    posix_thread.clear_tracees();

    if let Some(tracer) = posix_thread.tracer() {
        let tracer = tracer.as_posix_thread().unwrap();
        tracer.process().children_wait_queue().wake_all();
    }

    // Clean up the robust futex list before removing this task from `posix_process.tasks()`
    // and before clearing `clear_child_tid`, matching Linux thread-exit ordering where
    // robust futexes are cleaned up before `clear_child_tid` is cleared and woken. Removing
    // the task afterwards establishes a happens-before edge through the `tasks` mutex from
    // every exiting thread's robust-list cleanup to `exit_process()` and `execve`'s
    // `wait_other_threads_exit()`, while still removing the task before `wake_clear_ctid`
    // so a thread woken from `pthread_join` sees updated thread-group membership and
    // cannot observe pre-cleanup robust list state or unmap the exiting thread's TCB/TLS
    // before `wake_robust_list` reads it.
    robust_list::wake_robust_list(posix_thread, thread_local);

    // Detach `file_table` (along with `fs` and `ns_proxy`) before `remove_exited` so the
    // `posix_process.tasks()` mutex establishes a happens-before edge from every exiting
    // thread's teardown (including `wake_robust_list`) to `exit_process()` ->
    // `detach_dumpable_on_exit()` and `execve` -> `apply_exec_cred()`. A concurrent
    // `pidfd_getfd` or `get_robust_list` observing the detached or restored dumpable state
    // therefore cannot observe an exiting thread's open `file_table` or non-zero
    // `robust_list`.
    drop_after!(posix_thread.file_table().lock().take());
    drop_after!(posix_thread.fs.write().take());
    drop_after!(posix_thread.ns_proxy().lock().take());
    drop_after!(thread_local.remove_file_table());
    drop_after!(thread_local.remove_fs());
    drop_after!(thread_local.remove_ns_proxy());

    let is_last_thread = posix_process.tasks().lock().remove_exited(&current_task);

    // `VmWriter::atomic_compare_exchange` uses relaxed ordering and `wake_clear_ctid` clears
    // user memory with a plain write. When a robust futex has no waiters (or uses PI), cleanup
    // takes no futex bucket lock, so weakly-ordered architectures (AArch64/RISC-V/LoongArch)
    // could reorder clearing `clear_child_tid` ahead of robust-list reads or `FUTEX_OWNER_DIED`
    // stores. Order all robust-list cleanup accesses before `clear_child_tid` becomes zero.
    atomic::fence(Ordering::Release);

    wake_clear_ctid(thread_local);

    // According to Linux behavior, the main thread shouldn't be removed from the table until the
    // process is reaped by its parent.
    if posix_thread.tid() != posix_process.pid() {
        pid_table::pid_table_mut().remove_thread(posix_thread.tid());
    }

    // Drop the VMAR after `wake_clear_ctid`, which still accesses user memory through it.
    drop_after!(thread_local.vmar().borrow_mut().take());

    if is_last_thread {
        exit_process(&posix_process);
    }
}

/// Sends `SIGKILL` to all other threads in the current process.
pub(in crate::process) fn sigkill_other_threads(current_task: &Task, task_set: &TaskSet) {
    debug_assert!(
        task_set
            .as_slice()
            .iter()
            .any(|task| core::ptr::eq(current_task, task.as_ref()))
    );

    for task in task_set.as_slice() {
        if core::ptr::eq(current_task, task.as_ref()) {
            continue;
        }
        task.as_posix_thread()
            .unwrap()
            .enqueue_signal(Box::new(KernelSignal::new(SIGKILL)));
    }
}

/// Writes zero to `clear_child_tid` and performs a futex wake.
fn wake_clear_ctid(thread_local: &ThreadLocal) {
    let clear_ctid = thread_local.clear_child_tid().get();

    if clear_ctid == 0 {
        return;
    }

    let _ = current_userspace!()
        .write_val(clear_ctid, &0u32)
        .inspect_err(|err| debug!("exit: cannot clear the child TID: {:?}", err));
    let _ = futex_wake(clear_ctid, 1, FutexVisibility::Shared)
        .inspect_err(|err| debug!("exit: cannot wake the futex on the child TID: {:?}", err));

    thread_local.clear_child_tid().set(0);
}
