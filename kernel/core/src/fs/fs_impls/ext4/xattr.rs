// SPDX-License-Identifier: MPL-2.0

//! External extended attributes shared by EXT2 and EXT4.
//!
//! Each inode stores the number of its external attribute block, or zero
//! if there is none. Each name consists of a namespace index and a suffix.
//! Values occupy the opposite end of the block from the sorted entry headers.
//!
//! ```text
//! +-------------------------+
//! | block header            |
//! | entry headers and names | v
//! | zero terminator         |
//! | free space              |
//! | attribute values        | ^
//! +-------------------------+
//! ```
//!
//! Names and values are padded to four-byte boundaries. A zero word marks
//! the end of the sorted entries.
//! Inline attributes and shared attribute blocks are not supported.
//!
//! Callers must not hold `Inode::inner` during xattr operations. After a
//! mutation, they must copy the current `Xattr::bid` into `InodeDesc.file_acl`
//! under the inode lock. See `inode` for the locking hierarchy.

use core::cmp::Ordering;

use super::{fs::Ext4, journal::MetadataUpdate, metadata::MetadataReader, prelude::*};
use crate::fs::vfs::xattr::{XattrName, XattrNamespace, XattrSetFlags};

const XATTR_NBLOCKS: usize = 1;
const XATTR_MAGIC: u32 = 0xEA02_0000;
const XATTR_ALIGN: usize = 4;
const XATTR_ROUND: usize = XATTR_ALIGN - 1;
const XATTR_HEADER_SIZE: usize = size_of::<XattrHeader>();
const XATTR_ENTRY_HEADER_SIZE: usize = size_of::<XattrEntry>();
const XATTR_TERMINATOR_SIZE: usize = size_of::<u32>();
const XATTR_ENTRY_VALUE_GAP: usize = XATTR_ALIGN;

/// External extended-attribute block state for one inode.
#[derive(Debug)]
pub(super) struct Xattr {
    block: RwMutex<XattrBlockState>,
    // Serialize mutations until the inode records the new block number.
    // Release the block guard before taking the inode lock.
    pub(super) mutation_lock: Mutex<()>,
}

impl Xattr {
    /// Creates a new xattr handle for the block referenced by `InodeDesc.file_acl`.
    pub(super) fn new(bid: Ext4Bid, allocation_goal: Ext4Bid) -> Self {
        Self {
            block: RwMutex::new(XattrBlockState {
                bid,
                dirty: false,
                allocation_goal,
            }),
            mutation_lock: Mutex::new(()),
        }
    }

    /// Returns the current xattr block number for `InodeDesc.file_acl`.
    pub(super) fn bid(&self) -> Ext4Bid {
        self.block.read().bid
    }

    /// Creates or replaces one extended attribute.
    ///
    /// Allocates an xattr block if the inode does not have one yet.
    pub(super) fn set_xattr(
        &self,
        update: &mut MetadataUpdate<'_>,
        entry: XattrEntryData,
        flags: XattrSetFlags,
    ) -> Result<()> {
        self.block.write().set_entry(update, entry, flags)
    }

    /// Reads one extended attribute value.
    ///
    /// When `vm_writer.avail() == 0`, returns the value length without copying
    /// bytes to userspace.
    pub(super) fn get_xattr(
        &self,
        fs: &Ext4,
        name: XattrName,
        vm_writer: &mut VmWriter,
    ) -> Result<usize> {
        let (target_index, target_name) = Self::parse_target_name(name)?;
        let entries = self.block.read().load(fs)?;
        XattrBlockState::get_entry(&entries, target_index, &target_name, vm_writer)
    }

    /// Lists extended-attribute names selected by `namespace`.
    ///
    /// When `list_writer.avail() == 0`, returns the required list size without
    /// copying bytes to userspace.
    pub(super) fn list_xattr(
        &self,
        fs: &Ext4,
        namespace: XattrNamespace,
        list_writer: &mut VmWriter,
    ) -> Result<usize> {
        let entries = self.block.read().load(fs)?;
        XattrBlockState::list_entries(&entries, namespace, list_writer)
    }

