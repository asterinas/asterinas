// SPDX-License-Identifier: MPL-2.0

//! The securityfs filesystem.

mod fs;
mod inode;
mod node;

use aster_systree::EmptyNode;
use fs::SecurityFsType;
use node::SecurityRootNode;

use crate::fs::vfs::registry;

pub(super) fn init() {
    SecurityRootNode::singleton();
    super::sysfs::register_kernel_sysnode(EmptyNode::new("security".into())).unwrap();
    registry::register(&SecurityFsType).unwrap();
}
