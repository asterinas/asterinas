// SPDX-License-Identifier: MPL-2.0

//! VFS inode adapter for securityfs SysTree nodes.

use aster_systree::{SysNode, SysStr};

use super::{SecurityFsFile, fs::SecurityFs, node::SecurityDirectory};
use crate::{
    events::IoEvents,
    fs::{
        file::{
            AccessMode, InodeMode, InodeType, MappableObject, PerOpenFileOps, SettableStatusFlags,
            StatusFlags, SyncMode,
        },
        utils::systree_inode::{SysTreeInodeTy, SysTreeNodeKind},
        vfs::{
            file_system::FileSystem,
            inode::{Extension, FileOps, Inode, Metadata, RevalidationPolicy},
            path::Dentry,
        },
    },
    prelude::*,
    process::signal::{PollHandle, Pollable},
    vm::vmar::FileMmapRequest,
};

/// An inode abstraction used in the securityfs filesystem.
pub(super) struct SecurityFsInode {
    node_kind: SysTreeNodeKind,
    metadata: Metadata,
    extension: Extension,
    mode: RwLock<InodeMode>,
    parent: Weak<SecurityFsInode>,
    this: Weak<SecurityFsInode>,
}

impl SysTreeInodeTy for SecurityFsInode {
    fn new_arc(
        node_kind: SysTreeNodeKind,
        metadata: Metadata,
        mode: InodeMode,
        parent: Weak<Self>,
    ) -> Arc<Self>
    where
        Self: Sized,
    {
        Arc::new_cyclic(|this| Self {
            node_kind,
            metadata,
            extension: Extension::new(),
            mode: RwLock::new(mode),
            parent,
            this: this.clone(),
        })
    }

    fn node_kind(&self) -> &SysTreeNodeKind {
        &self.node_kind
    }

    fn metadata(&self) -> &Metadata {
        &self.metadata
    }

    fn mode(&self) -> Result<InodeMode> {
        Ok(*self.mode.read())
    }

    fn set_mode(&self, mode: InodeMode) -> Result<()> {
        *self.mode.write() = mode;
        Ok(())
    }

    fn parent(&self) -> &Weak<Self> {
        &self.parent
    }

    fn this(&self) -> Arc<Self> {
        self.this.upgrade().unwrap()
    }

    fn extension(&self) -> &Extension {
        &self.extension
    }
}

impl Inode for SecurityFsInode {
    fn open(
        &self,
        _self_dentry: &Dentry,
        _access_mode: AccessMode,
        _status_flags: StatusFlags,
    ) -> Option<Result<Box<dyn PerOpenFileOps>>> {
        let SysTreeNodeKind::Attr(attr, node) = self.node_kind() else {
            return None;
        };

        Some(
            SecurityFsAttrFile::open(attr.name(), node)
                .map(|file| Box::new(file) as Box<dyn PerOpenFileOps>),
        )
    }

    fn fs(&self) -> Arc<dyn FileSystem> {
        SecurityFs::singleton().clone()
    }

    fn create(
        &self,
        _self_dentry: &Dentry,
        _name: &str,
        _type_: InodeType,
        _mode: InodeMode,
    ) -> Result<Arc<dyn Inode>> {
        Err(errno!(
            EPERM,
            "file creation under securityfs is not allowed",
        ))
    }

    fn revalidation_policy(&self) -> RevalidationPolicy {
        match self.node_kind() {
            SysTreeNodeKind::Branch(_) | SysTreeNodeKind::Leaf(_) => {
                RevalidationPolicy::REVALIDATE_EXISTS | RevalidationPolicy::REVALIDATE_ABSENT
            }
            SysTreeNodeKind::Attr(..) | SysTreeNodeKind::Symlink(_) => RevalidationPolicy::empty(),
        }
    }

    fn revalidate_exists(&self, name: &str, child: &dyn Inode) -> bool {
        let child = child.downcast_ref::<Self>().unwrap();

        let child_node_id = match child.node_kind() {
            SysTreeNodeKind::Attr(attr, node) => {
                return node.node_attrs().get(attr.name()).is_some_and(|current| {
                    current.id() == attr.id() && current.perms() == attr.perms()
                }) && !node.is_attr_absent(name);
            }
            SysTreeNodeKind::Branch(node) => *node.id(),
            SysTreeNodeKind::Leaf(node) => *node.id(),
            SysTreeNodeKind::Symlink(node) => *node.id(),
        };

        match self.node_kind() {
            SysTreeNodeKind::Branch(branch) => branch
                .child(name)
                .is_some_and(|current| *current.id() == child_node_id),
            _ => false,
        }
    }

    fn revalidate_absent(&self, _name: &str) -> bool {
        false
    }
}

/// A per-open handle backing a static file declared in a [`super::SecurityFsDirectory`].
struct SecurityFsAttrFile(SecurityFsFile);

impl SecurityFsAttrFile {
    fn open(name: &SysStr, node: &Arc<dyn SysNode>) -> Result<Self> {
        let Some(directory) = node.as_any().downcast_ref::<SecurityDirectory>() else {
            return Err(errno!(ENOENT));
        };

        let Some(file) = directory.file(name) else {
            return Err(errno!(ENOENT));
        };

        Ok(Self(*file))
    }
}

impl FileOps for SecurityFsAttrFile {
    fn read_at(
        &self,
        offset: usize,
        writer: &mut VmWriter,
        _status_flags: StatusFlags,
    ) -> Result<usize> {
        self.0.read_at(offset, writer)
    }

    fn write_at(
        &self,
        offset: usize,
        reader: &mut VmReader,
        _status_flags: StatusFlags,
    ) -> Result<usize> {
        self.0.write_at(offset, reader)
    }
}

impl Pollable for SecurityFsAttrFile {
    fn poll(&self, mask: IoEvents, _poller: Option<&mut PollHandle>) -> IoEvents {
        mask & (IoEvents::IN | IoEvents::OUT)
    }
}

impl PerOpenFileOps for SecurityFsAttrFile {
    fn check_seekable(&self) -> Result<()> {
        Ok(())
    }

    fn is_offset_aware(&self) -> bool {
        !self.0.is_control()
    }

    fn seek_end(&self) -> Result<Option<usize>> {
        Ok(Some(0))
    }

    fn mappable(&self, _request: FileMmapRequest) -> Result<MappableObject<'_>> {
        Err(errno!(ENODEV, "the file is not mappable"))
    }

    fn settable_status_flags(&self) -> SettableStatusFlags {
        SettableStatusFlags::minimal().with_o_direct()
    }

    fn sync(&self, _mode: SyncMode) -> Result<()> {
        Ok(())
    }
}
