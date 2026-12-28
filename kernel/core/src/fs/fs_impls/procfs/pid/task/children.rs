// SPDX-License-Identifier: MPL-2.0

use aster_util::printer::VmPrinter;

use super::TidDirOps;
use crate::{
    fs::{
        file::mkmod,
        procfs::template::{ProcFile, ProcFileOps},
        vfs::inode::Inode,
    },
    prelude::*,
    thread::Thread,
};

/// The direct children of a single thread at `/proc/[pid]/task/[tid]/children`.
pub(super) struct ChildrenFileOps(TidDirOps);

impl ChildrenFileOps {
    pub(super) fn new_inode(dir: &TidDirOps, parent: Weak<dyn Inode>) -> Arc<dyn Inode> {
        ProcFile::new(Self(dir.clone()), parent, mkmod!(a+r))
    }
}

impl ProcFileOps for ChildrenFileOps {
    fn owner_thread(&self) -> Option<Arc<Thread>> {
        self.0.thread()
    }

    fn read_at(&self, offset: usize, writer: &mut VmWriter) -> Result<usize> {
        let Some((thread, process)) = self.0.thread_and_process() else {
            return Ok(0);
        };
        let mut printer = VmPrinter::new_skip(writer, offset);
        for pid in process.child_pids_of(&thread) {
            write!(printer, "{} ", pid)?;
        }
        Ok(printer.bytes_written())
    }
}
