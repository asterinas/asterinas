// SPDX-License-Identifier: MPL-2.0

//! Device Mapper control character device, open handles, and version negotiation.

use device_id::{DeviceId, MinorId};
use ostd::mm::VmIo;

use self::ioctl::{DM_IOCTL_MAGIC, DM_VERSION, DM_VERSION_CMD, is_version_compatible};
use crate::{
    context::current_userspace,
    device::{Device, DeviceType, misc, registry::char},
    events::IoEvents,
    fs::{
        devtmpfs::DevtmpfsNodeMeta,
        file::{PerOpenFileOps, StatusFlags},
        vfs::{inode::FileOps, path::Path},
    },
    prelude::*,
    process::{
        UserNamespace,
        credentials::capabilities::CapSet,
        posix_thread::AsPosixThread,
        signal::{PollHandle, Pollable},
    },
    security::lsm::hooks as lsm_hooks,
    util::ioctl::RawIoctl,
};

mod commands;
mod device;
mod ioctl;

/// The misc minor of `/dev/mapper/control`.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.6/source/include/linux/miscdevice.h>.
const DM_CONTROL_MINOR: u32 = 236;

pub(super) fn init_in_first_kthread() {
    char::register(DmControlDevice::new()).unwrap();
}

/// The shared Device Mapper control device at `/dev/mapper/control`.
#[derive(Debug)]
struct DmControlDevice {
    id: DeviceId,
}

impl DmControlDevice {
    fn new() -> Arc<Self> {
        let major = misc::MISC_MAJOR.get().unwrap().get();
        Arc::new(Self {
            id: DeviceId::new(major, MinorId::new(DM_CONTROL_MINOR)),
        })
    }
}

impl Device for DmControlDevice {
    fn type_(&self) -> DeviceType {
        DeviceType::Char
    }

    fn id(&self) -> DeviceId {
        self.id
    }

    fn devtmpfs_meta(&self) -> Option<DevtmpfsNodeMeta> {
        Some(DevtmpfsNodeMeta::new("mapper/control").unwrap())
    }

    fn open(&self) -> Result<Box<dyn PerOpenFileOps>> {
        Ok(Box::new(DmControlFile))
    }
}

/// A stateless handle opened from `/dev/mapper/control`.
struct DmControlFile;

impl Pollable for DmControlFile {
    fn poll(&self, _mask: IoEvents, _poller: Option<&mut PollHandle>) -> IoEvents {
        IoEvents::empty()
    }
}

impl FileOps for DmControlFile {
    fn read_at(
        &self,
        _offset: usize,
        _writer: &mut VmWriter,
        _status_flags: StatusFlags,
    ) -> Result<usize> {
        // No `.read` on the Linux control device, so `vfs_read` returns
        // `EINVAL` without `FMODE_CAN_READ`.
        // Reference: <https://elixir.bootlin.com/linux/v6.6/source/fs/read_write.c>.
        Err(errno!(
            EINVAL,
            "the Device Mapper control device does not support read"
        ))
    }

    fn write_at(
        &self,
        _offset: usize,
        _reader: &mut VmReader,
        _status_flags: StatusFlags,
    ) -> Result<usize> {
        // No `.write` on the Linux control device, so `vfs_write` returns
        // `EINVAL` without `FMODE_CAN_WRITE`.
        // Reference: <https://elixir.bootlin.com/linux/v6.6/source/fs/read_write.c>.
        Err(errno!(
            EINVAL,
            "the Device Mapper control device does not support write"
        ))
    }
}

impl PerOpenFileOps for DmControlFile {
    fn check_seekable(&self) -> Result<()> {
        // `dm_open` clears `FMODE_LSEEK`, so `vfs_llseek` returns `ESPIPE`.
        // Reference: <https://elixir.bootlin.com/linux/v6.6/source/drivers/md/dm-ioctl.c>.
        Err(errno!(
            ESPIPE,
            "the Device Mapper control device does not support seek"
        ))
    }

    fn is_offset_aware(&self) -> bool {
        false
    }

    /// Handles a Device Mapper control ioctl in Linux `ctl_ioctl` order:
    /// privilege, magic, version handshake, then command dispatch.
    ///
    /// Requires `CAP_SYS_ADMIN` in the initial user namespace.
    /// The version is written back even for an incompatible client, and a
    /// copyout failure takes precedence over the version mismatch.
    fn ioctl(&self, _path: &Path, raw_ioctl: RawIoctl) -> Result<i32> {
        lsm_hooks::on_capable(lsm_hooks::CapableContext::new(
            UserNamespace::get_init_singleton().as_ref(),
            current_thread!().as_posix_thread().unwrap(),
            CapSet::SYS_ADMIN,
        ))
        .map_err(|_| errno!(EACCES, "device-mapper ioctl requires CAP_SYS_ADMIN"))?;

        let raw_cmd = raw_ioctl.cmd();
        let (magic, command) = crate::util::ioctl::magic_and_nr_from_cmd(raw_cmd as u16);
        if magic != DM_IOCTL_MAGIC {
            return Err(errno!(ENOTTY, "not a device-mapper ioctl"));
        }

        check_version(raw_ioctl.arg())?;

        if command == DM_VERSION_CMD {
            return Ok(0);
        }
        // Linux negotiates the version before checking command support.
        let handler = commands::handler_for(command)?;
        ioctl::process_ioctl_parameters(raw_ioctl.arg(), command, handler)
    }
}

/// Validates the client version at `arg` and writes the kernel version back.
///
/// The version is written back even for an incompatible client, and a copyout
/// failure takes precedence over the version mismatch.
fn check_version(arg: usize) -> Result<()> {
    let client: [u32; 3] = current_userspace!().read_val(arg)?;
    let compatible = is_version_compatible(client);
    current_userspace!().write_val(arg, &DM_VERSION)?;

    if compatible {
        Ok(())
    } else {
        Err(errno!(
            EINVAL,
            "incompatible device-mapper interface version"
        ))
    }
}
