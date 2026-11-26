// SPDX-License-Identifier: MPL-2.0

//! Mount options for tmpfs.
//!
//! The `mode`, `uid`, and `gid` options set the mode and owner of the root directory.

use crate::{
    fs::file::InodeMode,
    process::{Gid, Uid},
};

/// The tmpfs mount options that set the mode and owner of the root directory.
pub(in crate::fs) struct MountOptions {
    pub(in crate::fs) root_mode: InodeMode,
    pub(in crate::fs) root_uid: Uid,
    pub(in crate::fs) root_gid: Gid,
}
