// SPDX-License-Identifier: MPL-2.0

mod buffer;
mod config;
pub mod device;
mod driver;
mod header;

pub const DEVICE_NAME: &str = "Virtio-Net";

pub(crate) fn init() {
    buffer::init();

    crate::driver::register_driver(driver::VirtioNetDriver).unwrap();
}
