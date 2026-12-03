// SPDX-License-Identifier: MPL-2.0

//! The framebuffer device (`fbdev`) interface.
//!
//! Userspace can enumerate framebuffers under `/sys/class/graphics`.
//! Each `fbN` link points to the graphics class device beneath its hardware parent in `/sys/devices`.
//! Open the corresponding `/dev/fbN` character device to access pixel data or query the display.
//!
//! Drivers call [`register`] to publish both interfaces
//! and pass the returned class device to [`unregister`] to remove them.

mod file;
mod ioctl;

use alloc::format;

use aster_device::common::{AnyDevice, Attr, DevNum};
use aster_framebuffer::{
    framebuffer::FrameBuffer,
    graphics::{self, GraphicsClassDevice},
};
use device_id::{DeviceId, MajorId, MinorId};
use sparse_id_alloc::SparseIdAlloc;
use spin::Once;

use self::file::FbHandle;
use super::{Device, DeviceType, registry::char};
use crate::{
    fs::{devtmpfs::DevtmpfsNodeMeta, file::PerOpenFileOps},
    prelude::*,
};

pub(super) fn init_in_first_kthread() {
    // Reference: <https://elixir.bootlin.com/linux/v6.18/source/include/uapi/linux/major.h#L55>.
    const FB_MAJOR_ID: u16 = 29;
    FB_MAJOR.call_once(|| char::acquire_major(MajorId::new(FB_MAJOR_ID)).unwrap());
}

static FB_MAJOR: Once<char::MajorIdOwner> = Once::new();
static FB_INDICES: SpinLock<SparseIdAlloc> =
    SpinLock::new(SparseIdAlloc::new(0, MinorId::MAX.get()));

static FB_ATTRS: &[Attr<GraphicsClassDevice>] = &[Attr::ro("stride", |dev, w| {
    writeln!(w, "{}", dev.line_size())?;
    Ok(())
})];

/// Registers a framebuffer below its hardware device and publishes its fbdev node.
pub fn register(
    parent: Arc<dyn AnyDevice>,
    framebuffer: Arc<FrameBuffer>,
) -> Result<Arc<GraphicsClassDevice>> {
    let index = FB_INDICES
        .lock()
        .alloc()
        .ok_or_else(|| errno!(ENOSPC, "no free framebuffer index"))?;
    let id = DeviceId::new(FB_MAJOR.get().unwrap().get(), MinorId::new(index));

    let device = GraphicsClassDevice::builder(graphics::class(), format!("fb{index}"), framebuffer)
        .parent(parent)
        .attrs(FB_ATTRS)
        .devnum(DevNum::char(id))
        .build();

    if let Err(err) = char::register(device.clone()) {
        FB_INDICES.lock().free(index);
        return Err(err);
    }

    if let Err(err) = aster_device::add_device(&device) {
        char::unregister(id).expect("fbdev character device was registered");
        FB_INDICES.lock().free(index);
        return Err(err.into());
    }

    Ok(device)
}

/// Unregisters the framebuffer returned by [`register`].
///
/// Remove all child devices first and call this once per registered framebuffer.
pub fn unregister(device: &Arc<GraphicsClassDevice>) {
    let id = device.devnum().unwrap().id();
    let index = id.minor().get();

    if let Err(err) = aster_device::remove_device(device) {
        error!("cannot remove fb{index} from the device model: {err:?}");
        return;
    }
    if let Err(err) = char::unregister(id) {
        error!("cannot unregister fb{index} from the character device registry: {err:?}");
    }

    FB_INDICES.lock().free(index);
}

impl Device for GraphicsClassDevice {
    fn type_(&self) -> DeviceType {
        DeviceType::Char
    }

    fn id(&self) -> DeviceId {
        self.devnum().unwrap().id()
    }

    fn devtmpfs_meta(&self) -> Option<DevtmpfsNodeMeta> {
        None
    }

    fn open(&self) -> Result<Box<dyn PerOpenFileOps>> {
        Ok(Box::new(FbHandle {
            framebuffer: self.payload().clone(),
        }))
    }
}
