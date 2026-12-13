// SPDX-License-Identifier: MPL-2.0

use device_id::MajorId;
use spin::Once;

use crate::{device::registry::char, fs::devpts::Ptmx, prelude::*};

mod driver;
mod file;
mod ioctl_defs;
mod master;
mod packet;

pub(crate) use driver::PtySlave;
pub(crate) use master::PtyMaster;

/// The maximum number of PTY pairs.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/linux/tty.h#L23>.
pub(crate) const MAX_PTY_NUM: usize = 4096;

// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/linux/major.h#L147>.
const SLAVE_MAJOR_ID: MajorId = MajorId::new(136);

static SLAVE_REGION: Once<char::DeviceIdRegionOwner> = Once::new();

pub(super) fn init_in_first_kthread() {
    SLAVE_REGION
        .call_once(|| char::acquire_region(SLAVE_MAJOR_ID, 0..MAX_PTY_NUM as u32, "pts").unwrap());
}

pub(crate) fn new_pty_pair(index: u32, ptmx: Arc<Ptmx>) -> Result<(Box<PtyMaster>, Arc<PtySlave>)> {
    debug!("pty index = {}", index);
    let master = PtyMaster::new(ptmx, index);
    let slave = master.slave().clone();
    Ok((master, slave))
}
