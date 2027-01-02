// SPDX-License-Identifier: MPL-2.0

//! Power management.

pub(in crate::arch) use self::init::InitPower;

mod qemu_isa_debug {
    //! The isa-debug-exit device in QEMU.
    //!
    //! Reference: <https://elixir.bootlin.com/qemu/v10.1.2/source/hw/misc/debugexit.c>

    use spin::Once;

    use crate::{arch::device::io_port::WriteOnlyAccess, io::IoPort, power::ExitCode};

    // For `qemu-system-x86_64`, the exit code will be `(code << 1) | 1`. So it is not possible to
    // let QEMU invoke `exit(0)`. We also need to check if the exit code is returned by the kernel,
    // so we cannot use `0` as `EXIT_SUCCESS` because it may conflict with QEMU's return value `1`,
    // which indicates that QEMU itself fails.
    const EXIT_SUCCESS: u32 = 0x10;
    const EXIT_FAILURE: u32 = 0x20;

    static DEBUG_EXIT_PORT: Once<IoPort<u32, WriteOnlyAccess>> = Once::new();

    pub(super) fn try_exit_qemu(code: ExitCode) {
        let value = match code {
            ExitCode::Success => EXIT_SUCCESS,
            ExitCode::Failure => EXIT_FAILURE,
        };

        // If possible, keep this method panic-free because it may be called by the panic handler.
        if let Some(port) = DEBUG_EXIT_PORT.get() {
            port.write(value);
        }
    }

    pub(super) fn init() {
        const DEBUG_EXIT_PORT_NUM: u16 = 0xF4;

        let debug_exit_port = IoPort::acquire(DEBUG_EXIT_PORT_NUM).unwrap();

        DEBUG_EXIT_PORT.call_once(|| debug_exit_port);
    }
}

/// Attempts to power off the system using an architecture-specific mechanism.
///
/// On x86, this function attempts to power off the system through QEMU's ISA debug-exit device if
/// QEMU was detected during initialization. Otherwise, it does nothing and returns.
pub fn try_poweroff(code: crate::power::ExitCode) {
    qemu_isa_debug::try_exit_qemu(code);
}

/// Attempts to restart the system using an architecture-specific mechanism.
///
/// On x86, this function currently does nothing and returns.
pub fn try_restart(_code: crate::power::ExitCode) {
    // TODO: Add an OSTD-level restart mechanism for x86.
}

mod init {
    use super::qemu_isa_debug;
    use crate::{
        bootstrap::{BootstrapStep, Condition},
        cpu::{CPU_FEATURES_ENABLED, local::CPU_LOCAL_READY},
        io::IO_ALLOCATORS_READY,
        irq::TRAP_HANDLING_READY,
        mm::heap::HEAP_READY,
        power::POWER_READY,
    };

    /// A step that initializes power management, which is only supported in QEMU for now.
    pub(in crate::arch) struct InitPower;

    // SAFETY: `run_once` queries the hypervisor with `cpuid`,
    // which causes virtualization exceptions in a TDX guest.
    // It acquires an I/O port, which is never released.
    unsafe impl BootstrapStep for InitPower {
        type Output = ();

        const NAME: &'static str = "arch::power::InitPower";
        const REQUIRED_CONDS: &'static [Condition] = &[
            CPU_FEATURES_ENABLED,
            CPU_LOCAL_READY,
            HEAP_READY,
            TRAP_HANDLING_READY,
            IO_ALLOCATORS_READY,
        ];
        const WILL_ADD_CONDS: &'static [Condition] = &[POWER_READY];

        unsafe fn run_once(self) {
            use crate::arch::cpu::cpuid;

            if !cpuid::query_if_running_in_qemu() {
                return;
            }

            // FIXME: We assume that the kernel is running in QEMU with the following QEMU command line
            // arguments that specify the isa-debug-exit device:
            // `-device isa-debug-exit,iobase=0xf4,iosize=0x04`.
            crate::info!(
                "QEMU hypervisor detected, assuming that the isa-debug-exit device exists"
            );

            qemu_isa_debug::init();
        }
    }
}
