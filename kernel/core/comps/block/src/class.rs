// SPDX-License-Identifier: MPL-2.0

//! The block class for whole disks and their partitions.

use alloc::{borrow::ToOwned, boxed::Box, sync::Arc};

use aster_device::{
    class::{Class, ClassDevice, ClassDeviceBuilder, ClassHandle},
    common::{Attr, DevNum, DeviceType},
    uevent::UeventVars,
};
use spin::Once;

use crate::{AnyBlockDevice, BlockDeviceKind, partition};

/// The class of block devices.
pub struct BlockClass;

/// A whole disk or partition registered in the device model.
pub type BlockDevice = ClassDevice<BlockClass>;

/// Block-specific operations on a registered device.
pub trait BlockDeviceExt {
    /// Returns the device payload as a block device.
    fn block_payload(&self) -> &dyn AnyBlockDevice;
}

impl BlockDeviceExt for BlockDevice {
    fn block_payload(&self) -> &dyn AnyBlockDevice {
        self.payload().as_ref()
    }
}

/// The registered block class.
pub static BLOCK_CLASS: Once<Arc<ClassHandle<BlockClass>>> = Once::new();

/// The device type for whole disks.
static DISK_TYPE: DeviceType<BlockDevice> = DeviceType::named("disk");

/// Starts building a block device using the backend's name, device ID and kind.
pub fn block_device_builder(device: Box<dyn AnyBlockDevice>) -> ClassDeviceBuilder<BlockClass> {
    let name = device.name().to_owned();
    let devnum = DevNum::block(device.id());
    let dev_type = match device.kind() {
        BlockDeviceKind::Disk(_) => &DISK_TYPE,
        BlockDeviceKind::Partition { .. } => &partition::PARTITION_TYPE,
    };

    BlockDevice::builder(BLOCK_CLASS.get().unwrap(), name, device)
        .dev_type(dev_type)
        .devnum(devnum)
}

impl Class for BlockClass {
    const NAME: &'static str = "block";

    type Device = Box<dyn AnyBlockDevice>;

    fn dev_attrs(&self) -> &'static [Attr<BlockDevice>] {
        const ATTRS: &[Attr<BlockDevice>] = &[Attr::ro("size", |dev, w| {
            writeln!(w, "{}", dev.metadata().nr_sectors)?;
            Ok(())
        })];
        ATTRS
    }

    fn append_uevent_vars(
        &self,
        _dev: &BlockDevice,
        _vars: &mut UeventVars,
    ) -> aster_device::common::Result<()> {
        Ok(())
    }
}
