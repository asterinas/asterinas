// SPDX-License-Identifier: MPL-2.0

//! VFS inode trait implementations for EROFS inodes.

use core::time::Duration;

use super::super::{
    inode::ErofsInode,
    ondisk::xattr::{ShortXattrNamespace, XattrEntry, XattrValue},
};
use crate::{
    fs::{
        file::{AccessMode, InodeMode, InodeType, PerOpenFileOps, StatusFlags, SyncMode},
        utils::DirentVisitor,
        vfs::{
            file_system::FileSystem,
            inode::{
                Extension, FallocMode, FileOps, HardLinkability, Inode, Metadata, MknodType,
                RenameMode, SymbolicLink,
            },
            path::Dentry,
            xattr::{self, XattrName, XattrNamespace, XattrSetFlags},
        },
    },
    prelude::*,
    process::{Gid, Uid},
    vm::page_cache::{Readahead, Vmo},
};

impl FileOps for ErofsInode {
    fn read_at(
        &self,
        offset: usize,
        writer: &mut VmWriter,
        status_flags: StatusFlags,
    ) -> Result<usize> {
        self.read_at(offset, writer, status_flags, None)
    }

    fn read_at_ahead(
        &self,
        offset: usize,
        writer: &mut VmWriter,
        status_flags: StatusFlags,
        readahead: &Readahead,
    ) -> Result<usize> {
        self.read_at(offset, writer, status_flags, Some(readahead))
    }

    fn write_at(
        &self,
        _offset: usize,
        _reader: &mut VmReader,
        _status_flags: StatusFlags,
    ) -> Result<usize> {
        Err(errno!(EROFS))
    }

    fn readdir_at(&self, offset: usize, visitor: &mut dyn DirentVisitor) -> Result<usize> {
        self.readdir_at(offset, visitor)
    }
}

impl Inode for ErofsInode {
    fn size(&self) -> usize {
        self.inode_desc().size_bytes()
    }

    fn resize(&self, _self_dentry: &Dentry, _new_size: usize) -> Result<()> {
        Err(errno!(EROFS))
    }

    fn metadata(&self) -> Result<Metadata> {
        let fs = self.file_system()?;
        Ok(self
            .inode_desc()
            .to_vfs_metadata(self.ino(), fs.super_block(), fs.device_id()))
    }

    fn ino(&self) -> u64 {
        self.ino()
    }

    fn type_(&self) -> InodeType {
        self.inode_desc().inode_type()
    }

    fn mode(&self) -> Result<InodeMode> {
        Ok(self.inode_desc().mode())
    }

    fn set_mode(&self, _self_dentry: &Dentry, _mode: InodeMode) -> Result<()> {
        Err(errno!(EROFS))
    }

    fn owner(&self) -> Result<Uid> {
        Ok(self.inode_desc().uid())
    }

    fn set_owner(&self, _self_dentry: &Dentry, _uid: Uid) -> Result<()> {
        Err(errno!(EROFS))
    }

    fn group(&self) -> Result<Gid> {
        Ok(self.inode_desc().gid())
    }

    fn set_group(&self, _self_dentry: &Dentry, _gid: Gid) -> Result<()> {
        Err(errno!(EROFS))
    }

    fn atime(&self) -> Duration {
        self.inode_desc().time()
    }

    fn set_atime(&self, _self_dentry: &Dentry, _time: Duration) {}

    fn mtime(&self) -> Duration {
        self.inode_desc().time()
    }

    fn set_mtime(&self, _self_dentry: &Dentry, _time: Duration) {}

    fn ctime(&self) -> Duration {
        self.inode_desc().time()
    }

    fn set_ctime(&self, _self_dentry: &Dentry, _time: Duration) {}

    fn fs(&self) -> Arc<dyn FileSystem> {
        self.file_system()
            .expect("erofs inode must belong to a live filesystem")
    }

    fn extension(&self) -> &Extension {
        self.extension()
    }

    fn page_cache(&self) -> Option<Arc<Vmo>> {
        self.file_cache().map(|cache| cache.as_vmo().clone())
    }

    fn open(
        &self,
        _self_dentry: &Dentry,
        access_mode: AccessMode,
        status_flags: StatusFlags,
    ) -> Option<Result<Box<dyn PerOpenFileOps>>> {
        open_error(self.type_(), access_mode, status_flags).map(|errno| Err(Error::new(errno)))
    }

    fn create(
        &self,
        _self_dentry: &Dentry,
        _name: &str,
        _type_: InodeType,
        _mode: InodeMode,
    ) -> Result<Arc<dyn Inode>> {
        Err(errno!(EROFS))
    }

    fn create_symlink(
        &self,
        _self_dentry: &Dentry,
        _name: &str,
        _target: &str,
        _mode: InodeMode,
    ) -> Result<Arc<dyn Inode>> {
        Err(errno!(EROFS))
    }

    fn create_tmpfile(
        &self,
        _self_dentry: &Dentry,
        _mode: InodeMode,
        _hard_linkability: HardLinkability,
    ) -> Result<Arc<dyn Inode>> {
        Err(errno!(EROFS))
    }

    fn mknod(
        &self,
        _self_dentry: &Dentry,
        _name: &str,
        _mode: InodeMode,
        _type_: MknodType,
    ) -> Result<Arc<dyn Inode>> {
        Err(errno!(EROFS))
    }

    fn link(&self, _self_dentry: &Dentry, _old_dentry: &Dentry, _name: &str) -> Result<()> {
        Err(errno!(EROFS))
    }

    fn unlink(&self, _child_dentry: &Dentry) -> Result<()> {
        Err(errno!(EROFS))
    }

