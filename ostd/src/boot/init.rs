// SPDX-License-Identifier: MPL-2.0

//! The bootstrap process of OSTD.
//!
//! [`init_on_bsp`] and [`init_on_ap`] are the main workflows,
//! which run the bootstrap steps defined by individual modules in order.
//! The rest of this file specifies the conditions
//! that hold before the workflows and those that the last steps require,
//! and defines the steps that belong to the boot process itself.
//!
//! The order of the steps is checked at compile time.
//! See the [`bootstrap`] module for how this works and how to add a step.
//!
//! [`bootstrap`]: crate::bootstrap

use alloc::string::ToString;
use core::sync::atomic::{AtomicBool, Ordering};

use super::{BootInfo, EARLY_INFO, INFO};
use crate::{
    arch,
    bootstrap::{BootstrapCtx, BootstrapStep, Condition, CpuRole, History, Record},
    console::{EARLY_CONSOLE_PROBED, InitEarlyConsole},
    cpu::{
        CPU_COUNT_READY, CPU_FEATURES_ENABLED, EnableCpuFeatures, InitCpuOnAp, InitCpuOnBsp,
        local::CPU_LOCAL_READY,
    },
    irq::{
        EnableLocalIrq, IRQ_CHIP_READY, InitTrapHandling, LOCAL_IRQ_ENABLED, TRAP_HANDLING_READY,
    },
    log::{InitLog, LOG_READY},
    mm::{
        frame::{
            allocator::{FRAME_ALLOC_READY, InitEarlyFrameAllocator, InitFrameAllocator},
            meta::{FRAME_METADATA_READY, InitFrameMetadata},
        },
        heap::HEAP_READY,
        kspace::{
            ActivateKernelPageTable, InitKernelPageTable, KERNEL_PAGE_TABLE_ACTIVE,
            KERNEL_PAGE_TABLE_READY,
        },
        page_table::boot_pt::{BOOT_PAGE_TABLE_IN_USE, DismissBootPageTable},
    },
    smp::{ALL_APS_ONLINE, APS_BOOTED, IPI_SENDER_READY, InitIpiSender},
    sync::{InitRcu, RCU_READY},
    timer::{LOCAL_TIMER_STARTED, TIMER_READY},
};

/// Bootstraps OSTD on the bootstrap processor (BSP).
///
/// All functionalities of OSTD are available after the call.
///
/// # Safety
///
/// The safety conditions are the same as those of [`start_kernel`],
/// which are also what makes the conditions in [`Bsp`] hold.
///
/// [`start_kernel`]: super::start_kernel
pub(crate) unsafe fn init_on_bsp() {
    // SAFETY: The caller ensures that this function is called only once on the BSP,
    // and that `EARLY_BOOT_INFO_READY` and `BOOT_PAGE_TABLE_IN_USE` hold.
    // No other conditions hold because no steps have run
    // and the caller ensures the initial state of IRQs, APs, and CPU-local storage.
    // We do not hold any guards below.
    let ctx = unsafe { BootstrapCtx::<Bsp>::new_once() };

    let ctx = ctx
        .run_once(EnableCpuFeatures)
        .run_once(InitEarlyFrameAllocator)
        .run_once(InitEarlyConsole)
        .run_once(InitLog)
        .run_once(InitCpuOnBsp);

    let (meta_pages, ctx) = ctx.run_once_with_output(InitFrameMetadata);
    // SAFETY: The pages are the output of `InitFrameMetadata`.
    let init_kernel_page_table = unsafe { InitKernelPageTable::new(meta_pages) };
    let ctx = ctx
        .run_once(InitFrameAllocator)
        .run_once(init_kernel_page_table)
        .run_once(ActivateKernelPageTable)
        .run_once(InitRcu)
        .run_once(InitBootInfo);

    let ctx = arch::late_init_on_bsp(ctx.run_once(InitTrapHandling));

    ctx.run_once(InitIpiSender)
        .run_once(DismissBootPageTable)
        .run_once(EnableLocalIrq)
        .run_once(RunInitFuncs)
        .finish();

    IS_IN_PROGRESS.store(false, Ordering::Relaxed);
}

