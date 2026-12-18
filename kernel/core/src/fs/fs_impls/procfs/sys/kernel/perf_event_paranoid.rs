// SPDX-License-Identifier: MPL-2.0

//! The procfs interface to the perf event permission level.
//!
//! Reference: <https://elixir.bootlin.com/linux/v7.0/source/kernel/events/core.c#L578>

use aster_util::printer::VmPrinter;

use crate::{
    events::perf::policy,
    fs::{
        file::mkmod,
        procfs::template::{ProcFile, ProcFileOps, read_i32_from},
        vfs::inode::Inode,
    },
    prelude::*,
};

/// Exposes the perf access policy at `/proc/sys/kernel/perf_event_paranoid`.
///
/// Reads return a decimal level followed by a newline.
/// Writes accept a single signed 32-bit integer and require `CAP_SYS_ADMIN`
/// in the initial user namespace.
pub(super) struct PerfEventParanoidFileOps;

impl PerfEventParanoidFileOps {
    pub(super) fn new_inode(parent: Weak<dyn Inode>) -> Arc<dyn Inode> {
        ProcFile::new(Self, parent, mkmod!(a+r, u+w))
    }
}

impl ProcFileOps for PerfEventParanoidFileOps {
    fn read_at(&self, offset: usize, writer: &mut VmWriter) -> Result<usize> {
        let mut printer = VmPrinter::new_skip(writer, offset);
        writeln!(printer, "{}", policy::paranoid())?;
        Ok(printer.bytes_written())
    }

    fn write_at(&self, _offset: usize, reader: &mut VmReader) -> Result<usize> {
        let (level, read_bytes) = read_i32_from(reader)?;
        if reader.remain() != 0 {
            return Err(errno!(EINVAL, "expected one perf_event_paranoid value"));
        }
        policy::set_paranoid(level)?;
        Ok(read_bytes)
    }
}
