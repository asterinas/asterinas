// SPDX-License-Identifier: MPL-2.0

//! NS16550A UART.
//!
//! This is used as an early console in x86 and LoongArch. It also exists on some (but not all)
//! RISC-V and ARM platforms.
//!
//! The `uart_16550` crate drives the hardware. This module adds the console configuration and the
//! console behavior on top of it.

use core::fmt;

use uart_16550::{
    BaudRate, Config, InitError, Uart16550,
    backend::Backend,
    spec::{
        NUM_REGISTERS,
        registers::{FifoTriggerLevel, IER},
    },
};

use crate::{
    io::IoMem,
    mm::{HasSize, VmIoOnce},
};

/// The configuration of a UART that serves as a console.
///
/// A FIFO trigger level of one raises an IRQ for every received byte, which keeps the latency of
/// interactive input low.
const CONFIG: Config = Config {
    interrupts: IER::DATA_READY,
    fifo_trigger_level: Some(FifoTriggerLevel::One),
    baud_rate: BaudRate::Baud115200,
    ..Config::DEFAULT
};

/// An NS16550A UART that serves as a console.
///
/// This wraps the [`Uart16550`] driver of the `uart_16550` crate and adds:
/// - the console configuration, which [`Self::init`] applies,
/// - a safe constructor for UARTs behind an [`IoMem`] ([`Self::new_io_mem`]),
/// - sending and receiving single bytes, and
/// - a [`fmt::Write`] implementation that translates `\n` into `\r\n` for terminals.
#[derive(Debug)]
pub struct Ns16550aUart<B: Backend> {
    uart: Uart16550<B>,
}

impl<B: Backend> Ns16550aUart<B> {
    /// Creates a new instance without touching the device.
    pub(crate) const fn new(uart: Uart16550<B>) -> Self {
        Self { uart }
    }

    /// Initializes the device.
    ///
    /// This will set the baud rate to 115200 bps and configure IRQs to trigger when new data is
    /// received.
    ///
    /// This fails if no device answers, e.g., because the UART is absent.
    pub fn init(&mut self) -> Result<(), InitError> {
        self.uart.init(CONFIG)
    }

    /// Sends a byte.
    ///
    /// If no room is available, it will spin until there is room.
    pub fn send(&mut self, data: u8) {
        self.uart.send_bytes_exact(&[data]);
    }

    /// Receives a byte.
    ///
    /// If no byte is available, it will return `None`.
    pub fn recv(&mut self) -> Option<u8> {
        self.uart.try_receive_byte().ok()
    }
}

impl Ns16550aUart<IoMemBackend> {
    /// Creates a new instance that accesses the registers via `io_mem`.
    ///
    /// # Panics
    ///
    /// This method panics if `io_mem` does not cover all registers.
    pub fn new_io_mem(io_mem: IoMem) -> Self {
        assert!(io_mem.size() >= NUM_REGISTERS);

        // SAFETY: The `IoMem` covers all registers and provides exclusive access to them.
        let uart = unsafe { Uart16550::new_with_backend(IoMemBackend { io_mem }) };
        Self::new(uart)
    }
}

impl<B: Backend> fmt::Write for Ns16550aUart<B> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for c in s.as_bytes() {
            if *c == b'\n' {
                self.send(b'\r');
            }
            self.send(*c);
        }
        Ok(())
    }
}

/// Access to NS16550A registers via `IoMem`.
#[derive(Debug)]
pub struct IoMemBackend {
    io_mem: IoMem,
}

impl Backend for IoMemBackend {
    unsafe fn read(&mut self, register_offset: u8) -> u8 {
        self.io_mem.read_once(usize::from(register_offset)).unwrap()
    }

    unsafe fn write(&mut self, register_offset: u8, value: u8) {
        self.io_mem
            .write_once(usize::from(register_offset), &value)
            .unwrap();
    }
}