/// Bootstraps OSTD on an application processor (AP).
///
/// # Safety
///
/// This function must be called only once on each AP, before running any other code
/// that relies on the conditions added here.
/// The AP must be booted by [`BootAllAps`] and `cpu_id` must be its CPU ID.
/// Local IRQs must be disabled.
///
/// [`BootAllAps`]: crate::boot::smp::BootAllAps
pub(crate) unsafe fn init_on_ap(cpu_id: u32) {
    // SAFETY: The caller ensures that this function is called only once on this AP,
    // which is booted by `BootAllAps`.
    // `AP_INHERITED_CONDS` hold because `BootAllAps` requires them.
    // `APS_BOOTED` holds because this AP is running.
    // `BOOT_PAGE_TABLE_IN_USE` holds because `BootAllAps` boots APs with the boot page table.
    // No other per-CPU conditions hold because no steps have run on this AP
    // and the caller ensures that local IRQs are disabled.
    // We do not hold any guards below.
    let ctx = unsafe { BootstrapCtx::<Ap>::new_once() };

    // SAFETY: The caller ensures that the CPU ID is correct.
    let init_cpu = unsafe { InitCpuOnAp::new(cpu_id) };
    let ctx = ctx
        .run_once(init_cpu)
        .run_once(EnableCpuFeatures)
        .run_once(InitTrapHandling)
        .run_once(ActivateKernelPageTable);

    arch::init_on_ap(ctx)
        .run_once(EnableLocalIrq)
        .run_once(DismissBootPageTable)
        .run_once(CompleteBootstrapOnAp)
        .finish();
}

/// Returns whether the bootstrap phase is still in progress on the BSP.
pub(crate) fn is_in_progress() -> bool {
    IS_IN_PROGRESS.load(Ordering::Relaxed)
}

static IS_IN_PROGRESS: AtomicBool = AtomicBool::new(true);

/// The global conditions that an AP can rely on from the very beginning.
///
/// They are required by [`BootAllAps`], so they hold when the BSP boots APs.
///
/// [`BootAllAps`]: crate::boot::smp::BootAllAps
pub(crate) const AP_INHERITED_CONDS: &[Condition] = {
    const COMMON: &[Condition] = &[
        EARLY_BOOT_INFO_READY,
        LOG_READY,
        CPU_COUNT_READY,
        FRAME_METADATA_READY,
        FRAME_ALLOC_READY,
        HEAP_READY,
        KERNEL_PAGE_TABLE_READY,
        RCU_READY,
        IRQ_CHIP_READY,
        TIMER_READY,
    ];
    const ARCH: &[Condition] = arch::AP_INHERITED_CONDS;

    &Condition::concat::<{ COMMON.len() + ARCH.len() }>(COMMON, ARCH)
};

// The state of an individual CPU cannot be inherited by another CPU.
const _: () = {
    let mut i = 0;
    while i < AP_INHERITED_CONDS.len() {
        assert!(AP_INHERITED_CONDS[i].is_global());
        i += 1;
    }
};

/// The bootstrap processor.
enum Bsp {}

impl History for Bsp {
    const RECORD: &'static Record = &Record::BspStart {
        initial: &[EARLY_BOOT_INFO_READY, BOOT_PAGE_TABLE_IN_USE],
    };
}

impl CpuRole for Bsp {}

/// An application processor.
enum Ap {}

impl History for Ap {
    const RECORD: &'static Record = &Record::ApStart {
        inherited: AP_INHERITED_CONDS,
        initial: &[APS_BOOTED, BOOT_PAGE_TABLE_IN_USE],
    };
}

impl CpuRole for Ap {}

/// The ultimate per-CPU conditions, under which the kernel above OSTD can run on a CPU.
///
/// They are required by the last step on every CPU.
const ULTIMATE_PER_CPU_CONDS: &[Condition] = {
    const COMMON: &[Condition] = &[
        CPU_FEATURES_ENABLED,
        CPU_LOCAL_READY,
        KERNEL_PAGE_TABLE_ACTIVE,
        TRAP_HANDLING_READY,
        LOCAL_TIMER_STARTED,
        LOCAL_IRQ_ENABLED,
    ];
    const ARCH: &[Condition] = arch::ULTIMATE_PER_CPU_CONDS;

    &Condition::concat::<{ COMMON.len() + ARCH.len() }>(COMMON, ARCH)
};

/// The ultimate global conditions, under which the kernel above OSTD can run.
///
/// They are required only by the last step on the BSP
/// because APs do not know which global conditions the BSP has added since it booted them.
const ULTIMATE_GLOBAL_CONDS: &[Condition] = {
    const COMMON: &[Condition] = &[
        BOOT_INFO_READY,
        EARLY_CONSOLE_PROBED,
        LOG_READY,
        CPU_COUNT_READY,
        FRAME_METADATA_READY,
        FRAME_ALLOC_READY,
        HEAP_READY,
        KERNEL_PAGE_TABLE_READY,
        RCU_READY,
        IRQ_CHIP_READY,
        TIMER_READY,
        crate::io::IO_ALLOCATORS_READY,
        ALL_APS_ONLINE,
        IPI_SENDER_READY,
    ];
    const ARCH: &[Condition] = arch::ULTIMATE_GLOBAL_CONDS;

    &Condition::concat::<{ COMMON.len() + ARCH.len() }>(COMMON, ARCH)
};

/// The early boot information is ready.
///
/// Specifically, [`EARLY_INFO`] is initialized.
/// So is the device tree on the architectures that use one.
/// The memory that they refer to is not usable memory, so it will not be overwritten.
/// It is accessible via the linear mapping in the boot page table or the kernel page table.
pub(crate) const EARLY_BOOT_INFO_READY: Condition =
    Condition::global("boot::EARLY_BOOT_INFO_READY");

