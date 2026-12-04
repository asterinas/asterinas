// SPDX-License-Identifier: MPL-2.0

//! Utility definitions and helper structs for implementing `SysTree` nodes.

use alloc::{
    collections::BTreeMap,
    string::String,
    sync::{Arc, Weak},
    vec::Vec,
};

use inherit_methods_macro::inherit_methods;
use ostd::{
    mm::{VmReader, VmWriter},
    sync::RwMutex,
};
use spin::Once;

use super::{
    Error, Result, SysStr,
    attr::SysAttrSet,
    node::{SysNodeId, SysObj},
};
use crate::{SysBranchNode, SysNode, SysSymlink};

/// Returns whether `name` is valid for a non-root `SysTree` node [`SysObj`]
/// or an attribute [`SysAttr`](crate::SysAttr).
///
/// A valid name is nonempty, is neither `.` nor `..`, and contains no `/` or `NUL`.
pub fn is_valid_name(name: &str) -> bool {
    !name.is_empty() && !matches!(name, "." | "..") && !name.contains(['/', '\0'])
}

/// Computes the relative path from the directory `from_dir` to the target `to`.
///
/// Both arguments are absolute paths within one `SysTree` as returned by
/// [`SysObj::path`] (the root is `/`). The result is suitable as the target of a
/// symlink placed inside `from_dir`, e.g. the relative path from `/class/mem` to
/// `/devices/virtual/mem/null` is `../../devices/virtual/mem/null`.
///
/// The result always ends with the last component of `to`, as the symlinks in
/// Linux's sysfs do: the relative path from `/devices/a/b/c` to `/devices/a`
/// is `../../../a`, not `../..`.
pub fn relative_path(from_dir: &str, to: &str) -> String {
    let from: Vec<&str> = from_dir.split('/').filter(|s| !s.is_empty()).collect();
    let to: Vec<&str> = to.split('/').filter(|s| !s.is_empty()).collect();
    let Some((last, to_parent)) = to.split_last() else {
        return String::from("/");
    };
    let common = from
        .iter()
        .zip(to_parent.iter())
        .take_while(|(a, b)| a == b)
        .count();

    let mut result = String::new();
    for _ in common..from.len() {
        result.push_str("../");
    }
    for component in &to_parent[common..] {
        result.push_str(component);
        result.push('/');
    }
    result.push_str(last);
    result
}

/// Fields for all `SysObj` types, including `SysNode` and `SysBranchNode`.
#[derive(Debug)]
pub struct ObjFields<T: SysObj + ?Sized> {
    id: SysNodeId,
    name: SysStr,
    parent: Once<Weak<dyn SysBranchNode>>,
    weak_self: Weak<T>,
}

impl<T: SysObj + ?Sized> ObjFields<T> {
    /// Creates object fields for a non-root node.
    ///
    /// # Panics
    ///
    /// Panics if the name is empty, `.` or `..`, or contains `/` or `NUL`.
    pub fn new(name: SysStr, weak_self: Weak<T>) -> Self {
        assert!(is_valid_name(&name), "invalid SysTree node name");
        Self {
            name,
            ..Self::new_root(weak_self)
        }
    }

    pub fn obj_field(&self) -> &ObjFields<T> {
        self
    }

    pub fn id(&self) -> &SysNodeId {
        &self.id
    }

    pub fn name(&self) -> &SysStr {
        &self.name
    }

    pub fn init_parent(&self, parent: Weak<dyn SysBranchNode>) {
        self.parent.call_once(|| parent);
    }

    pub fn parent(&self) -> Option<Arc<dyn SysBranchNode>> {
        self.parent
            .get()
            .and_then(|weak_parent| weak_parent.upgrade())
    }

    pub fn weak_self(&self) -> &Weak<T> {
        &self.weak_self
    }

    /// Creates object fields with an empty name for a root node.
    fn new_root(weak_self: Weak<T>) -> Self {
        Self {
            id: SysNodeId::new(),
            name: SysStr::from(""),
            parent: Once::new(),
            weak_self,
        }
    }
}

/// Fields for normal nodes in the `SysTree`.
#[derive(Debug)]
pub struct NormalNodeFields<T: SysNode> {
    base: ObjFields<T>,
    attr_set: Arc<SysAttrSet>,
}

