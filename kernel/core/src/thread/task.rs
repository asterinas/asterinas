// SPDX-License-Identifier: MPL-2.0

use ostd::{
    arch::cpu::context::UserContext,
    irq::DisabledLocalIrqGuard,
    mm::VmIo,
    sync::Waiter,
    task::{Task, TaskOptions},
    user::{ReturnReason, UserContextApi, UserMode, UserModeHooks},
};

use super::{Thread, oops};
use crate::{
    context::current_userspace,
    cpu::LinuxAbi,
    prelude::*,
    process::{
        posix_thread::{AsPosixThread, FIRST_POSIX_TID, ThreadLocal, ptrace::SyscallStop},
        signal::{
            HandlePendingSignal, PauseReason, handle_pending_signal,
            handle_pending_signal_after_syscall,
        },
    },
    syscall::{SyscallOutcome, handle_syscall},
    thread::{AsThread, exception::handle_exception},
    vm::vmar::is_userspace_vaddr,
};

/// create new task with userspace and parent process
pub(crate) fn create_new_user_task(
    user_ctx: Box<UserContext>,
    thread_ref: Arc<Thread>,
    thread_local: ThreadLocal,
) -> Task {
    let user_task_entry = move |user_ctx: UserContext| {
        let current_task = Task::current().unwrap();
        let current_thread = current_task.as_thread().unwrap();
        let current_posix_thread = current_thread.as_posix_thread().unwrap();
        let current_thread_local = current_task.as_thread_local().unwrap();
        let current_process = current_posix_thread.process();
        let (stop_waiter, _) = Waiter::new_pair();

        let mut user_mode = UserMode::new(user_ctx);
        debug!(
            "task entry: rip = {:#x}, rsp = {:#x}, rax = {:#x}",
            user_mode.context().instruction_pointer(),
            user_mode.context().stack_pointer(),
            user_mode.context().syscall_ret(),
        );

        // The `clone` syscall may require the child process to write its thread TID to the
        // specified address. Make sure that the store operation completes before we return control
        // to user space in the child process.
        let child_tid_ptr = current_thread_local.set_child_tid().get();
        if is_userspace_vaddr(child_tid_ptr) {
            // At this point, we can do almost nothing if the address is not valid and the store
            // operation fails. So we ignore the error here.
            let _ = current_userspace!().write_val(child_tid_ptr, &current_posix_thread.tid());
        }

        let ctx = Context {
            process: current_process,
            thread_local: current_thread_local,
            posix_thread: current_posix_thread,
            thread: current_thread.as_ref(),
            task: &current_task,
        };

        // The startup method is only executed when the first user thread starts up.
        if ctx.posix_thread.tid() == FIRST_POSIX_TID {
            crate::init::on_first_process_startup(&ctx);
        }

        if current_thread.is_exited() {
            return;
        }

        // Execute the user code
        user_mode.loop_with_until(&ctx, |ctx, return_reason, user_ctx| {
            let mut outcome = SyscallOutcome::InspectRegisters;
            // Handle user events
            match return_reason {
                ReturnReason::UserException => {
                    let exception = user_ctx.take_exception().unwrap();
                    ctx.thread_local.set_orig_syscall_ret(None);
                    handle_exception(ctx, user_ctx, exception)
                }
                ReturnReason::UserSyscall => {
                    let number = user_ctx.syscall_num();
                    ctx.thread_local
                        .set_orig_syscall_ret(Some(user_ctx.syscall_ret()));

                    let res = ctx.posix_thread.ptrace_may_stop_on_syscall(ctx, user_ctx);
                    if res != SyscallStop::Interrupted {
                        let number = if res == SyscallStop::Skipped {
                            number
                        } else {
                            user_ctx.syscall_num()
                        };
                        let result = handle_syscall(ctx, user_ctx, number);
                        let exit = ctx.posix_thread.ptrace_may_stop_on_syscall(ctx, user_ctx);
                        if exit == SyscallStop::Skipped {
                            outcome = result;
                        }
                    }
                }
                ReturnReason::KernelEvent => {
                    ctx.thread_local.set_orig_syscall_ret(None);
                }
            };

            // Exit if the thread terminates
            if ctx.thread.is_exited() {
                return true;
            }

            // Handle signals
            handle_pending_signal_after_syscall(user_ctx, ctx, outcome);
            if ctx.thread.is_exited() {
                return true;
            }

            // Handle signals while the thread is stopped
            // FIXME: Currently, we handle all signals when the process is stopped.
            // However, when the process is stopped, at least signals with user-provided handlers
            // should not be handled; these signals should only be handled when the process is continued.
            // Certain signals, such as SIGKILL, should be handled even if the process is stopped.
            // We need to further investigate Linux behavior regarding which signals should be handled
            // when the thread is stopped.
            while ctx.process.is_stopped() {
                let _ = stop_waiter.pause_until_by(
                    || (!ctx.process.is_stopped()).then_some(()),
                    // We currently do not support ptrace.
                    PauseReason::StopBySignal,
                );
                handle_pending_signal(user_ctx, ctx);
                if ctx.thread.is_exited() {
                    return true;
                }
            }

            false
        });
    };

    let user_task_func = move || user_task_entry(*user_ctx);

    TaskOptions::new(move || {
        // TODO: If a kernel "oops" is caught, we should kill the entire
        // process rather than just ending the thread.
        let _ = oops::catch_panics_as_oops(user_task_func);
    })
    .data(thread_ref)
    .local_data(thread_local)
    .build()
    .expect("spawn task failed")
}

impl UserModeHooks for Context<'_> {
    fn has_kernel_event(&self) -> bool {
        self.has_pending()
    }

    fn pre_user_run(&self, guard: &DisabledLocalIrqGuard) {
        self.thread_local
            .supp_user_context()
            .before_user_exec(guard);
    }
}
