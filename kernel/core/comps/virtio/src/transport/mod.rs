// SPDX-License-Identifier: MPL-2.0

use alloc::{boxed::Box, sync::Arc};
use core::fmt::Debug;

use aster_pci::cfg_space::BarAccess;
use aster_util::safe_ptr::SafePtr;
use ostd::{
    arch::device::io_port::{PortRead, PortWrite},
    io::IoMem,
    irq::IrqCallbackFunction,
    mm::{PodOnce, dma::DmaCoherent},
};
use ostd_pod::Pod;

use self::{mmio::virtio_mmio_init, pci::virtio_pci_init};
use crate::{
    VirtioDeviceType,
    queue::{AvailRing, Descriptor, UsedRing},
};

mod mmio;
pub(crate) mod pci;

/// The transport for a VirtIO device.
///
/// A VirtIO driver can use this transport for the following operations.
///
/// 1. Set device status.
/// 2. Negotiate features.
/// 3. Access device config memory.
/// 4. Configure virtqueues.
/// 5. Get the interrupt resources allocated to the device.
pub(crate) trait VirtioTransport: Sync + Send + Debug {
    // ====================Device related APIs=======================

    /// Gets the device type.
    fn device_type(&self) -> VirtioDeviceType;

    /// Reads the vendor ID.
    fn read_vendor_id(&self) -> u32;

    /// Reads the device features.
    fn read_device_features(&self) -> u64;

    /// Writes the driver features.
    fn write_driver_features(&self, features: u64) -> Result<(), VirtioTransportError>;

    /// Reads the device status.
    fn read_device_status(&self) -> DeviceStatus;

    /// Writes the device status.
    fn write_device_status(&self, status: DeviceStatus) -> Result<(), VirtioTransportError>;

    /// Reads the current device status, ORs it with `bits`, and writes the result back.
    /// This read-modify-write is atomic with respect to other status updates through this transport.
    fn add_device_status(&self, bits: DeviceStatus) -> Result<(), VirtioTransportError>;

    /// Resets the device and waits for the reset to complete.
    fn reset(&self) -> Result<(), VirtioTransportError> {
        self.write_device_status(DeviceStatus::empty())?;
        while !self.read_device_status().is_empty() {
            core::hint::spin_loop();
        }
        Ok(())
    }

    /// Gets access to the device config memory.
    fn device_config_mem(&self) -> Option<IoMem>;

    /// Gets access to the device config BAR space.
    fn device_config_bar(&self) -> Option<(BarAccess, usize)>;

    // ====================Virtqueue related APIs====================

    /// Gets the total number of queues.
    fn num_queues(&self) -> u16;

    /// Sets virtqueue information.
    ///
    /// The PCI transport sets the MSI-X vector in [`Self::register_queue_callback`].
    fn set_queue(
        &self,
        idx: u16,
        queue_size: u16,
        descriptor_ptr: &SafePtr<Descriptor, Arc<DmaCoherent>>,
        avail_ring_ptr: &SafePtr<AvailRing, Arc<DmaCoherent>>,
        used_ring_ptr: &SafePtr<UsedRing, Arc<DmaCoherent>>,
    ) -> Result<(), VirtioTransportError>;

    /// Gets the maximum queue size of a virtqueue.
    fn max_queue_size(&self, idx: u16) -> Result<u16, VirtioTransportError>;

    /// Gets the notify manager for a virtqueue.
    ///
    /// The driver should send a notification (e.g., by writing the queue index)
    /// after adding buffers to the corresponding virtqueue.
    fn notify_config(&self, idx: usize) -> ConfigManager<u32>;

    /// Returns whether the transport uses the legacy VirtIO interface.
    fn is_legacy_version(&self) -> bool;

    // ====================Device interrupt APIs=====================

    /// Registers a callback for queue interrupts.
    ///
    /// If `single_interrupt` is enabled, the transport will initially
    /// attempt to allocate a single IRQ line for the callback.
    /// If no available IRQ lines are found for allocation, the
    /// transport may assign the callback to a shared IRQ line.
    fn register_queue_callback(
        &self,
        index: u16,
        func: Box<IrqCallbackFunction>,
        single_interrupt: bool,
    ) -> Result<(), VirtioTransportError>;

    /// Registers a callback for configuration space change interrupts.
    fn register_cfg_callback(
        &self,
        func: Box<IrqCallbackFunction>,
    ) -> Result<(), VirtioTransportError>;

    /// Unregisters all functional driver callbacks and waits for running callbacks to finish.
    ///
    /// Call from task context without holding any lock acquired by callbacks
    /// registered through [`Self::register_queue_callback()`] or [`Self::register_cfg_callback()`].
    /// Otherwise, this call may wait for a callback that is waiting for your lock.
    fn clear_callbacks(&self);
}