#[inherit_methods(from = "self.base")]
impl<T: SysNode> NormalNodeFields<T> {
    pub fn new(name: SysStr, attr_set: SysAttrSet, weak_self: Weak<T>) -> Self {
        Self {
            base: ObjFields::new(name, weak_self),
            attr_set: Arc::new(attr_set),
        }
    }

    pub fn obj_field(&self) -> &ObjFields<T>;

    pub fn id(&self) -> &SysNodeId;

    pub fn name(&self) -> &SysStr;

    pub fn init_parent(&self, parent: Weak<dyn SysBranchNode>);

    pub fn parent(&self) -> Option<Arc<dyn SysBranchNode>>;

    pub fn weak_self(&self) -> &Weak<T>;

    pub fn attr_set(&self) -> &Arc<SysAttrSet> {
        &self.attr_set
    }
}

/// Fields for attribute-less branch nodes in the `SysTree`.
///
/// An attribute-less branch node is the `SysTree` branch node without any
/// specific attributes.
#[derive(Debug)]
pub struct AttrLessBranchNodeFields<C: SysObj + ?Sized, T: SysBranchNode> {
    base: ObjFields<T>,
    pub children: RwMutex<BTreeMap<SysStr, Arc<C>>>,
}

#[inherit_methods(from = "self.base")]
impl<C: SysObj + ?Sized, T: SysBranchNode> AttrLessBranchNodeFields<C, T> {
    pub fn new(name: SysStr, weak_self: Weak<T>) -> Self {
        Self {
            base: ObjFields::new(name, weak_self),
            children: RwMutex::new(BTreeMap::new()),
        }
    }

    pub fn obj_field(&self) -> &ObjFields<T>;

    pub fn id(&self) -> &SysNodeId;

    pub fn name(&self) -> &SysStr;

    pub fn init_parent(&self, parent: Weak<dyn SysBranchNode>);

    pub fn parent(&self) -> Option<Arc<dyn SysBranchNode>>;

    pub fn weak_self(&self) -> &Weak<T>;

    pub fn contains(&self, child_name: &str) -> bool {
        let children = self.children.read();
        children.contains_key(child_name)
    }

    pub fn add_child(&self, new_child: Arc<C>) -> Result<()> {
        let mut children = self.children.write();
        let name = new_child.name();
        if children.contains_key(name) {
            return Err(Error::AlreadyExists);
        }

        new_child.init_parent(self.weak_self().clone());
        children.insert(name.clone(), new_child);

        Ok(())
    }

    pub fn remove_child(&self, child_name: &str) -> Result<Arc<C>> {
        let mut children = self.children.write();
        children.remove(child_name).ok_or(Error::NotFound)
    }

    pub fn visit_child_with(&self, name: &str, f: &mut dyn FnMut(Option<&Arc<C>>)) {
        let children_guard = self.children.read();
        f(children_guard.get(name))
    }

    pub fn visit_children_with(&self, min_id: u64, f: &mut dyn FnMut(&Arc<C>) -> Option<()>) {
        let children_guard = self.children.read();
        for child_arc in children_guard.values() {
            if child_arc.id().as_u64() < min_id {
                continue;
            }

            if f(child_arc).is_none() {
                break;
            }
        }
    }

    pub fn child(&self, name: &str) -> Option<Arc<C>> {
        let children = self.children.read();
        children.get(name).cloned()
    }

    pub fn children_ref(&self) -> &RwMutex<BTreeMap<SysStr, Arc<C>>> {
        &self.children
    }

    pub fn attr_set(&self) -> &Arc<SysAttrSet> {
        SysAttrSet::empty()
    }

    /// Creates attribute-less branch fields with an empty name for a root node.
    fn new_root(weak_self: Weak<T>) -> Self {
        Self {
            base: ObjFields::new_root(weak_self),
            children: RwMutex::new(BTreeMap::new()),
        }
    }
}

/// Fields for normal branch nodes in the `SysTree`.
#[derive(Debug)]
pub struct BranchNodeFields<C: SysObj + ?Sized, T: SysBranchNode> {
    base: AttrLessBranchNodeFields<C, T>,
    attr_set: Arc<SysAttrSet>,
}

#[inherit_methods(from = "self.base")]
impl<C: SysObj + ?Sized, T: SysBranchNode> BranchNodeFields<C, T> {
    pub fn new(name: SysStr, attr_set: SysAttrSet, weak_self: Weak<T>) -> Self {
        Self {
            base: AttrLessBranchNodeFields::new(name, weak_self),
            attr_set: Arc::new(attr_set),
        }
    }

