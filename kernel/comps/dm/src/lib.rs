// SPDX-License-Identifier: MPL-2.0

//! Device Mapper core types and the manager that owns device numbers.
//!
//! Device Mapper maps the logical sectors of a mapped block device to backing
//! block devices through tables of targets. Userspace configures mapped devices
//! through the control device (`/dev/mapper/control`).
//!
//! [`DmManager`] owns the block major reserved for mapped devices. The control
//! device in `aster-core` adapts ioctl requests to these types.

#![no_std]
#![deny(unsafe_code)]

extern crate alloc;

use component::{ComponentInitError, init_component};
use spin::Once;

mod manager;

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

/// Reasons why the Device Mapper manager cannot be created.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DmError {
    /// Block device major numbers are exhausted.
    MajorExhausted,
}
