// SPDX-License-Identifier: MPL-2.0

//! Per-instance EROFS policy attributes under `/sys/fs/erofs`.
//!
//! [`SysErofsRootNode`] contains a leaf node for each mounted device.
//! Each leaf exposes the `sync_decompress` attribute through a weak filesystem reference.
//! [`ErofsSysfsBinding`] removes the corresponding leaf when the instance is dropped.
//!
//! The `sync_decompress` attribute selects where pcluster processing runs.
//! Values `0`, `1`, and `2` select [`SyncDecompressPolicy::Auto`],
//! [`SyncDecompressPolicy::ForceOn`], and [`SyncDecompressPolicy::ForceOff`], respectively.
//! See the [execution policy table](super::fs#compressed-read-execution-policy)
//! for how each policy handles demand reads and readahead.
//!
//! The attribute accepts decimal, octal, or hexadecimal values.
//! Leading ASCII whitespace, an optional `+`, and one trailing newline are accepted.
//!
//! The accepted policy values and leading whitespace follow the EROFS sysfs interface.
//! Reference: <https://github.com/gregkh/linux/blob/v7.3.8/fs/erofs/sysfs.c>
//!
//! The numeric syntax follows unsigned integer parsing.
//! Reference: <https://github.com/gregkh/linux/blob/v7.3.8/lib/kstrtox.c>

use aster_systree::{
    BranchNodeFields, Error as SysTreeError, NormalNodeFields, Result as SysTreeResult, SysAttrSet,
    SysAttrSetBuilder, SysBranchNode, SysObj, SysPerms, SysStr, inherit_sys_branch_node,
    inherit_sys_leaf_node,
};
use aster_util::printer::VmPrinter;

use super::fs::{Erofs, SyncDecompressPolicy};
use crate::{fs::utils, prelude::*};

/// Name of the per-instance decompression policy attribute.
const SYNC_DECOMPRESS_ATTR: &str = "sync_decompress";

#[derive(Debug)]
pub(super) struct SysErofsRootNode {
    /// Branch fields containing the per-device EROFS nodes.
    fields: BranchNodeFields<ErofsDeviceNode, Self>,
}

impl SysErofsRootNode {
    pub(super) fn new() -> Arc<Self> {
        Arc::new_cyclic(|weak| Self {
            fields: BranchNodeFields::new("erofs".into(), SysAttrSet::new_empty(), weak.clone()),
        })
    }

    pub(super) fn bind(
        self: &Arc<Self>,
        fs: &Arc<Erofs>,
        device_name: &str,
    ) -> SysTreeResult<ErofsSysfsBinding> {
        let name = SysStr::Owned(device_name.to_string());
        let node = ErofsDeviceNode::new(name.clone(), fs);
        node.init_parent(Arc::downgrade(self) as Weak<dyn SysBranchNode>);

        let removed = {
            let mut children = self.fields.children_ref().write();
            // Do not upgrade under this lock: dropping the last Arc can unbind.
            if children
                .get(&name)
                .is_some_and(|old| old.fs.strong_count() != 0)
            {
                return Err(SysTreeError::AlreadyExists);
            }
            children.insert(name.clone(), node)
        };
        drop(removed);

        Ok(ErofsSysfsBinding {
            root: self.clone(),
            name,
            fs: Arc::downgrade(fs),
        })
    }

    fn unbind(&self, name: &str, expected: &Weak<Erofs>) {
        let removed = {
            let mut children = self.fields.children_ref().write();
            if children
                .get(name)
                .is_some_and(|node| Weak::ptr_eq(&node.fs, expected))
            {
                children.remove(name)
            } else {
                None
            }
        };
        drop(removed);
    }
}

inherit_sys_branch_node!(SysErofsRootNode, fields, {
    fn perms(&self) -> SysPerms {
        SysPerms::DEFAULT_RO_PERMS
    }
});

#[derive(Debug)]
struct ErofsDeviceNode {
    /// Leaf fields for one mounted EROFS device.
    fields: NormalNodeFields<Self>,
    /// Filesystem instance whose policy is accessed through this node.
    fs: Weak<Erofs>,
}

