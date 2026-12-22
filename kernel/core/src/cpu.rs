// SPDX-License-Identifier: MPL-2.0

/// A trait that describes the Linux system call convention (ABI) for the user context.
pub(crate) trait LinuxAbi {
    /// Gets the system call number.
    fn syscall_num(&self) -> usize;

    /// Gets the return value of the system call.
    fn syscall_ret(&self) -> usize;

    /// Sets the return value of the system call.
    fn set_syscall_ret(&mut self, ret: usize);

    /// Gets the system call argument at the given zero-based index.
    fn syscall_arg(&self, index: usize) -> usize;
}
