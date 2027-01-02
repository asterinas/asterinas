// SPDX-License-Identifier: MPL-2.0

use ostd::{
    arch::cpu::context::{CpuException, UserContext},
    user::UserContextApi,
};

use crate::{
    process::signal::{SignalContext, sig_num::SigNum, signals::fault::FaultSignal},
    thread::exception::ToFaultSignal,
};

impl SignalContext for UserContext {
    fn set_arguments(&mut self, sig_num: SigNum, siginfo_addr: usize, ucontext_addr: usize) {
        self.set_x0(sig_num.as_u8() as usize);
        self.set_x1(siginfo_addr);
        self.set_x2(ucontext_addr);
    }
}

impl ToFaultSignal for CpuException {
    fn to_fault_signal(&self, user_ctx: &UserContext) -> Option<FaultSignal> {
        use crate::process::signal::constants::*;

        let elr = user_ctx.instruction_pointer() as u64;

        let (num, code, addr) = match self {
            CpuException::Unknown
            | CpuException::WfiInstruction
            | CpuException::FpuInstruction
            | CpuException::IllegalState
            | CpuException::SystemInstruction => (SIGILL, ILL_ILLOPC, Some(elr)),
            CpuException::InstructionAbort {
                address,
                fault_status,
            }
            | CpuException::DataAbort {
                address,
                fault_status,
                ..
            } => {
                // Derive the signal number and code from IFSC/DFSC (`ESR_EL1[5:0]`).
                // See <https://elixir.bootlin.com/linux/v7.0/source/arch/arm64/mm/fault.c#L861>.
                match fault_status {
                    // Translation faults (levels 0..=3 and level -1).
                    0b000100..=0b000111 | 0b101011 => (SIGSEGV, SEGV_MAPERR, Some(*address as u64)),
                    // Access flag faults and permission faults (levels 0..=3).
                    // FIXME: Report `SEGV_MAPERR` when the faulting address is outside any
                    // user mapping (e.g., kernel addresses accessed from EL0).
                    0b001000..=0b001111 => (SIGSEGV, SEGV_ACCERR, Some(*address as u64)),
                    // Synchronous external abort, parity/ECC error, and unsupported exclusive.
                    0b010000 | 0b011000 | 0b110101 => (SIGBUS, BUS_OBJERR, Some(*address as u64)),
                    // Alignment fault.
                    0b100001 => (SIGBUS, BUS_ADRALN, Some(*address as u64)),
                    // Address size faults, translation table walk aborts, and unknown codes.
                    _ => (SIGKILL, SI_KERNEL, None),
                }
            }
            CpuException::PcAlignmentFault => (SIGBUS, BUS_ADRALN, Some(elr)),
            CpuException::SpAlignmentFault => {
                (SIGBUS, BUS_ADRALN, Some(user_ctx.stack_pointer() as u64))
            }
            CpuException::FpuException => {
                // TODO: Derive the code from the floating-point status.
                (SIGFPE, FPE_FLTDIV, Some(elr))
            }
            CpuException::SoftwareStep => (SIGTRAP, TRAP_TRACE, Some(elr)),
            CpuException::BrkInstruction => (SIGTRAP, TRAP_BRKPT, Some(elr)),

            CpuException::Breakpoint | CpuException::Watchpoint => {
                // TODO: Properly handle these exceptions once hardware debugging is supported.
                return None;
            }
            CpuException::SvcInstruction | CpuException::SErrorInterrupt => return None,
        };

        Some(FaultSignal::new(num, code, addr))
    }
}
