// SPDX-License-Identifier: MPL-2.0

//! RISC-V ptrace ABI.

use ostd::arch::cpu::{
    context::DFpuContext,
    extension::{self, IsaExtensions},
};

use super::cpu::SigContext;
use crate::{prelude::*, process::posix_thread::ptrace::PtraceState};

/// `struct user_regs_struct` in Linux.
pub(crate) type CUserRegsStruct = SigContext;

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Pod)]
pub(crate) struct CUserFpregsStruct(DFpuContext);

impl CUserFpregsStruct {
    pub(crate) const ALLOWS_PARTIAL_WRITE: bool = true;
    pub(crate) const PAYLOAD_LEN: usize = size_of::<[u64; 32]>() + size_of::<u32>();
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

    let mut regs = CUserFpregsStruct::from_bytes(state.fpu_context.as_bytes());
    regs.as_mut_bytes()[CUserFpregsStruct::PAYLOAD_LEN..].fill(0);
    Ok(regs)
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
