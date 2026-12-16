// SPDX-License-Identifier: MPL-2.0

use crate::kvm::arch::vcpu::VcpuArch;
use super::{KVM_REG_ARCH_MASK, KVM_REG_SIZE_MASK, KVM_REG_RISCV, KVM_REG_SIZE_U32};
use super::KVM_REG_RISCV_FP_F;
use crate::prelude::*;

const FP_F_REG_SIZE: usize = size_of::<u32>();

impl VcpuArch {
    pub(super) fn get_fp_f(&self, reg_id: usize) -> Result<usize> {
        let reg_num = reg_id & !(KVM_REG_ARCH_MASK | KVM_REG_SIZE_MASK | KVM_REG_RISCV_FP_F);

        let ctx = self.fp_fctx.lock();
        let bytes = ctx.as_bytes();
        
        let offset = reg_num
            .checked_mul(FP_F_REG_SIZE)
            .ok_or_else(|| Error::new(Errno::ENOENT))?;
        let slice = bytes
            .get(offset..offset + FP_F_REG_SIZE)
            .ok_or_else(|| Error::new(Errno::ENOENT))?;
        
        let val = u32::from_ne_bytes(slice.try_into().unwrap());
        Ok(val as usize)
    }

    pub(super) fn set_fp_f(&self, reg_id: usize, reg_val: usize) -> Result<()> {
        let reg_num = reg_id & !(KVM_REG_ARCH_MASK | KVM_REG_SIZE_MASK | KVM_REG_RISCV_FP_F);
        let mut ctx = self.fp_fctx.lock();
        let bytes = ctx.as_bytes_mut();
    
        let offset = reg_num
            .checked_mul(FP_F_REG_SIZE)
            .ok_or_else(|| Error::new(Errno::ENOENT))?;
        let slice = bytes
            .get_mut(offset..offset + FP_F_REG_SIZE)
            .ok_or_else(|| Error::new(Errno::ENOENT))?;
    
        slice.copy_from_slice(&(reg_val as u32).to_ne_bytes());
        Ok(())
    }

    pub(super) fn copy_fp_f_reg_vec(&self, mut vec: Option<&mut Vec<usize>>) -> Result<usize> {
        let mut n = 0;
        let num_regs = self.fp_fctx.lock().as_bytes().len() / FP_F_REG_SIZE;
        for i in 0..num_regs {
            let reg = KVM_REG_RISCV | KVM_REG_SIZE_U32 | KVM_REG_RISCV_FP_F | i;
            if let Some(vec) = vec.as_deref_mut() {
                vec.push(reg);
            }
            n+=1;
        }
        Ok(n)
    }

    pub(super) fn num_fp_f_regs(&self) -> Result<usize> {
        self.copy_fp_f_reg_vec(None)
    }
}