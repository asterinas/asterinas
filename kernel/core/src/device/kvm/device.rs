// SPDX-License-Identifier: MPL-2.0

//! KVM device implementation

use core::sync::atomic::{AtomicU32, Ordering};
use crate::fs::file::file_table::FileTableInsert;

use device_id::{DeviceId, MajorId, MinorId};
use ostd::task::Task;

use super::{KVM_MAJOR, KVM_MINOR, vm_file::VmFile, ioctl::{GetApiVersion, CreateVm,CheckExtension,GetVcpuMmapSize,KVM_API_VERSION,KVM_RUN_MMAP_SIZE}};
use crate::{
    device::{Device, DeviceType},
    events::IoEvents,
    fs::{
        devtmpfs::DevtmpfsNodeMeta,
        file::{PerOpenFileOps, StatusFlags, file_table::FdFlags},
        vfs::{inode::FileOps, path::Path},
    },
    prelude::*,
    process::signal::{PollHandle, Pollable},
    util::ioctl::RawIoctl,
    kvm::Vm,
    dispatch_ioctl,
};

/// The main KVM device (`/dev/kvm`).
pub(super) struct KvmDevice {
    /// Next VM ID to allocate
    next_vm_id: Arc<AtomicU32>,
}

impl KvmDevice {
    /// Creates a new KVM device.
    pub(super) fn new() -> Self {
        Self {
            next_vm_id: Arc::new(AtomicU32::new(0)),
        }
    }
}

impl Device for KvmDevice {
    fn type_(&self) -> DeviceType {
        DeviceType::Char
    }

    fn id(&self) -> DeviceId {
        DeviceId::new(MajorId::new(KVM_MAJOR), MinorId::new(u32::from(KVM_MINOR)))
    }

    fn devtmpfs_meta(&self) -> Option<DevtmpfsNodeMeta> {
        Some(DevtmpfsNodeMeta::new("kvm").unwrap())
    }

    fn open(&self) -> Result<Box<dyn PerOpenFileOps>> {
        Ok(Box::new(KvmDeviceFile {
            next_vm_id: self.next_vm_id.clone(),
        }))
    }
}

/// File handle for the KVM device.
struct KvmDeviceFile {
    next_vm_id: Arc<AtomicU32>,
}

impl KvmDeviceFile {
    fn alloc_vm_id(&self) -> u32 {
        self.next_vm_id.fetch_add(1, Ordering::Relaxed)
    }
}

impl Pollable for KvmDeviceFile {
    fn poll(&self, mask: IoEvents, _poller: Option<&mut PollHandle>) -> IoEvents {
        let events = IoEvents::IN | IoEvents::OUT;
        events & mask
    }
}

impl FileOps for KvmDeviceFile {
    fn read_at(
        &self,
        _offset: usize,
        _writer: &mut VmWriter,
        _status_flags: StatusFlags,
    ) -> Result<usize> {
        return Err(Error::new(Errno::EINVAL));
    }

    fn write_at(
        &self,
        _offset: usize,
        _reader: &mut VmReader,
        _status_flags: StatusFlags,
    ) -> Result<usize> {
        return Err(Error::new(Errno::EINVAL));
    }
}

impl PerOpenFileOps for KvmDeviceFile {
    fn ioctl(&self, _path: &Path, raw_ioctl: RawIoctl) -> Result<i32> {
        dispatch_ioctl!(match raw_ioctl {
            GetApiVersion => {
                Ok(KVM_API_VERSION)
            }
            CreateVm => {
                // Allocate a new VM ID
                let vm_id = self.alloc_vm_id();

                // Create the VM and init
                let vm = Vm::new(vm_id)?;
                vm.init();

                // Create a file descriptor for the VM
                let vm_file = Arc::new(VmFile::new(vm));

                // Insert into the current process's file table
                let current = Task::current().unwrap();
                let file_table = current.as_thread_local().unwrap().borrow_file_table();
                let vm_fd = file_table.lock_and_insert(vm_file, FdFlags::CLOEXEC)?;
                
                Ok(vm_fd.into())
            }
            CheckExtension => {
                Ok(crate::kvm::check_extension(raw_ioctl))
            }
            GetVcpuMmapSize => {
                Ok(KVM_RUN_MMAP_SIZE as i32)
            }
            _ => {
                let ioctl_nr = raw_ioctl.cmd() & 0xff;
                error!(
                    "KVM: unimplemented device ioctl command: cmd={:#x}, nr={:#x}",
                    raw_ioctl.cmd(),
                    ioctl_nr
                );
                return Err(Error::new(Errno::ENOTTY));
            }
        })
    }

    fn check_seekable(&self) -> Result<()> {
        return Err(Error::new(Errno::ESPIPE));
    }

    fn is_offset_aware(&self) -> bool {
        false
    }
}