impl ErofsDeviceNode {
    fn new(name: SysStr, fs: &Arc<Erofs>) -> Arc<Self> {
        let mut attrs = SysAttrSetBuilder::new();
        attrs.add(SYNC_DECOMPRESS_ATTR.into(), SysPerms::DEFAULT_RW_ATTR_PERMS);
        Arc::new_cyclic(|weak| Self {
            fields: NormalNodeFields::new(name, attrs.build().unwrap(), weak.clone()),
            fs: Arc::downgrade(fs),
        })
    }
}

inherit_sys_leaf_node!(ErofsDeviceNode, fields, {
    fn is_attr_absent(&self, _name: &str) -> bool {
        self.fs.strong_count() == 0
    }

    fn perms(&self) -> SysPerms {
        SysPerms::DEFAULT_RO_PERMS
    }

    fn read_attr_at(
        &self,
        name: &str,
        offset: usize,
        writer: &mut VmWriter,
    ) -> SysTreeResult<usize> {
        if name != SYNC_DECOMPRESS_ATTR {
            return Err(SysTreeError::NotFound);
        }
        let fs = self.fs.upgrade().ok_or(SysTreeError::IsDead)?;
        let value = fs.sync_decompress_policy();
        let mut printer = VmPrinter::new_skip(writer, offset);
        writeln!(printer, "{}", u8::from(value))?;
        Ok(printer.bytes_written())
    }

    fn write_attr(&self, name: &str, reader: &mut VmReader) -> SysTreeResult<usize> {
        if name != SYNC_DECOMPRESS_ATTR {
            return Err(SysTreeError::NotFound);
        }
        // Sysfs assigns attribute ownership from the calling thread's filesystem UID,
        // so enforce root-only policy updates independently of inode permissions.
        if !utils::current_fs_ids().0.is_root() {
            return Err(SysTreeError::PermissionDenied);
        }
        let len = reader.remain();
        if len > aster_systree::MAX_ATTR_SIZE {
            return Err(SysTreeError::InvalidOperation);
        }
        let mut bytes = vec![0; len];
        reader
            .read_fallible(&mut VmWriter::from(bytes.as_mut_slice()))
            .map_err(|_| SysTreeError::PageFault)?;
        let text = core::str::from_utf8(&bytes).map_err(|_| SysTreeError::InvalidOperation)?;
        let policy = parse_sync_decompress_policy(text).ok_or(SysTreeError::InvalidOperation)?;

        let fs = self.fs.upgrade().ok_or(SysTreeError::IsDead)?;
        fs.set_sync_decompress_policy(policy);
        Ok(len)
    }
});

#[derive(Debug)]
pub(super) struct ErofsSysfsBinding {
    /// Sysfs root from which this binding removes its device node.
    root: Arc<SysErofsRootNode>,
    /// Device-node name assigned when the filesystem was bound.
    name: SysStr,
    /// Filesystem identity used to avoid removing a newer binding with the same name.
    fs: Weak<Erofs>,
}

impl Drop for ErofsSysfsBinding {
    fn drop(&mut self) {
        self.root.unbind(&self.name, &self.fs);
    }
}

/// Parses a decompression policy from its numeric attribute value.
fn parse_sync_decompress_policy(text: &str) -> Option<SyncDecompressPolicy> {
    let text = text.trim_start_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c']);
    let text = text.strip_suffix('\n').unwrap_or(text);
    let digits = text.strip_prefix('+').unwrap_or(text);
    let (digits, radix) = if let Some(hex) = digits
        .strip_prefix("0x")
        .or_else(|| digits.strip_prefix("0X"))
    {
        (hex, 16)
    } else if digits.len() > 1 && digits.starts_with('0') {
        (&digits[1..], 8)
    } else {
        (digits, 10)
    };
    if digits.starts_with('+') {
        return None;
    }
    let value = u8::from_str_radix(digits, radix).ok()?;
    SyncDecompressPolicy::try_from(value).ok()
}