    /// Removes one extended attribute.
    ///
    /// Frees the xattr block if this was the last entry in it.
    pub(super) fn remove_xattr(
        &self,
        update: &mut MetadataUpdate<'_>,
        name: XattrName,
    ) -> Result<()> {
        let (target_index, target_name) = Self::parse_target_name(name)?;
        self.block
            .write()
            .remove_entry(update, target_index, &target_name)
    }

    /// Frees the external attribute block during final reclaim of an unlinked inode.
    pub(super) fn delete_xattr_block(&self, update: &mut MetadataUpdate<'_>) -> Result<()> {
        let mut block = self.block.write();
        if update.is_journaled() {
            block.load(update.fs)?;
        }
        block.free_block(update)
    }

    /// Writes the dirty xattr block back to disk.
    pub(super) fn sync(&self, fs: &Ext4) -> Result<()> {
        let mut block = self.block.write();
        if block.dirty {
            fs.write_metadata_pages(core::iter::once(block.bid))?;
            block.dirty = false;
        }
        Ok(())
    }

    /// Parses a VFS [`XattrName`] into the EXT `(name_index, name_suffix)` pair.
    fn parse_target_name(name: XattrName) -> Result<(XattrNameIndex, Vec<u8>)> {
        let name_index = XattrNameIndex::from(name.namespace());
        let stripped_name = name_index.strip_prefix(name.full_name())?;
        if stripped_name.len() > u8::MAX as usize {
            return Err(errno!(ERANGE, "xattr name is too long"));
        }
        Ok((name_index, stripped_name.as_bytes().to_vec()))
    }
}

/// An inode's reference to its external attribute block in the metadata cache.
#[derive(Debug)]
struct XattrBlockState {
    /// Physical block number recorded in the inode, or zero if absent.
    bid: Ext4Bid,
    /// Whether the inode must write the block back. Journaled edits leave this clear.
    dirty: bool,
    /// The first block of the owning inode's group.
    allocation_goal: Ext4Bid,
}

impl XattrBlockState {
    fn set_entry(
        &mut self,
        update: &mut MetadataUpdate<'_>,
        entry: XattrEntryData,
        flags: XattrSetFlags,
    ) -> Result<()> {
        let mut entries = self.load(update.fs)?;

        let (found_idx, insert_at) =
            Self::find_entry_position(&entries, entry.name_index, &entry.name);

        if found_idx.is_some() {
            if flags.contains(XattrSetFlags::CREATE_ONLY) {
                return Err(errno!(EEXIST, "the target xattr already exists"));
            }
        } else if flags.contains(XattrSetFlags::REPLACE_ONLY) {
            return Err(errno!(ENODATA, "the target xattr does not exist"));
        }

        // Check the final layout before allocating or overwriting a page.
        let used = entries
            .iter()
            .enumerate()
            .filter(|(idx, _)| Some(*idx) != found_idx)
            .map(|(_, entry)| entry.storage_size())
            .sum::<usize>();
        if XATTR_HEADER_SIZE + used + entry.storage_size() + XATTR_ENTRY_VALUE_GAP > BLOCK_SIZE {
            return Err(errno!(ENOSPC, "insufficient xattr block space"));
        }
        if let Some(idx) = found_idx {
            entries[idx] = entry;
        } else {
            entries.insert(insert_at, entry);
        }

        self.store(update, &entries)
    }

    fn get_entry(
        entries: &[XattrEntryData],
        target_index: XattrNameIndex,
        target_name: &[u8],
        vm_writer: &mut VmWriter,
    ) -> Result<usize> {
        let (found_idx, _) = Self::find_entry_position(entries, target_index, target_name);
        let idx = found_idx.ok_or_else(|| errno!(ENODATA, "the target xattr does not exist"))?;
        let value = entries[idx].value.as_slice();

        if vm_writer.avail() == 0 {
            return Ok(value.len());
        }
        if value.len() > vm_writer.avail() {
            return Err(errno!(ERANGE, "the xattr value buffer is too small"));
        }

        vm_writer.write_fallible(&mut VmReader::from(value))?;
        Ok(value.len())
    }

