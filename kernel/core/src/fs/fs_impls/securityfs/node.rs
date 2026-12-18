// SPDX-License-Identifier: MPL-2.0

//! Securityfs SysTree nodes.

use aster_systree::{
    BranchNodeFields, Result as SysTreeResult, SysAttrSet, SysAttrSetBuilder, SysBranchNode,
    SysObj, SysPerms, SysStr, inherit_sys_branch_node,
};
use inherit_methods_macro::inherit_methods;
use spin::Once;

use super::{SecurityFsDirectory, SecurityFsFile};
use crate::{fs::utils, prelude::*};

/// The root SysTree node of securityfs.
#[derive(Debug)]
pub(super) struct SecurityRootNode {
    fields: BranchNodeFields<dyn SysObj, Self>,
}

#[inherit_methods(from = "self.fields")]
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

    pub(super) fn add_child(&self, new_child: Arc<dyn SysObj>) -> SysTreeResult<()>;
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

/// A securityfs directory holding static callback files and subdirectories.
#[derive(Debug)]
pub(super) struct SecurityDirectory {
    fields: BranchNodeFields<dyn SysObj, Self>,
    files: &'static [SecurityFsFile],
}

#[inherit_methods(from = "self.fields")]
impl SecurityDirectory {
    fn add_child(&self, new_child: Arc<dyn SysObj>) -> SysTreeResult<()>;
}

impl SecurityDirectory {
    pub(super) fn new(directory: &SecurityFsDirectory) -> Result<Arc<Self>> {
        let name = directory.name();
        let files = directory.files();
        let directories = directory.directories();
        if !is_valid_name(name) || (files.is_empty() && directories.is_empty()) {
            return Err(errno!(EINVAL));
        }

        let mut attrs = SysAttrSetBuilder::new();
        for file in files {
            if !is_valid_name(file.name()) {
                return Err(errno!(EINVAL));
            }
            attrs.add(SysStr::from(file.name()), file.perms());
        }
        let attrs = attrs.build()?;
        // SysAttrSetBuilder keeps the first attribute with each name.
        if attrs.len() != files.len() {
            return Err(errno!(EEXIST));
        }

        let node = Arc::new_cyclic(|weak_self| Self {
            fields: BranchNodeFields::new(SysStr::from(name), attrs, weak_self.clone()),
            files,
        });
        for child in directories {
            let child_node = Self::new(child)?;
            if node.file(child_node.name()).is_some() {
                return Err(errno!(EEXIST));
            }
            node.add_child(child_node)?;
        }
        Ok(node)
    }

    pub(super) fn file(&self, name: &str) -> Option<&SecurityFsFile> {
        self.files.iter().find(|file| file.name() == name)
    }
}

inherit_sys_branch_node!(SecurityDirectory, fields, {
    fn perms(&self) -> SysPerms {
        SysPerms::DEFAULT_RO_PERMS
    }
});

fn is_valid_name(name: &str) -> bool {
    name.len() <= utils::NAME_MAX && aster_systree::is_valid_name(name)
}

#[cfg(ktest)]
mod test {
    use ostd::prelude::ktest;

    use super::*;

    #[ktest]
    fn duplicate_file_names_are_rejected() {
        const FILE: SecurityFsFile = SecurityFsFile::read_only("status", |_, _| Ok(0));
        let directory = SecurityFsDirectory::new("module", &[FILE, FILE], &[]);

        assert_eq!(
            SecurityDirectory::new(&directory).unwrap_err().error(),
            Errno::EEXIST
        );
    }
}
