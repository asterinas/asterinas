// SPDX-License-Identifier: MPL-2.0

//! The `policy/profiles` tree and raw policy data in securityfs.
//!
//! Cached profile nodes retain only policy IDs.
//! An open `raw_data` file pins its profile until it is closed, including after removal.
//! Each read checks the caller's policy-management capability.

use alloc::sync::{Arc, Weak};
use core::any::Any;

use aster_systree::{
    Error, ObjFields, Result, SysAttrSet, SysAttrSetBuilder, SysBranchNode, SysNode, SysNodeId,
    SysNodeType, SysObj, SysPerms, SysStr,
};
use ostd::mm::{FallibleVmWrite, VmReader, VmWriter};

use crate::policy::{self, Profile};

#[derive(Debug)]
enum Content {
    Policy(Arc<PolicyNode>),
    Profiles,
    Profile(SysNodeId),
}

#[derive(Debug)]
pub(super) struct PolicyNode {
    fields: ObjFields<Self>,
    attrs: Arc<SysAttrSet>,
    content: Content,
}

impl PolicyNode {
    pub(super) fn new() -> Arc<Self> {
        let profiles = Self::new_node("profiles".into(), Content::Profiles);
        let policy = Self::new_node("policy".into(), Content::Policy(profiles.clone()));
        profiles.init_parent(Arc::downgrade(&policy) as Weak<dyn SysBranchNode>);
        policy
    }

    fn new_node(name: SysStr, content: Content) -> Arc<Self> {
        let mut attrs = SysAttrSetBuilder::new();
        if matches!(content, Content::Profile(..)) {
            attrs.add("raw_data".into(), SysPerms::DEFAULT_RO_ATTR_PERMS);
        }
        Arc::new_cyclic(|weak_self| Self {
            fields: ObjFields::new(name, weak_self.clone()),
            attrs: Arc::new(attrs.build().unwrap()),
            content,
        })
    }

    fn profile_node(&self, profile: &Arc<Profile>) -> Arc<dyn SysObj> {
        let node = Self::new_node(
            profile.directory_name().clone(),
            Content::Profile(*profile.id()),
        );
        node.init_parent(self.fields.weak_self().clone());
        node
    }

    fn published_profile(&self) -> Option<Arc<Profile>> {
        let Content::Profile(id) = &self.content else {
            return None;
        };
        policy::POLICY_STORE
            .snapshot()?
            .profiles()
            .iter()
            .find(|profile| profile.id() == id)
            .cloned()
    }

    fn open_raw_data(&self) -> Result<Arc<dyn SysNode>> {
        super::check_policy_admin().map_err(|_| Error::PermissionDenied)?;
        let profile = self.published_profile().ok_or(Error::NotFound)?;
        Ok(RawDataNode::new(profile, self.attrs.clone()))
    }
}

impl SysObj for PolicyNode {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn cast_to_node(&self) -> Option<Arc<dyn SysNode>> {
        self.fields.weak_self().upgrade().map(|node| node as _)
    }

    fn cast_to_branch(&self) -> Option<Arc<dyn SysBranchNode>> {
        if matches!(self.content, Content::Profile(..)) {
            None
        } else {
            self.fields.weak_self().upgrade().map(|node| node as _)
        }
    }

    fn id(&self) -> &SysNodeId {
        match &self.content {
            Content::Profile(id) => id,
            _ => self.fields.id(),
        }
    }

