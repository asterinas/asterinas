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

#[init_component]
fn init() -> Result<(), ComponentInitError> {
    let Some(info) = ostd::boot::boot_info().framebuffer_arg else {
        ostd::warn!("Framebuffer not found");
        return Ok(());
    };

    let device = device::FramebufferDevice::new(info);
    let fb = device.framebuffer().map_err(|err| {
        ostd::error!("cannot initialize boot framebuffer: {:?}", err);
        ComponentInitError::Unknown
    })?;

    // The boot console and fbdev still access the framebuffer through this global.
    framebuffer::FRAMEBUFFER.call_once(|| fb);

    aster_platform::register_device(device.find_pci_parent(), Box::new(device))
        .map_err(|_| ComponentInitError::Unknown)?;
    Ok(())
}

#[init_component(process)]
fn init_in_process() -> Result<(), ComponentInitError> {
    graphics::init();
    Ok(())
}
