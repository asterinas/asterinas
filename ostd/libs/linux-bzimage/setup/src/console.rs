// SPDX-License-Identifier: MPL-2.0

//! A serial console.

use core::fmt::{self, Write};

use uart_16550::{Config, Uart16550Tty, backend::PioBackend};

use crate::sync::Mutex;

struct Stdout {
    /// The serial port, or `None` if it is missing or broken.
    serial_port: Option<Uart16550Tty<PioBackend>>,
}

impl Stdout {
    fn new() -> Self {
        // FIXME: Is it safe to assume that the serial port always exists?
        // This performs the hardware initialization and a loopback test.
        // Some machines have no COM1: drop the output there instead of panicking.
        let serial_port = unsafe { Uart16550Tty::new_port(0x3F8, Config::DEFAULT) }.ok();

        Self { serial_port }
    }
}

impl Write for Stdout {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        match &mut self.serial_port {
            Some(serial_port) => serial_port.write_str(s),
            None => Ok(()),
        }
    }
}

static STDOUT: Mutex<Option<Stdout>> = Mutex::new(None);

/// Prints a format string and its arguments to the standard output.
pub(crate) fn print_fmt(args: fmt::Arguments) {
    let mut stdout = STDOUT.lock();

    // Fast path: The standard output has been initialized.
    if let Some(inner) = stdout.as_mut() {
        inner.write_fmt(args).unwrap();
        return;
    }

    // Initialize the standard output and print the string.
    let mut inner = Stdout::new();
    inner.write_fmt(args).unwrap();
    *stdout = Some(inner);
}

/// Prints to the standard output, with a newline.
#[macro_export]
macro_rules! println {
    ($fmt:literal $($arg:tt)*) => {
        $crate::console::print_fmt(format_args!(concat!($fmt, "\n") $($arg)*))
    }
}
