// SPDX-License-Identifier: MPL-2.0

mod config;
pub mod device;
mod driver;

pub const DEVICE_NAME: &str = "Virtio-Console";

pub(crate) fn init() {
    crate::driver::register_driver(driver::VirtioConsoleDriver).unwrap();
}
