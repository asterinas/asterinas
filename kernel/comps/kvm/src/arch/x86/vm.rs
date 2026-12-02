// SPDX-License-Identifier: MPL-2.0

use aster_core::{dispatch_ioctl, prelude::*, util::ioctl::RawIoctl};

use super::ioctl::SetTssAddr;
use crate::vm::Vm;

impl Vm {
    pub(crate) fn ioctl(&self, raw_ioctl: RawIoctl) -> Result<i32> {
        dispatch_ioctl!(match raw_ioctl {
            SetTssAddr => {
                Ok(0)
            }
            _ => {
                Err(errno!(ENOTTY, "unsupported VM ioctl"))
            }
        })
    }
}
