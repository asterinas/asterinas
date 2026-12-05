// SPDX-License-Identifier: MPL-2.0

//! Securityfs directories and callback-backed files.
//!
//! [`SecurityRootNode`] holds registered [`SecurityDirectory`] trees.
//! Files are SysTree attributes; child directories are branch nodes.

use aster_systree::{
    BranchNodeFields, Error as SysTreeError, Result as SysTreeResult, SysAttrSet,
    SysAttrSetBuilder, SysBranchNode, SysObj, SysPerms, SysStr, inherit_sys_branch_node,
};
use inherit_methods_macro::inherit_methods;
use spin::Once;

use crate::{
    fs::utils,
    prelude::*,
    security::securityfs::{SecurityFsDirectory, SecurityFsFile},
};

#[derive(Debug)]
pub(super) struct SecurityRootNode {
    fields: BranchNodeFields<SecurityDirectory, Self>,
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

    pub(super) fn add_child(&self, new_child: Arc<SecurityDirectory>) -> SysTreeResult<()>;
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
        for (index, file) in files.iter().enumerate() {
            if !is_valid_name(file.name()) {
                return Err(errno!(EINVAL));
            }
            if files[..index]
                .iter()
                .any(|existing| existing.name() == file.name())
            {
                return Err(errno!(EEXIST));
            }
            attrs.add(SysStr::from(file.name()), file.perms());
        }
        let attrs = attrs.build()?;

        let node = Arc::new_cyclic(|weak_self| Self {
            fields: BranchNodeFields::new(SysStr::from(name), attrs, weak_self.clone()),
            files,
        });
        for child in directories {
            node.add_node(Self::new(child)?)?;
        }
        Ok(node)
    }

    pub(super) fn validate_children(&self, children: &[Arc<dyn SysObj>]) -> Result<()> {
        for (index, child) in children.iter().enumerate() {
            let name = child.name();
            if !is_valid_name(name) {
                return Err(errno!(EINVAL));
            }
            if self.file(name).is_some()
                || self.child(name).is_some()
                || children[..index]
                    .iter()
                    .any(|existing| existing.name().as_ref() == name.as_ref())
            {
                return Err(errno!(EEXIST));
            }
        }
        Ok(())
    }

    pub(super) fn add_node(&self, child: Arc<dyn SysObj>) -> Result<()> {
        if !is_valid_name(child.name()) {
            return Err(errno!(EINVAL));
        }
        if self.file(child.name()).is_some() {
            return Err(errno!(EEXIST));
        }
        self.add_child(child)?;
        Ok(())
    }

    pub(super) fn file(&self, name: &str) -> Option<&SecurityFsFile> {
        self.files.iter().find(|file| file.name() == name)
    }

    fn read_file_at(&self, name: &str, offset: usize, writer: &mut VmWriter) -> Result<usize> {
        self.file(name)
            .ok_or_else(|| errno!(ENOENT))?
            .read_at(offset, writer)
    }

    fn write_file_at(&self, name: &str, offset: usize, reader: &mut VmReader) -> Result<usize> {
        self.file(name)
            .ok_or_else(|| errno!(ENOENT))?
            .write_at(offset, reader)
    }
}

inherit_sys_branch_node!(SecurityDirectory, fields, {
    fn perms(&self) -> SysPerms {
        SysPerms::DEFAULT_RO_PERMS
    }

    fn read_attr_at(
        &self,
        name: &str,
        offset: usize,
        writer: &mut VmWriter,
    ) -> SysTreeResult<usize> {
        self.read_file_at(name, offset, writer)
            .map_err(map_callback_error)
    }

    fn write_attr_at(
        &self,
        name: &str,
        offset: usize,
        reader: &mut VmReader,
    ) -> SysTreeResult<usize> {
        self.write_file_at(name, offset, reader)
            .map_err(map_callback_error)
    }
});

fn is_valid_name(name: &str) -> bool {
    name.len() <= utils::NAME_MAX && aster_systree::is_valid_name(name)
}

// Fallback error mapping when callback-backed files are accessed through
// generic SysTree attribute APIs; normal VFS opens use `SecurityFsAttrFile::Callback`
// to preserve the security module's exact `Errno`.
fn map_callback_error(error: Error) -> SysTreeError {
    match error.error() {
        Errno::ENOENT => SysTreeError::NotFound,
        Errno::EFAULT => SysTreeError::PageFault,
        Errno::EACCES | Errno::EPERM => SysTreeError::PermissionDenied,
        _ => SysTreeError::AttributeError,
    }
}
