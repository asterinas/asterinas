// SPDX-License-Identifier: MPL-2.0

//! The framebuffer of Asterinas.
#![no_std]
#![deny(unsafe_code)]

extern crate alloc;

// Set this crate's log prefix for `ostd::log`.
macro_rules! __log_prefix {
    () => {
        "framebuffer: "
    };
}

mod ansi_escape;
pub mod console;
pub mod device;
pub mod font;
pub mod framebuffer;
pub mod graphics;
pub mod mode;
pub mod pixel;

use alloc::boxed::Box;

use component::{ComponentInitError, init_component};

#[init_component(process)]
fn init_in_process() -> Result<(), ComponentInitError> {
    graphics::init();

    if let Some(info) = ostd::boot::boot_info().framebuffer_arg {
        let device = device::FramebufferDevice::new(info);
        aster_platform::register_device(device.find_pci_parent(), Box::new(device))
            .map_err(|_| ComponentInitError::Unknown)?;
    }
    Ok(())
}
