// SPDX-License-Identifier: MPL-2.0

//! NS16550A UART console support.

use alloc::string::ToString;

use fdt::node::FdtNode;
use fdt_util::{AcquireIoMems, AcquireIrqLines};
use ostd::{arch::irq::MappedIrqLine, console::uart_ns16650a::Ns16550aUart, sync::SpinLock};
use spin::Once;
use uart_16550::spec::NUM_REGISTERS;

use crate::console::{Uart, UartConsole};

pub(super) const FDT_COMPATIBLES: [&str; 1] = ["ns16550a"];

/// IRQ line for UART serial.
static IRQ_LINE: Once<MappedIrqLine> = Once::new();

pub(super) fn init(fdt_node: FdtNode) {
    let Some([io_mem]) = fdt_node.acquire_io_mems([NUM_REGISTERS]) else {
        return;
    };
    let Some([mut irq_line]) = fdt_node.acquire_irq_lines() else {
        return;
    };

    let mut uart = Ns16550aUart::new_io_mem(io_mem);
    if let Err(err) = uart.init() {
        ostd::warn!("NS16550A initialization failed: {:?}", err);
        return;
    }

    let uart_console = UartConsole::new(SpinLock::new(uart));

    aster_console::register_device(
        aster_console::UART_CONSOLE_NAME.to_string(),
        uart_console.clone(),
    );

    let cloned_uart_console = uart_console.clone();
    irq_line.on_active(move |_| cloned_uart_console.trigger_input_callbacks());
    IRQ_LINE.call_once(move || irq_line);
    uart_console.uart().flush();

    ostd::info!("Registered NS16550A as a console");
}