    pub fn obj_field(&self) -> &ObjFields<T>;

    pub fn id(&self) -> &SysNodeId;

    pub fn name(&self) -> &SysStr;

    pub fn init_parent(&self, parent: Weak<dyn SysBranchNode>);

    pub fn parent(&self) -> Option<Arc<dyn SysBranchNode>>;

    pub fn weak_self(&self) -> &Weak<T>;

    pub fn contains(&self, child_name: &str) -> bool;

    pub fn add_child(&self, new_child: Arc<C>) -> Result<()>;

    pub fn remove_child(&self, child_name: &str) -> Result<Arc<C>>;

    pub fn visit_child_with(&self, name: &str, f: &mut dyn FnMut(Option<&Arc<C>>));

    pub fn visit_children_with(&self, min_id: u64, f: &mut dyn FnMut(&Arc<C>) -> Option<()>);

    pub fn child(&self, name: &str) -> Option<Arc<C>>;

    pub fn children_ref(&self) -> &RwMutex<BTreeMap<SysStr, Arc<C>>>;

    pub fn attr_set(&self) -> &Arc<SysAttrSet> {
        &self.attr_set
    }

    /// Creates branch fields with an empty name for a root node.
    pub(crate) fn new_root(attr_set: SysAttrSet, weak_self: Weak<T>) -> Self {
        Self {
            base: AttrLessBranchNodeFields::new_root(weak_self),
            attr_set: Arc::new(attr_set),
        }
    }
}

/// Fields for symlink nodes in the `SysTree`.
#[derive(Debug)]
pub struct SymlinkNodeFields<T: SysSymlink> {
    base: ObjFields<T>,
    target_path: String,
}

#[inherit_methods(from = "self.base")]
impl<T: SysSymlink> SymlinkNodeFields<T> {
    pub fn new(name: SysStr, target_path: String, weak_self: Weak<T>) -> Self {
        Self {
            base: ObjFields::new(name, weak_self),
            target_path,
        }
    }

    pub fn obj_field(&self) -> &ObjFields<T>;

    pub fn id(&self) -> &SysNodeId;

    pub fn name(&self) -> &SysStr;

    pub fn init_parent(&self, parent: Weak<dyn SysBranchNode>);

    pub fn parent(&self) -> Option<Arc<dyn SysBranchNode>>;

    pub fn weak_self(&self) -> &Weak<T>;

    pub fn target_path(&self) -> &str {
        &self.target_path
    }
}

#[doc(hidden)]
#[macro_export]
macro_rules! _inner_impl_sys_node {
    ($struct_name:ident, $field:ident, $helper_trait:ty) => {
        impl $crate::SysNode for $struct_name {
            fn check_access(&self) -> $crate::Result<()> {
                <_ as $helper_trait>::check_access(self)
            }

            fn open_attr(
                &self,
                name: &str,
            ) -> Option<$crate::Result<alloc::sync::Arc<dyn $crate::SysNode>>> {
                <_ as $helper_trait>::open_attr(self, name)
            }

            fn attr_size(&self, name: &str) -> Option<usize> {
                <_ as $helper_trait>::attr_size(self, name)
            }

            fn node_attrs(&self) -> alloc::sync::Arc<$crate::SysAttrSet> {
                self.$field.attr_set().clone()
            }

            fn is_attr_absent(&self, name: &str) -> bool {
                <_ as $helper_trait>::is_attr_absent(self, name)
            }

            fn read_attr(
                &self,
                name: &str,
                writer: &mut ostd::mm::VmWriter,
            ) -> $crate::Result<usize> {
                <_ as $helper_trait>::read_attr(self, name, writer)
            }

            fn write_attr(
                &self,
                name: &str,
                reader: &mut ostd::mm::VmReader,
            ) -> $crate::Result<usize> {
                <_ as $helper_trait>::write_attr(self, name, reader)
            }

            fn read_attr_at(
                &self,
                name: &str,
                offset: usize,
                writer: &mut ostd::mm::VmWriter,
            ) -> $crate::Result<usize> {
                <_ as $helper_trait>::read_attr_at(self, name, offset, writer)
            }

            fn write_attr_at(
                &self,
                name: &str,
                offset: usize,
                reader: &mut ostd::mm::VmReader,
            ) -> $crate::Result<usize> {
                <_ as $helper_trait>::write_attr_at(self, name, offset, reader)
            }

            fn perms(&self) -> $crate::SysPerms {
                <_ as $helper_trait>::perms(self)
            }
        }
    };
}

