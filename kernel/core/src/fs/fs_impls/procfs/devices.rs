// SPDX-License-Identifier: MPL-2.0

//! Character and block device major numbers and registration names exposed by `/proc/devices`.
//!
//! Character and block reservations appear in separate sections.
//! A character major may appear on multiple rows for disjoint minor intervals.
//!
//! Reference: <https://elixir.bootlin.com/linux/v6.6/source/fs/proc/devices.c>.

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

/// Read-only enumeration of registered device-number owners.
pub(super) struct DevicesFileOps;

impl DevicesFileOps {
    pub(super) fn new_inode(parent: Weak<dyn Inode>) -> Arc<dyn Inode> {
        // Linux creates `/proc/devices` with the default read-only mode.
        // Reference: <https://elixir.bootlin.com/linux/v6.6/source/fs/proc/devices.c>
        ProcFile::new(Self, parent, mkmod!(a+r))
    }
}

impl ProcFileOps for DevicesFileOps {
    fn read_at(&self, offset: usize, writer: &mut VmWriter) -> Result<usize> {
        let characters = char::major_devices();
        let blocks = aster_block::major_devices();
        let mut printer = VmPrinter::new_skip(writer, offset);

        writeln!(printer, "Character devices:")?;
        for (major, name) in characters {
            writeln!(printer, "{major:3} {name}")?;
        }
        writeln!(printer)?;

        writeln!(printer, "Block devices:")?;
        for (major, name) in blocks {
            writeln!(printer, "{major:3} {name}")?;
        }

        Ok(printer.bytes_written())
    }
}
