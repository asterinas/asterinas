// SPDX-License-Identifier: MPL-2.0

//! Dispatch of the supported Device Mapper control commands.

use super::{device, ioctl::DM_DEV_CREATE_CMD};
use crate::prelude::*;

type CommandHandler = fn(&mut [u8]) -> Result<()>;

/// Selects only commands implemented by this control device.
pub(super) fn handler_for(command: u8) -> Result<CommandHandler> {
    match command {
        DM_DEV_CREATE_CMD => Ok(device::create_device),
        _ => Err(errno!(ENOTTY, "unsupported device-mapper ioctl command")),
    }
}

#[cfg(ktest)]
mod tests {
    use ostd::prelude::ktest;

    use super::*;

    #[ktest]
    fn unimplemented_commands_are_rejected() {
        for command in [1u8, 2, 4, 5, 7, 10, 11, 13, 255] {
            assert_eq!(handler_for(command).err().unwrap().error(), Errno::ENOTTY);
        }
    }
}
