// SPDX-License-Identifier: MPL-2.0

//! The root SysTree node of securityfs.

use aster_systree::{
    BranchNodeFields, SysAttrSet, SysBranchNode, SysObj, SysPerms, SysStr, inherit_sys_branch_node,
};
use spin::Once;

use crate::prelude::*;

/// The root SysTree node of securityfs.
#[derive(Debug)]
pub(super) struct SecurityRootNode {
    fields: BranchNodeFields<dyn SysObj, Self>,
}

impl SecurityRootNode {
    pub(super) fn singleton() -> &'static Arc<Self> {
        static SINGLETON: Once<Arc<SecurityRootNode>> = Once::new();

        SINGLETON.call_once(Self::new)
    }

    fn new() -> Arc<Self> {
        Arc::new_cyclic(|weak_self| Self {
            fields: BranchNodeFields::new(
                SysStr::from("security"),
                SysAttrSet::new_empty(),
                weak_self.clone(),
            ),
        })
    }
}

inherit_sys_branch_node!(SecurityRootNode, fields, {
    fn is_root(&self) -> bool {
        true
    }

    fn init_parent(&self, _parent: Weak<dyn SysBranchNode>) {}

    fn perms(&self) -> SysPerms {
        SysPerms::DEFAULT_RO_PERMS
    }
});