    fn remove_entry(
        &mut self,
        update: &mut MetadataUpdate<'_>,
        target_index: XattrNameIndex,
        target_name: &[u8],
    ) -> Result<()> {
        let mut entries = self.load(update.fs)?;

        let (found_idx, _) = Self::find_entry_position(&entries, target_index, target_name);
        let Some(found_idx) = found_idx else {
            return Err(errno!(ENODATA, "the target xattr does not exist"));
        };
        if entries.len() == 1 {
            return self.free_block(update);
        }
        entries.remove(found_idx);
        self.store(update, &entries)
    }

    // TODO: The VFS `Inode::list_xattr` trait passes a single namespace,
    // but `sys_listxattr` only queries one namespace (Trusted for root,
    // User otherwise), which is wrong — Linux returns all visible
    // namespaces.  As a workaround we replicate the old ext2 behavior:
    // when the caller passes User, list only user.* entries; otherwise
    // list all entries (matching root visibility in Linux).  The proper
    // fix is to enumerate all visible namespaces in the syscall layer
    // (see `kernel/core/src/syscall/listxattr.rs`).
    fn list_entries(
        entries: &[XattrEntryData],
        namespace: XattrNamespace,
        list_writer: &mut VmWriter,
    ) -> Result<usize> {
        let buffer_size = list_writer.avail();
        let mut total_list_size = 0usize;
        let mut remaining_size = buffer_size;

        for entry in entries {
            if namespace == XattrNamespace::User
                && entry.name_index.namespace() != XattrNamespace::User
            {
                continue;
            }

            let prefix = entry.name_index.prefix().as_bytes();
            let list_entry_size = prefix.len() + entry.name.len() + 1;
            total_list_size += list_entry_size;

            if buffer_size > 0 {
                if list_entry_size > remaining_size {
                    return Err(errno!(ERANGE, "the xattr list buffer is too small"));
                }
                list_writer.write_fallible(&mut VmReader::from(prefix))?;
                list_writer.write_fallible(&mut VmReader::from(entry.name.as_slice()))?;
                list_writer.write_fallible(&mut VmReader::from(&[0u8][..]))?;
                remaining_size -= list_entry_size;
            }
        }

        if buffer_size > 0 {
            Ok(buffer_size - remaining_size)
        } else {
            Ok(total_list_size)
        }
    }

    /// Finds the position of an entry key in the sorted entry list.
    fn find_entry_position(
        entries: &[XattrEntryData],
        target_index: XattrNameIndex,
        target_name: &[u8],
    ) -> (Option<usize>, usize) {
        let mut found_idx = None;
        let mut insert_at = entries.len();

        for (idx, entry) in entries.iter().enumerate() {
            match cmp_entry_key(entry.name_index, &entry.name, target_index, target_name) {
                Ordering::Less => continue,
                Ordering::Equal => {
                    found_idx = Some(idx);
                    insert_at = idx;
                    break;
                }
                Ordering::Greater => {
                    insert_at = idx;
                    break;
                }
            }
        }

        (found_idx, insert_at)
    }

    fn load(&self, fs: &Ext4) -> Result<Vec<XattrEntryData>> {
        if self.bid == 0 {
            return Ok(Vec::new());
        }
        fs.validate_data_range(self.bid, 1)?;
        let page = fs.lock_metadata_page(self.bid)?;
        Self::validate_block(&*page)?;
        if fs.super_block().has_journal() && page.read_val::<XattrHeader>(0)?.ref_count != 1 {
            return Err(errno!(EOPNOTSUPP, "shared xattr block"));
        }
        Self::parse_entries_from_block(&*page)
    }

    fn store(&mut self, update: &mut MetadataUpdate<'_>, entries: &[XattrEntryData]) -> Result<()> {
        let (bid, page) = if self.bid == 0 {
            let bid = update.alloc_blocks(1, self.allocation_goal)?.start;
            (bid, update.fs.lock_new_metadata_page(bid))
        } else {
            (self.bid, update.fs.lock_metadata_page(self.bid))
        };
        let journaled = update.is_journaled();
        let result = page.and_then(|page| {
            update.edit(&page, |page| {
                // The previous transaction may still need the old layout.
                if self.bid != 0 {
                    page.fill_zeros(0, BLOCK_SIZE)?;
                }
                if !journaled {
                    page.set_managed_dirty();
                }
                Self::write_entries(entries, &**page)
            })?
        });
        if let Err(error) = result {
            if let Some(mount) = update.fs.journal.get() {
                mount.abort();
            } else if self.bid == 0 {
                update.retire_metadata_block(bid)?;
                update.free_blocks(bid, 1)?;
            }
            return Err(error);
        }
        self.bid = bid;
        self.dirty = !journaled;
        Ok(())
    }

