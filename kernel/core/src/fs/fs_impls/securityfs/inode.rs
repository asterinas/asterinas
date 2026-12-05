// SPDX-License-Identifier: MPL-2.0

//! VFS inode adapter for securityfs SysTree nodes.
//!
//! Callback-backed files preserve the security module's error codes.
//! Other nodes use the SysTree attribute operations and error mapping.

use aster_systree::{SysNode, SysStr};

use super::{fs::SecurityFs, node::SecurityDirectory};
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
    process::{
        Gid, Uid,
        signal::{PollHandle, Pollable},
    },
    security::securityfs::SecurityFsFile,
    vm::vmar::FileMmapRequest,
};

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
        mut metadata: Metadata,
        mode: InodeMode,
        parent: Weak<Self>,
    ) -> Arc<Self> {
        // Ownership must not depend on which process first looks up a control file.
        metadata.uid = Uid::new_root();
        metadata.gid = Gid::new_root();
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
        self.check_access()?;
        *self.mode.write() = mode;
        Ok(())
    }

    fn parent(&self) -> &Weak<Self> {
        &self.parent
    }

    fn this(&self) -> Arc<Self> {
        self.this
            .upgrade()
            .expect("invalid weak reference to `self`")
    }

    fn extension(&self) -> &Extension {
        &self.extension
    }
}

impl Inode for SecurityFsInode {
    fn check_access(&self) -> Result<()> {
        match self.node_kind() {
            SysTreeNodeKind::Branch(node) => Ok(node.check_access()?),
            SysTreeNodeKind::Leaf(node) | SysTreeNodeKind::Attr(_, node) => {
                Ok(node.check_access()?)
            }
            SysTreeNodeKind::Symlink(_) => Ok(()),
        }
    }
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
            // Revalidate branch and leaf entries on lookup so dynamically added or
            // removed securityfs nodes stay consistent with cached dentries.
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

/// A per-open handle backing an attribute file in securityfs.
///
/// Static callback files are resolved once at open time so their exact module
/// error codes and transactional write-offset semantics bypass SysTree error folding.
/// Dynamic attribute nodes delegate to [`SysNode::open_attr`] so modules can pin
/// per-open snapshots independently of cached directory entries.
pub(super) enum SecurityFsAttrFile {
    Callback(SecurityFsFile),
    Dynamic {
        name: SysStr,
        node: Arc<dyn SysNode>,
    },
}

impl SecurityFsAttrFile {
    pub(super) fn open(name: &SysStr, node: &Arc<dyn SysNode>) -> Result<Self> {
        let callback = node
            .as_any()
            .downcast_ref::<SecurityDirectory>()
            .and_then(|directory| directory.file(name))
            .copied();
        if let Some(file) = callback {
            return Ok(Self::Callback(file));
        }

        let opened_node = node.open_attr(name).unwrap_or_else(|| Ok(node.clone()))?;
        Ok(Self::Dynamic {
            name: name.clone(),
            node: opened_node,
        })
    }
}

impl FileOps for SecurityFsAttrFile {
    fn read_at(
        &self,
        offset: usize,
        writer: &mut VmWriter,
        _status_flags: StatusFlags,
    ) -> Result<usize> {
        match self {
            Self::Callback(file) => file.read_at(offset, writer),
            Self::Dynamic { name, node } => Ok(node.read_attr_at(name, offset, writer)?),
        }
    }

    fn write_at(
        &self,
        offset: usize,
        reader: &mut VmReader,
        _status_flags: StatusFlags,
    ) -> Result<usize> {
        match self {
            Self::Callback(file) => file.write_at(offset, reader),
            Self::Dynamic { name, node } => Ok(node.write_attr_at(name, offset, reader)?),
        }
    }

    fn should_advance_write_offset(&self) -> bool {
        match self {
            Self::Callback(file) => !file.is_control(),
            Self::Dynamic { .. } => true,
        }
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
        true
    }

    fn seek_end(&self) -> Result<Option<usize>> {
        match self {
            Self::Callback(_) => Ok(Some(0)),
            Self::Dynamic { name, node } => Ok(node.attr_size(name)),
        }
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
