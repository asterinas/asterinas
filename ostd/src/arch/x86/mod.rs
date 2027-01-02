// SPDX-License-Identifier: MPL-2.0

//! Platform-specific code for the x86 platform.

pub(crate) mod boot;
pub mod cpu;
pub mod device;
pub(crate) mod io;
pub(crate) mod iommu;
pub mod irq;
pub mod kernel;
pub(crate) mod mm;
pub mod power;
pub mod serial;
pub(crate) mod task;
mod timer;
pub mod trap;
pub mod vm;

#[cfg(feature = "cvm_guest")]
pub(crate) mod tdx_guest;

use self::{
    iommu::InitIommu,
    irq::{chip::InitIrqChip, ipi::InitIpi},
    kernel::{
        acpi::{ACPI_INFO_READY, InitAcpiInfo},
        apic::{APIC_READY, InitApic},
        tsc::InitTscFreq,
    },
    power::InitPower,
    timer::{InitTimerOnAp, InitTimerOnBsp},
};
#[cfg(feature = "cvm_guest")]
use crate::{
    arch::serial::{InitTdxEarlyConsole, TDX_EARLY_CONSOLE_PROBED},
    mm::frame::unaccepted::{self, AcceptMemory},
};
use crate::{
    boot::smp::BootAllAps,
    bootstrap::{BootstrapCtx, Condition, History},
    io::{CreateIoMemAllocatorBuilder, InitIoAllocators},
    power::POWER_READY,
    smp::IPI_LINE_READY,
};

/// Initializes the confidential virtual machine (CVM) guest, if the kernel runs in one.
///
/// # Safety
///
/// The caller must ensure that this function is called only once in the boot context of the BSP,
/// before [`EARLY_INFO`] is initialized, and that `boot_params` come from the EFI stub.
///
/// [`EARLY_INFO`]: crate::boot::EARLY_INFO
#[cfg(feature = "cvm_guest")]
pub(crate) unsafe fn init_cvm_guest(boot_params: &linux_boot_params::BootParams) {
    use ::tdx_guest::{
        SeptVeError, disable_sept_ve, init_tdx, metadata, reduce_unnecessary_ve,
        tdcall::{InitError, write_td_metadata},
        tdvmcall::report_fatal_error_simple,
    };

    match init_tdx() {
        Ok(td_info) => {
            reduce_unnecessary_ve().unwrap();
            match disable_sept_ve(td_info.attributes) {
                Ok(_) => {}
                Err(SeptVeError::Misconfiguration) => {
                    crate::early_println!(
                        "[kernel] Error: TD misconfiguration: \
                        The SEPT_VE_DISABLE bit of the TD attributes must be set by VMM \
                        when running in non-debug mode and FLEXIBLE_PENDING_VE is not enabled."
                    );
                    report_fatal_error_simple("TD misconfiguration: SEPT #VE has to be disabled");
                }
                Err(e) => {
                    crate::early_println!("[kernel] Error: Unexpected TDX error: {:?}", e);
                    report_fatal_error_simple(
                        "Disabling SEPT #VE failed due to unexpected TDX error",
                    );
                }
            }
            // Enable notification for zero step attack detection.
            write_td_metadata(metadata::NOTIFY_ENABLES, 1, 1).unwrap();

            crate::early_println!(
                "[kernel] Intel TDX initialized\n[kernel] td gpaw: {}, td attributes: {:?}",
                td_info.gpaw,
                td_info.attributes
            );
            // SAFETY: The safety is upheld by the caller.
            unsafe { unaccepted::init(boot_params) };
        }
        Err(InitError::TdxGetVpInfoError(td_call_error)) => {
            crate::early_println!(
                "[kernel] Intel TDX not initialized, Failed to get TD info. TD call error: {:?}",
                td_call_error
            );
            report_fatal_error_simple("Intel TDX not initialized, Failed to get TD info.");
        }
        // The machine has no TDX support.
        Err(_) => {}
    }
}

