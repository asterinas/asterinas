// SPDX-License-Identifier: MPL-2.0

//! Loop block devices and their `/dev/loop-control` allocation interface.

use alloc::format;
use core::sync::atomic::{AtomicUsize, Ordering};

use aster_block::{
    AnyBlockDevice, BlockDevice, BlockDeviceKind, BlockDeviceMeta, MajorIdOwner, SECTOR_SIZE,
    WholeDisk,
    bio::{BioEnqueueError, BioStatus, BioType, SubmittedBio},
};
use aster_device::{
    common::DevNum,
    uevent::{self, UeventAction},
};
use device_id::{DeviceId, MajorId, MinorId};
use inherit_methods_macro::inherit_methods;
use ostd::{const_assert, mm::io::util::HasVmReaderWriter, task::Task};
use spin::Once;

use super::{
    misc::{self, AnyMiscDevice},
    registry::OpenBlockFile,
};
use crate::{
    dispatch_ioctl,
    events::IoEvents,
    fs::{
        file::{
            FileLike, InodeHandle, InodeType, PerOpenFileOps, SettableStatusFlags, StatusFlags,
            SyncMode, file_table,
        },
        vfs::{inode::FileOps, path::Path, xattr},
    },
    prelude::*,
    process::{
        UserNamespace,
        credentials::capabilities::CapSet,
        posix_thread::AsPosixThread,
        signal::{PollHandle, Pollable},
    },
    security::lsm::hooks::{self as lsm_hook, CapableContext},
    util::ioctl::RawIoctl,
};

const LOOP_MAJOR: u16 = 7;
const LOOP_CTL_MINOR: u32 = 237;
const INITIAL_DISKS: u32 = 8;
const MAX_DISKS: u32 = 256;
const MAX_NR_SEGMENTS_PER_BIO: usize = 128;

const LO_FLAGS_READ_ONLY: i32 = 1;
const LO_NAME_SIZE: usize = 64;
const LO_KEY_SIZE: usize = 32;
const OLD_DEV_COMPONENT_MAX: u32 = 0xff;

static POOL: Once<Pool> = Once::new();

pub(super) fn init_in_first_kthread() {
    if let Err(error) = init_devices() {
        warn!("cannot initialize loop devices: {:?}", error);
    }
}

fn init_devices() -> Result<()> {
    let major = aster_block::acquire_major(MajorId::new(LOOP_MAJOR))
        .map_err(|_| errno!(EBUSY, "loop major is already allocated"))?;
    let mut devices = BTreeMap::new();
    let result = (|| {
        for number in 0..INITIAL_DISKS {
            add_disk(&mut devices, Some(number))?;
        }
        misc::register("loop-control", MinorId::new(LOOP_CTL_MINOR), LoopControl)
    })();
    if let Err(error) = result {
        for device in devices.into_values() {
            if let Err(error) = aster_device::remove_device(&device) {
                warn!("failed to roll back {}: {:?}", device.name(), error);
            }
        }
        return Err(error);
    }
    POOL.call_once(|| Pool {
        devices: Mutex::new(devices),
        _major: major,
    });
    Ok(())
}

pub(super) fn try_open(device: &Arc<BlockDevice>) -> Result<Option<Box<dyn PerOpenFileOps>>> {
    let Some(disk) = device.payload().downcast_ref::<LoopDisk>() else {
        return Ok(None);
    };
    *disk.state.write().opens.as_mut().ok_or(errno!(ENODEV))? += 1;
    Ok(Some(Box::new(LoopFile(OpenBlockFile::new(device.clone())))))
}

fn loop_disk(device: &BlockDevice) -> &LoopDisk {
    device.payload().downcast_ref::<LoopDisk>().unwrap()
}

struct Pool {
    devices: Mutex<BTreeMap<u32, Arc<BlockDevice>>>,
    _major: MajorIdOwner,
}