/// A helper trait to inherit common methods for `SysTree` leaf types.
#[doc(hidden)]
pub trait _InheritSysLeafNode<T: SysNode> {
    fn field(&self) -> &ObjFields<T>;

    fn is_root(&self) -> bool {
        false
    }

    fn init_parent(&self, parent: Weak<dyn SysBranchNode>) {
        self.field().init_parent(parent);
    }

    fn check_access(&self) -> Result<()> {
        Ok(())
    }

    fn open_attr(&self, _name: &str) -> Option<Result<Arc<dyn SysNode>>> {
        None
    }

    fn attr_size(&self, _name: &str) -> Option<usize> {
        None
    }

    fn is_attr_absent(&self, _name: &str) -> bool {
        false
    }

    fn read_attr(&self, name: &str, writer: &mut VmWriter) -> Result<usize> {
        self.read_attr_at(name, 0, writer)
    }

    fn write_attr(&self, _name: &str, _reader: &mut VmReader) -> Result<usize> {
        Err(Error::AttributeError)
    }

    fn read_attr_at(&self, _name: &str, _offset: usize, _writer: &mut VmWriter) -> Result<usize> {
        Err(Error::AttributeError)
    }

    fn write_attr_at(&self, name: &str, _offset: usize, reader: &mut VmReader) -> Result<usize> {
        // In general, the `offset` for attribute write operations is ignored directly.
        self.write_attr(name, reader)
    }

    fn perms(&self) -> crate::SysPerms;
}

/// A convenience macro for implementing [`SysObj`] and [`SysNode`] trait for a `SysTree` leaf type
/// through inheriting the implementation of the target field.
///
/// Users must ensures the target field is a [`NormalNodeFields`] type.
///
/// This macro takes three parameters. The first two parameters correspond to:
/// 1. The name of the struct that implements the `SysObj` trait,
/// 2. The name of the field to be inherited,
///
/// The third parameter is used to implement the required trait methods or override default
/// implementations. For `SysObj` and `SysNode` traits, some of their methods require users
/// to implement them within this macro, some methods provide default implementations that users
/// can override, and some methods provide default implementations that users cannot override.
/// The breakdown is as follows:
///
/// - Methods that require users to implement:
///   - [`SysNode::perms`]
/// - Methods with default implementations that users can override:
///   - [`SysObj::is_root`]
///   - [`SysObj::init_parent`]
///   - [`SysNode::check_access`]
///   - [`SysNode::open_attr`]
///   - [`SysNode::attr_size`]
///   - [`SysNode::is_attr_absent`]
///   - [`SysNode::read_attr`]
///   - [`SysNode::write_attr`]
///   - [`SysNode::read_attr_at`]
///   - [`SysNode::write_attr_at`]
/// - Other methods are provided with default implementations that users cannot override.
///
/// Here, "default implementations" refer to either directly inheriting the implementation of a
/// method with the same name from the target `field` or, in the absence of a method with the same
/// name, the default implementation provided by the trait.
///
/// Note that for the `SysNode` trait, `read_attr` can be automatically implemented in terms of
/// `read_attr_at`, and `write_attr_at` can be automatically implemented in terms of `write_attr`
/// since most sysfs attributes do not support partial writes and will ignore the `offset`.
/// Therefore, it is **recommended** to override the `read_attr_at` and `write_attr` methods. In
/// addition, users can use [`aster_util::printer::VmPrinter`] to easily handle the `offset` when
/// overriding the `read_attr_at` method.
///
/// ## Examples
///
/// ```rust
/// /// // A struct representing a `SysTree` leaf node.
/// struct LeafNode {
///     fields: NormalNodeFields<dyn SysObj, Self>,
///     // ... other fields
/// }
///
/// inherit_sys_leaf_node!(
///   LeafNode,      // The struct name.
///   fields,        // The field to be inherited.
///   {
///      fn perms(&self) -> SysPerms {
///        SysPerms::DEFAULT_RW_PERMS
///      }
///   } // Override the `perms` method.
/// );
/// ```
#[macro_export]
macro_rules! inherit_sys_leaf_node {
    ($struct_name:ident, $field:ident, {$($fn_override:item)*}) => {
        impl $crate::_InheritSysLeafNode<$struct_name> for $struct_name {
            fn field(&self) -> &$crate::ObjFields<$struct_name> {
                &self.$field.obj_field()
            }

            $($fn_override)*
        }

        impl $crate::SysObj for $struct_name {
            fn as_any(&self) -> &dyn core::any::Any {
                self
            }

            fn cast_to_node(&self) -> Option<alloc::sync::Arc<dyn $crate::SysNode>> {
                <_ as $crate::_InheritSysLeafNode<$struct_name>>::field(self)
                    .weak_self()
                    .upgrade()
                    .map(|arc| arc as alloc::sync::Arc<dyn $crate::SysNode>)
            }

            fn type_(&self) -> $crate::SysNodeType {
                $crate::SysNodeType::Leaf
            }

            fn id(&self) -> &$crate::SysNodeId {
                self.$field.id()
            }

            fn name(&self) -> &$crate::SysStr {
                self.$field.name()
            }

            fn is_root(&self) -> bool {
                <_ as $crate::_InheritSysLeafNode<$struct_name>>::is_root(self)
            }

            fn init_parent(&self, parent: alloc::sync::Weak<dyn $crate::SysBranchNode>) {
                <_ as $crate::_InheritSysLeafNode<$struct_name>>::init_parent(self, parent)
            }

            fn parent(&self) -> Option<alloc::sync::Arc<dyn $crate::SysBranchNode>> {
                self.$field.parent()
            }
        }

        $crate::_inner_impl_sys_node!(
            $struct_name,
            $field,
            $crate::_InheritSysLeafNode<$struct_name>
        );
    };
}

