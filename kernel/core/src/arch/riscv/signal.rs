// SPDX-License-Identifier: MPL-2.0

use align_ext::AlignExt;
use ostd::{
    arch::cpu::context::{
        CpuException, CtxHdr, FpArea, FpuContext, UserContext, VectorCsrs, VectorStateMut,
    },
    mm::VmIo,
    user::UserContextApi,
};

use crate::{
    prelude::*,
    process::signal::{
        SignalContext,
        c_types::{siginfo_t, ucontext_t},
        sig_num::SigNum,
        signals::fault::FaultSignal,
    },
    thread::exception::ToFaultSignal,
};

impl SignalContext for UserContext {
    fn set_arguments(&mut self, sig_num: SigNum, siginfo_addr: usize, ucontext_addr: usize) {
        self.set_a0(sig_num.as_u8() as usize);
        self.set_a1(siginfo_addr);
        self.set_a2(ucontext_addr);
    }
}

impl ToFaultSignal for CpuException {
    fn to_fault_signal(&self, user_ctx: &UserContext) -> Option<FaultSignal> {
        use CpuException::*;

        use crate::process::signal::constants::*;

        let sepc = user_ctx.instruction_pointer() as u64;

        let (num, code, addr) = match self {
            InstructionMisaligned => (SIGBUS, BUS_ADRALN, sepc),
            InstructionFault => (SIGSEGV, SEGV_ACCERR, sepc),
            IllegalInstruction(_) => (SIGILL, ILL_ILLOPC, sepc),
            Breakpoint => (SIGTRAP, TRAP_BRKPT, sepc),
            LoadMisaligned(_) | StoreMisaligned(_) => {
                // The address should be the memory address, but Linux reports the instruction
                // address. So we follow it.
                //
                // Reference: <https://elixir.bootlin.com/linux/v7.0/source/arch/riscv/kernel/traps.c#L230-L232>
                (SIGBUS, BUS_ADRALN, sepc)
            }
            LoadFault(_) | StoreFault(_) => {
                // The address should be the memory address, but Linux reports the instruction
                // address. So we follow it.
                //
                // Reference:
                // <https://elixir.bootlin.com/linux/v7.0/source/arch/riscv/kernel/traps.c#L198-L199>
                // <https://elixir.bootlin.com/linux/v7.0/source/arch/riscv/kernel/traps.c#L252-L253>
                (SIGSEGV, SEGV_ACCERR, sepc)
            }
            SupervisorEnvCall => (SIGILL, ILL_ILLTRP, sepc),
            InstructionPageFault(addr) | LoadPageFault(addr) | StorePageFault(addr) => {
                // FIXME: The code should be `SEGV_ACCERR` for faults within an existing mapping.
                (SIGSEGV, SEGV_MAPERR, *addr as u64)
            }
            Unknown => (SIGILL, ILL_ILLTRP, sepc),

            UserEnvCall => return None,
        };

        Some(FaultSignal::new(num, code, Some(addr)))
    }
}

/// Returns the size of the FPU context in the signal frame.
///
/// Like Linux, the vector state is omitted if the thread has never used it.
/// Otherwise, the signal frame may not fit in the alternate signal stack
/// of a program that is not aware of the V extension.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/arch/riscv/kernel/signal.c#L206-L223>.
pub(crate) fn fpu_context_size_in_signal_frame(user_ctx: &UserContext) -> usize {
    if user_ctx.has_used_vector() {
        FpuContext::size_in_bytes()
    } else {
        size_of::<FpArea>()
    }
}

/// Returns the size of the signal frame that will be written for the thread.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/arch/riscv/kernel/signal.c#L206-L223>.
pub(crate) fn signal_frame_size(user_ctx: &UserContext) -> usize {
    signal_frame_size_with(fpu_context_size_in_signal_frame(user_ctx))
}

/// Returns the maximum size of the signal frame of any thread.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/arch/riscv/kernel/signal.c#L467-L476>.
pub(crate) fn max_signal_frame_size() -> usize {
    signal_frame_size_with(FpuContext::size_in_bytes())
}

