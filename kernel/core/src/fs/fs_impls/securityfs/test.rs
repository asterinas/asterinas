// SPDX-License-Identifier: MPL-2.0

use aster_systree::{
    Error as SysTreeError, NormalNodeFields, Result as SysTreeResult, SysAttrSetBuilder, SysNode,
    SysPerms, SysStr, inherit_sys_leaf_node,
};
use ostd::prelude::ktest;

use super::{inode::SecurityFsAttrFile, node::SecurityDirectory};
use crate::{
    fs::{
        file::{PerOpenFileOps, StatusFlags},
        vfs::inode::FileOps,
    },
    prelude::*,
    security::securityfs::{SecurityFsDirectory, SecurityFsFile},
};

fn read_ok(_offset: usize, writer: &mut VmWriter) -> Result<usize> {
    writer
        .write_fallible(&mut VmReader::from(&b"ok"[..]))
        .map_err(|_| errno!(EFAULT))
}

fn write_exact_or_espipe(offset: usize, reader: &mut VmReader) -> Result<usize> {
    if offset != 0 {
        return Err(errno!(ESPIPE));
    }
    Ok(reader.remain())
}

#[derive(Debug)]
struct MockPinnedNode {
    fields: NormalNodeFields<Self>,
    len: usize,
}

impl MockPinnedNode {
    fn new(len: usize) -> Arc<Self> {
        let mut builder = SysAttrSetBuilder::new();
        builder.add("data".into(), SysPerms::DEFAULT_RO_ATTR_PERMS);
        let attrs = builder.build().unwrap();
        Arc::new_cyclic(|weak_self| Self {
            fields: NormalNodeFields::new("pinned".into(), attrs, weak_self.clone()),
            len,
        })
    }
}

inherit_sys_leaf_node!(MockPinnedNode, fields, {
    fn perms(&self) -> SysPerms {
        SysPerms::DEFAULT_RO_PERMS
    }

    fn attr_size(&self, name: &str) -> Option<usize> {
        (name == "data").then_some(self.len)
    }

    fn read_attr_at(
        &self,
        _name: &str,
        _offset: usize,
        _writer: &mut VmWriter,
    ) -> SysTreeResult<usize> {
        Ok(0)
    }
});

#[derive(Debug)]
struct MockDynamicNode {
    fields: NormalNodeFields<Self>,
    pinned_len: usize,
}

impl MockDynamicNode {
    fn new(pinned_len: usize) -> Arc<Self> {
        let mut builder = SysAttrSetBuilder::new();
        builder.add("data".into(), SysPerms::DEFAULT_RO_ATTR_PERMS);
        let attrs = builder.build().unwrap();
        Arc::new_cyclic(|weak_self| Self {
            fields: NormalNodeFields::new("dynamic".into(), attrs, weak_self.clone()),
            pinned_len,
        })
    }
}

inherit_sys_leaf_node!(MockDynamicNode, fields, {
    fn perms(&self) -> SysPerms {
        SysPerms::DEFAULT_RO_PERMS
    }

    fn open_attr(&self, name: &str) -> Option<SysTreeResult<Arc<dyn SysNode>>> {
        (name == "data").then(|| Ok(MockPinnedNode::new(self.pinned_len) as _))
    }

    fn read_attr_at(
        &self,
        _name: &str,
        _offset: usize,
        _writer: &mut VmWriter,
    ) -> SysTreeResult<usize> {
        Err(SysTreeError::NotFound)
    }
});

