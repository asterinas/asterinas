// SPDX-License-Identifier: MPL-2.0

use core::sync::atomic::{self, Ordering};

use aster_rights::ReadWriteOp;
#[cfg(target_arch = "x86_64")]
use ostd::arch::cpu::context::{FsBase, GsBase};
use ostd::{
    arch::cpu::context::{FpuContext, UserContext},
    mm::VmIo,
    sync::Waiter,
    user::UserContextApi,
};

use super::process_vm::activate_vmar;
use crate::{
    fs::vfs::path::{Path, PerMountFlags},
    prelude::*,
    process::{
        ContextUnshareAdminApi, Credentials, Dumpable, Process,
        credentials::{ExecCred, FileCapabilities},
        pid_table,
        posix_thread::{
            self, AsPosixThread, ContextPthreadAdminApi, ThreadLocal, ThreadName,
            ptrace::PtraceEvent, sigkill_other_threads,
        },
        process_vm::{MAX_LEN_STRING_ARG, MAX_NR_STRING_ARGS, ProcessVm},
        program_loader::{ExecDumpability, ProgramToLoad, UndetectedExecutable, elf::ElfLoadInfo},
        signal::{
            HandlePendingSignal, PauseReason, SigStack,
            constants::{SIGCHLD, SIGKILL},
            signals::kernel::KernelSignal,
        },
    },
    vm::vmar::VmarHandle,
};

pub(crate) fn do_execve(
    executable: UndetectedExecutable,
    thread_name: ThreadName,
    argv_ptr_ptr: Vaddr,
    envp_ptr_ptr: Vaddr,
    ctx: &Context,
    user_context: &mut UserContext,
) -> Result<()> {
    // FIXME: A malicious user could cause a kernel panic by exhausting available memory.
    // Currently, the implementation reads up to `MAX_NR_STRING_ARGS` arguments, each up to
    // `MAX_LEN_STRING_ARG` in length, without first verifying the total combined size.
    // To prevent excessive memory allocation, a preliminary check should sum the lengths
    // of all strings to enforce a sensible overall limit.
    let argv = read_cstring_vec(argv_ptr_ptr, MAX_NR_STRING_ARGS, MAX_LEN_STRING_ARG, ctx)?;
    let envp = read_cstring_vec(envp_ptr_ptr, MAX_NR_STRING_ARGS, MAX_LEN_STRING_ARG, ctx)?;

    let fs_ref = ctx.thread_local.borrow_fs();
    let path_resolver = fs_ref.resolver().read();

    debug!(
        "file path: {:?}, argv = {:?}, envp = {:?}",
        path_resolver.make_abs_path(executable.path()).into_string(),
        argv,
        envp
    );

    let executable_path = executable.path().clone();
    let program_to_load = ProgramToLoad::from_executable(executable, &path_resolver, argv, envp)?;
    let exec_cred = prepare_exec_cred(program_to_load.elf_path(), ctx)?;

    let new_vmar = VmarHandle::new(ProcessVm::new(executable_path.clone()));
    let elf_load_info = program_to_load.load_to_vmar(&new_vmar, &path_resolver, &exec_cred)?;

    // Ensure no other thread is concurrently performing exit_group or execve.
    // If such an operation is in progress, return EAGAIN.
    let mut task_set = ctx.process.tasks().lock();
    if task_set.has_exited_group() || task_set.in_execve() {
        return Err(errno!(
            EAGAIN,
            "the process has exited or has already executed a new program"
        ));
    }
    task_set.start_execve();

    // Terminate all other threads
    sigkill_other_threads(ctx.task, &task_set);
    drop(task_set);

    let former_tid = ctx.posix_thread.tid();

    // After this point, failures in subsequent operations are fatal: the process
    // state may be left inconsistent and it can never return to user mode.

    let res = do_execve_no_return(
        ctx,
        user_context,
        thread_name,
        new_vmar,
        &elf_load_info,
        exec_cred,
    );

    if res.is_ok() {
        ctx.posix_thread
            .ptrace_may_stop_on(PtraceEvent::Exec(former_tid), ctx, user_context);
    } else {
        ctx.posix_thread
            .enqueue_signal(Box::new(KernelSignal::new(SIGKILL)));
    }

    ctx.process.tasks().lock().finish_execve();

    res
}