    fn free_block(&mut self, update: &mut MetadataUpdate<'_>) -> Result<()> {
        if self.bid != 0 {
            update.retire_metadata_block(self.bid)?;
            update.free_blocks(self.bid, 1)?;
            self.bid = 0;
            self.dirty = false;
        }
        Ok(())
    }

    /// Serializes the xattr block into its on-disk layout.
    ///
    /// The block contains an `XattrHeader`, raw `XattrEntry` records with
    /// inline names, value bytes packed from the end of the block, and a
    /// terminator entry.
    fn write_entries(entries: &[XattrEntryData], block: &impl VmIo) -> Result<()> {
        const BLOCK_HASH_SHIFT: u32 = 16;
        let mut block_hash = Some(0u32);
        let mut entry_cursor = XATTR_HEADER_SIZE;
        let mut value_cursor = BLOCK_SIZE;

        for entry in entries {
            let entry_padded_size = xattr_entry_len(entry.name.len());
            let value_padded_size = xattr_value_size(entry.value.len());

            value_cursor = value_cursor
                .checked_sub(value_padded_size)
                .ok_or_else(|| errno!(ENOSPC, "insufficient xattr value space"))?;

            if entry_cursor + entry_padded_size + XATTR_ENTRY_VALUE_GAP > value_cursor {
                return Err(errno!(ENOSPC, "xattr entry/value regions overlap"));
            }

            if !entry.value.is_empty() {
                block.write_bytes(value_cursor, &entry.value)?;
            }

            let raw_entry = XattrEntry {
                name_len: entry.name.len() as u8,
                name_index: entry.name_index as u8,
                value_offset: if entry.value.is_empty() {
                    0
                } else {
                    value_cursor as u16
                },
                value_block: 0,
                value_len: entry.value.len() as u32,
                hash: entry.hash(),
            };
            // A zero entry hash disables sharing for the entire block, even
            // if subsequent entries have nonzero hashes.
            if raw_entry.hash == 0 {
                block_hash = None;
            } else if let Some(hash) = &mut block_hash {
                *hash = hash.rotate_left(BLOCK_HASH_SHIFT) ^ raw_entry.hash;
            }
            block.write_val(entry_cursor, &raw_entry)?;

            let name_offset = entry_cursor + XATTR_ENTRY_HEADER_SIZE;
            block.write_bytes(name_offset, &entry.name)?;

            entry_cursor += entry_padded_size;
        }

        block.write_val(entry_cursor, &0u32)?;

        let header = XattrHeader {
            magic: XATTR_MAGIC,
            ref_count: 1,
            nblocks: XATTR_NBLOCKS as u32,
            hash: block_hash.unwrap_or(0),
            reserved: [0u32; 4],
        };
        block.write_val(0, &header)?;
        Ok(())
    }

    fn validate_header(block_buf: &impl VmIo) -> Result<()> {
        let header = block_buf.read_val::<XattrHeader>(0)?;
        if header.magic != XATTR_MAGIC || header.nblocks != XATTR_NBLOCKS as u32 {
            return Err(errno!(EIO, "invalid xattr header"));
        }
        Ok(())
    }

    fn validate_entry(entry: &XattrEntry, offset: usize) -> Result<()> {
        let entry_len = xattr_entry_len(entry.name_len as usize);
        let next_entry_offset = offset + entry_len;
        if next_entry_offset >= BLOCK_SIZE {
            return Err(errno!(EIO, "xattr entry overflows block"));
        }
        if entry.value_block != 0 {
            return Err(errno!(EIO, "xattr external value blocks are not supported"));
        }

        let value_size = entry.value_len as usize;
        let value_offset = entry.value_offset as usize;
        if value_size > BLOCK_SIZE {
            return Err(errno!(EIO, "xattr value range is out of block bounds"));
        }
        let value_end = value_offset + value_size;
        if value_end > BLOCK_SIZE {
            return Err(errno!(EIO, "xattr value range is out of block bounds"));
        }
        Ok(())
    }

