// SPDX-License-Identifier: MPL-2.0

use core::num::NonZeroU64;

use ostd::{arch::cpu::context::UserContext, mm::VmIo};

use super::SyscallReturn;
use crate::{
    prelude::*,
    process::{CloneArgs, CloneFlags, clone_child, signal::sig_num::SigNum},
    vm::vmar::is_userspace_vaddr,
};

pub(super) fn sys_clone(
    clone_flags: u64,
    new_sp: u64,
    parent_tidptr: Vaddr,
    arg4: u64,
    arg5: u64,
    ctx: &Context,
    parent_context: &UserContext,
) -> Result<SyscallReturn> {
    // Linux passes the TLS pointer before the child TID pointer on RISC-V and AArch64.
    #[cfg(any(target_arch = "riscv64", target_arch = "aarch64"))]
    let (child_tidptr, tls) = (arg5 as Vaddr, arg4);
    #[cfg(any(target_arch = "x86_64", target_arch = "loongarch64"))]
    let (child_tidptr, tls) = (arg4 as Vaddr, arg5);

    let args = CloneArgs::for_clone(clone_flags, parent_tidptr, child_tidptr, tls, new_sp)?;
    debug!("clone args = {:x?}", args);

    let child_pid = clone_child(ctx, parent_context, args)?;
    Ok(SyscallReturn::Return(child_pid as _))
}

pub(super) fn sys_clone3(
    clong_args_addr: Vaddr,
    size: usize,
    ctx: &Context,
    parent_context: &UserContext,
) -> Result<SyscallReturn> {
    debug!(
        "clone args addr = 0x{:x}, size = 0x{:x}",
        clong_args_addr, size
    );

    const CLONE_ARGS_SIZE_VER0: usize = 64;
    if size < CLONE_ARGS_SIZE_VER0 {
        return Err(errno!(EINVAL, "the size is too small"));
    }
    if size > PAGE_SIZE {
        return Err(errno!(E2BIG, "the size is too large"));
    }

    let clone_args = {
        let user_space = ctx.user_space();

        // Fields that the given size does not cover are zero, as with Linux's
        // `copy_struct_from_user()`.
        let mut buf = [0u8; size_of::<Clone3Args>()];
        let base_len = size.min(size_of::<Clone3Args>());
        user_space.read_bytes(clong_args_addr, &mut buf[..base_len])?;

        // A size larger than the argument struct is allowed if the extra bytes are
        // readable and zero.
        if size > buf.len() {
            let mut extra = vec![0u8; size - buf.len()];
            user_space.read_bytes(clong_args_addr + buf.len(), &mut extra)?;
            if extra.iter().any(|byte| *byte != 0) {
                return Err(errno!(EINVAL, "the extra bytes are not zero"));
            }
        }

        let args = Clone3Args::from_bytes(&buf);
        debug!("clone3 args = {:x?}", args);
        CloneArgs::try_from(args)?
    };
    debug!("clone args = {:x?}", clone_args);

    let child_pid = clone_child(ctx, parent_context, clone_args)?;
    debug!("child pid = {}", child_pid);
    Ok(SyscallReturn::Return(child_pid as _))
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
struct Clone3Args {
    /// Flags bit mask
    flags: u64,
    /// Where to store PID file descriptor
    pidfd: u64,
    /// Where to store child TID in child's memory
    child_tid: u64,
    ///  Where to store child TID in parent's memory
    parent_tid: u64,
    /// Signal to deliver to parent on child termination
    exit_signal: u64,
    /// Pointer to lowest byte of stack
    stack: u64,
    /// Size of stack
    stack_size: u64,
    /// Location of new TLS
    tls: u64,
    /// Pointer to a pid_t array
    set_tid: u64,
    /// Number of elements in set_tid
    set_tid_size: u64,
    /// File descriptor for target cgroup of child
    cgroup: u64,
}

impl TryFrom<Clone3Args> for CloneArgs {
    type Error = Error;

    fn try_from(value: Clone3Args) -> Result<Self> {
        // TODO: Deal with set_tid, set_tid_size, cgroup
        if value.set_tid != 0 || value.set_tid_size != 0 {
            warn!("set_tid is not supported");
        }
        if value.cgroup != 0 {
            warn!("cgroup is not supported");
        }

        // This checks arguments only for the `clone3()` system call.
        // Reference: <https://elixir.bootlin.com/linux/v6.16.9/source/kernel/fork.c#L2843-L2869>.

        let flags = CloneFlags::from_bits(value.flags as u32)
            .ok_or_else(|| errno!(EINVAL, "invalid clone flags"))?;
        let exit_signal = if value.exit_signal == 0 {
            None
        } else {
            let exit_signal = u8::try_from(value.exit_signal)
                .ok()
                .and_then(|exit_signal| SigNum::try_from(exit_signal).ok())
                .ok_or_else(|| errno!(EINVAL, "invalid exit signal"))?;
            Some(exit_signal)
        };
        if flags.intersects(CloneFlags::CLONE_PARENT | CloneFlags::CLONE_THREAD)
            && exit_signal.is_some()
        {
            return Err(errno!(
                EINVAL,
                "`CLONE_PARENT` and  `CLONE_THREAD` cannot be used if the exit signal is specified"
            ));
        }

        let (stack, stack_size) = match (
            NonZeroU64::new(value.stack),
            NonZeroU64::new(value.stack_size),
        ) {
            (Some(_), None) | (None, Some(_)) => {
                return Err(errno!(
                    EINVAL,
                    "the stack and the stack size must be specified together"
                ));
            }
            (Some(stack), Some(stack_size))
                if !is_userspace_vaddr(stack.get() as Vaddr)
                    || stack
                        .checked_add(stack_size.get() - 1)
                        .is_none_or(|stack_end| !is_userspace_vaddr(stack_end.get() as Vaddr)) =>
            {
                return Err(errno!(EINVAL, "the stack address is not in the userspace"));
            }
            vals => vals,
        };

        Ok(Self {
            flags,
            pidfd: Some(value.pidfd as Vaddr),
            child_tid: value.child_tid as _,
            parent_tid: Some(value.parent_tid as _),
            exit_signal,
            stack,
            stack_size,
            tls: value.tls,
            _set_tid: Some(value.set_tid),
            _set_tid_size: Some(value.set_tid_size),
            _cgroup: Some(value.cgroup),
        })
    }
}