/// The architecture-specific part of [`crate::boot::init::AP_INHERITED_CONDS`].
pub(crate) const AP_INHERITED_CONDS: &[Condition] = &[APIC_READY, IPI_LINE_READY];

/// The architecture-specific part of `boot::init::ULTIMATE_GLOBAL_CONDS`.
pub(crate) const ULTIMATE_GLOBAL_CONDS: &[Condition] = &[
    ACPI_INFO_READY,
    POWER_READY,
    #[cfg(feature = "cvm_guest")]
    unaccepted::MEMORY_ACCEPTED,
    #[cfg(feature = "cvm_guest")]
    TDX_EARLY_CONSOLE_PROBED,
];

/// The architecture-specific part of `boot::init::ULTIMATE_PER_CPU_CONDS`.
pub(crate) const ULTIMATE_PER_CPU_CONDS: &[Condition] = &[];

/// Initializes the architecture-specific part of OSTD on the bootstrapping processor.
pub(crate) fn late_init_on_bsp<H: History>(ctx: BootstrapCtx<H>) -> BootstrapCtx<impl History> {
    let (io_mem_builder, ctx) = ctx.run_once_with_output(CreateIoMemAllocatorBuilder);
    let (io_mem_builder, ctx) = ctx.run_once_with_output(InitApic { io_mem_builder });
    let (io_mem_builder, ctx) = ctx.run_once_with_output(InitIrqChip { io_mem_builder });
    let ctx = ctx
        .run_once(InitIpi)
        .run_once(InitTscFreq)
        .run_once(InitTimerOnBsp)
        .run_once(BootAllAps);

    #[cfg(feature = "cvm_guest")]
    let ctx = ctx.run_once(AcceptMemory);

    let (io_mem_builder, ctx) = ctx.run_once_with_output(InitIommu { io_mem_builder });
    let ctx = ctx
        .run_once(InitIoAllocators { io_mem_builder })
        .run_once(InitAcpiInfo)
        .run_once(InitPower);

    #[cfg(feature = "cvm_guest")]
    let ctx = ctx.run_once(InitTdxEarlyConsole);

    ctx
}

/// Initializes the architecture-specific part of OSTD on an application processor.
pub(crate) fn init_on_ap<H: History>(ctx: BootstrapCtx<H>) -> BootstrapCtx<impl History> {
    ctx.run_once(InitTimerOnAp)
}

/// Returns the frequency of TSC. The unit is Hz.
pub fn tsc_freq() -> u64 {
    use core::sync::atomic::Ordering;

    kernel::tsc::TSC_FREQ.load(Ordering::Acquire)
}

/// Reads the current value of the processor's time-stamp counter (TSC).
pub fn read_tsc() -> u64 {
    use core::arch::x86_64::_rdtsc;

    // SAFETY: It is safe to read a time-related counter.
    unsafe { _rdtsc() }
}

/// Reads a hardware generated 64-bit random value.
///
/// Returns `None` if no random value was generated.
pub fn read_random() -> Option<u64> {
    use core::arch::x86_64::_rdrand64_step;

    use cpu::extension::{IsaExtensions, has_extensions};

    if !has_extensions(IsaExtensions::RDRAND) {
        return None;
    }

    // Recommendation from "Intel(R) Digital Random Number Generator (DRNG) Software
    // Implementation Guide" - Section 5.2.1 and "Intel(R) 64 and IA-32 Architectures
    // Software Developer's Manual" - Volume 1 - Section 7.3.17.1.
    const RETRY_LIMIT: usize = 10;

    for _ in 0..RETRY_LIMIT {
        let mut val = 0;
        let generated = unsafe { _rdrand64_step(&mut val) };
        if generated == 1 {
            return Some(val);
        }
    }
    None
}

