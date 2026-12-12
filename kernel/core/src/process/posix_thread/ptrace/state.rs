// SPDX-License-Identifier: MPL-2.0

//! Ptrace register state and register sets.

use ostd::arch::cpu::context::{FpuContext, UserContext};
#[cfg(target_arch = "x86_64")]
use ostd::arch::cpu::context::{FsBase, GsBase};

use super::super::thread_local::SuppUserContext;
#[cfg(any(target_arch = "riscv64", target_arch = "x86_64"))]
use crate::{arch::ptrace as arch_ptrace, prelude::*};

/// Register set selected by an ELF note type (`NT_*`).
#[cfg(any(target_arch = "riscv64", target_arch = "x86_64"))]
#[repr(u32)]
#[derive(Clone, Copy, Debug, TryFromInt)]
pub(crate) enum Regset {
    /// General-purpose registers (`NT_PRSTATUS`).
    General = 1,
    /// Floating-point registers (`NT_PRFPREG`).
    Fp = 2,
}

#[cfg(any(target_arch = "riscv64", target_arch = "x86_64"))]
impl Regset {
    /// Validates the requested byte length and truncates it to the register set size.
    pub(crate) fn validate_and_truncate_len(self, len: usize) -> Result<usize> {
        let size = match self {
            Self::General => size_of::<arch_ptrace::CUserRegsStruct>(),
            Self::Fp => size_of::<arch_ptrace::CUserFpregsStruct>(),
        };

        if !len.is_multiple_of(size_of::<usize>()) {
            return Err(errno!(EINVAL, "invalid register set length"));
        }
        Ok(len.min(size))
    }
}

/// Register state saved while a tracee is stopped.
pub(crate) struct PtraceState {
    pub user_context: UserContext,
    #[cfg(target_arch = "x86_64")]
    pub fs_base: FsBase,
    #[cfg(target_arch = "x86_64")]
    pub gs_base: GsBase,
    pub orig_syscall_ret: Option<usize>,
    pub fpu_context: FpuContext,
    is_fpu_dirty: bool,
}

impl PtraceState {
    /// Creates the ptrace state from saved registers.
    pub(super) fn new(
        user_context: &UserContext,
        supp_context: &SuppUserContext,
        orig_syscall_ret: Option<usize>,
    ) -> Self {
        Self {
            user_context: user_context.clone(),
            #[cfg(target_arch = "x86_64")]
            fs_base: supp_context.fs_base().get(),
            #[cfg(target_arch = "x86_64")]
            gs_base: supp_context.gs_base().get(),
            orig_syscall_ret,
            fpu_context: supp_context.fpu().get(),
            is_fpu_dirty: false,
        }
    }

    /// Restores the possibly modified registers when the tracee resumes.
    pub(super) fn restore(self, user_context: &mut UserContext, supp_context: &SuppUserContext) {
        *user_context = self.user_context;
        #[cfg(target_arch = "x86_64")]
        {
            supp_context.fs_base().set(self.fs_base);
            supp_context.gs_base().set(self.gs_base);
        }
        if self.is_fpu_dirty {
            supp_context.fpu().set(self.fpu_context);
        }
    }

    /// Returns the general-purpose register ABI snapshot.
    #[cfg(target_arch = "x86_64")]
    pub(super) fn get_user_regs(&self) -> arch_ptrace::CUserRegsStruct {
        arch_ptrace::get_general_regs(self)
    }

    /// Applies a general-purpose register ABI snapshot.
    #[cfg(target_arch = "x86_64")]
    pub(super) fn set_user_regs(&mut self, regs: arch_ptrace::CUserRegsStruct) -> Result<()> {
        arch_ptrace::apply_general_regs(self, regs.as_bytes())
    }

    /// Copies a prefix of the register set into the writer.
    #[cfg(any(target_arch = "riscv64", target_arch = "x86_64"))]
    pub(super) fn get_regset(&self, regset: Regset, writer: &mut VmWriter) -> Result<()> {
        match regset {
            Regset::General => {
                let regs = arch_ptrace::get_general_regs(self);
                writer.write_fallible(&mut VmReader::from(regs.as_bytes()))?;
            }
            Regset::Fp => {
                let regs = arch_ptrace::get_fp_regs(self)?;
                writer.write_fallible(&mut VmReader::from(regs.as_bytes()))?;
            }
        }
        Ok(())
    }

    /// Applies a register set from the reader.
    #[cfg(any(target_arch = "riscv64", target_arch = "x86_64"))]
    pub(super) fn set_regset(&mut self, regset: Regset, reader: &mut VmReader) -> Result<()> {
        match regset {
            Regset::General => {
                if !reader.has_remain() {
                    return Ok(());
                }
                let mut buf = [0u8; size_of::<arch_ptrace::CUserRegsStruct>()];
                let len = reader.read_fallible(&mut VmWriter::from(buf.as_mut_slice()))?;
                arch_ptrace::apply_general_regs(self, &buf[..len])
            }
            Regset::Fp => {
                if !arch_ptrace::CUserFpregsStruct::ALLOWS_PARTIAL_WRITE
                    && reader.remain() != size_of::<arch_ptrace::CUserFpregsStruct>()
                {
                    return Err(errno!(EINVAL, "invalid FPU register set length"));
                }
                let mut buf = [0u8; arch_ptrace::CUserFpregsStruct::PAYLOAD_LEN];
                let len = reader.read_fallible(&mut VmWriter::from(buf.as_mut_slice()))?;
                arch_ptrace::apply_fp_regs(self, &buf[..len])?;
                if len > 0 {
                    self.is_fpu_dirty = true;
                }
                Ok(())
            }
        }
    }

    /// Reads one word from the x86-64 USER area.
    #[cfg(target_arch = "x86_64")]
    pub(super) fn peek_user(&self, offset: usize) -> Result<usize> {
        arch_ptrace::peek_user(self, offset)
    }

    /// Writes one word to the x86-64 USER area.
    #[cfg(target_arch = "x86_64")]
    pub(super) fn poke_user(&mut self, offset: usize, value: usize) -> Result<()> {
        arch_ptrace::poke_user(self, offset, value)
    }

    /// Enables single-step execution.
    #[cfg(target_arch = "x86_64")]
    pub(super) fn enable_single_step(&mut self) {
        arch_ptrace::enable_single_step(&mut self.user_context);
    }

    /// Disables single-step execution.
    #[cfg(target_arch = "x86_64")]
    pub(super) fn disable_single_step(&mut self) {
        arch_ptrace::disable_single_step(&mut self.user_context);
    }
}
