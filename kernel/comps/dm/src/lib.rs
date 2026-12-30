// SPDX-License-Identifier: MPL-2.0

//! Device Mapper core types and the manager that owns device numbers.
//!
//! Device Mapper maps the logical sectors of a mapped block device to backing
//! block devices through tables of targets. Userspace configures mapped devices
//! through the control device (`/dev/mapper/control`).
//!
//! [`DmManager`] owns the block major, minor allocator, and name/UUID indexes;
//! [`DmDevice`] holds a created device's identity. The control device in
//! `aster-core` adapts ioctl requests to these types.

#![no_std]
#![deny(unsafe_code)]

extern crate alloc;

use component::{ComponentInitError, init_component};
use spin::Once;

mod device;
mod manager;

pub use device::DmDevice;
pub use manager::DmManager;

static DM_MANAGER: Once<DmManager> = Once::new();

/// Returns the process-wide Device Mapper manager, creating it on first use.
pub fn manager() -> &'static DmManager {
    DM_MANAGER.call_once(|| DmManager::new().unwrap())
}

#[init_component]
fn dm_component_init() -> Result<(), ComponentInitError> {
    let _ = manager();
    Ok(())
}

/// Reasons why creating the mapper manager failed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DmInitError {
    /// Block device major numbers are exhausted.
    MajorExhausted,
}

/// Reasons why creating a tableless mapper failed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DmCreateError {
    /// The name already exists.
    NameExists,
    /// The UUID already exists.
    UuidExists,
    /// The specified minor number is busy.
    MinorBusy,
    /// Minor numbers are exhausted.
    MinorExhausted,
    /// The requested minor number is out of range.
    MinorOutOfRange,
}