impl Pool {
    fn remove(&self, number: u32) -> Result<i32> {
        let mut devices = self.devices.lock();
        let device = devices.get(&number).ok_or(errno!(ENODEV))?;
        let disk = loop_disk(device);
        {
            let mut state = disk.state.write();
            if state.opens != Some(0) || state.attached.is_some() {
                return Err(errno!(EBUSY));
            }
            state.opens = None;
        }
        if let Err(error) = aster_device::remove_device(device) {
            disk.state.write().opens = Some(0);
            return Err(error.into());
        }
        devices.remove(&number);
        Ok(0)
    }

    fn get_free(&self) -> Result<i32> {
        let mut devices = self.devices.lock();
        let free = devices.iter().find_map(|(&number, device)| {
            loop_disk(device)
                .state
                .try_read()
                .is_some_and(|state| state.attached.is_none())
                .then_some(number as i32)
        });
        match free {
            Some(number) => Ok(number),
            None => add_disk(&mut devices, None),
        }
    }
}

fn add_disk(devices: &mut BTreeMap<u32, Arc<BlockDevice>>, number: Option<u32>) -> Result<i32> {
    let number = match number {
        Some(number) if devices.contains_key(&number) => return Err(errno!(EEXIST)),
        Some(number) if number < MAX_DISKS => number,
        Some(_) => return Err(errno!(ENOSPC)),
        None => (0..MAX_DISKS)
            .find(|number| !devices.contains_key(number))
            .ok_or(errno!(ENOSPC))?,
    };
    let class = aster_block::BLOCK_CLASS.get().ok_or(errno!(ENODEV))?;
    let name = format!("loop{number}");
    let disk = LoopDisk::new(number, name.clone());
    let devnum = DevNum::block(disk.id());
    let device = BlockDevice::builder(class, name, Box::new(disk))
        .dev_type(&aster_block::DISK_TYPE)
        .devnum(devnum)
        .build();
    aster_device::add_device(&device)?;
    devices.insert(number, device);
    Ok(number as i32)
}

struct LoopControl;

impl AnyMiscDevice for LoopControl {
    fn open(&self) -> Result<Box<dyn PerOpenFileOps>> {
        Ok(Box::new(Self))
    }
}

impl FileOps for LoopControl {
    fn read_at(&self, _: usize, _: &mut VmWriter, _: StatusFlags) -> Result<usize> {
        Err(errno!(EINVAL))
    }
    fn write_at(&self, _: usize, _: &mut VmReader, _: StatusFlags) -> Result<usize> {
        Err(errno!(EINVAL))
    }
}

impl Pollable for LoopControl {
    fn poll(&self, mask: IoEvents, _: Option<&mut PollHandle>) -> IoEvents {
        mask & (IoEvents::IN | IoEvents::OUT)
    }
}

impl PerOpenFileOps for LoopControl {
    fn check_seekable(&self) -> Result<()> {
        Err(errno!(ESPIPE))
    }
    fn is_offset_aware(&self) -> bool {
        false
    }
    fn ioctl(&self, _: &Path, raw_ioctl: RawIoctl) -> Result<i32> {
        use ioctl_defs::*;
        let pool = POOL.get().ok_or(errno!(ENODEV))?;
        dispatch_ioctl!(match raw_ioctl {
            ControlGetFree => {
                pool.get_free()
            }
            cmd @ ControlAdd => {
                add_disk(&mut pool.devices.lock(), u32::try_from(cmd.get()).ok())
            }
            cmd @ ControlRemove => {
                pool.remove(u32::try_from(cmd.get()).map_err(|_| errno!(EINVAL))?)
            }
            _ => Err(errno!(ENOTTY)),
        })
    }
}

#[derive(Debug)]
struct LoopDisk {
    number: u32,
    name: String,
    state: RwMutex<LoopState>,
    nr_sectors: AtomicUsize,
}

#[derive(Debug)]
struct LoopState {
    opens: Option<usize>,
    attached: Option<Attachment>,
}

#[derive(Debug)]
struct Attachment {
    file: Arc<InodeHandle>,
    offset: usize,
    is_read_only: bool,
    file_name: [u8; LO_NAME_SIZE],
}

impl LoopDisk {
    fn new(number: u32, name: String) -> Self {
        Self {
            number,
            name,
            state: RwMutex::new(LoopState {
                opens: Some(0),
                attached: None,
            }),
            nr_sectors: AtomicUsize::new(0),
        }
    }