    fn type_(&self) -> SysNodeType {
        match self.content {
            Content::Profile(..) => SysNodeType::Leaf,
            _ => SysNodeType::Branch,
        }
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

impl SysNode for PolicyNode {
    fn check_access(&self) -> Result<()> {
        if matches!(self.content, Content::Profiles | Content::Profile(..)) {
            super::check_policy_admin().map_err(|_| Error::PermissionDenied)?;
        }
        Ok(())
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
        matches!(self.content, Content::Profile(..)) && self.published_profile().is_none()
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

impl SysBranchNode for PolicyNode {
    fn child(&self, name: &str) -> Option<Arc<dyn SysObj>> {
        match &self.content {
            Content::Policy(profiles) if name == "profiles" => Some(profiles.clone()),
            Content::Profiles => {
                let snapshot = policy::POLICY_STORE.snapshot()?;
                let profile = snapshot
                    .profiles()
                    .iter()
                    .find(|profile| profile.directory_name() == name)?;
                Some(self.profile_node(profile))
            }
            _ => None,
        }
    }

    fn visit_child_with(&self, name: &str, visit_fn: &mut dyn FnMut(Option<&Arc<dyn SysObj>>)) {
        visit_fn(self.child(name).as_ref());
    }

    fn visit_children_with(
        &self,
        min_id: u64,
        visit_fn: &mut dyn FnMut(&Arc<dyn SysObj>) -> Option<()>,
    ) {
        match &self.content {
            Content::Policy(profiles) if profiles.id().as_u64() >= min_id => {
                visit_fn(&(profiles.clone() as Arc<dyn SysObj>));
            }
            Content::Profiles => {
                let Some(snapshot) = policy::POLICY_STORE.snapshot() else {
                    return;
                };
                // Readdir offsets use node IDs, so visit profiles in ID order.
                let mut profiles = snapshot.profiles().to_vec();
                profiles.sort_unstable_by_key(|profile| *profile.id());
                for profile in &profiles {
                    if profile.id().as_u64() >= min_id
                        && visit_fn(&self.profile_node(profile)).is_none()
                    {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
}

#[derive(Debug)]
struct RawDataNode {
    fields: ObjFields<Self>,
    attrs: Arc<SysAttrSet>,
    profile: Arc<Profile>,
}

impl RawDataNode {
    fn new(profile: Arc<Profile>, attrs: Arc<SysAttrSet>) -> Arc<Self> {
        Arc::new_cyclic(|weak_self| Self {
            fields: ObjFields::new(profile.directory_name().clone(), weak_self.clone()),
            attrs,
            profile,
        })
    }
}

impl SysObj for RawDataNode {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn cast_to_node(&self) -> Option<Arc<dyn SysNode>> {
        self.fields.weak_self().upgrade().map(|node| node as _)
    }

    fn id(&self) -> &SysNodeId {
        self.profile.id()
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

impl SysNode for RawDataNode {
    fn node_attrs(&self) -> Arc<SysAttrSet> {
        self.attrs.clone()
    }

    fn is_attr_absent(&self, _name: &str) -> bool {
        false
    }

    fn attr_size(&self, name: &str) -> Option<usize> {
        (name == "raw_data").then(|| self.profile.raw_data().len())
    }

    fn read_attr(&self, name: &str, writer: &mut VmWriter) -> Result<usize> {
        self.read_attr_at(name, 0, writer)
    }

    fn read_attr_at(&self, name: &str, offset: usize, writer: &mut VmWriter) -> Result<usize> {
        if name != "raw_data" {
            return Err(Error::NotFound);
        }
        super::check_policy_admin().map_err(|_| Error::PermissionDenied)?;
        let bytes = self.profile.raw_data().get(offset..).unwrap_or(&[]);
        writer
            .write_fallible(&mut VmReader::from(bytes))
            .map_err(|_| Error::PageFault)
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

#[cfg(ktest)]
mod test {
    use ostd::prelude::ktest;

    use super::*;
    use crate::policy::ProfileMode;

    #[ktest]
    fn cached_profile_node_does_not_retain_removed_policy() {
        aster_systree::init_for_ktest();
        let profile = Arc::new(
            Profile::new("test".into(), ProfileMode::Enforce, alloc::vec![1, 2, 3]).unwrap(),
        );
        let profile_ref = Arc::downgrade(&profile);
        let profiles = PolicyNode::new_node("profiles".into(), Content::Profiles);
        let cached_node = profiles.profile_node(&profile);
        drop(profile);
        assert!(profile_ref.upgrade().is_none());
        drop(cached_node);
    }

    #[ktest]
    fn open_policy_data_is_released_after_last_handle() {
        aster_systree::init_for_ktest();
        let profile = Arc::new(
            Profile::new("test".into(), ProfileMode::Enforce, alloc::vec![1, 2, 3]).unwrap(),
        );
        let profile_ref = Arc::downgrade(&profile);
        let profiles = PolicyNode::new_node("profiles".into(), Content::Profiles);
        let cached_node = profiles.profile_node(&profile);
        let node = cached_node.as_any().downcast_ref::<PolicyNode>().unwrap();
        let open_data = RawDataNode::new(profile.clone(), node.attrs.clone());
        assert!(open_data.cast_to_branch().is_none());
        assert_eq!(open_data.attr_size("raw_data"), Some(3));
        drop(profile);
        assert!(profile_ref.upgrade().is_some());
        assert_eq!(open_data.attr_size("raw_data"), Some(3));
        drop(open_data);
        assert!(profile_ref.upgrade().is_none());
    }
}
