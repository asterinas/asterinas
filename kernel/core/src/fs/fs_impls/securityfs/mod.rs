// SPDX-License-Identifier: MPL-2.0

//! The securityfs filesystem and registration interface for security modules.

mod fs;
mod inode;
mod node;

use aster_systree::{EmptyNode, SysPerms};
use fs::SecurityFsType;
use node::{SecurityDirectory, SecurityRootNode};

use crate::{fs::vfs::registry, prelude::*};

/// A read operation receiving the file offset and destination buffer.
///
/// Returns the number of bytes copied, or an error passed unchanged to the caller.
pub type ReadCallback = fn(usize, &mut VmWriter) -> Result<usize>;

/// A write operation receiving the file offset and source buffer.
///
/// Returns the number of bytes consumed, or an error passed unchanged to the caller.
pub type WriteCallback = fn(usize, &mut VmReader) -> Result<usize>;

#[derive(Clone, Copy, Debug)]
enum FileKind {
    ReadOnly(ReadCallback),
    Control(WriteCallback),
}

/// A static callback-backed file in a securityfs directory.
#[derive(Clone, Copy, Debug)]
pub struct SecurityFsFile {
    name: &'static str,
    kind: FileKind,
}

impl SecurityFsFile {
    /// Creates a read-only file with mode `0444`.
    pub const fn read_only(name: &'static str, read_fn: ReadCallback) -> Self {
        Self {
            name,
            kind: FileKind::ReadOnly(read_fn),
        }
    }

    /// Creates a write control file with mode `0666`.
    ///
    /// Each write is handled as a complete transaction at offset 0.
    /// Positional writes (`pwrite`) still supply their explicit offsets to the callback.
    /// The callback must enforce module-specific access restrictions.
    pub const fn write_control(name: &'static str, write_fn: WriteCallback) -> Self {
        Self {
            name,
            kind: FileKind::Control(write_fn),
        }
    }

    pub(self) const fn name(&self) -> &'static str {
        self.name
    }

    pub(self) const fn is_control(&self) -> bool {
        matches!(self.kind, FileKind::Control(_))
    }

    pub(self) const fn perms(&self) -> SysPerms {
        match self.kind {
            FileKind::ReadOnly(_) => SysPerms::DEFAULT_RO_ATTR_PERMS,
            // Match Linux's top-level security control-file mode (`0666`);
            // reads still fail with `EBADF` and callbacks enforce authorization.
            FileKind::Control(_) => SysPerms::ALL_RW,
        }
    }

    pub(self) fn read_at(&self, offset: usize, writer: &mut VmWriter) -> Result<usize> {
        match self.kind {
            FileKind::ReadOnly(read_fn) => read_fn(offset, writer),
            FileKind::Control(_) => Err(errno!(EBADF)),
        }
    }

    pub(self) fn write_at(&self, offset: usize, reader: &mut VmReader) -> Result<usize> {
        match self.kind {
            FileKind::ReadOnly(_) => Err(errno!(EBADF)),
            FileKind::Control(write_fn) => write_fn(offset, reader),
        }
    }
}

/// A static securityfs directory declaration.
#[derive(Clone, Copy, Debug)]
pub struct SecurityFsDirectory {
    name: &'static str,
    files: &'static [SecurityFsFile],
    directories: &'static [SecurityFsDirectory],
}

impl SecurityFsDirectory {
    /// Creates a directory declaration whose names are validated during registration.
    pub const fn new(
        name: &'static str,
        files: &'static [SecurityFsFile],
        directories: &'static [SecurityFsDirectory],
    ) -> Self {
        Self {
            name,
            files,
            directories,
        }
    }

    pub(self) const fn name(&self) -> &'static str {
        self.name
    }

    pub(self) const fn files(&self) -> &'static [SecurityFsFile] {
        self.files
    }

    pub(self) const fn directories(&self) -> &'static [SecurityFsDirectory] {
        self.directories
    }
}

/// Registers a static directory hierarchy in securityfs.
///
/// Names must be nonempty, at most 255 bytes, and contain neither `/` nor NUL.
/// `.` and `..` are also invalid.
/// Invalid declarations return `EINVAL`, and duplicate names return `EEXIST`.
pub fn register_directory(directory: &SecurityFsDirectory) -> Result<()> {
    let dir_node = SecurityDirectory::new(directory)?;
    SecurityRootNode::singleton().add_child(dir_node)?;
    Ok(())
}

pub(super) fn init() {
    SecurityRootNode::singleton();
    super::sysfs::register_kernel_sysnode(EmptyNode::new("security".into())).unwrap();
    registry::register(&SecurityFsType).unwrap();
}
