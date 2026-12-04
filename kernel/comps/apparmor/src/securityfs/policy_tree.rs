// SPDX-License-Identifier: MPL-2.0

//! The dynamic `policy/profiles` tree and per-open raw policy data in securityfs.
//!
//! [`PolicyDir`] holds the dynamic [`ProfilesDir`] branch, whose cached
//! [`ProfileNode`] leaves retain only [`SysNodeId`]s so removed profiles can be
//! reclaimed immediately instead of being pinned by dentry caches.
//! Opening `raw_data` mints an independent [`RawDataNode`] that pins `Arc<Profile>`
//! until the file description is closed, allowing in-flight readers to finish
//! even after profile removal while still checking `CAP_MAC_ADMIN` on each read.

use alloc::sync::{Arc, Weak};
use core::any::Any;

use aster_systree::{
    AttrLessBranchNodeFields, Error, NormalNodeFields, ObjFields, Result, SysAttrSet,
    SysAttrSetBuilder, SysBranchNode, SysNode, SysNodeId, SysNodeType, SysObj, SysPerms, SysStr,
    inherit_sys_branch_node, inherit_sys_leaf_node,
};
use ostd::mm::{FallibleVmWrite, VmReader, VmWriter};

use crate::policy::{self, Profile};

#[derive(Debug)]
pub(super) struct PolicyDir {
    fields: AttrLessBranchNodeFields<ProfilesDir, Self>,
}

impl PolicyDir {
    pub(super) fn new() -> Arc<Self> {
        let policy = Arc::new_cyclic(|weak_self| Self {
            fields: AttrLessBranchNodeFields::new("policy".into(), weak_self.clone()),
        });
        policy.fields.add_child(ProfilesDir::new()).unwrap();
        policy
    }
}

inherit_sys_branch_node!(PolicyDir, fields, {
    fn perms(&self) -> SysPerms {
        SysPerms::DEFAULT_RO_PERMS
    }
});

#[derive(Debug)]
struct ProfilesDir {
    fields: ObjFields<Self>,
    profile_attrs: Arc<SysAttrSet>,
}

impl ProfilesDir {
    fn new() -> Arc<Self> {
        let mut builder = SysAttrSetBuilder::new();
        builder.add("raw_data".into(), SysPerms::DEFAULT_RO_ATTR_PERMS);
        let profile_attrs = Arc::new(builder.build().unwrap());

        Arc::new_cyclic(|weak_self| Self {
            fields: ObjFields::new("profiles".into(), weak_self.clone()),
            profile_attrs,
        })
    }

    fn profile_node(&self, profile: &Arc<Profile>) -> Arc<dyn SysObj> {
        let node = Arc::new_cyclic(|weak_self| ProfileNode {
            fields: ObjFields::new(profile.directory_name().clone(), weak_self.clone()),
            attrs: self.profile_attrs.clone(),
            profile_id: *profile.id(),
        });
        node.init_parent(self.fields.weak_self().clone());
        node
    }
}

impl SysObj for ProfilesDir {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn cast_to_node(&self) -> Option<Arc<dyn SysNode>> {
        self.fields.weak_self().upgrade().map(|node| node as _)
    }

    fn cast_to_branch(&self) -> Option<Arc<dyn SysBranchNode>> {
        self.fields.weak_self().upgrade().map(|node| node as _)
    }

    fn id(&self) -> &SysNodeId {
        self.fields.id()
    }

    fn type_(&self) -> SysNodeType {
        SysNodeType::Branch
    }

    fn name(&self) -> &SysStr {
        self.fields.name()
    }

    fn init_parent(&self, parent: Weak<dyn SysBranchNode>) {
        self.fields.init_parent(parent);
    }

    fn parent(&self) -> Option<Arc<dyn SysBranchNode>> {
        self.fields.parent()
    }
}

impl SysNode for ProfilesDir {
    fn check_access(&self) -> Result<()> {
        super::check_policy_admin().map_err(|_| Error::PermissionDenied)
    }

    fn node_attrs(&self) -> Arc<SysAttrSet> {
        SysAttrSet::empty().clone()
    }

