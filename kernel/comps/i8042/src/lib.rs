// SPDX-License-Identifier: MPL-2.0

//! The i8042 platform driver for PS/2 keyboards and mice.
#![no_std]
#![deny(unsafe_code)]
#![cfg(target_arch = "x86_64")]

extern crate alloc;

use aster_core::{power::Priority, register_restart_handler};
use component::{ComponentInitError, init_component};
use ostd::power::ExitCode;

// Set this crate's log prefix for `ostd::log`.
macro_rules! __log_prefix {
    () => {
        "i8042: "
    };
}

mod controller;
mod keyboard;
mod mouse;
mod platform;
mod ps2;
mod serio;

#[init_component]
fn init() -> Result<(), ComponentInitError> {
    platform::register().map_err(|_| ComponentInitError::Unknown)
}

/// Attempts to reset the CPU via the i8042 PS/2 controller.
fn try_cpu_reset(_code: ExitCode) {
    // If possible, keep this method panic-free because it may be called by the panic handler.
    if let Some(controller) = platform::controller() {
        controller.reset_cpu();
    }
}
register_restart_handler!(try_cpu_reset, Priority::LOW);