/// The boot information is ready, so [`boot_info`] can be called.
///
/// [`boot_info`]: super::boot_info
const BOOT_INFO_READY: Condition = Condition::global("boot::init::BOOT_INFO_READY");

/// A step that initializes the boot information.
///
/// This step copies the boot-time accessible information to the heap to
/// allow [`boot_info`] to work properly.
///
/// [`boot_info`]: super::boot_info
struct InitBootInfo;

// SAFETY: `run_once` allocates memory from the heap. It sets `INFO`, which is never cleared.
unsafe impl BootstrapStep for InitBootInfo {
    type Output = ();

    const NAME: &'static str = "boot::init::InitBootInfo";
    const REQUIRED_CONDS: &'static [Condition] = &[
        EARLY_BOOT_INFO_READY,
        CPU_FEATURES_ENABLED,
        CPU_LOCAL_READY,
        HEAP_READY,
    ];
    const WILL_ADD_CONDS: &'static [Condition] = &[BOOT_INFO_READY];

    unsafe fn run_once(self) {
        let boot_time_info = EARLY_INFO.get().unwrap();

        INFO.call_once(|| BootInfo {
            bootloader_name: boot_time_info.bootloader_name.to_string(),
            kernel_cmdline: boot_time_info.kernel_cmdline.to_string(),
            initramfs: boot_time_info.initramfs,
            framebuffer_arg: boot_time_info.framebuffer_arg,
            memory_regions: boot_time_info.memory_regions.to_vec(),
        });
    }
}

/// The initialization functions registered by the kernel above OSTD have been called.
const INIT_FUNCS_RUN: Condition = Condition::global("boot::init::INIT_FUNCS_RUN");

/// A step that calls the initialization functions registered by the kernel above OSTD.
///
/// The component system uses such functions to register components.
///
/// This is the last step on the BSP, so it requires all ultimate conditions.
struct RunInitFuncs;

// SAFETY: The functions are defined by the kernel above OSTD.
// So all conditions that are necessary to run the kernel are required.
unsafe impl BootstrapStep for RunInitFuncs {
    type Output = ();

    const NAME: &'static str = "boot::init::RunInitFuncs";
    const REQUIRED_CONDS: &'static [Condition] = &Condition::concat::<
        { ULTIMATE_GLOBAL_CONDS.len() + ULTIMATE_PER_CPU_CONDS.len() },
    >(
        ULTIMATE_GLOBAL_CONDS, ULTIMATE_PER_CPU_CONDS
    );
    const CONFLICTING_CONDS: &'static [Condition] = &[BOOT_PAGE_TABLE_IN_USE];
    const WILL_ADD_CONDS: &'static [Condition] = &[INIT_FUNCS_RUN];

    unsafe fn run_once(self) {
        unsafe extern "C" {
            fn __sinit_array();
            fn __einit_array();
        }
        type InitFunc = unsafe extern "C" fn();

        let start = __sinit_array as *const () as *const InitFunc;
        let end = __einit_array as *const () as *const InitFunc;
        let num_funcs = (end.addr() - start.addr()) / size_of::<InitFunc>();
        for i in 0..num_funcs {
            // SAFETY: The linker script collects all `.init_array` sections between the two symbols.
            // By the ELF ABI, they form an array of aligned pointers to functions of this type.
            // The functions can be called because the kernel above OSTD can run now.
            unsafe { (*start.add(i))() };
        }
    }
}

/// The bootstrap phase of the current AP is complete.
///
/// The kernel above OSTD can run on the AP after the BSP has also completed its bootstrap phase.
/// See [`register_ap_entry`] for how the AP waits for this.
///
/// [`register_ap_entry`]: crate::boot::smp::register_ap_entry
const AP_BOOTSTRAP_COMPLETED: Condition = Condition::per_cpu("boot::init::AP_BOOTSTRAP_COMPLETED");

/// A step that completes the bootstrap phase of an AP.
///
/// This is the last step on APs, so it requires all ultimate per-CPU conditions.
/// It has nothing else to do.
struct CompleteBootstrapOnAp;

// SAFETY: `run_once` does nothing.
// `AP_BOOTSTRAP_COMPLETED` holds because all conditions that it stands for are required.
// No step on an AP removes them afterwards because this is the last one.
unsafe impl BootstrapStep for CompleteBootstrapOnAp {
    type Output = ();

    const NAME: &'static str = "boot::init::CompleteBootstrapOnAp";
    const REQUIRED_CONDS: &'static [Condition] = ULTIMATE_PER_CPU_CONDS;
    const CONFLICTING_CONDS: &'static [Condition] = &[BOOT_PAGE_TABLE_IN_USE];
    const WILL_ADD_CONDS: &'static [Condition] = &[AP_BOOTSTRAP_COMPLETED];

    unsafe fn run_once(self) {}
}
