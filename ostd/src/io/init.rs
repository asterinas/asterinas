// SPDX-License-Identifier: MPL-2.0

//! Initialization of the I/O allocators.

use super::{IoMemAllocatorBuilder, io_mem};
use crate::{
    arch::io::SYSTEM_DEVICES_READY,
    boot::EARLY_BOOT_INFO_READY,
    bootstrap::{BootstrapStep, Condition},
    cpu::{CPU_FEATURES_ENABLED, local::CPU_LOCAL_READY},
    mm::{heap::HEAP_READY, kspace::KERNEL_PAGE_TABLE_ACTIVE},
};

/// The builder of the I/O memory allocator is created.
///
/// So system devices can reserve their I/O memory from the [`IoMemAllocatorBuilder`],
/// as long as [`InitIoAllocators`] has not consumed it.
pub(crate) const IO_MEM_BUILDER_CREATED: Condition =
    Condition::global("io::IO_MEM_BUILDER_CREATED");

/// The allocators of device I/O are ready, so [`IoMem::acquire`] and the like can be called.
///
/// [`IoMem::acquire`]: super::IoMem::acquire
pub(crate) const IO_ALLOCATORS_READY: Condition = Condition::global("io::IO_ALLOCATORS_READY");

/// A step that creates the builder of the I/O memory allocator.
pub(crate) struct CreateIoMemAllocatorBuilder;

// SAFETY: `run_once` collects I/O memory regions from the early boot information.
// The builder can map I/O memory, so the kernel page table must be active.
unsafe impl BootstrapStep for CreateIoMemAllocatorBuilder {
    type Output = IoMemAllocatorBuilder;

    const NAME: &'static str = "io::CreateIoMemAllocatorBuilder";
    const REQUIRED_CONDS: &'static [Condition] = &[
        EARLY_BOOT_INFO_READY,
        CPU_FEATURES_ENABLED,
        CPU_LOCAL_READY,
        HEAP_READY,
        KERNEL_PAGE_TABLE_ACTIVE,
    ];
    const WILL_ADD_CONDS: &'static [Condition] = &[IO_MEM_BUILDER_CREATED];

    unsafe fn run_once(self) -> Self::Output {
        // SAFETY:
        // 1. This is called only once in the boot context of the BSP.
        // 2. The kernel page table is activated on the BSP.
        unsafe { crate::arch::io::construct_io_mem_allocator_builder() }
    }
}

/// A step that initializes the allocators of device I/O.
pub(crate) struct InitIoAllocators {
    pub(crate) io_mem_builder: IoMemAllocatorBuilder,
}

// SAFETY:
// 1. `run_once` makes all I/O memory that is still in the builder available to drivers.
//    So all system devices must have reserved their I/O memory.
//    Such devices are listed by `arch::io::SYSTEM_DEVICES_READY`.
// 2. The allocators are never destroyed.
unsafe impl BootstrapStep for InitIoAllocators {
    type Output = ();

    const NAME: &'static str = "io::InitIoAllocators";
    const REQUIRED_CONDS: &'static [Condition] = &Condition::concat::<
        { COMMON_CONDS.len() + SYSTEM_DEVICES_READY.len() },
    >(COMMON_CONDS, SYSTEM_DEVICES_READY);
    const WILL_ADD_CONDS: &'static [Condition] = &[IO_ALLOCATORS_READY];

    unsafe fn run_once(self) {
        let Self { io_mem_builder } = self;

        // SAFETY: The interrupt controllers and the like have removed their I/O memory
        // because the conditions in `SYSTEM_DEVICES_READY` hold.
        //
        // FIXME: Some I/O memory has not been removed:
        // - that of the early console on AArch64 and LoongArch (see `arch::serial::init`);
        // - that of the GICv3 ITS on AArch64; and
        // - that of the IOMMUs on x86-64, except for the first page of the IOMMU in use.
        unsafe { io_mem::init(io_mem_builder) };

        // SAFETY:
        // 1. All the port I/O regions belonging to the system devices are defined
        //    using the macros `sensitive_io_port` and `reserve_io_port_range`.
        // 2. `MAX_IO_PORT` defined in `crate::arch::io` is the maximum value
        //    specified by the architecture.
        #[cfg(target_arch = "x86_64")]
        unsafe {
            super::io_port::init()
        };
    }
}

/// The conditions that [`InitIoAllocators`] requires on all architectures.
const COMMON_CONDS: &[Condition] = &[
    CPU_FEATURES_ENABLED,
    CPU_LOCAL_READY,
    HEAP_READY,
    IO_MEM_BUILDER_CREATED,
];