    fn is_attr_absent(&self, _name: &str) -> bool {
        false
    }

    fn read_attr(&self, name: &str, writer: &mut VmWriter) -> Result<usize> {
        self.read_attr_at(name, 0, writer)
    }

    fn read_attr_at(&self, _name: &str, _offset: usize, _writer: &mut VmWriter) -> Result<usize> {
        Err(Error::NotFound)
    }

    fn write_attr(&self, _name: &str, _reader: &mut VmReader) -> Result<usize> {
        Err(Error::PermissionDenied)
    }

    fn write_attr_at(&self, name: &str, _offset: usize, reader: &mut VmReader) -> Result<usize> {
        self.write_attr(name, reader)
    }

    fn perms(&self) -> SysPerms {
        SysPerms::DEFAULT_RO_PERMS
    }
}

impl SysBranchNode for ProfilesDir {
    fn child(&self, name: &str) -> Option<Arc<dyn SysObj>> {
        let snapshot = policy::POLICY_STORE.snapshot()?;
        let profile = snapshot
            .profiles()
            .iter()
            .find(|profile| profile.directory_name() == name)?;
        Some(self.profile_node(profile))
    }

    fn visit_child_with(&self, name: &str, visit_fn: &mut dyn FnMut(Option<&Arc<dyn SysObj>>)) {
        visit_fn(self.child(name).as_ref());
    }

    fn visit_children_with(
        &self,
        min_id: u64,
        visit_fn: &mut dyn FnMut(&Arc<dyn SysObj>) -> Option<()>,
    ) {
        let Some(snapshot) = policy::POLICY_STORE.snapshot() else {
            return;
        };
        // `SysTreeInodeTy::readdir_at` sorts collected children by inode number.
        for profile in snapshot.profiles() {
            if profile.id().as_u64() >= min_id && visit_fn(&self.profile_node(profile)).is_none() {
                break;
            }
        }
    }
}

/// A single `<name>.<id>/` profile leaf retaining only its [`SysNodeId`].
#[derive(Debug)]
struct ProfileNode {
    fields: ObjFields<Self>,
    attrs: Arc<SysAttrSet>,
    profile_id: SysNodeId,
}

impl ProfileNode {
    fn published_profile(&self) -> Option<Arc<Profile>> {
        policy::POLICY_STORE
            .snapshot()?
            .profiles()
            .iter()
            .find(|profile| *profile.id() == self.profile_id)
            .cloned()
    }

    fn open_raw_data(&self) -> Result<Arc<dyn SysNode>> {
        super::check_policy_admin().map_err(|_| Error::PermissionDenied)?;
        let profile = self.published_profile().ok_or(Error::NotFound)?;
        Ok(RawDataNode::new(profile))
    }
}

impl SysObj for ProfileNode {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn cast_to_node(&self) -> Option<Arc<dyn SysNode>> {
        self.fields.weak_self().upgrade().map(|node| node as _)
    }

    fn id(&self) -> &SysNodeId {
        &self.profile_id
    }

    fn type_(&self) -> SysNodeType {
        SysNodeType::Leaf
    }

    fn name(&self) -> &SysStr {
        self.fields.name()
    }

    fn init_parent(&self, parent: Weak<dyn SysBranchNode>) {
        self.fields.init_parent(parent);
    }

    fn parent(&self) -> Option<Arc<dyn SysBranchNode>> {
        self.fields.parent()
    }
}

impl SysNode for ProfileNode {
    fn check_access(&self) -> Result<()> {
        super::check_policy_admin().map_err(|_| Error::PermissionDenied)
    }

    fn open_attr(&self, name: &str) -> Option<Result<Arc<dyn SysNode>>> {
        if name != "raw_data" {
            return None;
        }
        Some(self.open_raw_data())
    }

    fn node_attrs(&self) -> Arc<SysAttrSet> {
        self.attrs.clone()
    }

    fn is_attr_absent(&self, _name: &str) -> bool {
        // Signal to securityfs dentry revalidation that `raw_data` vanished
        // once the profile is no longer present in the current policy snapshot.
        self.published_profile().is_none()
    }

