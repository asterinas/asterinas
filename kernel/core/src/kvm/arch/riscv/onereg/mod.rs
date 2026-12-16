// SPDX-License-Identifier: MPL-2.0

use ::core::{mem::offset_of};
use super::vcpu::VcpuArch;
use crate::prelude::*;

mod config;
mod core;
mod csr;
mod fp_d;
mod fp_f;
mod timer;

const KVM_REG_ARCH_MASK: usize = 0xff00000000000000;

const KVM_REG_RISCV:usize = 0x8000000000000000;
/// The size mask of regs
pub const KVM_REG_SIZE_MASK: usize = 0x00f0000000000000;
/// The size of reg is u32
pub const KVM_REG_SIZE_U32:usize = 0x0020000000000000;
/// The size of reg is u64
pub const KVM_REG_SIZE_U64:usize = 0x0030000000000000;

const KVM_REG_RISCV_TYPE_MASK: usize = 0x00000000FF000000;
const KVM_REG_RISCV_TYPE_SHIFT: usize = 24;
const KVM_REG_RISCV_SUBTYPE_MASK: usize = 0x0000000000FF0000;
const KVM_REG_RISCV_SUBTYPE_SHIFT: usize = 16;

const KVM_REG_RISCV_CONFIG: usize = 0x01 << KVM_REG_RISCV_TYPE_SHIFT;
const KVM_REG_RISCV_CORE: usize = 0x02 << KVM_REG_RISCV_TYPE_SHIFT;
const KVM_REG_RISCV_CSR: usize = 0x03 << KVM_REG_RISCV_TYPE_SHIFT;
const KVM_REG_RISCV_TIMER: usize = 0x04 << KVM_REG_RISCV_TYPE_SHIFT;
const KVM_REG_RISCV_FP_F: usize = 0x05 << KVM_REG_RISCV_TYPE_SHIFT;
const KVM_REG_RISCV_FP_D: usize = 0x06 << KVM_REG_RISCV_TYPE_SHIFT;
const KVM_REG_RISCV_ISA_EXT: usize = 0x07 << KVM_REG_RISCV_TYPE_SHIFT;
const KVM_REG_RISCV_SBI_EXT: usize = 0x08 << KVM_REG_RISCV_TYPE_SHIFT;
const KVM_REG_RISCV_VECTOR: usize = 0x09 << KVM_REG_RISCV_TYPE_SHIFT;
const KVM_REG_RISCV_SBI_STATE: usize = 0x0A << KVM_REG_RISCV_TYPE_SHIFT;

impl VcpuArch {
    pub fn general_reg(&self, index: usize) -> Result<usize> {
        if(index>31) {
            panic!("general_reg, index!")
        }
        let offset = index * 8;
        let guard = self.inner.lock();
        let bytes = guard.regs.as_bytes();

        let arr: [u8; 8] = bytes
            .get(offset..offset + 8)
            .ok_or_else(|| Error::new(Errno::ENOENT))?
            .try_into()
            .map_err(|_| Error::new(Errno::ENOENT))?;
        Ok(u64::from_ne_bytes(arr) as usize)
    }

    pub fn set_general_reg(&self, index: usize, value: usize) -> Result<()> {
        if(index>31) {
            panic!("general_reg, index!")
        }
        let offset = index * 8;
        let mut guard = self.inner.lock();
        let bytes = guard.regs.as_mut_bytes();
        bytes[offset..offset + 8].copy_from_slice(&(value as u64).to_ne_bytes());
        Ok(())
    }

    pub fn csr_reg(&self, index: usize) -> Result<usize> {
		let offset = index * 8;
		let guard = self.supp_inner.lock();
        let bytes = guard.csrs.as_bytes();
        Ok(u64::from_ne_bytes(
            bytes[offset..offset + 8]
                    .try_into()
                    .unwrap(),
        ) as usize)
    }
    
    // SAFETY: Access to union members is safe.
    pub fn set_csr_reg(&self, index: usize, value: usize) -> Result<()> {
        let offset = index * 8;
    
        let mut guard = self.supp_inner.lock();
        let bytes = guard.csrs.as_mut_bytes();
    
        bytes[offset..offset + 8].copy_from_slice(&(value as u64).to_ne_bytes());
        Ok(())
    }
}

impl VcpuArch {
    /// Get one reg by reg_id
    pub fn get_one_reg(&self, reg_id: usize) -> Result<usize> {
        match reg_id & KVM_REG_RISCV_TYPE_MASK {
            KVM_REG_RISCV_CONFIG => self.get_config(reg_id),
            KVM_REG_RISCV_CORE => self.get_core(reg_id),
            KVM_REG_RISCV_CSR => self.get_csr(reg_id),
            KVM_REG_RISCV_TIMER => self.get_timer(reg_id),
            KVM_REG_RISCV_FP_F => self.get_fp_f(reg_id),
            KVM_REG_RISCV_FP_D => self.get_fp_d(reg_id),
            _ => Err(Error::new(Errno::ENOENT))
        }
    }

    /// Set one reg by reg_id
    pub fn set_one_reg(&self, reg_id: usize, reg_val: usize) -> Result<()> {
        match reg_id & KVM_REG_RISCV_TYPE_MASK {
            KVM_REG_RISCV_CORE => self.set_core(reg_id, reg_val),
            KVM_REG_RISCV_CSR => self.set_csr(reg_id, reg_val),
            KVM_REG_RISCV_FP_F => self.set_fp_f(reg_id, reg_val),
            KVM_REG_RISCV_FP_D => self.set_fp_d(reg_id, reg_val),
            _ => Err(Error::new(Errno::ENOENT))
        }
    }

    /// Get numbers of regs which can be used in GetOneReg/SetOneReg
    pub fn num_regs(&self) -> Result<usize> {
        let mut res = 0;

        res+=self.num_config_regs()?;
        res+=self.num_core_regs()?;
        res+=self.num_csr_regs()?;
        res+=self.num_timer_regs()?;
        res+=self.num_fp_f_regs()?;
        res+=self.num_fp_d_regs()?;

        Ok(res)
    }

    /// Get reg_id of regs which can be used in GetOneReg/SetOneReg
    pub fn copy_reg_vec(&self, mut vec: Option<&mut Vec<usize>>) -> Result<()> {
        self.copy_config_reg_vec(vec.as_deref_mut())?;
        self.copy_core_reg_vec(vec.as_deref_mut())?;
        self.copy_csr_reg_vec(vec.as_deref_mut())?;
        self.copy_timer_reg_vec(vec.as_deref_mut())?;
        self.copy_fp_f_reg_vec(vec.as_deref_mut())?;
        self.copy_fp_d_reg_vec(vec.as_deref_mut())?;

        Ok(())
    }
}