fn read_cstring_vec(
    array_ptr: Vaddr,
    max_string_number: usize,
    max_string_len: usize,
    ctx: &Context,
) -> Result<Vec<CString>> {
    // On Linux, argv pointer and envp pointer can be specified as NULL.
    if array_ptr == 0 {
        return Ok(Vec::new());
    }

    let mut res = Vec::new();
    let mut read_addr = array_ptr;

    let user_space = ctx.user_space();
    for _ in 0..max_string_number {
        let cstring_ptr = user_space.read_val::<usize>(read_addr)?;
        read_addr += 8;

        if cstring_ptr == 0 {
            return Ok(res);
        }

        let cstring = user_space
            .read_cstring(cstring_ptr, max_string_len)
            .map_err(|err| {
                if err.error() == Errno::ENAMETOOLONG {
                    errno!(E2BIG, "there are too many bytes in the argument")
                } else {
                    err
                }
            })?;
        res.push(cstring);
    }

    Err(errno!(E2BIG, "there are too many arguments"))
}

/// Prepares credential changes.
fn prepare_exec_cred(elf_path: &Path, ctx: &Context) -> Result<ExecCred> {
    let credentials = ctx.posix_thread.credentials();
    if elf_path
        .mount_node()
        .flags()
        .contains(PerMountFlags::NOSUID)
    {
        return credentials.prepare_exec_cred(None, None, None);
    }

    let current_user_ns_owner_uid = ctx.thread_local.borrow_user_ns().owner_uid()?;
    let file_capabilities =
        FileCapabilities::read_from_inode(elf_path.inode())?.filter(|file_capabilities| {
            file_capabilities
                .root_uid()
                .map_or(current_user_ns_owner_uid.is_root(), |root_uid| {
                    // FIXME: When creating new user namespaces is supported, compare file
                    // capability root IDs against the current namespace owner UID mapped into
                    // the initial user namespace.
                    root_uid == current_user_ns_owner_uid
                })
        });
    let elf_mode = elf_path.mode()?;
    let setuid = if elf_mode.has_set_uid() {
        Some(elf_path.owner()?)
    } else {
        None
    };
    let setgid = if elf_mode.has_set_gid() && elf_mode.is_group_executable() {
        Some(elf_path.group()?)
    } else {
        None
    };

    credentials.prepare_exec_cred(file_capabilities, setuid, setgid)
}

