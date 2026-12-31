// SPDX-License-Identifier: MPL-2.0

//! TPM 2.0 support for the MMIO TIS interface.
//!
//! The raw and resource-managed character devices share a single TPM chip.

#![no_std]
#![deny(unsafe_code)]
#![cfg(target_arch = "x86_64")]

extern crate alloc;

use alloc::sync::Arc;

use component::{ComponentInitError, init_component};

macro_rules! __log_prefix {
    () => {
        "tpm: "
    };
}

mod class;
mod device;
mod driver;
mod file;
mod mmio;
mod space_io;

// The device model, misc major and work queues are ready at this stage.
#[init_component(process)]
fn init() -> Result<(), ComponentInitError> {
    let chip = match driver::probe() {
        Ok(chip) => chip,
        Err(error) => {
            ostd::warn!("TPM initialization failed: {error:?}");
            return Ok(());
        }
    };

    if let Err(error) = class::register_devices(Arc::new(chip)) {
        ostd::warn!("failed to register TPM devices: {error:?}");
    }
    Ok(())
}
