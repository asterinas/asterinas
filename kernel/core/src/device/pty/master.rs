// SPDX-License-Identifier: MPL-2.0

use ostd::task::Task;

use super::{PtySlave, driver::PtyDriver};
use crate::{
    device::tty::TtyFlags,
    dispatch_ioctl,
    events::IoEvents,
    fs::{
        devpts::Ptmx,
        file::{
            CreationFlags, InodeMode, OpenArgs, PerOpenFileOps, SettableStatusFlags, StatusFlags,
            file_table::{FdFlags, FileTableInsert},
        },
        vfs::{inode::FileOps, path::Path},
    },
    prelude::*,
    process::{
        Terminal,
        signal::{PollHandle, Pollable},
    },
    util::ioctl::RawIoctl,
};

const IO_CAPACITY: usize = 4096;

/// A pseudoterminal master.
///
/// A pseudoterminal contains two buffers:
///  * The input buffer is written by the master and read by the slave, which is maintained in the
///    line discipline (part of [`PtySlave`], which is a [`Tty`]).
///  * The output buffer is written by the slave and read by the master, which is maintained in the
///    driver (i.e., [`PtyDriver`]).
///
/// [`Tty`]: crate::device::tty::Tty
pub(crate) struct PtyMaster {
    ptmx: Arc<Ptmx>,
    slave: Arc<PtySlave>,
}

impl PtyMaster {
    pub(super) fn new(ptmx: Arc<Ptmx>, index: u32) -> Box<Self> {
        let slave = PtySlave::new(index, PtyDriver::new());

        Box::new(Self { ptmx, slave })
    }

    pub(super) fn slave(&self) -> &Arc<PtySlave> {
        &self.slave
    }

    fn master_flags(&self) -> &TtyFlags {
        self.slave.driver().tty_flags()
    }

    fn slave_flags(&self) -> &TtyFlags {
        self.slave.tty_flags()
    }

    fn check_io_events(&self) -> IoEvents {
        let mut events = IoEvents::empty();

        if self.slave().driver().buffer_len() > 0 {
            events |= IoEvents::IN | IoEvents::RDNORM;
        }

        if self.slave().can_push() {
            events |= IoEvents::OUT;
        }

        if self.master_flags().is_other_closed() {
            events |= IoEvents::HUP;
        }

        // Deal with packet mode.
        let packet_ctrl = self.slave.driver().packet_ctrl();
        if packet_ctrl.has_status() {
            events |= IoEvents::PRI | IoEvents::IN | IoEvents::RDNORM;
        }

        events
    }
}

impl Pollable for PtyMaster {
    fn poll(&self, mask: IoEvents, poller: Option<&mut PollHandle>) -> IoEvents {
        self.slave
            .driver()
            .pollee()
            .poll_with(mask, poller, || self.check_io_events())
    }
}

impl FileOps for PtyMaster {
    fn read_at(
        &self,
        _offset: usize,
        writer: &mut VmWriter,
        status_flags: StatusFlags,
    ) -> Result<usize> {
        // TODO: Add support for timeout.
        let mut buf = vec![0u8; writer.avail().min(IO_CAPACITY)];
        let is_nonblocking = status_flags.contains(StatusFlags::O_NONBLOCK);
        let read_len = if is_nonblocking {
            self.slave.driver().try_read(&mut buf)?
        } else {
            self.wait_events(IoEvents::IN, None, || {
                self.slave.driver().try_read(&mut buf)
            })?
        };
        self.slave.driver().pollee().invalidate();
        self.slave.notify_output();

        // TODO: Confirm what we should do if `write_fallible` fails in the middle.
        writer.write_fallible(&mut buf[..read_len].into())?;
        Ok(read_len)
    }

    fn write_at(
        &self,
        _offset: usize,
        reader: &mut VmReader,
        status_flags: StatusFlags,
    ) -> Result<usize> {
        let mut buf = vec![0u8; reader.remain().min(IO_CAPACITY)];
        let write_len = reader.read_fallible(&mut buf.as_mut_slice().into())?;

        // TODO: Add support for timeout.
        let is_nonblocking = status_flags.contains(StatusFlags::O_NONBLOCK);
        let len = if is_nonblocking {
            self.slave.push_input(&buf[..write_len])?
        } else {
            self.wait_events(IoEvents::OUT, None, || {
                self.slave.push_input(&buf[..write_len])
            })?
        };
        self.slave.driver().pollee().invalidate();
        Ok(len)
    }
}

