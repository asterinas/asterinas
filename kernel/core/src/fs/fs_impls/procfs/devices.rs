// SPDX-License-Identifier: MPL-2.0

//! This module offers `/proc/devices` file support, which provides character
//! and block device major numbers and registration names.
//!
//! Character and block reservations appear in separate sections.
//! A character major may appear on multiple rows for disjoint minor intervals.
//!
//! Reference: <https://man7.org/linux/man-pages/man5/proc_devices.5.html>

use aster_util::printer::VmPrinter;

use crate::{
    device::registry::char,
    fs::{
        file::mkmod,
        procfs::template::{ProcFile, ProcFileOps},
        vfs::inode::Inode,
    },
    prelude::*,
};

/// Represents the inode at `/proc/devices`.
pub(super) struct DevicesFileOps;

impl DevicesFileOps {
    pub(super) fn new_inode(parent: Weak<dyn Inode>) -> Arc<dyn Inode> {
        // Reference:
        // <https://elixir.bootlin.com/linux/v6.16.5/source/fs/proc/devices.c#L60>
        // <https://elixir.bootlin.com/linux/v6.16.5/source/fs/proc/generic.c#L549-L550>
        ProcFile::new(Self, parent, mkmod!(a+r))
    }
}

impl ProcFileOps for DevicesFileOps {
    fn read_at(&self, offset: usize, writer: &mut VmWriter) -> Result<usize> {
        let mut printer = VmPrinter::new_skip(writer, offset);

        writeln!(printer, "Character devices:")?;
        for (major, name) in char::major_devices() {
            writeln!(printer, "{major:3} {name}")?;
        }
        writeln!(printer)?;

        writeln!(printer, "Block devices:")?;
        for (major, name) in aster_block::major_devices() {
            writeln!(printer, "{major:3} {name}")?;
        }

        Ok(printer.bytes_written())
    }
}
