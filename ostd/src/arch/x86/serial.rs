// SPDX-License-Identifier: MPL-2.0

//! The console I/O.

use core::array;

use spin::Once;
use uart_16550::{Uart16550, backend::Backend, spec::NUM_REGISTERS};
use x86_64::instructions::port::ReadWriteAccess;

use crate::{
    boot::EarlyCmdline,
    console::uart_ns16650a::Ns16550aUart,
    io::{IoPort, reserve_io_port_range},
    sync::{LocalIrqDisabled, SpinLock},
};

/// The primary serial port, which serves as an early console.
pub static SERIAL_PORT: Once<SpinLock<Ns16550aUart<SerialAccess>, LocalIrqDisabled>> = Once::new();

/// Access to serial registers via I/O ports in x86.
#[derive(Debug)]
pub struct SerialAccess {
    ports: [IoPort<u8, ReadWriteAccess>; NUM_REGISTERS],
}

impl SerialAccess {
    /// # Safety
    ///
    /// The caller must ensure that the base port is a valid serial base port and that it has
    /// exclusive ownership of the serial registers.
    unsafe fn new(port: u16) -> Self {
        Self {
            // SAFETY: The safety is upheld by the caller.
            ports: array::from_fn(|i| unsafe { IoPort::new(port + i as u16) }),
        }
    }
}

impl Backend for SerialAccess {
    unsafe fn read(&mut self, register_offset: u8) -> u8 {
        self.ports[usize::from(register_offset)].read()
    }

    unsafe fn write(&mut self, register_offset: u8, value: u8) {
        self.ports[usize::from(register_offset)].write(value);
    }
}

/// Initializes the serial port.
///
/// # Safety
///
/// This function should be called only once.
pub(crate) unsafe fn init(early_cmdline: &EarlyCmdline) {
    if !early_cmdline.has_early_console {
        return;
    }

    // SAFETY:
    // 1. The legacy COM1 serial port at 0x3F8 can be disabled via the command line.
    //    (FIXME: This needs to be confirmed by checking the ACPI table or using more specific
    //    kernel parameters to obtain early information for building the early console.)
    // 2. `reserve_io_port_range` guarantees exclusive ownership of the I/O registers.
    let access = unsafe { SerialAccess::new(0x3F8) };
    // SAFETY: `SerialAccess` provides access to all registers.
    let mut serial = Ns16550aUart::new(unsafe { Uart16550::new_with_backend(access) });
    if serial.init().is_err() {
        // The `IoPort`s in the UART are backed by statically reserved ranges,
        // but dropping the UART would recycle these ranges through the port
        // allocator, which is not initialized yet at this point.
        core::mem::forget(serial);
        return;
    }

    SERIAL_PORT.call_once(|| SpinLock::new(serial));
}
reserve_io_port_range!(0x3F8..0x400);

#[cfg(feature = "cvm_guest")]
pub(super) use self::init::{InitTdxEarlyConsole, TDX_EARLY_CONSOLE_PROBED};

#[cfg(feature = "cvm_guest")]
mod init {
    use super::*;
    use crate::{
        boot::{self, EARLY_BOOT_INFO_READY},
        bootstrap::{BootstrapStep, Condition},
        irq::TRAP_HANDLING_READY,
    };

    /// The early console has been probed in a TDX guest.
    ///
    /// This is separate from [`EARLY_CONSOLE_PROBED`],
    /// which does not cover the console of a TDX guest.
    ///
    /// [`EARLY_CONSOLE_PROBED`]: crate::console::EARLY_CONSOLE_PROBED
    pub(in crate::arch) const TDX_EARLY_CONSOLE_PROBED: Condition =
        Condition::global("arch::serial::TDX_EARLY_CONSOLE_PROBED");

    /// A step that initializes the early console if the kernel runs in a TDX guest.
    pub(in crate::arch) struct InitTdxEarlyConsole;

    // SAFETY: `run_once` accesses I/O ports,
    // which causes virtualization exceptions in a TDX guest.
    // No other steps access the hardware of the console.
    unsafe impl BootstrapStep for InitTdxEarlyConsole {
        type Output = ();

        const NAME: &'static str = "arch::serial::InitTdxEarlyConsole";
        const REQUIRED_CONDS: &'static [Condition] = &[EARLY_BOOT_INFO_READY, TRAP_HANDLING_READY];
        const WILL_ADD_CONDS: &'static [Condition] = &[TDX_EARLY_CONSOLE_PROBED];

        unsafe fn run_once(self) {
            crate::arch::if_tdx_enabled!({
                // SAFETY: This is called only once
                // because this step and `InitEarlyConsole` do not both call the function.
                unsafe { init(boot::early_cmdline()) };
            });
        }
    }
}
