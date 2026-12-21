// SPDX-License-Identifier: MPL-2.0

//! Conservative proof of unconditional ALLOW for the native syscall ABI.
//!
//! See `seccomp_is_const_allow` in
//! <https://github.com/torvalds/linux/blob/v6.16/kernel/seccomp.c>.

use super::{Opcode, VerifiedProgram};
use crate::security::seccomp::abi::{RET_ALLOW, SeccompData};

const SYSCALL_COUNT: usize = 512;
const WORD_BITS: usize = u64::BITS as usize;

/// One bit per syscall. A clear bit always means "interpret the chain".
pub(in crate::security::seccomp) struct AllowCache([u64; SYSCALL_COUNT / WORD_BITS]);

impl AllowCache {
    pub(in crate::security::seccomp) fn new(program: &VerifiedProgram) -> Self {
        let mut words = [0; SYSCALL_COUNT / WORD_BITS];
        for nr in 0..SYSCALL_COUNT {
            if program.always_allows(nr as u32) {
                words[nr / WORD_BITS] |= 1 << (nr % WORD_BITS);
            }
        }
        Self(words)
    }

    pub(in crate::security::seccomp) fn intersect(&mut self, previous: &Self) {
        for (word, old) in self.0.iter_mut().zip(&previous.0) {
            *word &= old;
        }
    }

    pub(in crate::security::seccomp) fn allows(&self, data: &SeccompData) -> bool {
        // Negative syscall numbers also fall outside the unsigned range.
        let nr = data.syscall_number() as usize;
        data.arch() == SeccompData::NATIVE_ARCH
            && nr < SYSCALL_COUNT
            && self.0[nr / WORD_BITS] & (1 << (nr % WORD_BITS)) != 0
    }
}

impl VerifiedProgram {
    // Verification guarantees forward jumps and a terminating return. Only
    // executed instructions matter. Never substitute zeros for unknown inputs.
    fn always_allows(&self, nr: u32) -> bool {
        let mut accumulator = 0;
        let mut pc = 0;
        loop {
            let insn = &self.instructions[pc];
            pc += 1;
            match insn.op {
                Opcode::LdAbs => {
                    accumulator = match insn.k {
                        SeccompData::NR_OFFSET => nr,
                        SeccompData::ARCH_OFFSET => SeccompData::NATIVE_ARCH,
                        _ => return false,
                    };
                }
                Opcode::AndK => accumulator &= insn.k,
                Opcode::Ja => pc += insn.k as usize,
                Opcode::JeqK | Opcode::JgtK | Opcode::JgeK | Opcode::JsetK => {
                    pc += insn.branch_offset(accumulator, insn.k);
                }
                Opcode::RetK => return insn.k == RET_ALLOW,
                _ => return false,
            }
        }
    }
}
