// SPDX-License-Identifier: MPL-2.0

mod file;
mod ioctl;

use aster_framebuffer::framebuffer::FRAMEBUFFER;
use device_id::{DeviceId, MajorId, MinorId};

use self::file::FbHandle;
use super::{Device, DeviceType, registry::char};
use crate::{
    fs::{devtmpfs::DevtmpfsNodeMeta, file::PerOpenFileOps},
    prelude::*,
};

pub(super) fn init_in_first_kthread() {
    if FRAMEBUFFER.get().is_none() {
        return;
    }

    char::register(Arc::new(Fb)).expect("failed to register framebuffer char device");
}

#[derive(Debug)]
struct Fb;

impl Device for Fb {
    fn type_(&self) -> DeviceType {
        DeviceType::Char
    }

    fn id(&self) -> DeviceId {
        // Same value with Linux: major 29, minor 0
        DeviceId::new(MajorId::new(29), MinorId::new(0))
    }

    fn devtmpfs_meta(&self) -> Option<DevtmpfsNodeMeta> {
        // Linux names framebuffer device nodes as `fbN`.
        // TODO: We currently expose only one framebuffer device,
        // so the devtmpfs node is fixed to `fb0`.
        // Reference: <https://elixir.bootlin.com/linux/v6.18/source/drivers/video/fbdev/core/fbsysfs.c#L482>.
        Some(DevtmpfsNodeMeta::new("fb0").unwrap())
    }

    fn open(&self) -> Result<Box<dyn PerOpenFileOps>> {
        let Some(framebuffer) = FRAMEBUFFER.get() else {
            return Err(errno!(ENODEV, "the framebuffer device is not present"));
        };
        let framebuffer = framebuffer.clone();
        Ok(Box::new(FbHandle { framebuffer }))
    }
}