/// A helper trait to inherit common methods for `SysTree` branch types.
#[doc(hidden)]
pub trait _InheritSysBranchNode<T: SysBranchNode> {
    fn field(&self) -> &ObjFields<T>;

    fn is_root(&self) -> bool {
        false
    }

    fn init_parent(&self, parent: Weak<dyn SysBranchNode>) {
        self.field().init_parent(parent);
    }

    fn check_access(&self) -> Result<()> {
        Ok(())
    }

    fn open_attr(&self, _name: &str) -> Option<Result<Arc<dyn SysNode>>> {
        None
    }

    fn attr_size(&self, _name: &str) -> Option<usize> {
        None
    }

    fn is_attr_absent(&self, _name: &str) -> bool {
        false
    }

    fn read_attr(&self, name: &str, writer: &mut VmWriter) -> Result<usize> {
        self.read_attr_at(name, 0, writer)
    }

    fn write_attr(&self, _name: &str, _reader: &mut VmReader) -> Result<usize> {
        Err(Error::AttributeError)
    }

    fn read_attr_at(&self, _name: &str, _offset: usize, _writer: &mut VmWriter) -> Result<usize> {
        Err(Error::AttributeError)
    }

    fn write_attr_at(&self, name: &str, _offset: usize, reader: &mut VmReader) -> Result<usize> {
        // In general, the `offset` for attribute write operations is ignored directly.
        self.write_attr(name, reader)
    }

    fn perms(&self) -> crate::SysPerms;

    fn create_child(&self, _name: &str) -> Result<Arc<dyn SysObj>> {
        Err(Error::PermissionDenied)
    }
}

