// SPDX-License-Identifier: MPL-2.0

use alloc::{boxed::Box, string::ToString, sync::Arc};

use aster_core::{
    dispatch_ioctl,
    events::IoEvents,
    fs::{
        file::{
            AccessMode, FileCommon, FileLike, StatusFlags,
            file_table::{FdFlags, FileTableInsert},
        },
        pseudofs::AnonInodeFs,
    },
    prelude::*,
    process::{
        posix_thread::AsThreadLocal,
        signal::{PollHandle, Pollable},
    },
    util::ioctl::RawIoctl,
};
use ostd::task::Task;

use crate::{ioctl::*, vcpu_file::VcpuFile, vm::Vm};

/// A file description that owns a VM.
pub(super) struct VmFile {
    vm: Arc<Vm>,
    common: FileCommon,
}

impl VmFile {
    pub(super) fn new(vm: Arc<Vm>) -> Result<Self> {
        Ok(Self {
            vm,
            common: FileCommon::new(
                AnonInodeFs::new_path(|_| "anon_inode:kvm-vm".to_string()),
                AccessMode::O_RDWR,
                StatusFlags::empty(),
            ),
        })
    }
}

impl FileLike for VmFile {
    fn ioctl(&self, raw_ioctl: RawIoctl) -> Result<i32> {
        self.vm.check_current_vmar()?;

        dispatch_ioctl!(match raw_ioctl {
            CheckExtension => {
                Ok(check_extension(raw_ioctl.arg()))
            }
            CreateVcpu => {
                let vcpu_id = u32::try_from(raw_ioctl.arg())?;
                let vcpu = self.vm.create_vcpu(vcpu_id)?;
                let vcpu_file = Arc::new(VcpuFile::new(self.vm.clone(), vcpu)?);

                // Insert into the current process's file table
                let current = Task::current().unwrap();
                let file_table = current.as_thread_local().unwrap().borrow_file_table();
                let vcpu_fd = file_table.lock_and_insert(vcpu_file, FdFlags::CLOEXEC)?;

                Ok(vcpu_fd.into())
            }
            cmd @ SetUserMemoryRegion => {
                let region: UserMemoryRegion = cmd.read()?;
                if region.flags != 0 {
                    return Err(errno!(EINVAL, "unsupported memory region flags"));
                }

                self.vm.memory().set_region(
                    region.slot,
                    region.guest_phys_addr as _,
                    region.memory_size as _,
                    region.userspace_addr as _,
                )?;
                Ok(0)
            }
            _ => {
                self.vm.ioctl(raw_ioctl)
            }
        })
    }

    fn common(&self) -> &FileCommon {
        &self.common
    }

    fn dump_proc_fdinfo(self: Arc<Self>, _fd_flags: FdFlags) -> Box<dyn core::fmt::Display> {
        Box::new("hypervisor_vm\n")
    }
}

impl Pollable for VmFile {
    fn poll(&self, _mask: IoEvents, _poller: Option<&mut PollHandle>) -> IoEvents {
        IoEvents::empty()
    }
}
