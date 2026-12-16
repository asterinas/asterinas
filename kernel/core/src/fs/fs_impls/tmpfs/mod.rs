// SPDX-License-Identifier: MPL-2.0

//! Temporary file system (tmpfs) based on ramfs.

pub(super) use fs::TmpFs;
use fs::TmpFsType;
pub(super) use options::MountOptions;

mod fs;
mod options;

pub(super) fn init() {
    crate::fs::vfs::registry::register(&TmpFsType).unwrap();
}