/// A convenience macro for implementing [`SysObj`], [`SysNode`] and [`SysBranchNode`] trait
/// for a `SysTree` branch type through inheriting the implementation of the target field.
///
/// Users must ensures the target field is a [`BranchNodeFields`] type or a
/// [`AttrLessBranchNodeFields`] type.
///
/// The parameters and requirements of this macro are the same to those of
/// [`inherit_sys_leaf_node`]. Here lists the additional override rules for the [`SysBranchNode`]
/// trait methods:
///
/// - No method is required to be implemented by users.
/// - Methods with default implementations that users can override:
///  - [`SysBranchNode::create_child`]
/// - Other methods are provided with default implementations that users cannot override.
///
/// ## Examples
///
/// ```rust
/// /// // A struct representing a `SysTree` branch node.
/// struct BranchNode {
///     fields: BranchNodeFields<dyn SysObj, Self>,
///     // ... other fields
/// }
///
/// inherit_sys_branch_node!{
///   BranchNode,     // The struct name.
///   fields,         // The field to be inherited.
///   {
///      fn perms(&self) -> SysPerms {
///        SysPerms::DEFAULT_RW_PERMS
///      }
///
///      fn create_child(&self, name: &str) -> Result<Arc<dyn SysObj>> {
///        //..implementation
///      }
///   } // Override the `perms` and `create_child` methods.
/// }
/// ```
#[macro_export]
macro_rules! inherit_sys_branch_node {
    ($struct_name:ident, $field:ident, {$($fn_override:item)*}) => {
        impl $crate::_InheritSysBranchNode<$struct_name> for $struct_name {
            fn field(&self) -> &$crate::ObjFields<$struct_name> {
                &self.$field.obj_field()
            }

            $($fn_override)*
        }

        impl $crate::SysObj for $struct_name {
            fn as_any(&self) -> &dyn core::any::Any {
                self
            }

            fn cast_to_node(&self) -> Option<alloc::sync::Arc<dyn $crate::SysNode>> {
                <_ as $crate::_InheritSysBranchNode<$struct_name>>::field(self)
                    .weak_self()
                    .upgrade()
                    .map(|arc| arc as alloc::sync::Arc<dyn $crate::SysNode>)
            }

            fn cast_to_branch(&self) -> Option<alloc::sync::Arc<dyn $crate::SysBranchNode>> {
                <_ as $crate::_InheritSysBranchNode<$struct_name>>::field(self)
                    .weak_self()
                    .upgrade()
                    .map(|arc| arc as alloc::sync::Arc<dyn $crate::SysBranchNode>)
            }

            fn type_(&self) -> $crate::SysNodeType {
                $crate::SysNodeType::Branch
            }

            fn id(&self) -> &$crate::SysNodeId {
                self.$field.id()
            }

            fn name(&self) -> &$crate::SysStr {
                self.$field.name()
            }

            fn is_root(&self) -> bool {
                <_ as $crate::_InheritSysBranchNode<$struct_name>>::is_root(self)
            }

            fn init_parent(&self, parent: alloc::sync::Weak<dyn $crate::SysBranchNode>) {
                <_ as $crate::_InheritSysBranchNode<$struct_name>>::init_parent(self, parent)
            }

            fn parent(&self) -> Option<alloc::sync::Arc<dyn $crate::SysBranchNode>> {
                self.$field.parent()
            }
        }

        $crate::_inner_impl_sys_node!(
            $struct_name,
            $field,
            $crate::_InheritSysBranchNode<$struct_name>
        );

        impl $crate::SysBranchNode for $struct_name {
            fn visit_child_with(
                &self,
                name: &str,
                f: &mut dyn FnMut(Option<&alloc::sync::Arc<dyn $crate::SysObj>>)
            ) {
                let children_guard = self.$field.children_ref().read();
                let child = children_guard
                    .get(name)
                    .map(|child| child.clone() as alloc::sync::Arc<dyn $crate::SysObj>);

                f(child.as_ref())
            }

            fn visit_children_with(
                &self,
                min_id: u64,
                f: &mut dyn for<'a> FnMut(&'a alloc::sync::Arc<dyn $crate::SysObj>) -> Option<()>,
            ) {
                let children_guard = self.$field.children_ref().read();
                for child_arc in children_guard.values() {
                    if child_arc.id().as_u64() < min_id {
                        continue;
                    }

                    let child = child_arc.clone() as alloc::sync::Arc<dyn $crate::SysObj>;
                    if f(&child).is_none() {
                        break;
                    }
                }
            }

            fn child(&self, name: &str) -> Option<Arc<dyn $crate::SysObj>> {
                self.$field
                    .child(name)
                    .map(|child| child as Arc<dyn $crate::SysObj>)
            }

            fn create_child(
                &self,
                name: &str
            ) -> $crate::Result<alloc::sync::Arc<dyn $crate::SysObj>> {
                <_ as $crate::_InheritSysBranchNode<Self>>::create_child(self, name)
            }

            fn remove_child(
                &self,
                name: &str
            ) -> $crate::Result<alloc::sync::Arc<dyn $crate::SysObj>> {
                self.$field
                    .remove_child(name)
                    .map(|child| child as Arc<dyn $crate::SysObj>)
            }
        }
    };
}

