// SPDX-License-Identifier: MPL-2.0

//! The console I/O.

use core::ptr::NonNull;

use spin::Once;
use uart_16550::{Uart16550, backend::MmioBackend};

use crate::{
    arch::{boot::DEVICE_TREE, mm::paddr_to_daddr},
    boot::EarlyCmdline,
    console::uart_ns16650a::Ns16550aUart,
    sync::{LocalIrqDisabled, SpinLock},
};

/// The primary serial port, which serves as an early console.
pub static SERIAL_PORT: Once<SpinLock<Ns16550aUart<MmioBackend>, LocalIrqDisabled>> = Once::new();

/// The distance between two consecutive registers in bytes.
const REG_STRIDE: u8 = 1;

/// Initializes the serial port.
pub(crate) fn init(early_cmdline: &EarlyCmdline) {
    if !early_cmdline.has_early_console {
        return;
    }

    let Some(base_address) = lookup_uart_base_address() else {
        return;
    };

    let Some(base) = NonNull::new(paddr_to_daddr(base_address) as *mut u8) else {
        return;
    };
    // SAFETY:
    // 1. The base address is valid and correct because it is acquired from the device tree and
    //    mapped in DMW2.
    // 2. FIXME: We should reserve the address region in `io_mem_allocator` to ensure the
    //    exclusive ownership.
    let Ok(uart) = (unsafe { Uart16550::new_mmio(base, REG_STRIDE) }) else {
        return;
    };
    let mut serial = Ns16550aUart::new(uart);
    if serial.init().is_err() {
        return;
    }
    SERIAL_PORT.call_once(move || SpinLock::new(serial));
}

fn lookup_uart_base_address() -> Option<usize> {
    let device_tree = DEVICE_TREE.get().unwrap();
    let stdout_path = device_tree
        .find_node("/chosen")?
        .property("stdout-path")?
        .as_str()?;
    let stdout = device_tree.find_node(stdout_path)?;
    if stdout.compatible()?.all().any(|c| c == "ns16550a") {
        Some(stdout.reg()?.next()?.starting_address as usize)
    } else {
        None
    }
}
