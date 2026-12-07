// SPDX-License-Identifier: MPL-2.0

//! Device Mapper device registration.

mod control;

/// Registers the Device Mapper control device with userspace.
///
/// The misc subsystem must already hold the character major used by the control device.
pub(super) fn init_in_first_kthread() {
    control::init_in_first_kthread();
}