fn do_execve_no_return(
    ctx: &Context,
    user_context: &mut UserContext,
    thread_name: ThreadName,
    new_vmar: VmarHandle,
    elf_load_info: &ElfLoadInfo,
    exec_cred: ExecCred,
) -> Result<()> {
    let Context {
        process,
        thread_local,
        posix_thread,
        ..
    } = ctx;

    // Wait for all other threads to terminate, promote the current thread to be
    // the process's main thread if necessary, and then wake any robust futexes
    // registered in the old address space.
    //
    // On Linux, a non-main thread calling `execve` assumes the process PID before
    // the old address space is released and its robust futex list is walked, so
    // cleanup matches entries owned by the promoted TID (the process PID).
    wait_other_threads_exit(ctx)?;
    make_current_main_thread(ctx);
    posix_thread::wake_robust_list(posix_thread, thread_local);

    // Unshare the file descriptor table and close `O_CLOEXEC` descriptors before
    // `apply_exec_cred` can publish `Dumpable::User` (matching Linux `execve(2)`
    // ordering), so a concurrent `pidfd_getfd` cannot observe `Dumpable::User`
    // while sensitive `O_CLOEXEC` descriptors are still open. Keeping this outside
    // `vmar_guard` also avoids holding the VMAR mutex while dropping closed files.
    unshare_and_close_files(ctx);

    // Activate the new VMAR in the current context and apply file-capability changes,
    // while holding the process VMAR lock.
    // This prevents race conditions when checking access permissions while opening
    // `/proc/[pid]/mem` or `/proc/[pid]/maps`.
    let (vmar_guard, old_vmar) = activate_vmar(ctx, new_vmar);
    apply_exec_cred(
        process,
        &ctx.credentials_mut(),
        exec_cred,
        elf_load_info.dumpability,
    );
    drop(vmar_guard);
    drop(old_vmar);

    // After the program has been successfully loaded, the virtual memory of the current process
    // is initialized. Hence, it is necessary to clear `clear_child_tid`.
    thread_local.clear_child_tid().set(0);

    // Set up the CPU context.
    set_cpu_context(thread_local, user_context, elf_load_info);

    // If this was a vfork child, reset vfork-specific state.
    reset_vfork_child(process);

    // Set the thread name.
    *posix_thread.thread_name().lock() = thread_name;

    // Unshare and reset signal dispositions to their default actions.
    unshare_and_reset_sigdispositions(process);
    // Reset the alternate signal stack to its default state.
    *thread_local.sig_stack().borrow_mut() = SigStack::default();
    // Restore the process exit signal to SIGCHLD.
    process.set_exit_signal(SIGCHLD);

    Ok(())
}

fn wait_other_threads_exit(ctx: &Context) -> Result<()> {
    let is_main_thread = ctx.posix_thread.tid() == ctx.process.pid();

    let mut tasks = ctx.process.tasks().lock();
    loop {
        if is_main_thread {
            if tasks.as_slice().len() == 1 {
                return Ok(());
            }
        } else if tasks.as_slice().len() == 2 && tasks.has_exited_main() {
            return Ok(());
        }

        // Wait until any signal comes or any other thread exits.
        let (waiter, waker) = Waiter::new_pair();

        ctx.posix_thread
            .set_signalled_waker(waker.clone(), PauseReason::Sleep);
        if ctx.has_pending_sigkill() {
            ctx.posix_thread.clear_signalled_waker();
            return Err(errno!(EAGAIN, "the current thread has received SIGKILL"));
        }

        tasks.set_execve_waker(waker);
        drop(tasks);

        waiter.wait();

        ctx.posix_thread.clear_signalled_waker();

        tasks = ctx.process.tasks().lock();
        tasks.clear_execve_waker();
    }
}

fn make_current_main_thread(ctx: &Context) {
    let pid = ctx.process.pid();
    let old_tid = ctx.posix_thread.tid();

    // The current thread is already the main thread.
    if old_tid == pid {
        return;
    }

    // The current thread is not the main thread.

    // Lock order: PID table -> tracer.tracees -> tasks of process
    let mut pid_table = pid_table::pid_table_mut();
    let tracer = ctx.posix_thread.tracer();
    let mut tracer_tracees = tracer
        .as_ref()
        .map(|tracer| tracer.as_posix_thread().unwrap().tracees().unwrap().lock());
    let mut tasks = ctx.process.tasks().lock();

    assert!(tasks.has_exited_main());
    assert!(tasks.in_execve());
    assert_eq!(tasks.as_slice().len(), 2);
    assert!(core::ptr::eq(ctx.task, tasks.as_slice()[1].as_ref()));

    tasks.swap_main();
    ctx.posix_thread.set_main(pid);

    if let Some(tracer_tracees) = tracer_tracees.as_mut()
        && let Some(tracee) = tracer_tracees.remove(&old_tid)
    {
        tracer_tracees.insert(pid, tracee);
    }

    drop(tasks);
    drop(tracer_tracees);

    let thread = pid_table.take_thread(old_tid).unwrap();
    pid_table.replace_thread(pid, &thread);
}