/// A helper trait to inherit common methods for `SysTree` symlink types.
#[doc(hidden)]
pub trait _InheritSysSymlinkNode<T: SysSymlink> {
    fn field(&self) -> &ObjFields<T>;

    fn is_root(&self) -> bool {
        false
    }

    fn init_parent(&self, parent: Weak<dyn SysBranchNode>) {
        self.field().init_parent(parent);
    }
}

/// A convenience macro for implementing [`SysObj`] and [`SysSymlink`] trait for a `SysTree` symlink
/// type through inheriting the implementation of the target field.
///
/// Users must ensures the target field is a [`SymlinkNodeFields`] type.
///
/// The parameters and requirements of this macro are similar to [`inherit_sys_leaf_node`],
/// except that the third parameter is optional. This macro follows the same override rules
/// as the [`SysObj`] component in `inherit_sys_leaf_node`, allowing users to use it
/// without implementing or overriding any methods.
///
/// ## Examples
///
/// ```rust
/// /// // A struct representing a `SysTree` symlink node.
/// struct SymlinkNode {
///     fields: SymlinkNodeFields<dyn SysObj, Self>,
///     // ... other fields
/// }
///
/// inherit_sys_symlink_node!(
///   BranchNode,     // The struct name.
///   fields         // The field to be inherited.
/// ); // No overrides.
/// ```
#[macro_export]
macro_rules! inherit_sys_symlink_node {
    ($struct_name:ident, $field:ident, {$($fn_override:item)*}) => {
        impl $crate::_InheritSysSymlinkNode<$struct_name> for $struct_name {
            fn field(&self) -> &$crate::ObjFields<$struct_name> {
                &self.$field.obj_field()
            }

            $($fn_override)*
        }

        impl $crate::SysObj for $struct_name {
            fn as_any(&self) -> &dyn core::any::Any {
                self
            }

            fn cast_to_symlink(&self) -> Option<Arc<dyn $crate::SysSymlink>> {
                <_ as $crate::_InheritSysSymlinkNode<$struct_name>>::field(self)
                    .weak_self()
                    .upgrade()
                    .map(|arc| arc as Arc<dyn $crate::SysSymlink>)
            }

            fn type_(&self) -> $crate::SysNodeType {
                $crate::SysNodeType::Symlink
            }

            fn id(&self) -> &$crate::SysNodeId {
                self.$field.id()
            }

            fn name(&self) -> &$crate::SysStr {
                self.$field.name()
            }

            fn is_root(&self) -> bool {
                <_ as $crate::_InheritSysSymlinkNode<$struct_name>>::is_root(self)
            }

            fn init_parent(&self, parent: alloc::sync::Weak<dyn $crate::SysBranchNode>) {
                <_ as $crate::_InheritSysSymlinkNode<$struct_name>>::init_parent(self, parent)
            }

            fn parent(&self) -> Option<alloc::sync::Arc<dyn $crate::SysBranchNode>> {
                self.$field.parent()
            }
        }

        impl $crate::SysSymlink for $struct_name {
            fn target_path(&self) -> &str {
                self.$field.target_path()
            }
        }
    };

    ($struct_name:ident, $field:ident) => {
        $crate::inherit_sys_symlink_node!($struct_name, $field, {/* no overrides */});
    };
}

/// An empty node in the `SysTree`.
///
/// This node has no attributes. It is usually used to represent a placeholder for a mount point.
#[derive(Debug)]
pub struct EmptyNode {
    fields: NormalNodeFields<Self>,
}

impl EmptyNode {
    pub fn new(name: SysStr) -> Arc<Self> {
        Arc::new_cyclic(|weak_self| {
            let attr_set = SysAttrSet::new_empty();
            let fields = NormalNodeFields::new(name, attr_set, weak_self.clone());
            Self { fields }
        })
    }
}

inherit_sys_leaf_node!(EmptyNode, fields, {
    fn perms(&self) -> crate::SysPerms {
        crate::SysPerms::DEFAULT_RO_PERMS
    }

    fn read_attr(&self, _name: &str, _writer: &mut VmWriter) -> Result<usize> {
        Err(Error::NotFound)
    }

    fn write_attr(&self, _name: &str, _reader: &mut VmReader) -> Result<usize> {
        Err(Error::NotFound)
    }
});