/// Returns the size of the signal frame with an FPU context of `fpu_context_size` bytes.
///
/// The size includes the padding for a stack whose top is not aligned.
fn signal_frame_size_with(fpu_context_size: usize) -> usize {
    const STACK_ALIGN: usize = 16;

    let size = size_of::<siginfo_t>() + size_of::<ucontext_t>() + fpu_context_size;
    (size + STACK_ALIGN - 1).align_up(STACK_ALIGN)
}

/// Prepares the FPU context for being written to the signal frame at `fpu_context_addr`.
///
/// Only the first [`fpu_context_size_in_signal_frame`] bytes should be written.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/arch/riscv/kernel/signal.c#L73-L110>.
pub(crate) fn prepare_fpu_context_for_signal_frame(
    fpu_context: &mut FpuContext,
    fpu_context_addr: Vaddr,
    user_ctx: &UserContext,
) {
    let (fp_area, vector) = fpu_context.fp_and_vector_mut();

    if user_ctx.has_used_vector()
        && let Some(vector) = vector
    {
        // The vector registers follow the vector CSRs in the signal frame.
        vector.csrs.datap = fpu_context_addr + size_of::<FpArea>() + size_of::<VectorCsrs>();
    } else {
        fp_area.hdr = CtxHdr::END;
    }
}

/// Reads the FPU context from the signal frame at `fpu_context_addr`.
///
/// Like Linux, this validates the `reserved` word and the extension headers,
/// and reads the vector registers from where `datap` points.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/arch/riscv/kernel/signal.c#L116-L204>.
pub(crate) fn read_fpu_context_from_signal_frame(
    ctx: &Context,
    fpu_context_addr: Vaddr,
    user_ctx: &UserContext,
) -> Result<FpuContext> {
    let user_space = ctx.user_space();

    // Start from the current context,
    // so that the vector state of the signal handler is kept
    // if the signal frame does not contain the vector state.
    // Linux discards the vector state on every system call, including `rt_sigreturn`,
    // so the vector state is unspecified in this case.
    let mut fpu_context = ctx.thread_local.supp_user_context().fpu().get();
    let (fp_area, vector) = fpu_context.fp_and_vector_mut();

    // The first header belongs to the layout of `FpuContext`,
    // so it must not be overwritten by the one from user space.
    let expected_hdr = fp_area.hdr;
    *fp_area = user_space.read_val(fpu_context_addr)?;
    let mut hdr = core::mem::replace(&mut fp_area.hdr, expected_hdr);

    if fp_area.reserved != 0 {
        return Err(errno!(EINVAL, "the reserved word is not zero"));
    }

    if hdr.magic == CtxHdr::RISCV_V_MAGIC {
        let Some(vector) = vector else {
            return Err(errno!(EINVAL, "the V extension is not available"));
        };
        if !user_ctx.has_used_vector() || hdr != expected_hdr {
            return Err(errno!(EINVAL, "the vector state is invalid"));
        }

        let regs_len = vector.regs.len();
        let vector_addr = fpu_context_addr + size_of::<FpArea>();
        read_vector_state(ctx, vector_addr, vector)?;

        let next_hdr_addr = vector_addr + size_of::<VectorCsrs>() + regs_len;
        hdr = user_space.read_val(next_hdr_addr)?;
    }

    if hdr != CtxHdr::END {
        return Err(errno!(EINVAL, "the extension header is invalid"));
    }

    Ok(fpu_context)
}

/// Reads the vector state whose CSRs are at `vector_addr` in the signal frame.
fn read_vector_state(ctx: &Context, vector_addr: Vaddr, vector: VectorStateMut) -> Result<()> {
    let user_space = ctx.user_space();

    *vector.csrs = user_space.read_val(vector_addr)?;
    // `datap` is meaningful only in the signal frame.
    let datap = core::mem::take(&mut vector.csrs.datap);
    user_space.read_bytes(datap, vector.regs)?;

    Ok(())
}