fn set_cpu_context(
    thread_local: &ThreadLocal,
    user_context: &mut UserContext,
    elf_load_info: &ElfLoadInfo,
) {
    let supp = thread_local.supp_user_context();

    // Reset FPU context.
    supp.fpu().set(FpuContext::new());

    // Clear the TLS pointer.
    #[cfg(target_arch = "x86_64")]
    {
        supp.fs_base().set(FsBase::default());
        supp.gs_base().set(GsBase::default());
    }

    // Reset the user register context.
    *user_context = UserContext::default();

    // Set the new instruction pointer to the ELF entry point.
    user_context.set_instruction_pointer(elf_load_info.entry_point as _);
    debug!("entry_point: 0x{:x}", elf_load_info.entry_point);
    // Set the new user-space stack pointer.
    user_context.set_stack_pointer(elf_load_info.user_stack_top as _);
    debug!("user stack top: 0x{:x}", elf_load_info.user_stack_top);
}

/// Applies prepared credentials and updates process dumpability.
fn apply_exec_cred(
    process: &Process,
    credentials: &Credentials<ReadWriteOp>,
    exec_cred: ExecCred,
    exec_dumpability: ExecDumpability,
) {
    if exec_cred.honors_setid() {
        process.clear_parent_death_signal();
    }

    // Match Linux `execve(2)` and `prctl(2)` (`PR_SET_DUMPABLE`) semantics:
    // - Clear dumpability if the executed ELF image or its dynamic linker was unreadable
    //   or if `euid != ruid` / `egid != rgid`, and otherwise allow resetting it
    //   to `Dumpable::User`.
    // - Clear dumpability if effective or filesystem IDs change or if the new
    //   permitted capabilities are not a subset of the previous permitted set.
    let new_dumpable = {
        let old_euid = credentials.euid();
        let old_egid = credentials.egid();
        let old_fsuid = credentials.fsuid();
        let old_fsgid = credentials.fsgid();
        let old_permitted = credentials.permitted_capset();

        let is_image_dumpable = exec_dumpability == ExecDumpability::AllowUser;
        let is_real_id_matched = old_euid == exec_cred.ruid() && old_egid == exec_cred.rgid();
        let is_effective_id_unchanged = exec_cred.new_euid() == old_euid
            && exec_cred.new_egid() == old_egid
            && exec_cred.new_euid() == old_fsuid
            && exec_cred.new_egid() == old_fsgid;
        let is_permitted_subset = old_permitted.contains(exec_cred.permitted());

        if is_image_dumpable
            && is_real_id_matched
            && is_effective_id_unchanged
            && is_permitted_subset
        {
            Dumpable::User
        } else {
            Dumpable::Disable
        }
    };

    // Always detach into a new dumpable cell on `execve` so a `CLONE_VM` child
    // never mutates its parent's or sibling's dumpability in either direction.
    if new_dumpable == Dumpable::User {
        credentials.apply_exec_cred(exec_cred);
        atomic::fence(Ordering::Release);
        process.reset_dumpable_for_exec(Dumpable::User);
    } else {
        process.reset_dumpable_for_exec(Dumpable::Disable);
        atomic::fence(Ordering::Release);
        credentials.apply_exec_cred(exec_cred);
    }
}

fn reset_vfork_child(process: &Process) {
    if process.status().is_vfork_child() {
        // Resumes the parent process.
        process.status().set_vfork_child(false);
        let parent = process.parent().lock().process().upgrade().unwrap();
        parent.children_wait_queue().wake_all();
    }
}

fn unshare_and_close_files(ctx: &Context) {
    ctx.unshare_files();

    let closed_files = {
        let file_table = ctx.thread_local.borrow_file_table();
        let mut file_table_locked = file_table.write();
        file_table_locked.close_files_on_exec()
    };
    drop(closed_files);
}

fn unshare_and_reset_sigdispositions(process: &Process) {
    let mut sig_dispositions = process.sig_dispositions().lock();

    let mut new = *sig_dispositions.lock();
    new.inherit();

    *sig_dispositions = Arc::new(Mutex::new(new));
}
