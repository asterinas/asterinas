// SPDX-License-Identifier: MPL-2.0

//! System call handlers.

#![cfg_attr(
    any(
        target_arch = "riscv64",
        target_arch = "loongarch64",
        target_arch = "aarch64"
    ),
    expect(dead_code)
)]

pub(crate) use clock_gettime::ClockId;
use ostd::arch::cpu::context::UserContext;
pub(crate) use timer_create::create_timer_for_clock;

use crate::{cpu::LinuxAbi, prelude::*};

#[cfg_attr(target_arch = "x86_64", path = "arch/x86.rs")]
#[cfg_attr(target_arch = "riscv64", path = "arch/riscv.rs")]
#[cfg_attr(target_arch = "loongarch64", path = "arch/loongarch.rs")]
#[cfg_attr(target_arch = "aarch64", path = "arch/arm.rs")]
mod arch;

mod accept;
mod access;
mod alarm;
#[cfg(target_arch = "x86_64")]
mod arch_prctl;
mod bind;
mod brk;
mod capget;
mod capset;
mod chdir;
mod chmod;
mod chown;
mod chroot;
mod clock_gettime;
mod clone;
mod close;
mod connect;
mod constants;
mod dup;
mod epoll;
mod eventfd;
mod execve;
mod exit;
mod exit_group;
mod fadvise64;
mod fallocate;
mod fcntl;
mod flock;
mod fork;
mod fsconfig;
mod fsmount;
mod fsopen;
mod fsync;
mod futex;
mod get_ioprio;
mod get_priority;
mod getcpu;
mod getcwd;
mod getdents64;
mod getegid;
mod geteuid;
mod getgid;
mod getgroups;
mod getpeername;
mod getpgid;
mod getpgrp;
mod getpid;
mod getppid;
mod getrandom;
mod getresgid;
mod getresuid;
mod getrusage;
mod getsid;
mod getsockname;
mod getsockopt;
mod gettid;
mod gettimeofday;
mod getuid;
mod getxattr;
mod inotify;
mod ioctl;
mod kill;
mod link;
mod listen;
mod listmount;
mod listxattr;
mod lseek;
mod madvise;
mod memfd_create;
mod mkdir;
mod mknod;
mod mmap;
mod mount;
mod move_mount;
mod mprotect;
mod mremap;
mod msync;
mod munmap;
mod nanosleep;
mod open;
mod pause;
mod personality;
mod pidfd_getfd;
mod pidfd_open;
mod pidfd_send_signal;
mod pipe;
mod pivot_root;
mod poll;
mod ppoll;
mod prctl;
mod pread64;
mod preadv;
mod prlimit64;
mod pselect6;
mod ptrace;
mod pwrite64;
mod pwritev;
mod read;
mod readlink;
mod reboot;
mod recvfrom;
mod recvmsg;
mod removexattr;
mod rename;
mod rmdir;
mod rt_sigaction;
mod rt_sigpending;
mod rt_sigprocmask;
mod rt_sigreturn;
mod rt_sigsuspend;
mod rt_sigtimedwait;
mod sched_affinity;
mod sched_get_priority_max;
mod sched_get_priority_min;
mod sched_getattr;
mod sched_getparam;
mod sched_getscheduler;
mod sched_setattr;
mod sched_setparam;
mod sched_setscheduler;
mod sched_yield;
mod select;
mod semctl;
mod semget;
mod semop;
mod sendfile;
mod sendmmsg;
mod sendmsg;
mod sendto;
mod set_ioprio;
mod set_priority;
mod set_robust_list;
mod set_tid_address;
mod setdomainname;
mod setfsgid;
mod setfsuid;
mod setgid;
mod setgroups;
mod sethostname;
mod setitimer;
mod setns;
mod setpgid;
mod setregid;
mod setresgid;
mod setresuid;
mod setreuid;
mod setsid;
mod setsockopt;
mod setuid;
mod setxattr;
mod shutdown;
mod sigaltstack;
mod signalfd;
mod socket;
mod socketpair;
mod stat;
mod statfs;
mod statx;
mod symlink;
mod sync;
mod sysinfo;
mod tgkill;
mod time;
mod timer_create;
mod timer_settime;
mod timerfd_create;
mod timerfd_gettime;
mod timerfd_settime;
mod truncate;
mod umask;
mod umount;
mod uname;
mod unlink;
mod unshare;
mod utimens;
mod wait4;
mod waitid;
mod write;

