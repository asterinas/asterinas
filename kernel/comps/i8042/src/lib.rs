// SPDX-License-Identifier: MPL-2.0

//! Handle keyboard input.
#![no_std]
#![deny(unsafe_code)]
#![cfg(target_arch = "x86_64")]

extern crate alloc;

use alloc::boxed::Box;

use aster_core::{
    power::Priority,
    register_restart_handler,
    thread::work_queue::{self, WorkItem, WorkPriority},
};
use component::{ComponentInitError, init_component};
use ostd::power::ExitCode;

use self::controller::I8042_CONTROLLER;

// Set this crate's log prefix for `ostd::log`.
macro_rules! __log_prefix {
    () => {
        "i8042: "
    };
}

mod controller;
mod keyboard;
mod mouse;
mod ps2;

#[init_component]
fn init() -> Result<(), ComponentInitError> {
    if let Err(err) = controller::init() {
        ostd::warn!("i8042 controller initialization failed: {:?}", err);
    }
    Ok(())
}

#[init_component(process)]
fn init_in_first_process() -> Result<(), ComponentInitError> {
    // Devices may take seconds to reply, so they are probed off the boot path. The global work
    // queues are not ready before this stage.
    let work_item = WorkItem::new(Box::new(controller::probe_devices));
    work_queue::submit_work_item(work_item, WorkPriority::Normal);
    Ok(())
}

/// Attempts to reset the CPU via the i8042 PS/2 controller.
fn try_cpu_reset(_code: ExitCode) {
    // If possible, keep this method panic-free because it may be called by the panic handler.
    if let Some(controller) = I8042_CONTROLLER.get() {
        controller.lock().reset_cpu();
    }
}
register_restart_handler!(try_cpu_reset, Priority::LOW);
