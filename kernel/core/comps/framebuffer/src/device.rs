// SPDX-License-Identifier: MPL-2.0

//! The boot framebuffer device on the platform bus.

use alloc::sync::Arc;

use aster_device::common::AnyDevice;
use aster_pci::cfg_space::Bar;
use aster_platform::AnyPlatformDevice;
use ostd::{
    Result,
    boot::{BootloaderFramebufferArg, memory_region::MemoryRegion},
};
use spin::Once;

use crate::framebuffer::FrameBuffer;

/// The framebuffer configured by the bootloader.
pub struct FramebufferDevice {
    info: BootloaderFramebufferArg,
    framebuffer: Once<Arc<FrameBuffer>>,
}

impl FramebufferDevice {
    /// The base name used for driver matching on the platform bus.
    pub const NAME: &'static str = "simple-framebuffer";

    /// Creates a platform device from the bootloader's framebuffer information.
    pub(super) fn new(info: BootloaderFramebufferArg) -> Self {
        Self {
            info,
            framebuffer: Once::new(),
        }
    }

    /// Returns a shared handle to this device's framebuffer.
    ///
    /// The first successful call maps and clears the video memory.
    pub fn framebuffer(&self) -> Result<Arc<FrameBuffer>> {
        self.framebuffer
            .try_call_once(|| FrameBuffer::new(self.info).map(Arc::new))
            .cloned()
    }

    /// Finds the PCI display controller that provides the boot framebuffer, if any.
    ///
    /// The bootloader tells us where to access framebuffer memory.
    /// Like Linux, we identify the controller that provides it by looking for a PCI
    /// display device whose memory BAR contains the reported framebuffer range.
    /// Reference: <https://elixir.bootlin.com/linux/v6.16/source/drivers/firmware/sysfb.c#L124>.
    pub(super) fn find_pci_parent(&self) -> Option<Arc<dyn AnyDevice>> {
        const PCI_CLASS_DISPLAY: u8 = 0x03;

        let region = MemoryRegion::framebuffer(&self.info);
        if region.is_empty() {
            return None;
        }
        let start = region.base() as u64;
        let end = start.checked_add(region.len() as u64)?;

        let parent = aster_pci::PCI_BUS
            .get()?
            .devices()
            .into_iter()
            .filter(|device| device.device_id().class == PCI_CLASS_DISPLAY)
            .find(|device| {
                device.bar_manager().bars().any(|bar| {
                    let Bar::Memory(bar) = bar else { return false };
                    bar.base() <= start && end <= bar.base().saturating_add(bar.size())
                })
            })?;
        Some(parent)
    }
}

impl AnyPlatformDevice for FramebufferDevice {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn instance_id(&self) -> Option<u32> {
        Some(0)
    }
}
