// SPDX-License-Identifier: MPL-2.0

use crate::kvm::arch::vcpu::VcpuArch;
use super::{KVM_REG_ARCH_MASK, KVM_REG_SIZE_MASK, KVM_REG_RISCV, KVM_REG_SIZE_U64};
use super::KVM_REG_RISCV_FP_D;
use crate::prelude::*;

const FP_D_F_REG_SIZE: usize = size_of::<u64>();
const FP_D_NUM_F_REGS: usize = 32;
const FP_D_FCSR_OFFSET: usize = FP_D_NUM_F_REGS * FP_D_F_REG_SIZE;
const FP_D_FCSR_SIZE: usize = size_of::<u32>();

impl VcpuArch {
    pub(super) fn get_fp_d(&self, reg_id: usize) -> Result<usize> {
        let reg_num = reg_id & !(KVM_REG_ARCH_MASK | KVM_REG_SIZE_MASK | KVM_REG_RISCV_FP_D);
        let ctx = self.fp_dctx.lock();
        let bytes = ctx.as_bytes();
        
        match reg_num {
            32 => {
                let slice = bytes
                    .get(FP_D_FCSR_OFFSET..FP_D_FCSR_OFFSET + FP_D_FCSR_SIZE)
                    .ok_or_else(|| Error::new(Errno::ENOENT))?;
                Ok(u32::from_ne_bytes(slice.try_into().unwrap()) as usize)
            }
            0..32 => {
                let offset = reg_num * FP_D_F_REG_SIZE;
                let slice = bytes
                    .get(offset..offset + FP_D_F_REG_SIZE)
                    .ok_or_else(|| Error::new(Errno::ENOENT))?;
                Ok(u64::from_ne_bytes(slice.try_into().unwrap()) as usize)
            }
            _ => Err(Error::new(Errno::ENOENT)),
        }
    }

    pub(super) fn set_fp_d(&self, reg_id: usize, reg_val: usize) -> Result<()> {
        let reg_num = reg_id & !(KVM_REG_ARCH_MASK | KVM_REG_SIZE_MASK | KVM_REG_RISCV_FP_D);
        let mut ctx = self.fp_dctx.lock();
        let bytes = ctx.as_bytes_mut();
        
        match reg_num {
            32 => {
                let slice = bytes
                    .get_mut(FP_D_FCSR_OFFSET..FP_D_FCSR_OFFSET + FP_D_FCSR_SIZE)
                    .ok_or_else(|| Error::new(Errno::ENOENT))?;
                slice.copy_from_slice(&(reg_val as u32).to_ne_bytes());
            }
            0..32 => {
                let offset = reg_num * FP_D_F_REG_SIZE;
                let slice = bytes
                    .get_mut(offset..offset + FP_D_F_REG_SIZE)
                    .ok_or_else(|| Error::new(Errno::ENOENT))?;
                slice.copy_from_slice(&(reg_val as u64).to_ne_bytes());
            }
            _ => return Err(Error::new(Errno::ENOENT)),
        }
        Ok(())
    }

    pub(super) fn copy_fp_d_reg_vec(&self, mut vec: Option<&mut Vec<usize>>) -> Result<usize> {
        let mut n = 0;
        for i in 0..FP_D_NUM_F_REGS {
            let reg = KVM_REG_RISCV | KVM_REG_SIZE_U64 | KVM_REG_RISCV_FP_D | i;
            if let Some(vec) = vec.as_deref_mut() {
                vec.push(reg);
            }
            n += 1;
        }
        
        let reg = KVM_REG_RISCV | KVM_REG_SIZE_U64 | KVM_REG_RISCV_FP_D | 32;
        if let Some(vec) = vec.as_deref_mut() {
            vec.push(reg);
        }
        n += 1;
        Ok(n)
    }

    pub(super) fn num_fp_d_regs(&self) -> Result<usize> {
        self.copy_fp_d_reg_vec(None)
    }
}