/// Manage PCI device/notify configuration space (legacy/modern).
#[derive(Debug)]
pub(crate) struct ConfigManager<T: Pod> {
    modern_space: Option<SafePtr<T, IoMem>>,
    legacy_space: Option<(BarAccess, usize)>,
}

impl<T: Pod> ConfigManager<T> {
    pub(super) fn new(
        modern_space: Option<SafePtr<T, IoMem>>,
        legacy_space: Option<(BarAccess, usize)>,
    ) -> Self {
        Self {
            modern_space,
            legacy_space,
        }
    }

    /// Return if the modern configuration space exists.
    pub(super) fn is_modern(&self) -> bool {
        self.modern_space.is_some()
    }

    fn read_modern<V: PodOnce + PortRead>(&self, offset: usize) -> Result<V, VirtioTransportError> {
        let Some(safe_ptr) = self.modern_space.as_ref() else {
            return Err(VirtioTransportError::InvalidArgs);
        };

        let field_ptr: SafePtr<V, &IoMem> = {
            let mut ptr = safe_ptr.borrow_vm();
            ptr.byte_add(offset);
            ptr.cast()
        };

        field_ptr
            .read_once()
            .map_err(|_| VirtioTransportError::DeviceStatusError)
    }

    fn read_legacy<V: PodOnce + PortRead>(&self, offset: usize) -> Result<V, VirtioTransportError> {
        let Some((bar, base)) = self.legacy_space.as_ref() else {
            return Err(VirtioTransportError::InvalidArgs);
        };

        bar.read_once(base + offset)
            .map_err(|_| VirtioTransportError::DeviceStatusError)
    }

    /// Read a specific configuration.
    pub(super) fn read_once<V: PodOnce + PortRead>(
        &self,
        offset: usize,
    ) -> Result<V, VirtioTransportError> {
        debug_assert!(offset + size_of::<V>() <= size_of::<T>());
        if self.is_modern() {
            self.read_modern(offset)
        } else {
            self.read_legacy(offset)
        }
    }

    fn write_modern<V: PodOnce + PortWrite>(
        &self,
        offset: usize,
        value: V,
    ) -> Result<(), VirtioTransportError> {
        let Some(safe_ptr) = self.modern_space.as_ref() else {
            return Err(VirtioTransportError::InvalidArgs);
        };

        let field_ptr: SafePtr<V, &IoMem> = {
            let mut ptr = safe_ptr.borrow_vm();
            ptr.byte_add(offset);
            ptr.cast()
        };

        field_ptr
            .write_once(&value)
            .map_err(|_| VirtioTransportError::DeviceStatusError)
    }

    fn write_legacy<V: PodOnce + PortWrite>(
        &self,
        offset: usize,
        value: V,
    ) -> Result<(), VirtioTransportError> {
        let Some((bar, base)) = self.legacy_space.as_ref() else {
            return Err(VirtioTransportError::InvalidArgs);
        };

        bar.write_once(base + offset, value)
            .map_err(|_| VirtioTransportError::DeviceStatusError)
    }

    /// Write a specific configuration.
    pub(super) fn write_once<V: PodOnce + PortWrite>(
        &self,
        offset: usize,
        value: V,
    ) -> Result<(), VirtioTransportError> {
        debug_assert!(offset + size_of::<V>() <= size_of::<T>());
        if self.is_modern() {
            self.write_modern(offset, value)
        } else {
            self.write_legacy(offset, value)
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum VirtioTransportError {
    DeviceStatusError,
    InvalidArgs,
}

bitflags::bitflags! {
    /// The device status field.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub(crate) struct DeviceStatus: u8 {
        /// Indicates that the guest OS has found the device and recognized it
        /// as a valid virtio device.
        const ACKNOWLEDGE        = 1;

        /// Indicates that the guest OS knows how to drive the device.
        const DRIVER             = 2;

        /// Indicates that something went wrong in the guest, and it has given
        /// up on the device. This could be an internal error, or the driver
        /// didn’t like the device for some reason, or even a fatal error
        /// during device operation.
        const FAILED             = 128;

        /// Indicates that the driver has acknowledged all the features it
        /// understands, and feature negotiation is complete.
        const FEATURES_OK        = 8;

        /// Indicates that the driver is set up and ready to drive the device.
        const DRIVER_OK          = 4;

        /// Indicates that the device has experienced an error from which it
        /// can’t recover.
        const DEVICE_NEEDS_RESET = 64;

        // Reset completes when the device reports zero. Discarding unrecognized bits
        // could turn a nonzero status into zero. Keeping all eight bits also lets
        // sysfs report the exact status byte.
        const _                  = !0;
    }
}

/// Registers the PCI and MMIO transport drivers to discover VirtIO devices.
pub(super) fn init() {
    virtio_pci_init();
    virtio_mmio_init();
}