/// This macro is used to define syscall handler.
/// The first param is the number of parameters,
/// The second param is the function name of syscall handler,
/// The third reads an argument by index,
/// The fourth is optional, means if cpu ctx is required.
macro_rules! syscall_handler {
    (0, $fn_name: ident, $arg: ident, $ctx: expr) => {
        $fn_name($ctx)
    };
    (0, $fn_name: ident, $arg: ident, $ctx: expr, $user_ctx: expr) => {
        $fn_name($ctx, $user_ctx)
    };

    (1, $fn_name: ident, $arg: ident, $ctx: expr) => {
        $fn_name($arg(0) as _, $ctx)
    };
    (1, $fn_name: ident, $arg: ident, $ctx: expr, $user_ctx: expr) => {
        $fn_name($arg(0) as _, $ctx, $user_ctx)
    };

    (2, $fn_name: ident, $arg: ident, $ctx: expr) => {
        $fn_name($arg(0) as _, $arg(1) as _, $ctx)
    };
    (2, $fn_name: ident, $arg: ident, $ctx: expr, $user_ctx: expr) => {
        $fn_name($arg(0) as _, $arg(1) as _, $ctx, $user_ctx)
    };

    (3, $fn_name: ident, $arg: ident, $ctx: expr) => {
        $fn_name($arg(0) as _, $arg(1) as _, $arg(2) as _, $ctx)
    };
    (3, $fn_name: ident, $arg: ident, $ctx: expr, $user_ctx: expr) => {
        $fn_name($arg(0) as _, $arg(1) as _, $arg(2) as _, $ctx, $user_ctx)
    };

    (4, $fn_name: ident, $arg: ident, $ctx: expr) => {
        $fn_name($arg(0) as _, $arg(1) as _, $arg(2) as _, $arg(3) as _, $ctx)
    };
    (4, $fn_name: ident, $arg: ident, $ctx: expr, $user_ctx: expr) => {
        $fn_name(
            $arg(0) as _,
            $arg(1) as _,
            $arg(2) as _,
            $arg(3) as _,
            $ctx,
            $user_ctx,
        )
    };

    (5, $fn_name: ident, $arg: ident, $ctx: expr) => {
        $fn_name(
            $arg(0) as _,
            $arg(1) as _,
            $arg(2) as _,
            $arg(3) as _,
            $arg(4) as _,
            $ctx,
        )
    };
    (5, $fn_name: ident, $arg: ident, $ctx: expr, $user_ctx: expr) => {
        $fn_name(
            $arg(0) as _,
            $arg(1) as _,
            $arg(2) as _,
            $arg(3) as _,
            $arg(4) as _,
            $ctx,
            $user_ctx,
        )
    };

    (6, $fn_name: ident, $arg: ident, $ctx: expr) => {
        $fn_name(
            $arg(0) as _,
            $arg(1) as _,
            $arg(2) as _,
            $arg(3) as _,
            $arg(4) as _,
            $arg(5) as _,
            $ctx,
        )
    };
    (6, $fn_name: ident, $arg: ident, $ctx: expr, $user_ctx: expr) => {
        $fn_name(
            $arg(0) as _,
            $arg(1) as _,
            $arg(2) as _,
            $arg(3) as _,
            $arg(4) as _,
            $arg(5) as _,
            $ctx,
            $user_ctx,
        )
    };
}

macro_rules! dispatch_fn_inner {
    ( $arg: ident, $ctx: ident, $user_ctx: ident, $handler: ident ( args[ .. $cnt: tt ] ) ) => {
        $crate::syscall::syscall_handler!($cnt, $handler, $arg, $ctx)
    };
    ( $arg: ident, $ctx: ident, $user_ctx: ident, $handler: ident ( args[ .. $cnt: tt ] , &user_ctx ) ) => {
        $crate::syscall::syscall_handler!($cnt, $handler, $arg, $ctx, &$user_ctx)
    };
    ( $arg: ident, $ctx: ident, $user_ctx: ident, $handler: ident ( args[ .. $cnt: tt ] , &mut user_ctx ) ) => {
        // `$user_ctx` is already of type `&mut ostd::cpu::UserContext`,
        // so no need to take `&mut` again
        $crate::syscall::syscall_handler!($cnt, $handler, $arg, $ctx, $user_ctx)
    };
}

