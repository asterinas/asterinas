// SPDX-License-Identifier: MPL-2.0

//! System call dispatch in the ARM architecture.

#[path = "./generic.rs"]
mod generic;

use crate::syscall::rename::sys_renameat;

generic::define_syscalls_with_generic_syscall_table! {
    // Linux exposes `renameat` only on AArch64; on RISC-V and LoongArch the
    // number is not assigned and the call returns `ENOSYS`.
    SYS_RENAMEAT = 38 => sys_renameat(args[..4]);
}