    fn attach(&self, fd: i32) -> Result<()> {
        let mut state = self.state.write();
        if state.attached.is_some() {
            return Err(errno!(EBUSY));
        }
        let file = backing_file(fd)?;
        let is_read_only = !file.access_mode().is_writable();
        let attached = Attachment {
            file,
            offset: 0,
            is_read_only,
            file_name: [0; LO_NAME_SIZE],
        };
        self.refresh_capacity(&attached);
        state.attached = Some(attached);
        Ok(())
    }

    fn detach(&self) -> Result<()> {
        let mut state = self.state.write();
        let attached = state.attached.as_ref().ok_or(errno!(ENXIO))?;
        if state.opens.unwrap() > 1 {
            return Err(errno!(EBUSY, "the loop device has other openers"));
        }
        attached.file.sync(SyncMode::Full)?;
        self.nr_sectors.store(0, Ordering::Relaxed);
        let attached = state.attached.take();
        drop(state);
        drop(attached);
        Ok(())
    }

    fn status(&self) -> Result<LoopInfo> {
        let state = self.state.read();
        let attached = state.attached.as_ref().ok_or(errno!(ENXIO))?;
        let inode = attached.file.path().inode();
        let dev = inode.metadata()?.container_dev_id;
        let (major, minor) = (dev.major().get() as u32, dev.minor().get());
        if major > OLD_DEV_COMPONENT_MAX || minor > OLD_DEV_COMPONENT_MAX {
            return Err(errno!(
                EOVERFLOW,
                "loop device number does not fit the legacy ABI"
            ));
        }
        let mut info = LoopInfo::new_zeroed();
        info.number = self.number as i32;
        info.device = ((major << 8) | minor).into();
        info.inode = inode.ino();
        info.offset = attached.offset as i32;
        info.flags = if attached.is_read_only {
            LO_FLAGS_READ_ONLY
        } else {
            0
        };
        info.file_name = attached.file_name;
        Ok(info)
    }

    fn set_status(&self, mut info: LoopInfo) -> Result<bool> {
        let mut state = self.state.write();
        let attached = state.attached.as_mut().ok_or(errno!(ENXIO))?;
        if info.encrypt_type | info.encrypt_key_size | (info.flags & !LO_FLAGS_READ_ONLY) != 0 {
            return Err(errno!(EINVAL, "unsupported loop encryption or flags"));
        }
        let offset =
            usize::try_from(info.offset).map_err(|_| errno!(EOVERFLOW, "negative loop offset"))?;
        info.file_name[LO_NAME_SIZE - 1] = 0;
        attached.offset = offset;
        attached.file_name = info.file_name;
        Ok(self.refresh_capacity(attached))
    }

    fn refresh_capacity(&self, attached: &Attachment) -> bool {
        let sectors = attached.file.path().size().saturating_sub(attached.offset) / SECTOR_SIZE;
        self.nr_sectors.swap(sectors, Ordering::Relaxed) != sectors
    }
}

impl AnyBlockDevice for LoopDisk {
    fn enqueue(&self, bio: SubmittedBio) -> Result<(), BioEnqueueError> {
        let result = {
            let state = self.state.read();
            let sectors = self.nr_sectors.load(Ordering::Relaxed);
            match (&state.attached, bio.type_()) {
                (Some(attached), BioType::Flush) => attached.file.sync(SyncMode::Full),
                (None, BioType::Flush) => Ok(()),
                (Some(attached), _) => transfer(attached, sectors, &bio),
                (None, _) => return Err(BioEnqueueError::Refused),
            }
        };
        // A completion callback may reenter the device.
        bio.complete(match result {
            Ok(()) => BioStatus::Complete,
            Err(error) if error.error() == Errno::ENOSPC => BioStatus::NoSpace,
            Err(_) => BioStatus::IoError,
        });
        Ok(())
    }

