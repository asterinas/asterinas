// SPDX-License-Identifier: MPL-2.0

//! The virtio of Asterinas.
#![no_std]
#![deny(unsafe_code)]
#![feature(custom_inner_attributes)]

extern crate alloc;
#[macro_use]
extern crate ostd_pod;

use aster_block::MajorIdOwner;
use component::{ComponentInitError, init_component};
use device::VirtioDeviceType;
use spin::Once;
use transport::DeviceStatus;

use crate::bus::VirtioBus;

// Set this crate's log prefix for `ostd::log`.
macro_rules! __log_prefix {
    () => {
        "virtio: "
    };
}

mod bus;
pub mod device;
mod dma_buf;
mod driver;
mod id_alloc;
mod queue;
mod transport;

static VIRTIO_BLOCK_MAJOR_ID: Once<MajorIdOwner> = Once::new();

#[init_component]
fn virtio_component_init() -> Result<(), ComponentInitError> {
    VIRTIO_BLOCK_MAJOR_ID.call_once(|| aster_block::allocate_major("virtblk").unwrap());

    bus::VIRTIO_BUS.call_once(|| aster_device::bus::register(VirtioBus).unwrap());
    transport::init();

    device::block::init();
    device::console::init();
    device::entropy::init();
    device::filesystem::init();
    device::input::init();
    device::network::init();
    device::socket::init();

    Ok(())
}
