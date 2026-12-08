// SPDX-License-Identifier: MPL-2.0

use crate::{
    fs::{
        file::mkmod,
        procfs::template::{ProcSym, ProcSymOps},
        vfs::inode::{Inode, SymbolicLink},
    },
    prelude::*,
};

/// Represents the inode at `/proc/mounts`.
pub(super) struct MountsSymOps;

impl MountsSymOps {
    pub(super) fn new_inode(parent: Weak<dyn Inode>) -> Arc<dyn Inode> {
        // Reference:
        // <https://elixir.bootlin.com/linux/v6.16.5/source/fs/proc/root.c#L291>
        // <https://elixir.bootlin.com/linux/v6.16.5/source/fs/proc/generic.c#L466>
        ProcSym::new(Self, parent, mkmod!(a+rwx))
    }
}

const MOUNTS_LINK_TARGET: &str = "self/mounts";

impl ProcSymOps for MountsSymOps {
    fn inode_size(&self) -> usize {
        MOUNTS_LINK_TARGET.len()
    }

    fn read_link(&self) -> Result<SymbolicLink> {
        Ok(SymbolicLink::Plain(MOUNTS_LINK_TARGET.to_string()))
    }
}
