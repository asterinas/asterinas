// SPDX-License-Identifier: MPL-2.0

//! The graphics class and its framebuffer devices.

use alloc::sync::Arc;

use aster_device::{
    class::{Class, ClassDevice, ClassHandle},
    common::{Attr, Result},
    uevent::UeventVars,
};
use spin::Once;

use crate::framebuffer::FrameBuffer;

pub struct GraphicsClass;

pub type GraphicsClassDevice = ClassDevice<GraphicsClass>;

/// Returns the registered graphics class.
///
/// # Panics
///
/// Panics if called before the framebuffer component registers the class.
pub fn class() -> &'static Arc<ClassHandle<GraphicsClass>> {
    GRAPHICS_CLASS
        .get()
        .expect("graphics class is not initialized")
}

impl Class for GraphicsClass {
    const NAME: &'static str = "graphics";

    // Registering the graphics class device must leave the same framebuffer
    // available to its provider and to the DRM driver for scanout.
    // So we use an `Arc` here.
    type Device = Arc<FrameBuffer>;

    fn dev_attrs(&self) -> &'static [Attr<GraphicsClassDevice>] {
        &[]
    }

    fn append_uevent_vars(&self, _dev: &GraphicsClassDevice, _vars: &mut UeventVars) -> Result<()> {
        Ok(())
    }
}

static GRAPHICS_CLASS: Once<Arc<ClassHandle<GraphicsClass>>> = Once::new();

pub(super) fn init() {
    GRAPHICS_CLASS.call_once(|| aster_device::class::register(GraphicsClass).unwrap());
}