pub(crate) fn enable_cpu_features() {
    use cpu::extension::{IsaExtensions, has_extensions};
    use x86_64::registers::{
        control::{Cr0Flags, Cr4Flags},
        xcontrol::XCr0Flags,
    };

    cpu::extension::init();
    vm::init();

    let mut cr0 = x86_64::registers::control::Cr0::read();
    cr0 |= Cr0Flags::WRITE_PROTECT;
    // These FPU control bits should be set for new CPUs (e.g., all CPUs with 64-bit support) and
    // modern OSes. See recommendation from "Intel(R) 64 and IA-32 Architectures Software
    // Developer's Manual" - Volume 3 - Section 10.2.1, Configuring the x87 FPU Environment.
    cr0 |= Cr0Flags::NUMERIC_ERROR | Cr0Flags::MONITOR_COPROCESSOR;
    // SAFETY: The flags only make the CPU report more errors in the kernel mode.
    unsafe { x86_64::registers::control::Cr0::write(cr0) };

    let mut cr4 = x86_64::registers::control::Cr4::read();
    cr4 |= Cr4Flags::OSFXSR | Cr4Flags::OSXMMEXCPT_ENABLE | Cr4Flags::PAGE_GLOBAL;
    if has_extensions(IsaExtensions::XSAVE) {
        cr4 |= Cr4Flags::OSXSAVE;
    }
    // For now, we unconditionally require the `rdfsbase`, `wrfsbase`, `rdgsbase`, and `wrgsbase`
    // instructions because they are used when switching contexts, getting the address of a
    // CPU-local variable, e.t.c. Meanwhile, this is at a very early stage of the boot process, so
    // we want to avoid failing immediately even if we cannot enable these instructions (though the
    // kernel will certainly fail later when they are absent).
    //
    // Note that this also enables the userspace to control their own FS/GS bases, which requires
    // the kernel to properly deal with the arbitrary base values set by the userspace program.
    if has_extensions(IsaExtensions::FSGSBASE) {
        cr4 |= Cr4Flags::FSGSBASE;
    }
    // SAFETY: The flags only make more instructions available and enable global pages, which the
    // page table code takes into account when flushing the TLB.
    unsafe { x86_64::registers::control::Cr4::write(cr4) };

    if has_extensions(IsaExtensions::XSAVE) {
        let mut xcr0 = x86_64::registers::xcontrol::XCr0::read();
        xcr0 |= XCr0Flags::SSE;
        if has_extensions(IsaExtensions::AVX) {
            xcr0 |= XCr0Flags::AVX;
        }
        if has_extensions(IsaExtensions::AVX512F) {
            xcr0 |= XCr0Flags::OPMASK | XCr0Flags::ZMM_HI256 | XCr0Flags::HI16_ZMM;
        }
        // SAFETY: The CPU supports the extended states that we enable, which are saved and restored
        // along with the user context.
        unsafe { x86_64::registers::xcontrol::XCr0::write(xcr0) };
    }

    cpu::context::enable_essential_features();

    mm::enable_essential_features();
}

/// Inserts a TDX-specific code block.
///
/// This macro conditionally executes a TDX-specific code block based on the following conditions:
/// (1) The `cvm_guest` feature is enabled at compile time.
/// (2) The TDX feature is detected at runtime via `::tdx_guest::tdx_is_enabled()`.
///
/// If both conditions are met, the `if_block` is executed. If an `else_block` is provided, it will be executed
/// when either the `cvm_guest` feature is not enabled or the TDX feature is not detected at runtime.
#[macro_export]
macro_rules! if_tdx_enabled {
    // Match when there is an else block
    ($if_block:block else $else_block:block) => {{
        #[cfg(feature = "cvm_guest")]
        {
            if ::tdx_guest::tdx_is_enabled() {
                $if_block
            } else {
                $else_block
            }
        }
        #[cfg(not(feature = "cvm_guest"))]
        {
            $else_block
        }
    }};
    // Match when there is no else block
    ($if_block:block) => {{
        #[cfg(feature = "cvm_guest")]
        {
            if ::tdx_guest::tdx_is_enabled() {
                $if_block
            }
        }
    }};
}

pub use if_tdx_enabled;
