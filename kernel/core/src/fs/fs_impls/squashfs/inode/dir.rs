// SPDX-License-Identifier: MPL-2.0

//! Directory lookup and listing for Squashfs inodes.

use core::cmp::Ordering;

use super::{
    super::{
        format::dir::MAX_NAME_LEN,
        fs::Squashfs,
        image::{DOT_ENTRY_OFFSET, DirBody, InodeRecord, OWN_ENTRIES_OFFSET},
    },
    SquashfsInode,
};
use crate::{
    fs::{file::InodeType, utils::DirentVisitor, vfs::inode::Inode},
    prelude::*,
};

impl SquashfsInode {
    /// Looks up the directory entry with the given name.
    ///
    /// Squashfs directory entries are sorted in byte-lexicographical order, and
    /// Linux stops early on the first byte.
    ///
    /// Reference:
    /// <https://elixir.bootlin.com/linux/v7.2/source/fs/squashfs/namei.c#L190-L191>
    pub(in super::super) fn lookup_impl(&self, name: &str) -> Result<Arc<dyn Inode>> {
        if !self.type_impl().is_directory() {
            return Err(errno!(ENOTDIR, "a file has no children"));
        }
        if name.len() > MAX_NAME_LEN {
            return Err(errno!(
                ENAMETOOLONG,
                "the name is longer than the format allows"
            ));
        }

        let fs = self.mount();
        let context = fs.read_context();
        let mut cursor = self
            .dir_body()
            .lookup_cursor(context, name, self.page_cache.as_ref())?;

        while let Some(entry) = cursor.next_entry()? {
            match entry.name().cmp(name.as_bytes()) {
                Ordering::Less => continue,
                Ordering::Greater => break,
                Ordering::Equal => {}
            }
            if let Some(inode) = fs.lookup_cached_inode(entry.inode_number()) {
                return Ok(inode);
            }

            let record = fs.read_checked_record(entry.inode_ref())?;
            // A bad xattr index makes the inode unusable here, as it does in stat and
            // the xattr paths, so a lookup by name fails with the same error.
            validate_xattr_index(&fs, &record)?;
            let inode_number = record.inode_number();
            let fs_weak = Arc::downgrade(&fs);
            let fs_error_record = fs.fs_error_record().clone();
            let inode = Arc::new_cyclic(|self_weak| {
                SquashfsInode::new(record, fs_weak.clone(), self_weak, fs_error_record)
                    .expect("the page cache is installed before its pages are read")
            });

            return Ok(fs.cache_inode(inode_number, inode));
        }

        Err(errno!(ENOENT, "the name is not in the directory"))
    }

    pub(in super::super) fn readdir_impl(
        &self,
        offset: usize,
        visitor: &mut dyn DirentVisitor,
    ) -> Result<usize> {
        if !self.type_impl().is_directory() {
            return Err(errno!(ENOTDIR, "a file has no children"));
        }

        let fs = self.mount();
        let context = fs.read_context();
        let dir = self.dir_body();

        let dots = self.visit_dot_entries(offset, dir, visitor);
        if !dots.complete {
            return Ok(dots.next - offset);
        }
        let mut current = dots.next;

        let mut cursor = dir.readdir_cursor(context, current, self.page_cache.as_ref())?;
        while let Some(entry) = cursor.next_entry()? {
            let next = cursor.position();
            let kind = entry
                .kind()
                .map(Self::vfs_inode_type)
                .unwrap_or(InodeType::Unknown);
            let name = core::str::from_utf8(entry.name())
                .map_err(|_| errno!(EOPNOTSUPP, "the directory entry name is not UTF-8"))?;
            if visitor
                .visit(name, entry.inode_number(), kind, next)
                .is_err()
            {
                break;
            }
            current = next;
        }

        Ok(current - offset)
    }

    /// Visits synthesized `.` and `..` entries from `offset` and reports where listing continues.
    ///
    /// External offsets map `0` to `.` (advancing to `DOT_ENTRY_OFFSET`, 1), `1..=2` to `..`
    /// (advancing to `OWN_ENTRIES_OFFSET`, 3), and `>= 3` directly into the image's own entries
    /// without rewinding. When `visitor.visit` fills the buffer (`is_err()`), returns
    /// `complete: false` with `next` at the last emitted boundary (`0` if `.` failed, `1` if `.`
    /// succeeded from `0` and `..` failed, or `offset` when starting at `1..=2`); otherwise
    /// returns `complete: true` with `next` at `OWN_ENTRIES_OFFSET` (or `offset` if already
    /// `>= 3`).
    fn visit_dot_entries(
        &self,
        offset: usize,
        dir: &DirBody,
        visitor: &mut dyn DirentVisitor,
    ) -> DotEntries {
        // The synthesized `.` and `..` occupy external offsets 1 and 3.
        if offset >= OWN_ENTRIES_OFFSET {
            // Both entries are behind the offset already, and the listing must resume
            // exactly there rather than rewind to 3.
            return DotEntries {
                next: offset,
                complete: true,
            };
        }

        if offset == 0
            && visitor
                .visit(".", self.ino_impl(), InodeType::Dir, DOT_ENTRY_OFFSET)
                .is_err()
        {
            // `.` filled the buffer from offset 0; report no progress so the next call retries `.`.
            return DotEntries {
                next: offset,
                complete: false,
            };
        }
        if visitor
            .visit(
                "..",
                u64::from(dir.parent_inode()),
                InodeType::Dir,
                OWN_ENTRIES_OFFSET,
            )
            .is_err()
        {
            // `..` filled the buffer: advance to 1 if `.` just succeeded, or preserve `1..=2`.
            return DotEntries {
                next: if offset == 0 {
                    DOT_ENTRY_OFFSET
                } else {
                    offset
                },
                complete: false,
            };
        }

        DotEntries {
            next: OWN_ENTRIES_OFFSET,
            complete: true,
        }
    }
}

/// The result of visiting the synthesized `.` and `..` entries.
struct DotEntries {
    /// The external offset the listing has reached.
    next: usize,
    /// Whether both synthesized entries have been visited.
    complete: bool,
}

/// Validates the inode's xattr index, so a bad index fails at stat or open rather than at the
/// first getxattr.
fn validate_xattr_index(fs: &Squashfs, record: &InodeRecord) -> Result<()> {
    let context = fs.read_context();
    let Some(xattr_table) = fs.xattrs() else {
        return Ok(());
    };
    let Some(xattr_index) = record.xattr_index(context)? else {
        return Ok(());
    };
    xattr_table.lookup(xattr_index, context)?;
    Ok(())
}