#[ktest]
fn directory_validation_rejects_empty_invalid_and_duplicate_names() {
    aster_systree::init_for_ktest();

    static EMPTY: SecurityFsDirectory = SecurityFsDirectory::new("empty", &[], &[]);
    assert!(matches!(
        SecurityDirectory::new(&EMPTY),
        Err(error) if error.error() == Errno::EINVAL
    ));

    static ONE_FILE: [SecurityFsFile; 1] = [SecurityFsFile::read_only("ok", read_ok)];
    for bad_name in ["", ".", "..", "a/b"] {
        let dir = SecurityFsDirectory::new(bad_name, &ONE_FILE, &[]);
        assert!(matches!(
            SecurityDirectory::new(&dir),
            Err(error) if error.error() == Errno::EINVAL
        ));
    }

    static DUP_FILES: [SecurityFsFile; 2] = [
        SecurityFsFile::read_only("dup", read_ok),
        SecurityFsFile::write_control("dup", write_exact_or_espipe),
    ];
    static DUP_FILE_DIR: SecurityFsDirectory = SecurityFsDirectory::new("root", &DUP_FILES, &[]);
    assert!(matches!(
        SecurityDirectory::new(&DUP_FILE_DIR),
        Err(error) if error.error() == Errno::EEXIST
    ));

    static SUB_FILES: [SecurityFsFile; 1] = [SecurityFsFile::read_only("leaf", read_ok)];
    static SUB_DIRS: [SecurityFsDirectory; 1] = [SecurityFsDirectory::new("same", &SUB_FILES, &[])];
    static COLLIDE_FILES: [SecurityFsFile; 1] = [SecurityFsFile::read_only("same", read_ok)];
    static COLLIDE_DIR: SecurityFsDirectory =
        SecurityFsDirectory::new("root", &COLLIDE_FILES, &SUB_DIRS);
    assert!(matches!(
        SecurityDirectory::new(&COLLIDE_DIR),
        Err(error) if error.error() == Errno::EEXIST
    ));
}

#[ktest]
fn attr_file_handles_callbacks_and_dynamic_pinned_nodes() {
    aster_systree::init_for_ktest();

    static FILES: [SecurityFsFile; 2] = [
        SecurityFsFile::read_only("ro", read_ok),
        SecurityFsFile::write_control("ctl", write_exact_or_espipe),
    ];
    static DIR_DECL: SecurityFsDirectory = SecurityFsDirectory::new("sec_test", &FILES, &[]);
    let dir = SecurityDirectory::new(&DIR_DECL).unwrap();
    let dir_node: Arc<dyn SysNode> = dir;

    let ro_file = SecurityFsAttrFile::open(&SysStr::from("ro"), &dir_node).unwrap();
    assert!(ro_file.should_advance_write_offset());
    assert_eq!(ro_file.seek_end().unwrap(), Some(0));
    let mut read_buf = [0u8; 4];
    assert_eq!(
        ro_file
            .read_at(
                0,
                &mut VmWriter::from(read_buf.as_mut_slice()).to_fallible(),
                StatusFlags::empty()
            )
            .unwrap(),
        2
    );
    assert_eq!(&read_buf[..2], b"ok");
    assert!(matches!(
        ro_file.write_at(
            0,
            &mut VmReader::from(&b"x"[..]).to_fallible(),
            StatusFlags::empty()
        ),
        Err(error) if error.error() == Errno::EBADF
    ));

    let ctl_file = SecurityFsAttrFile::open(&SysStr::from("ctl"), &dir_node).unwrap();
    assert!(!ctl_file.should_advance_write_offset());
    assert!(matches!(
        ctl_file.read_at(
            0,
            &mut VmWriter::from(read_buf.as_mut_slice()).to_fallible(),
            StatusFlags::empty()
        ),
        Err(error) if error.error() == Errno::EBADF
    ));
    assert!(matches!(
        ctl_file.write_at(
            1,
            &mut VmReader::from(&b"x"[..]).to_fallible(),
            StatusFlags::empty()
        ),
        Err(error) if error.error() == Errno::ESPIPE
    ));
    assert_eq!(
        ctl_file
            .write_at(
                0,
                &mut VmReader::from(&b"abc"[..]).to_fallible(),
                StatusFlags::empty()
            )
            .unwrap(),
        3
    );

    let dyn_node: Arc<dyn SysNode> = MockDynamicNode::new(42);
    let dyn_file = SecurityFsAttrFile::open(&SysStr::from("data"), &dyn_node).unwrap();
    assert!(dyn_file.should_advance_write_offset());
    assert_eq!(dyn_file.seek_end().unwrap(), Some(42));
}