    fn validate_block(block_buf: &impl VmIo) -> Result<()> {
        Self::validate_header(block_buf)?;

        let mut offset = XATTR_HEADER_SIZE;
        loop {
            if offset + XATTR_TERMINATOR_SIZE > BLOCK_SIZE {
                return Err(errno!(EIO, "xattr entry terminator is missing"));
            }

            let marker = block_buf.read_val::<u32>(offset)?;
            if marker == 0 {
                return Ok(());
            }

            let entry = block_buf.read_val::<XattrEntry>(offset)?;
            let _ = XattrNameIndex::try_from(entry.name_index)
                .map_err(|_| errno!(EIO, "invalid xattr name index on disk"))?;
            Self::validate_entry(&entry, offset)?;
            offset += xattr_entry_len(entry.name_len as usize);
        }
    }

    fn parse_entries_from_block(block_buf: &impl VmIo) -> Result<Vec<XattrEntryData>> {
        let mut entries: Vec<XattrEntryData> = Vec::new();
        let mut offset = XATTR_HEADER_SIZE;
        loop {
            if offset + XATTR_TERMINATOR_SIZE > BLOCK_SIZE {
                return Err(errno!(EIO, "xattr entry terminator is missing"));
            }

            let marker = block_buf.read_val::<u32>(offset)?;
            if marker == 0 {
                break;
            }

            let entry = block_buf.read_val::<XattrEntry>(offset)?;
            let name_index = XattrNameIndex::try_from(entry.name_index)
                .map_err(|_| errno!(EIO, "invalid xattr name index on disk"))?;
            Self::validate_entry(&entry, offset)?;

            let name_len = entry.name_len as usize;
            let mut name = vec![0u8; name_len];
            block_buf.read_bytes(offset + XATTR_ENTRY_HEADER_SIZE, &mut name)?;

            // Entries must be strictly sorted by their key.
            if let Some(prev_entry) = entries.last() {
                let ordering =
                    cmp_entry_key(prev_entry.name_index, &prev_entry.name, name_index, &name);
                if ordering != Ordering::Less {
                    return Err(errno!(EIO, "xattr entries are not strictly sorted"));
                }
            }

            let value_len = entry.value_len as usize;
            let mut value = vec![0u8; value_len];
            if value_len > 0 {
                block_buf.read_bytes(entry.value_offset as usize, &mut value)?;
            }

            entries.push(XattrEntryData {
                name_index,
                name,
                value,
            });

            offset += xattr_entry_len(name_len);
        }

        Ok(entries)
    }
}
/// The EXT xattr namespace index stored in `name_index`.
///
/// Determines the namespace prefix prepended to the attribute name
/// (e.g., `user.`, `security.`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, TryFromInt)]
enum XattrNameIndex {
    User = 1,
    PosixAclAccess = 2,
    PosixAclDefault = 3,
    Trusted = 4,
    Lustre = 5,
    Security = 6,
}

impl From<XattrNamespace> for XattrNameIndex {
    fn from(namespace: XattrNamespace) -> Self {
        match namespace {
            XattrNamespace::User => Self::User,
            XattrNamespace::Trusted => Self::Trusted,
            XattrNamespace::Security => Self::Security,
            XattrNamespace::System => {
                // TODO: POSIX ACL xattrs are not implemented yet.
                Self::PosixAclAccess
            }
        }
    }
}

