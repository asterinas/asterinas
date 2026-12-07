// SPDX-License-Identifier: MPL-2.0

//! Device Mapper control-plane manager.

#![no_std]
#![deny(unsafe_code)]

extern crate alloc;

mod manager;

pub use manager::DmManager;

/// Reasons why a core Device Mapper operation failed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DmError {
    /// The requested table transition cannot be performed in the current state.
    InvalidState,
    /// The name already exists.
    NameExists,
    /// The UUID already exists.
    UuidExists,
    /// The specified device was not found.
    DeviceNotFound,
    /// The specified minor number is busy.
    MinorBusy,
    /// Minor numbers are exhausted or out of range.
    MinorExhausted,
    /// Block device major numbers are exhausted.
    MajorExhausted,
}
