// SPDX-License-Identifier: MPL-2.0

//! RISC-V ptrace ABI.

use core::mem::offset_of;

use ostd::arch::cpu::extension::{self, IsaExtensions};

use super::cpu::SigContext;
use crate::{prelude::*, process::posix_thread::ptrace::PtraceState};

/// `struct user_regs_struct` in Linux.
pub(crate) type CUserRegsStruct = SigContext;

/// `struct __riscv_d_ext_state` in Linux.
//
// Reference: <https://elixir.bootlin.com/linux/v6.16.5/source/arch/riscv/include/uapi/asm/ptrace.h#L57-L60>
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(crate) struct CUserFpregsStruct {
    f: [u64; 32],
    fcsr: u32,
    // Linux pads the floating-point regset to an 8-byte boundary and returns the padding as zero.
    // Reference: <https://elixir.bootlin.com/linux/v6.16.5/source/arch/riscv/kernel/ptrace.c#L67>
    padding: u32,
}

impl CUserFpregsStruct {
    pub(crate) const ALLOWS_PARTIAL_WRITE: bool = true;
    pub(crate) const PAYLOAD_LEN: usize = offset_of!(Self, padding);
}

/// Returns the RISC-V general-purpose register ABI snapshot.
pub(crate) fn get_general_regs(state: &PtraceState) -> CUserRegsStruct {
    let mut regs = CUserRegsStruct::default();
    regs.copy_user_regs_from(&state.user_context);
    regs
}

/// Applies a byte prefix of `CUserRegsStruct` to the saved register state.
pub(crate) fn apply_general_regs(state: &mut PtraceState, bytes: &[u8]) -> Result<()> {
    let mut regs = get_general_regs(state);
    regs.as_mut_bytes()[..bytes.len()].copy_from_slice(bytes);
    regs.copy_user_regs_to(&mut state.user_context);
    Ok(())
}

/// Returns the RISC-V floating-point register ABI snapshot.
pub(crate) fn get_fp_regs(state: &PtraceState) -> Result<CUserFpregsStruct> {
    if !extension::has_extensions(IsaExtensions::D) || extension::has_extensions(IsaExtensions::Q) {
        return Err(errno!(
            EINVAL,
            "only D floating-point contexts are supported"
        ));
    }

    Ok(CUserFpregsStruct {
        padding: 0,
        ..CUserFpregsStruct::from_bytes(state.fpu_context.as_bytes())
    })
}

/// Applies a byte prefix of `CUserFpregsStruct` to the saved FPU state,
/// preserving unwritten registers and padding bytes.
pub(crate) fn apply_fp_regs(state: &mut PtraceState, bytes: &[u8]) -> Result<()> {
    if !extension::has_extensions(IsaExtensions::D) || extension::has_extensions(IsaExtensions::Q) {
        return Err(errno!(
            EINVAL,
            "only D floating-point contexts are supported"
        ));
    }

    if bytes.is_empty() {
        return Ok(());
    }

    let copy_len = bytes.len().min(CUserFpregsStruct::PAYLOAD_LEN);
    state.fpu_context.as_bytes_mut()[..copy_len].copy_from_slice(&bytes[..copy_len]);
    Ok(())
}
