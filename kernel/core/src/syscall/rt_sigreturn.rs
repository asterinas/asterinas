// SPDX-License-Identifier: MPL-2.0

use ostd::{arch::cpu::context::UserContext, mm::VmIo, user::UserContextApi};

use super::SyscallReturn;
use crate::{
    prelude::*,
    process::{posix_thread::ContextPthreadAdminApi, signal::c_types::ucontext_t},
    syscall::sigaltstack::set_new_stack,
};

pub(super) fn sys_rt_sigreturn(ctx: &Context, user_ctx: &mut UserContext) -> Result<SyscallReturn> {
    let sig_context_addr = user_ctx.stack_pointer() as Vaddr;
    debug!(
        "sys_rt_sigreturn: sig_context_addr = {:#x}",
        sig_context_addr
    );

    let ucontext = ctx.user_space().read_val::<ucontext_t>(sig_context_addr)?;

    // Read the FPU context first,
    // so that nothing is restored if the FPU context is invalid.
    //
    // FIXME: Linux sends `SIGSEGV` if the signal frame is invalid,
    // instead of returning an error.
    // Reference: <https://elixir.bootlin.com/linux/v6.17/source/arch/riscv/kernel/signal.c#L256-L265>.
    let fpu_context_addr = cfg_select! {
        target_arch = "x86_64" => ucontext.uc_mcontext.fpu_context_addr(),
        any(
            target_arch = "riscv64",
            target_arch = "loongarch64",
            target_arch = "aarch64"
        ) => {
            // In RISC-V/LoongArch64/ARM, the FPU context is placed directly after `ucontext_t` on
            // the signal stack.
            sig_context_addr + size_of::<ucontext_t>()
        }
        _ => compile_error!("unsupported target"),
    };
    let fpu_context = cfg_select! {
        target_arch = "riscv64" => crate::arch::signal::read_fpu_context_from_signal_frame(
            ctx,
            fpu_context_addr,
            user_ctx,
        )?,
        _ => {{
            let mut fpu_context = ostd::arch::cpu::context::FpuContext::new();
            ctx.user_space()
                .read_bytes(fpu_context_addr, fpu_context.as_bytes_mut())?;
            fpu_context
        }}
    };

    // Restore general-purpose registers.
    ucontext.uc_mcontext.copy_user_regs_to(user_ctx);

    // Restore signal stack settings.
    let stack = ucontext.uc_stack;
    // If the stack setting is invalid, we silently ignore the error,
    // following Linux's behavior.
    // Reference: <https://elixir.bootlin.com/linux/v6.15/source/kernel/signal.c#L4456>.
    let _ = set_new_stack(stack, ctx, user_ctx.stack_pointer());

    // Restore the FPU context.
    ctx.thread_local.supp_user_context().fpu().set(fpu_context);

    // Restore the signal mask.
    let sig_mask = ucontext.uc_sigmask;
    ctx.set_sig_mask(sig_mask.into());

    Ok(SyscallReturn::NoReturn)
}