    fn metadata(&self) -> BlockDeviceMeta {
        BlockDeviceMeta {
            max_nr_segments_per_bio: MAX_NR_SEGMENTS_PER_BIO,
            nr_sectors: self.nr_sectors.load(Ordering::Relaxed),
        }
    }
    fn name(&self) -> &str {
        &self.name
    }
    fn id(&self) -> DeviceId {
        DeviceId::new(MajorId::new(LOOP_MAJOR), MinorId::new(self.number))
    }
    fn kind(&self) -> BlockDeviceKind<'_> {
        BlockDeviceKind::Disk(self)
    }
}

impl WholeDisk for LoopDisk {
    fn handle_requests(&self) -> Option<()> {
        None
    }
}

fn transfer(attached: &Attachment, capacity: usize, bio: &SubmittedBio) -> Result<()> {
    let range = bio.sid_range();
    let (start, end) = (range.start.to_raw(), range.end.to_raw());
    let end_sector = end.checked_add(bio.sid_offset()).ok_or(errno!(EIO))?;
    if end_sector > capacity as u64 {
        return Err(errno!(EIO));
    }
    let op = bio.type_();
    if op == BioType::Write && attached.is_read_only {
        return Err(errno!(EPERM));
    }
    let mut offset = attached.offset + (start + bio.sid_offset()) as usize * SECTOR_SIZE;
    let flags = StatusFlags::empty();
    let file_ops = attached.file.file_ops_for_positional_io()?;
    if op == BioType::Write && start < end {
        xattr::clear_file_priv(attached.file.path().dentry())?;
    }
    for segment in bio.segments() {
        let slice = segment.dma_slice();
        if op == BioType::Read {
            let mut writer = slice.writer()?.to_fallible();
            while writer.has_avail() {
                offset += match file_ops.read_at(offset, &mut writer, flags)? {
                    0 => writer.fill_zeros(writer.avail())?,
                    count => count,
                };
            }
        } else {
            let mut reader = slice.reader()?.to_fallible();
            while reader.has_remain() {
                offset += match file_ops.write_at(offset, &mut reader, flags)? {
                    0 => return Err(errno!(EIO)),
                    count => count,
                };
            }
        }
    }
    Ok(())
}

fn backing_file(fd: i32) -> Result<Arc<InodeHandle>> {
    let task = Task::current().ok_or(errno!(EBADF))?;
    let local = task.as_thread_local().ok_or(errno!(EBADF))?;
    let mut table = local.borrow_file_table_mut();
    let file = file_table::get_file_fast!(&mut table, fd.try_into()?).into_owned();
    drop(table);
    let file = (file as Arc<dyn Any + Send + Sync>)
        .downcast::<InodeHandle>()
        .map_err(|_| errno!(EINVAL, "loop backing must be a regular file"))?;
    if file.status_flags().contains(StatusFlags::O_PATH) || !file.access_mode().is_readable() {
        return Err(errno!(EBADF, "loop backing is not readable"));
    }
    if file.path().type_() != InodeType::File {
        return Err(errno!(EINVAL, "loop backing must be a regular file"));
    }
    // An overlay can hide a loop-backed layer, so checking its device ID is not enough.
    let fs = file.path().fs();
    if fs.sb().container_dev_id.major().get() == LOOP_MAJOR || fs.name() == "overlay" {
        return Err(errno!(EINVAL, "recursive loop backing"));
    }
    Ok(file)
}

struct LoopFile(OpenBlockFile);

impl Drop for LoopFile {
    fn drop(&mut self) {
        *loop_disk(self.0.device())
            .state
            .write()
            .opens
            .as_mut()
            .unwrap() -= 1;
    }
}

#[inherit_methods(from = "self.0")]
impl FileOps for LoopFile {
    fn read_at(&self, offset: usize, writer: &mut VmWriter, flags: StatusFlags) -> Result<usize>;

    fn write_at(&self, offset: usize, reader: &mut VmReader, flags: StatusFlags) -> Result<usize> {
        if reader.has_remain()
            && loop_disk(self.0.device())
                .state
                .read()
                .attached
                .as_ref()
                .is_some_and(|attached| attached.is_read_only)
        {
            return Err(errno!(EPERM, "the loop device is read-only"));
        }
        self.0.write_at(offset, reader, flags)
    }
}

