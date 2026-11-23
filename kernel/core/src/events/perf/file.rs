// SPDX-License-Identifier: MPL-2.0

//! Exposes per-thread hardware counting events as file descriptors.
//!
//! Reference: <https://man7.org/linux/man-pages/man2/perf_event_open.2.html>

use core::fmt::Display;

use super::{
    EventSpec, ThreadPerf,
    context::{Operation, PerfContext, Ticket},
    policy,
};
use crate::{
    dispatch_ioctl,
    events::IoEvents,
    fs::{
        file::{AccessMode, CreationFlags, FileCommon, FileLike, StatusFlags, file_table::FdFlags},
        pseudofs::AnonInodeFs,
    },
    prelude::*,
    process::{
        Process,
        posix_thread::AsPosixThread,
        signal::{PollHandle, Pollable},
    },
    thread::Tid,
    util::ioctl::RawIoctl,
};

bitflags::bitflags! {
    /// Selects the optional fields returned when reading a standalone event.
    ///
    /// The selected fields follow the count in the order listed below.
    #[derive(Clone, Copy, Debug)]
    pub(crate) struct ReadFormat: u64 {
        /// Includes the event's enabled time while the target was scheduled, in nanoseconds.
        const TOTAL_TIME_ENABLED = 1 << 0;
        /// Includes the time spent running on a hardware counter in nanoseconds.
        const TOTAL_TIME_RUNNING = 1 << 1;
        /// Includes the event ID returned by `PERF_EVENT_IOC_ID`.
        const ID = 1 << 2;
    }
}

/// An open `perf_event` file backed by a target thread's [`PerfContext`].
///
/// The file keeps the event's accumulated count readable after the target exits.
/// Reading or controlling it requires target access under [`policy`].
/// Dropping the last file reference closes the event.
pub(crate) struct PerfEventFile {
    common: FileCommon,
    context: Arc<PerfContext>,
    ticket: Ticket,
    read_format: ReadFormat,
    target_tid: Tid,
    target_process: Weak<Process>,
}

impl PerfEventFile {
    /// Attaches an event to the target thread and creates its file.
    ///
    /// The perf state, thread ID, and process must identify the same target.
    /// Call from task context after validating the specification and authorizing the target.
    /// Attaching the event may wait for the target CPU.
    pub(crate) fn new(
        perf: &ThreadPerf,
        target_tid: Tid,
        spec: EventSpec,
        target_process: Weak<Process>,
        read_format: ReadFormat,
    ) -> Result<Self> {
        // Allocate the anonymous inode path before attaching the event so that
        // no fallible step occurs after the event is attached.
        let path = AnonInodeFs::new_path(|_| "anon_inode:[perf_event]".to_string());
        // Reference: <https://elixir.bootlin.com/linux/v7.0/source/kernel/events/core.c#L13820>.
        let common = FileCommon::new(path, AccessMode::O_RDWR, StatusFlags::empty());
        let context = perf.context();
        let ticket = context.create(spec)?;
        Ok(Self {
            common,
            context: context.clone(),
            ticket,
            read_format,
            target_tid,
            target_process,
        })
    }

    fn check_access(&self) -> Result<()> {
        let caller = current_thread!();
        let caller = caller
            .as_posix_thread()
            .ok_or_else(|| errno!(EACCES, "perf access requires a userspace thread"))?;
        policy::check_target_access(caller, &self.target_process)
    }
}

impl FileLike for PerfEventFile {
    /// Writes a snapshot of the event in its requested read format.
    ///
    /// Each field is a native-endian `u64`.
    /// Returns the number of bytes written or `ENOSPC` if the buffer is too small.
    fn read(&self, writer: &mut VmWriter) -> Result<usize> {
        self.check_access()?;
        let word_count = 1 + self.read_format.bits().count_ones() as usize;
        let byte_len = word_count * size_of::<u64>();
        if writer.avail() < byte_len {
            return Err(errno!(ENOSPC, "perf read buffer is too small"));
        }

        let snapshot = self.context.read(self.ticket)?;

        // Write from the stack snapshot so user page faults never occur under PMU locks.
        writer.write_val(&snapshot.count)?;
        if self.read_format.contains(ReadFormat::TOTAL_TIME_ENABLED) {
            writer.write_val(&snapshot.enabled_ns)?;
        }
        if self.read_format.contains(ReadFormat::TOTAL_TIME_RUNNING) {
            writer.write_val(&snapshot.running_ns)?;
        }
        if self.read_format.contains(ReadFormat::ID) {
            writer.write_val(&self.ticket.id())?;
        }
        Ok(byte_len)
    }

    /// Controls the event or writes its ID to user memory.
    ///
    /// Enable, disable, and reset take a zero argument.
    /// The ID request takes a pointer to a `u64` and writes the event ID there.
    /// Returns zero on success.
    fn ioctl(&self, raw_ioctl: RawIoctl) -> Result<i32> {
        use ioctl_defs::*;

        self.check_access()?;
        let operation = dispatch_ioctl!(match raw_ioctl {
            Enable => {
                Operation::Enable
            }
            Disable => {
                Operation::Disable
            }
            Reset => {
                Operation::Reset
            }
            cmd @ Id => {
                cmd.write(&self.ticket.id())?;
                return Ok(0);
            }
            _ => return Err(errno!(ENOTTY, "unsupported perf ioctl command")),
        });

        if raw_ioctl.arg() != 0 {
            return Err(errno!(EOPNOTSUPP, "perf group ioctl flags are unsupported"));
        }

        self.context.control(self.ticket, operation)?;
        Ok(0)
    }

    fn common(&self) -> &FileCommon {
        &self.common
    }

    fn dump_proc_fdinfo(self: Arc<Self>, fd_flags: FdFlags) -> Box<dyn Display> {
        let mut flags = self.common.status_flags().bits() | self.common.access_mode() as u32;
        if fd_flags.contains(FdFlags::CLOEXEC) {
            flags |= CreationFlags::O_CLOEXEC.bits();
        }
        Box::new(FdInfo {
            flags,
            id: self.ticket.id(),
            target_tid: self.target_tid,
        })
    }
}

impl Pollable for PerfEventFile {
    fn poll(&self, _mask: IoEvents, _poller: Option<&mut PollHandle>) -> IoEvents {
        IoEvents::empty()
    }
}

impl Drop for PerfEventFile {
    fn drop(&mut self) {
        self.context.close(self.ticket);
    }
}

mod ioctl_defs {
    use crate::{
        ioc,
        util::ioctl::{NoData, OutData},
    };

    pub(super) type Enable = ioc!(PERF_EVENT_IOC_ENABLE, b'$', 0, NoData);
    pub(super) type Disable = ioc!(PERF_EVENT_IOC_DISABLE, b'$', 1, NoData);
    pub(super) type Reset = ioc!(PERF_EVENT_IOC_RESET, b'$', 3, NoData);
    pub(super) type Id = ioc!(PERF_EVENT_IOC_ID, b'$', 7, OutData<u64>);
}

struct FdInfo {
    flags: u32,
    id: u64,
    target_tid: Tid,
}

impl Display for FdInfo {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        writeln!(f, "pos:	0")?;
        writeln!(f, "flags:	0{:o}", self.flags)?;
        writeln!(f, "mnt_id:	{}", AnonInodeFs::mount_node().id())?;
        writeln!(f, "ino:	{}", AnonInodeFs::shared_inode().ino())?;
        writeln!(f, "event-id:	{}", self.id)?;
        writeln!(f, "pmu-target-tid:	{}", self.target_tid)
    }
}