impl XattrNameIndex {
    /// Returns the namespace prefix string (e.g. `"user."`).
    pub(super) fn prefix(self) -> &'static str {
        match self {
            Self::User => "user.",
            Self::PosixAclAccess => "system.posix_acl_access.",
            Self::PosixAclDefault => "system.posix_acl_default.",
            Self::Trusted => "trusted.",
            Self::Lustre => "lustre.",
            Self::Security => "security.",
        }
    }

    /// Strips the namespace prefix from `full_name` and returns the remainder.
    pub(super) fn strip_prefix(self, full_name: &str) -> Result<&str> {
        full_name.strip_prefix(self.prefix()).ok_or_else(|| {
            errno!(
                EINVAL,
                "xattr name does not match namespace-specific prefix",
            )
        })
    }

    /// Maps the on-disk `name_index` byte back to a VFS [`XattrNamespace`].
    fn namespace(self) -> XattrNamespace {
        match self {
            Self::User => XattrNamespace::User,
            Self::Trusted => XattrNamespace::Trusted,
            Self::Security => XattrNamespace::Security,
            Self::PosixAclAccess | Self::PosixAclDefault | Self::Lustre => XattrNamespace::System,
        }
    }
}

/// An owned attribute name and value used for lookup and mutation.
#[derive(Clone, Debug)]
pub(super) struct XattrEntryData {
    name_index: XattrNameIndex,
    name: Vec<u8>,
    value: Vec<u8>,
}

impl XattrEntryData {
    /// Copies an attribute into kernel memory before journal admission.
    pub(super) fn from_reader(name: XattrName, reader: &mut VmReader) -> Result<Self> {
        let (name_index, name) = Xattr::parse_target_name(name)?;
        if reader.remain() > BLOCK_SIZE {
            return Err(errno!(ERANGE, "xattr value is too large"));
        }

        let mut value = vec![0u8; reader.remain()];
        reader.read_fallible(&mut VmWriter::from(value.as_mut_slice()))?;
        Ok(Self {
            name_index,
            name,
            value,
        })
    }

    fn storage_size(&self) -> usize {
        xattr_entry_len(self.name.len()) + xattr_value_size(self.value.len())
    }

    /// Computes the on-disk hash of an external attribute entry.
    ///
    /// Filesystem checkers validate this hash even for unshared blocks.
    ///
    /// Reference: <https://docs.kernel.org/filesystems/ext4/attributes.html>
    fn hash(&self) -> u32 {
        const NAME_HASH_SHIFT: u32 = 5;
        const VALUE_HASH_SHIFT: u32 = 16;

        let mut hash = 0u32;
        for &byte in &self.name {
            hash = hash.rotate_left(NAME_HASH_SHIFT) ^ u32::from(byte);
        }
        for chunk in self.value.chunks(size_of::<u32>()) {
            let mut word = [0; size_of::<u32>()];
            word[..chunk.len()].copy_from_slice(chunk);
            hash = hash.rotate_left(VALUE_HASH_SHIFT) ^ u32::from_le_bytes(word);
        }
        hash
    }
}

/// On-disk header of an EXT extended-attribute block (32 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
struct XattrHeader {
    magic: u32,
    // TODO: support block_sharing, currently the `ref_count` is always 1
    ref_count: u32,
    nblocks: u32,
    hash: u32,
    reserved: [u32; 4],
}

/// On-disk extended-attribute entry header.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
struct XattrEntry {
    name_len: u8,
    name_index: u8,
    value_offset: u16,
    value_block: u32,
    value_len: u32,
    hash: u32,
}

fn xattr_entry_len(name_len: usize) -> usize {
    (name_len + XATTR_ENTRY_HEADER_SIZE + XATTR_ROUND) & !XATTR_ROUND
}

fn xattr_value_size(size: usize) -> usize {
    (size + XATTR_ROUND) & !XATTR_ROUND
}

/// Compares attribute keys in the order required by external blocks.
///
/// Keys sort first by namespace index, then by suffix length in bytes,
/// then lexicographically by the suffix bytes.
///
/// Reference: <https://docs.kernel.org/filesystems/ext4/attributes.html>
fn cmp_entry_key(
    lhs_index: XattrNameIndex,
    lhs_name: &[u8],
    rhs_index: XattrNameIndex,
    rhs_name: &[u8],
) -> Ordering {
    (lhs_index as u8)
        .cmp(&(rhs_index as u8))
        .then(lhs_name.len().cmp(&rhs_name.len()))
        .then(lhs_name.cmp(rhs_name))
}
