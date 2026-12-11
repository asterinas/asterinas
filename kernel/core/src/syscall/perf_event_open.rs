// SPDX-License-Identifier: MPL-2.0

//! Opens per-thread hardware events for cycles and retired instructions on x86-64.
//!
//! Reference: <https://man7.org/linux/man-pages/man2/perf_event_open.2.html>

use ostd::{
    cpu::{self, CpuId},
    pmu::{self, Event},
};

mod attributes;

use super::SyscallReturn;
use crate::{
    events::perf::{PerfContext, PerfEventFile, policy, to_error},
    fs::file::file_table::{FdFlags, FileTableInsert},
    prelude::*,
    process::{Process, pid_table, posix_thread::AsPosixThread},
    thread::Tid,
};
const PERF_FLAG_FD_CLOEXEC: u64 = 1 << 3;

/// Opens a standalone counting event and returns its file descriptor.
///
/// Pass a user-space `perf_event_attr` and a positive thread ID or `pid = 0` for the caller.
/// Set `cpu` to a logical CPU ID or to `-1` to follow the thread across CPUs.
/// Use `group_fd = -1` and either zero or `PERF_FLAG_FD_CLOEXEC` for `flags`.
///
/// Opening requires the requested scope and target to pass the [`policy`] checks.
/// Attaching to a running thread may wait for its CPU.
///
/// Returns `ESRCH` if the target thread is missing or has exited.
/// Unsupported event configurations return `EOPNOTSUPP`.
pub(super) fn sys_perf_event_open(
    attr_addr: Vaddr,
    pid: i32,
    cpu: i32,
    group_fd: i32,
    flags: u64,
    ctx: &Context,
) -> Result<SyscallReturn> {
    if flags & !PERF_FLAG_FD_CLOEXEC != 0 || pid < -1 || cpu < -1 || group_fd < -1 {
        return Err(errno!(EINVAL, "invalid perf_event_open arguments"));
    }
    if pid == -1 && cpu == -1 {
        return Err(errno!(
            EINVAL,
            "system-wide perf_event_open requires a valid CPU"
        ));
    }
    if pid == -1 || group_fd != -1 {
        return Err(errno!(
            EOPNOTSUPP,
            "system-wide events and event groups are unsupported"
        ));
    }

    let target_cpu = if cpu == -1 {
        None
    } else {
        Some(
            CpuId::try_from(cpu as usize)
                .map_err(|_| errno!(EINVAL, "PMU CPU number is out of range"))?,
        )
    };

    let (spec, read_format) = attributes::read_counting(attr_addr, ctx, target_cpu)?;
    policy::check_open(&spec.config, ctx.posix_thread)?;
    let target = authorize_target(pid, ctx)?;
    check_cpu_capabilities(target_cpu, spec.config.event())?;
    let event_file = Arc::new(PerfEventFile::new(
        target.context,
        target.tid,
        spec,
        target.process,
        read_format,
    )?);

    let fd_flags = if flags & PERF_FLAG_FD_CLOEXEC != 0 {
        FdFlags::CLOEXEC
    } else {
        FdFlags::empty()
    };
    let file_table = ctx.thread_local.borrow_file_table();
    let fd = file_table.lock_and_insert(event_file, fd_flags)?;
    Ok(SyscallReturn::Return(fd.into()))
}

struct AuthorizedTarget {
    context: Arc<PerfContext>,
    tid: Tid,
    process: Weak<Process>,
}

fn authorize_target(pid: i32, ctx: &Context) -> Result<AuthorizedTarget> {
    if pid == 0 {
        return Ok(AuthorizedTarget {
            context: ctx.thread.perf().clone(),
            tid: ctx.posix_thread.tid(),
            process: ctx.posix_thread.weak_process().clone(),
        });
    }
    let thread = pid_table::pid_table_mut()
        .get_thread(pid as u32)
        .ok_or_else(|| errno!(ESRCH, "the PMU target thread does not exist"))?;
    let target = thread
        .as_posix_thread()
        .ok_or_else(|| errno!(ESRCH, "the PMU target is not a POSIX thread"))?;
    policy::check_target_access(ctx.posix_thread, target.weak_process())?;
    Ok(AuthorizedTarget {
        context: thread.perf().clone(),
        tid: pid as u32,
        process: target.weak_process().clone(),
    })
}

/// Checks that the event is supported everywhere it may count.
///
/// Without a CPU filter, every CPU must support the event.
fn check_cpu_capabilities(target_cpu: Option<CpuId>, event: Event) -> Result<()> {
    let check = |cpu| {
        let caps = pmu::capabilities(cpu).map_err(to_error)?;
        if !caps.supports_event(event) {
            return Err(errno!(
                EOPNOTSUPP,
                "PMU event is unavailable on a target CPU"
            ));
        }
        Ok(())
    };
    if let Some(cpu) = target_cpu {
        return check(cpu);
    }
    cpu::all_cpus().try_for_each(check)
}
