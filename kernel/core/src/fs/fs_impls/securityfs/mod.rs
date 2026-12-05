// SPDX-License-Identifier: MPL-2.0

//! The securityfs filesystem.
//!
//! Security modules register files and directories through
//! [`crate::security::securityfs`].
//! All mounts share the same tree.

mod fs;
mod inode;
mod node;
#[cfg(ktest)]
mod test;

use aster_systree::{EmptyNode, SysBranchNode, SysObj};
use fs::SecurityFsType;
use node::{SecurityDirectory, SecurityRootNode};

use crate::{fs::vfs::registry, prelude::*, security::securityfs::SecurityFsDirectory};

pub(super) fn init() {
    SecurityRootNode::singleton();
    super::sysfs::register_kernel_sysnode(EmptyNode::new("security".into())).unwrap();
    registry::register(&SecurityFsType).unwrap();
}

pub(crate) fn register_directory(
    directory: &SecurityFsDirectory,
    children: &[Arc<dyn SysObj>],
) -> Result<()> {
    static REGISTER_LOCK: Mutex<()> = Mutex::new(());

    let _guard = REGISTER_LOCK.lock();
    let node = SecurityDirectory::new(directory)?;
    node.validate_children(children)?;
    if SecurityRootNode::singleton()
        .child(directory.name())
        .is_some()
    {
        return Err(errno!(EEXIST));
    }
    for child in children {
        node.add_node(child.clone())?;
    }
    SecurityRootNode::singleton().add_child(node)?;
    Ok(())
}
