// SPDX-License-Identifier: MPL-2.0

use super::super::debugfs;
use crate::{
    fs::{
        file::{InodeType, mkmod},
        procfs::{
            ProcDir, StaticEntry,
            template::{
                ProcDirOps, ProcFile, ProcFileOps, ReaddirEntry, listed_entries_from_table,
                lookup_child_from_table, visit_listed_entries,
            },
        },
        vfs::inode::Inode,
    },
    prelude::*,
};

struct ControlOps;

impl ControlOps {
    fn new_inode(parent: Weak<dyn Inode>) -> Arc<dyn Inode> {
        ProcFile::new(Self, parent, mkmod!(a+r, u+w))
    }
}

impl ProcFileOps for ControlOps {
    fn read_at(&self, offset: usize, writer: &mut VmWriter) -> Result<usize> {
        debugfs::read_control(offset, writer)
    }

    fn write_at(&self, _offset: usize, reader: &mut VmReader) -> Result<usize> {
        debugfs::write_control(reader)
    }
}

pub(super) struct DynamicDebugDirOps;

impl DynamicDebugDirOps {
    pub(super) fn new_inode(parent: Weak<dyn Inode>) -> Arc<dyn Inode> {
        ProcDir::new(Self, parent, mkmod!(a+rx))
    }

    const ENTRIES: &'static [StaticEntry] = &[("control", InodeType::File, ControlOps::new_inode)];
}

impl ProcDirOps for DynamicDebugDirOps {
    fn lookup_child(&self, dir: &ProcDir<Self>, name: &str) -> Result<Arc<dyn Inode>> {
        lookup_child_from_table(name, Self::ENTRIES, |f| f(dir.this_weak().clone()))
            .ok_or_else(|| errno!(ENOENT, "no such dynamic debug entry"))
    }

    fn visit_entries_from_offset<'a, F>(&'a self, offset: usize, visitor: F) -> Result<()>
    where
        F: FnMut(ReaddirEntry<'a>) -> Result<()>,
    {
        visit_listed_entries(offset, listed_entries_from_table(Self::ENTRIES), visitor)
    }
}
