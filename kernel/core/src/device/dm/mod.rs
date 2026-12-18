// SPDX-License-Identifier: MPL-2.0

//! Device Mapper device registration.

use aster_dm::DmManager;
use spin::Once;

mod control;

static DM_MANAGER: Once<DmManager> = Once::new();

/// Creates the mapper manager before exposing the control device to userspace.
///
/// The misc subsystem must already hold the character major used by the control device.
pub(super) fn init_in_first_kthread() {
    DM_MANAGER.call_once(|| DmManager::new().unwrap());
    control::init_in_first_kthread();
}
