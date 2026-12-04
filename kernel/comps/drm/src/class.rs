// SPDX-License-Identifier: MPL-2.0

//! The DRM class and its userspace device nodes.

use alloc::{format, sync::Arc};

use aster_device::{
    class::{Class, ClassDevice, ClassHandle},
    common::{Attr, DevNode, Result},
    uevent::UeventVars,
};
use aster_systree::SysObj;
use spin::Once;

use crate::minor::DrmMinor;

pub(super) struct DrmClass;
pub(super) type DrmClassDevice = ClassDevice<DrmClass>;

pub(super) static DRM_CLASS: Once<Arc<ClassHandle<DrmClass>>> = Once::new();

impl Class for DrmClass {
    const NAME: &'static str = "drm";

    type Device = DrmMinor;

    fn devnode(&self, dev: &DrmClassDevice) -> Option<DevNode> {
        Some(DevNode {
            path: Some(format!("dri/{}", dev.name()).into()),
            mode: None,
        })
    }

    fn dev_attrs(&self) -> &'static [Attr<DrmClassDevice>] {
        &[]
    }

    fn append_uevent_vars(&self, _dev: &DrmClassDevice, _vars: &mut UeventVars) -> Result<()> {
        Ok(())
    }
}