    fn rmdir(&self, _child_dentry: &Dentry) -> Result<()> {
        Err(errno!(EROFS))
    }

    fn rename(
        &self,
        _old_child_dentry: &Dentry,
        _new_dir_dentry: &Dentry,
        _new_name: &str,
        _replaced_inode: Option<&Arc<dyn Inode>>,
        _mode: RenameMode,
    ) -> Result<()> {
        Err(errno!(EROFS))
    }

    fn lookup(&self, name: &str) -> Result<Arc<dyn Inode>> {
        ErofsInode::lookup(self, name).map(|inode| inode as Arc<dyn Inode>)
    }

    fn read_link(&self) -> Result<SymbolicLink> {
        self.read_link().map(SymbolicLink::Plain)
    }

    fn sync(&self, _mode: SyncMode) -> Result<()> {
        Ok(())
    }

    fn fallocate(&self, _mode: FallocMode, _offset: usize, _len: usize) -> Result<()> {
        Err(errno!(EROFS))
    }

    fn get_xattr(&self, name: XattrName, writer: &mut VmWriter) -> Result<usize> {
        let namespace = match name.namespace() {
            XattrNamespace::User => ShortXattrNamespace::User,
            XattrNamespace::Trusted => ShortXattrNamespace::Trusted,
            XattrNamespace::Security => ShortXattrNamespace::Security,
            XattrNamespace::System => {
                let namespace = ShortXattrNamespace::DefaultAcl;
                if name.full_name() != namespace.prefix() {
                    return Err(errno!(ENODATA));
                }
                namespace
            }
        };
        // XattrName validated the namespace prefix; the ACL case matched the
        // complete name above and therefore has an empty suffix.
        let suffix = &name.full_name()[namespace.prefix().len()..];
        let entry = self
            .inode_desc()
            .xattrs()
            .find(namespace, suffix)
            .ok_or_else(|| errno!(ENODATA))?;
        let value = entry.value();
        let value_len = value.len();
        let capacity = writer.avail();
        if capacity == 0 || value_len == 0 {
            return Ok(value_len);
        }
        if capacity < value_len {
            return Err(errno!(ERANGE));
        }
        match value {
            XattrValue::Inline(value) => {
                writer.write_fallible(&mut VmReader::from(value))?;
            }
            XattrValue::Shared(range) => {
                let fs = self.file_system()?;
                {
                    let mut value_writer = writer.clone_exclusive();
                    value_writer.limit(value_len);
                    fs.metadata_cache().read(range.start, &mut value_writer)?;
                }
                writer.skip(value_len);
            }
        }
        Ok(value_len)
    }

    fn list_xattr(&self, namespace: XattrNamespace, writer: &mut VmWriter) -> Result<usize> {
        let entries = self.inode_desc().xattrs().entries();
        // listxattr uses Trusted as its privileged visibility selector, not as
        // an exact namespace filter (see syscall/listxattr.rs).
        let matches_fn = |entry: &&XattrEntry| {
            namespace == XattrNamespace::Trusted
                || entry.namespace() != ShortXattrNamespace::Trusted
        };
        let mut total = 0usize;
        for entry in entries.iter().filter(matches_fn) {
            total += entry.namespace().prefix().len() + entry.suffix().len() + 1;
        }
        isize::try_from(total).map_err(|_| errno!(EOVERFLOW))?;
        let capacity = writer.avail();
        if capacity == 0 {
            return Ok(total);
        }
        // Validate the entire request before copying any prefix or name.
        if capacity < total {
            return Err(Error::new(if capacity >= xattr::XATTR_LIST_MAX_LEN {
                Errno::E2BIG
            } else {
                Errno::ERANGE
            }));
        }
        for entry in entries.iter().filter(matches_fn) {
            writer.write_fallible(&mut VmReader::from(entry.namespace().prefix().as_bytes()))?;
            writer.write_fallible(&mut VmReader::from(entry.suffix().as_bytes()))?;
            writer.write_fallible(&mut VmReader::from(&[0u8][..]))?;
        }
        Ok(total)
    }

    fn set_xattr(
        &self,
        _self_dentry: &Dentry,
        _name: XattrName,
        _value_reader: &mut VmReader,
        _flags: XattrSetFlags,
    ) -> Result<()> {
        Err(errno!(EROFS))
    }

    fn remove_xattr(&self, _self_dentry: &Dentry, _name: XattrName) -> Result<()> {
        Err(errno!(EROFS))
    }
}

/// Returns an error for open requests that cannot use the default read-only operations.
fn open_error(
    type_: InodeType,
    access_mode: AccessMode,
    status_flags: StatusFlags,
) -> Option<Errno> {
    if status_flags.contains(StatusFlags::O_PATH) {
        return None;
    }
    match type_ {
        InodeType::File => {
            if access_mode.is_writable() {
                Some(Errno::EROFS)
            } else if status_flags.contains(StatusFlags::O_DIRECT) {
                Some(Errno::EOPNOTSUPP)
            } else {
                None
            }
        }
        InodeType::Dir => access_mode.is_writable().then_some(Errno::EISDIR),
        InodeType::SymLink => Some(Errno::ELOOP),
        // These inode types retain metadata support, but EROFS does not
        // provide device, FIFO or socket runtime objects.
        InodeType::BlockDevice
        | InodeType::CharDevice
        | InodeType::NamedPipe
        | InodeType::Socket => Some(Errno::EOPNOTSUPP),
        // Checked EROFS metadata rejects Unknown before inode construction.
        InodeType::Unknown => Some(Errno::EINVAL),
    }
}