    fn read_attr(&self, name: &str, writer: &mut VmWriter) -> Result<usize> {
        self.read_attr_at(name, 0, writer)
    }

    fn read_attr_at(&self, _name: &str, _offset: usize, _writer: &mut VmWriter) -> Result<usize> {
        Err(Error::NotFound)
    }

    fn write_attr(&self, _name: &str, _reader: &mut VmReader) -> Result<usize> {
        Err(Error::PermissionDenied)
    }

    fn write_attr_at(&self, name: &str, _offset: usize, reader: &mut VmReader) -> Result<usize> {
        self.write_attr(name, reader)
    }

    fn perms(&self) -> SysPerms {
        SysPerms::DEFAULT_RO_PERMS
    }
}

/// A per-open [`SysNode`] that pins an `Arc<Profile>` for reading `raw_data`.
///
/// Separating this node from cached [`ProfileNode`]s lets an open file descriptor
/// continue reading and `SEEK_END`-seeking a removed profile until closed,
/// without keeping the profile alive in the directory cache.
#[derive(Debug)]
struct RawDataNode {
    fields: NormalNodeFields<Self>,
    profile: Arc<Profile>,
}

impl RawDataNode {
    fn new(profile: Arc<Profile>) -> Arc<Self> {
        Arc::new_cyclic(|weak_self| Self {
            fields: NormalNodeFields::new(
                profile.directory_name().clone(),
                SysAttrSet::new_empty(),
                weak_self.clone(),
            ),
            profile,
        })
    }
}

inherit_sys_leaf_node!(RawDataNode, fields, {
    fn perms(&self) -> SysPerms {
        SysPerms::DEFAULT_RO_PERMS
    }

    fn attr_size(&self, name: &str) -> Option<usize> {
        (name == "raw_data").then(|| self.profile.raw_data().len())
    }

    fn read_attr_at(&self, name: &str, offset: usize, writer: &mut VmWriter) -> Result<usize> {
        if name != "raw_data" {
            return Err(Error::NotFound);
        }
        // Re-verify privileges on every read so a task that drops `CAP_MAC_ADMIN`
        // after opening `raw_data` cannot continue reading policy bytes.
        super::check_policy_admin().map_err(|_| Error::PermissionDenied)?;
        let bytes = self.profile.raw_data().get(offset..).unwrap_or(&[]);
        writer
            .write_fallible(&mut VmReader::from(bytes))
            .map_err(|_| Error::PageFault)
    }

    fn write_attr(&self, _name: &str, _reader: &mut VmReader) -> Result<usize> {
        Err(Error::PermissionDenied)
    }
});

#[cfg(ktest)]
mod test {
    use ostd::prelude::ktest;

    use super::*;
    use crate::policy::ProfileMode;

    #[ktest]
    fn cached_profile_node_does_not_retain_removed_policy() {
        aster_systree::init_for_ktest();
        let profile = Arc::new(
            Profile::new_for_ktest("test".into(), ProfileMode::Enforce, alloc::vec![1, 2, 3])
                .unwrap(),
        );
        let profile_ref = Arc::downgrade(&profile);
        let profiles = ProfilesDir::new();
        let cached_node = profiles.profile_node(&profile);
        drop(profile);
        assert!(profile_ref.upgrade().is_none());
        drop(cached_node);
    }

    #[ktest]
    fn open_policy_data_is_released_after_last_handle() {
        aster_systree::init_for_ktest();
        let profile = Arc::new(
            Profile::new_for_ktest("test".into(), ProfileMode::Enforce, alloc::vec![1, 2, 3])
                .unwrap(),
        );
        let profile_ref = Arc::downgrade(&profile);
        let open_data = RawDataNode::new(profile.clone());
        assert!(open_data.cast_to_branch().is_none());
        assert_eq!(open_data.attr_size("raw_data"), Some(3));
        drop(profile);
        assert!(profile_ref.upgrade().is_some());
        assert_eq!(open_data.attr_size("raw_data"), Some(3));
        drop(open_data);
        assert!(profile_ref.upgrade().is_none());
    }
}