impl PerOpenFileOps for PtyMaster {
    fn check_seekable(&self) -> Result<()> {
        Err(errno!(ESPIPE, "the inode is a pty"))
    }

    fn is_offset_aware(&self) -> bool {
        false
    }

    fn ioctl(&self, path: &Path, raw_ioctl: RawIoctl) -> Result<i32> {
        use super::ioctl_defs::*;
        use crate::{device::tty::ioctl_defs::*, util::ioctl::common_defs::GetNumBytesToRead};

        dispatch_ioctl!(match raw_ioctl {
            GetTermios | GetTermios2 | SetTermios | SetTermios2 | SetTermiosWait
            | SetTermios2Wait | SetTermiosFlush | SetTermios2Flush | GetWinSize | SetWinSize
            | GetPtyNumber => {
                return self.slave.ioctl(raw_ioctl);
            }
            cmd @ FlushQueue => {
                if raw_ioctl.arg() > u32::MAX as usize {
                    return Err(errno!(EINVAL, "the queue selector is invalid"));
                }
                let queue_selector = QueueSelector::try_from(cmd.get())?;

                match queue_selector {
                    // The master's input queue is the driver's output buffer.
                    QueueSelector::Input | QueueSelector::Both => {
                        self.slave.driver().clear_output();
                        self.slave.notify_output();
                    }
                    // Nothing in flight to discard: pty writes reach the slave synchronously.
                    QueueSelector::Output => {}
                }
            }

            cmd @ SetPtyLock => {
                let should_lock = cmd.read()? != 0;

                let flags = self.master_flags();
                if should_lock {
                    flags.set_pty_locked();
                } else {
                    flags.clear_pty_locked();
                }
            }
            cmd @ GetPtyLock => {
                let is_locked = if self.master_flags().is_pty_locked() {
                    1
                } else {
                    0
                };

                cmd.write(&is_locked)?;
            }
            cmd @ OpenPtySlave => {
                let flags = cmd.get();
                let open_args = OpenArgs::from_flags_and_mode(flags, InodeMode::empty())?;
                let fd_flags = if CreationFlags::from_bits_truncate(flags)
                    .contains(CreationFlags::O_CLOEXEC)
                {
                    FdFlags::CLOEXEC
                } else {
                    FdFlags::empty()
                };

                let slave = {
                    let devpts_root = Path::new_root(path.mount_node().clone());
                    let slave_path = devpts_root.lookup_child(&self.slave.index().to_string())?;
                    Arc::new(slave_path.open(open_args)?)
                };

                let fd = {
                    let current_task = Task::current().unwrap();
                    let thread_local = current_task.as_thread_local().unwrap();
                    let file_table = thread_local.borrow_file_table();
                    file_table.lock_and_insert(slave, fd_flags)?
                };
                return Ok(fd.into());
            }
            cmd @ GetNumBytesToRead => {
                let len = self.slave.driver().buffer_len() as i32;

                cmd.write(&len)?;
            }
            cmd @ SetPktMode => {
                let new_mode = cmd.read()? != 0;

                self.slave.driver().packet_ctrl().set_mode(new_mode);
            }
            cmd @ GetPktMode => {
                let packet_mode = if self.slave.driver().packet_ctrl().mode() {
                    1
                } else {
                    0
                };

                cmd.write(&packet_mode)?;
            }

            _ => {
                let terminal = self.slave.clone() as Arc<dyn Terminal>;

                if terminal.job_ioctl(raw_ioctl, true)? {
                    return Ok(0);
                }

                return Err(errno!(ENOTTY, "the ioctl command is unknown"));
            }
        });

        Ok(0)
    }

    fn settable_status_flags(&self) -> SettableStatusFlags {
        SettableStatusFlags::minimal().with_o_async()
    }
}

impl Drop for PtyMaster {
    fn drop(&mut self) {
        let devpts = self.ptmx.devpts().unwrap();
        let index = self.slave.index();
        devpts.remove_slave(index);

        self.slave_flags().set_other_closed();
        self.slave.notify_hup();
    }
}