#[inherit_methods(from = "self.0")]
impl Pollable for LoopFile {
    fn poll(&self, mask: IoEvents, poller: Option<&mut PollHandle>) -> IoEvents;
}

#[inherit_methods(from = "self.0")]
impl PerOpenFileOps for LoopFile {
    fn check_seekable(&self) -> Result<()>;
    fn is_offset_aware(&self) -> bool;
    fn seek_end(&self) -> Result<Option<usize>>;
    fn settable_status_flags(&self) -> SettableStatusFlags;
    fn sync(&self, mode: SyncMode) -> Result<()>;

    fn ioctl(&self, path: &Path, raw_ioctl: RawIoctl) -> Result<i32> {
        use ioctl_defs::*;
        let device = self.0.device().as_ref();
        let disk = loop_disk(device);
        let changed = dispatch_ioctl!(match raw_ioctl {
            cmd @ SetFd => {
                check_admin()?;
                disk.attach(cmd.get())?;
                true
            }
            ClearFd => {
                check_admin()?;
                disk.detach()?;
                true
            }
            cmd @ SetStatus => {
                check_admin()?;
                disk.set_status(cmd.read()?)?
            }
            cmd @ GetStatus => {
                cmd.write(&disk.status()?)?;
                return Ok(0);
            }
            _ => return self.0.ioctl(path, raw_ioctl),
        });
        if changed && let Err(error) = uevent::emit(device, UeventAction::Change) {
            warn!("failed to broadcast loop change: {:?}", error);
        }
        Ok(0)
    }
}

fn check_admin() -> Result<()> {
    let task = Task::current().ok_or(errno!(EPERM))?;
    let posix_thread = task.as_posix_thread().ok_or(errno!(EPERM))?;
    lsm_hook::on_capable(CapableContext::new(
        UserNamespace::get_init_singleton().as_ref(),
        posix_thread,
        CapSet::SYS_ADMIN,
    ))
}

mod ioctl_defs {
    use super::LoopInfo;
    use crate::{
        ioc,
        util::ioctl::{InData, NoData, OutData, PassByVal},
    };

    // Reference: <https://elixir.bootlin.com/linux/v6.18/source/include/uapi/linux/loop.h>.
    pub(super) type SetFd          = ioc!(LOOP_SET_FD,       0x4c00, InData<i32, PassByVal>);
    pub(super) type ClearFd        = ioc!(LOOP_CLR_FD,       0x4c01, NoData);
    pub(super) type SetStatus      = ioc!(LOOP_SET_STATUS,   0x4c02, InData<LoopInfo>);
    pub(super) type GetStatus      = ioc!(LOOP_GET_STATUS,   0x4c03, OutData<LoopInfo>);
    pub(super) type ControlAdd     = ioc!(LOOP_CTL_ADD,      0x4c80, InData<i32, PassByVal>);
    pub(super) type ControlRemove  = ioc!(LOOP_CTL_REMOVE,   0x4c81, InData<i32, PassByVal>);
    pub(super) type ControlGetFree = ioc!(LOOP_CTL_GET_FREE, 0x4c82, NoData);
}

// `__kernel_old_dev_t` is `u64` on x86-64 and `u32` on other 64-bit targets.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
struct LoopInfo {
    number: i32,
    #[cfg(target_arch = "x86_64")]
    _pad: u32,
    #[cfg(target_arch = "x86_64")]
    device: u64,
    #[cfg(not(target_arch = "x86_64"))]
    device: u32,
    inode: u64,
    #[cfg(target_arch = "x86_64")]
    rdevice: u64,
    #[cfg(not(target_arch = "x86_64"))]
    rdevice: u32,
    offset: i32,
    encrypt_type: i32,
    encrypt_key_size: i32,
    flags: i32,
    file_name: [u8; LO_NAME_SIZE],
    encrypt_key: [u8; LO_KEY_SIZE],
    #[cfg(not(target_arch = "x86_64"))]
    _pad: u32,
    init: [u64; 2],
    reserved: [u8; 4],
    _tail_pad: u32,
}

const_assert!(
    size_of::<LoopInfo>()
        == if cfg!(target_arch = "x86_64") {
            168
        } else {
            160
        }
);
