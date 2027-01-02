// SPDX-License-Identifier: MPL-2.0

//! Device I/O access and corresponding allocator.
//!
//! This module allows device drivers to access the device I/O they need
//! through _allocators_. There are two types of device I/O:
//!  - `IoMem` for memory I/O (MMIO).
//!  - `IoPort` for port I/O (PIO).

mod init;
pub(crate) mod io_mem;

#[cfg_attr(target_arch = "loongarch64", expect(unused_imports))]
pub(crate) use self::init::IO_MEM_BUILDER_CREATED;
pub(crate) use self::init::{CreateIoMemAllocatorBuilder, IO_ALLOCATORS_READY, InitIoAllocators};
pub use self::io_mem::IoMem;
#[cfg_attr(target_arch = "loongarch64", expect(unused_imports))]
pub(crate) use self::io_mem::{IoMemAllocatorBuilder, Sensitive};

cfg_select! {
    target_arch = "x86_64" => {
        mod io_port;

        pub use self::io_port::IoPort;
        pub(crate) use self::io_port::{RawIoPortRange, reserve_io_port_range, sensitive_io_port};
    }
    _ => {}
}
