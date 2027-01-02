// SPDX-License-Identifier: MPL-2.0

mod eiointc;
mod init;

use self::eiointc::Eiointc;
pub(in crate::arch) use self::init::InitIrqChip;

pub(in crate::arch) fn claim() -> Option<u8> {
    Eiointc::claim()
}

pub(in crate::arch) fn complete(irq: u8) {
    Eiointc::complete(irq);
}