macro_rules! impl_syscall_nums_and_dispatch_fn {
    ( $( $name: ident = $num: literal => $handler: ident $args: tt );* $(;)? ) => {
        // First, define the syscall numbers
        $(
            pub(crate) const $name: u64 = $num;
        )*

        // Every registered syscall has the same ordinary POSIX wrapper ABI.
        // A function table keeps argument promotion and cold error frames out
        // of the dispatcher, including for syscalls with large stack frames.
        #[inline(never)]
        pub(crate) fn syscall_dispatch(
            syscall_number: u64,
            ctx: &crate::context::Context,
            user_ctx: &mut ostd::arch::cpu::context::UserContext,
        ) -> $crate::syscall::SyscallOutcome {
            type Handler = fn(
                u64,
                &crate::context::Context,
                &mut ostd::arch::cpu::context::UserContext,
            ) -> $crate::syscall::SyscallOutcome;

            #[cold]
            #[inline(never)]
            fn unknown(
                number: u64,
                _ctx: &crate::context::Context,
                user_ctx: &mut ostd::arch::cpu::context::UserContext,
            ) -> $crate::syscall::SyscallOutcome {
                ostd::warn!("Unimplemented syscall number: {}", number);
                let error = $crate::errno!(ENOSYS, "syscall was unimplemented");
                $crate::syscall::finish_syscall(user_ctx, Err(error))
            }

            const TABLE_LEN: usize = {
                let mut length = 0;
                $(
                    if $num >= length {
                        length = $num + 1;
                    }
                )*
                length
            };
            static TABLE: [Handler; TABLE_LEN] = {
                let mut table = [unknown as Handler; TABLE_LEN];
                let mut occupied = [false; TABLE_LEN];
                $(
                    assert!(!occupied[$num], "duplicate syscall number");
                    occupied[$num] = true;
                    table[$num] = {
                        #[inline(never)]
                        fn invoke(
                            _number: u64,
                            ctx: &crate::context::Context,
                            user_ctx: &mut ostd::arch::cpu::context::UserContext,
                        ) -> $crate::syscall::SyscallOutcome {
                            $crate::syscall::log_syscall_entry!($name);
                            let _arg = |index| $crate::cpu::LinuxAbi::syscall_arg(user_ctx, index);
                            let result = $crate::syscall::dispatch_fn_inner!(
                                _arg, ctx, user_ctx, $handler $args
                            );
                            $crate::syscall::finish_syscall(user_ctx, result)
                        }
                        invoke
                    };
                )*
                table
            };

            // Check the original u64 before narrowing to a table index.
            // Unknown numbers, including holes, retain their real number.
            if syscall_number < TABLE_LEN as u64 {
                TABLE[syscall_number as usize](syscall_number, ctx, user_ctx)
            } else {
                unknown(syscall_number, ctx, user_ctx)
            }
        }
    };
}

// Export macros to sub-modules
use dispatch_fn_inner;
use impl_syscall_nums_and_dispatch_fn;
use syscall_handler;

/// Syscall return
#[derive(Clone, Copy, Debug)]
enum SyscallReturn {
    /// return isize, this value will be used to set rax
    Return(isize),
    /// does not need to set rax
    NoReturn,
}

/// The signal path must recheck the registers after a ptrace stop.
#[derive(Clone, Copy)]
pub(crate) enum SyscallOutcome {
    Complete,
    Restart,
    InspectRegisters,
}

pub(crate) fn handle_syscall(
    ctx: &Context,
    user_ctx: &mut UserContext,
    number: usize,
) -> SyscallOutcome {
    arch::syscall_dispatch(number as u64, ctx, user_ctx)
}

// Write back the result inside the wrapper so the dispatcher only returns
// the information needed for signal delivery and syscall restart.
#[inline(always)]
fn finish_syscall(user_ctx: &mut UserContext, result: Result<SyscallReturn>) -> SyscallOutcome {
    let value = match result {
        Ok(SyscallReturn::Return(value)) => value as usize,
        Ok(SyscallReturn::NoReturn) => return SyscallOutcome::InspectRegisters,
        Err(err) => {
            debug!("syscall return error: {:?}", err);
            let errno = err.error() as i32;
            (-errno) as usize
        }
    };
    user_ctx.set_syscall_ret(value);
    if value == -(Errno::ERESTARTSYS as i32) as usize {
        SyscallOutcome::Restart
    } else {
        SyscallOutcome::Complete
    }
}

macro_rules! log_syscall_entry {
    ($syscall_name: tt) => {
        if ostd::log_enabled!(ostd::log::Level::Info) {
            $crate::syscall::log_syscall_entry_slow($syscall_name, stringify!($syscall_name));
        }
    };
}

use log_syscall_entry;

#[cold]
#[inline(never)]
fn log_syscall_entry_slow(number: u64, name: &str) {
    use crate::process::posix_thread::AsPosixThread;

    let pid = crate::current!().pid();
    let tid = crate::context::current_thread!()
        .as_posix_thread()
        .unwrap()
        .tid();
    ostd::info!("[pid={}][tid={}][id={}][{}]", pid, tid, number, name);
}
