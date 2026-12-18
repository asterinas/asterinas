// SPDX-License-Identifier: MPL-2.0

use ostd::{
    arch::cpu::context::{CpuException, FpuContext, UserContext},
    mm::VmIo,
    user::UserContextApi,
};

use crate::{
    prelude::*,
    process::signal::{SignalContext, sig_num::SigNum, signals::fault::FaultSignal},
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

// The signal-frame layout of the FPU context, which follows `ucontext_t`.
//
// Reference: <https://elixir.bootlin.com/linux/v6.17/source/arch/riscv/include/uapi/asm/ptrace.h#L79-L112>.

/// The offset of the `reserved` word, which must be zero.
const RESERVED_OFFSET: usize = 516;
/// The offset of the first extension header.
const FIRST_HDR_OFFSET: usize = 520;
/// The size of an extension header.
const HDR_SIZE: usize = 8;
/// The size of the floating-point area, i.e., `union __riscv_fp_state`.
const FP_AREA_SIZE: usize = 528;
/// The offset of `datap` in `struct __riscv_v_ext_state`.
const VECTOR_DATAP_OFFSET: usize = 40;
/// The size of `struct __riscv_v_ext_state`.
const VECTOR_CSRS_SIZE: usize = 48;

/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/arch/riscv/include/uapi/asm/sigcontext.h#L12-L16>.
const RISCV_V_MAGIC: u32 = 0x53465457;
const END_MAGIC: u32 = 0;
const END_HDR_SIZE: u32 = 0;

/// Prepares the FPU context for being written to the signal frame at `fpu_context_addr`.
///
/// This points `datap` of the vector state, if any, to the vector registers that follow it
/// in the signal frame.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/arch/riscv/kernel/signal.c#L73-L110>.
pub(crate) fn prepare_fpu_context_for_signal_frame(
    fpu_context: &mut FpuContext,
    fpu_context_addr: Vaddr,
) {
    let bytes = fpu_context.as_bytes_mut();
    let (magic, _) = read_hdr(bytes, FIRST_HDR_OFFSET);
    if magic != RISCV_V_MAGIC {
        return;
    }

    let datap_offset = FP_AREA_SIZE + VECTOR_DATAP_OFFSET;
    let datap = fpu_context_addr + FP_AREA_SIZE + VECTOR_CSRS_SIZE;
    bytes[datap_offset..datap_offset + size_of::<usize>()].copy_from_slice(&datap.to_ne_bytes());
}

/// Reads the FPU context from the signal frame at `fpu_context_addr`.
///
/// Like Linux, this validates the `reserved` word and the extension headers, and reads the
/// vector registers from where `datap` points.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/arch/riscv/kernel/signal.c#L116-L204>.
pub(crate) fn read_fpu_context_from_signal_frame(
    ctx: &Context,
    fpu_context_addr: Vaddr,
) -> Result<FpuContext> {
    let user_space = ctx.user_space();

    // Start from the current context so that the vector state is kept if the signal frame
    // does not contain it, as Linux does.
    let mut fpu_context = ctx.thread_local.supp_user_context().fpu().get();
    let bytes = fpu_context.as_bytes_mut();
    let expected_hdr = read_hdr(bytes, FIRST_HDR_OFFSET);

    user_space.read_bytes(fpu_context_addr, &mut bytes[..FP_AREA_SIZE])?;

    let reserved = &bytes[RESERVED_OFFSET..RESERVED_OFFSET + size_of::<u32>()];
    if reserved != [0; 4] {
        return Err(errno!(EINVAL, "the reserved word is not zero"));
    }

    let mut hdr_offset = FIRST_HDR_OFFSET;
    let mut hdr = read_hdr(bytes, hdr_offset);
    // Restore the header, which belongs to the layout of `FpuContext`.
    write_hdr(bytes, FIRST_HDR_OFFSET, expected_hdr);

    if hdr.0 == RISCV_V_MAGIC {
        if hdr != expected_hdr {
            return Err(errno!(EINVAL, "the vector state is invalid"));
        }

        let csrs = &mut bytes[FP_AREA_SIZE..FP_AREA_SIZE + VECTOR_CSRS_SIZE];
        user_space.read_bytes(fpu_context_addr + FP_AREA_SIZE, &mut *csrs)?;
        let datap_bytes = &mut csrs[VECTOR_DATAP_OFFSET..];
        let datap = usize::from_ne_bytes(datap_bytes.try_into().unwrap());
        datap_bytes.fill(0);

        let regs_offset = FP_AREA_SIZE + VECTOR_CSRS_SIZE;
        let regs_len = hdr.1 as usize - HDR_SIZE - VECTOR_CSRS_SIZE;
        user_space.read_bytes(datap, &mut bytes[regs_offset..regs_offset + regs_len])?;

        hdr_offset += hdr.1 as usize;
        hdr = read_user_hdr(ctx, fpu_context_addr + hdr_offset)?;
    }

    if hdr != (END_MAGIC, END_HDR_SIZE) {
        return Err(errno!(EINVAL, "the extension header is invalid"));
    }

    Ok(fpu_context)
}

fn read_hdr(bytes: &[u8], offset: usize) -> (u32, u32) {
    let field = |offset: usize| u32::from_ne_bytes(bytes[offset..offset + 4].try_into().unwrap());
    (field(offset), field(offset + 4))
}

fn write_hdr(bytes: &mut [u8], offset: usize, (magic, size): (u32, u32)) {
    bytes[offset..offset + 4].copy_from_slice(&magic.to_ne_bytes());
    bytes[offset + 4..offset + 8].copy_from_slice(&size.to_ne_bytes());
}

fn read_user_hdr(ctx: &Context, addr: Vaddr) -> Result<(u32, u32)> {
    let mut bytes = [0u8; HDR_SIZE];
    ctx.user_space().read_bytes(addr, &mut bytes[..])?;
    Ok(read_hdr(&bytes, 0))
}
