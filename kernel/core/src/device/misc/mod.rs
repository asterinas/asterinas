// SPDX-License-Identifier: MPL-2.0

//! Misc devices.
//!
//! Character device with major number 10.

use device_id::MajorId;
use spin::Once;

use super::registry::char;

mod hwrng;
#[cfg(all(target_arch = "x86_64", feature = "cvm_guest"))]
pub(crate) mod tdxguest;

// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/linux/major.h#L26>.
const MISC_MAJOR_ID: MajorId = MajorId::new(10);

static MISC_MAJOR: Once<char::DeviceIdRegionOwner> = Once::new();

pub(super) fn init_in_first_kthread() {
    MISC_MAJOR.call_once(|| char::acquire_major(MISC_MAJOR_ID, "misc").unwrap());

    hwrng::init_in_first_kthread();

    #[cfg(target_arch = "x86_64")]
    ostd::if_tdx_enabled!({
        tdxguest::init().unwrap();
    });
}
