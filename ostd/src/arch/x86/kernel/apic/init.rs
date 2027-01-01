// SPDX-License-Identifier: MPL-2.0

//! Initialization of the APIC.

use super::{APIC_TYPE, ApicType, x2apic, xapic};
use crate::{
    bootstrap::{BootstrapStep, Condition},
    cpu::{CPU_FEATURES_ENABLED, local::CPU_LOCAL_READY},
    io::{IO_MEM_BUILDER_CREATED, IoMemAllocatorBuilder},
    mm::{heap::HEAP_READY, kspace::KERNEL_PAGE_TABLE_ACTIVE},
};

/// The APIC of the system is detected, so [`get_or_init`] can be called.
///
/// To create the APIC instance of a CPU, the heap must be usable on the CPU
/// and [`KERNEL_PAGE_TABLE_ACTIVE`] must hold on the CPU.
///
/// [`get_or_init`]: super::get_or_init
pub(in crate::arch) const APIC_READY: Condition =
    Condition::global("arch::kernel::apic::APIC_READY");

/// A step that detects the APIC and reserves its I/O memory, if any.
///
/// # Panics
///
/// The step panics if no APIC is found.
pub(in crate::arch) struct InitApic {
    pub(in crate::arch) io_mem_builder: IoMemAllocatorBuilder,
}

// SAFETY: `run_once` maps I/O memory via the builder.
// It sets `APIC_TYPE`, which is never cleared.
unsafe impl BootstrapStep for InitApic {
    type Output = IoMemAllocatorBuilder;

    const NAME: &'static str = "arch::kernel::apic::InitApic";
    const REQUIRED_CONDS: &'static [Condition] = &[
        CPU_FEATURES_ENABLED,
        CPU_LOCAL_READY,
        HEAP_READY,
        KERNEL_PAGE_TABLE_ACTIVE,
        IO_MEM_BUILDER_CREATED,
    ];
    const WILL_ADD_CONDS: &'static [Condition] = &[APIC_READY];

    unsafe fn run_once(self) -> Self::Output {
        let Self { io_mem_builder } = self;

        if x2apic::X2Apic::has_x2apic() {
            crate::info!("x2APIC found!");
            APIC_TYPE.call_once(|| ApicType::X2Apic);
        } else if xapic::XApic::has_xapic() {
            crate::info!("xAPIC found!");
            // SAFETY: xAPIC is present.
            let base_address = unsafe { xapic::read_xapic_base_address() };
            let io_mem = io_mem_builder.reserve(
                base_address..(base_address + xapic::XAPIC_MMIO_SIZE),
                crate::mm::CachePolicy::Uncacheable,
            );
            APIC_TYPE.call_once(|| ApicType::XApic(io_mem));
        } else {
            panic!("neither x2APIC nor xAPIC found");
        }

        io_mem_builder
    }
}
