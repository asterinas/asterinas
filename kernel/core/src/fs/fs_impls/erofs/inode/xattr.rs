// SPDX-License-Identifier: MPL-2.0

//! On-demand initialization and scanning of an inode's extended attributes.
//!
//! [`Xattrs`] stores the local region's location and caches only shared indices.
//! Each query scans inline entries before shared entries, in their stored order.
//! Names and values are read through the metadata cache as the query needs them.
//!
//! Reference: <https://github.com/gregkh/linux/blob/v7.3.8/fs/erofs/xattr.c>

#![short_vis_path::add(erofs)]

use ostd::mm::{FallibleVmWrite, VmWriter};

use super::super::{
    meta::MetadataCache,
    ondisk::xattr::{self, RawXattrBodyHeader, RawXattrEntryHeader, ShortXattrNamespace},
    super_block::SuperBlock,
};
use crate::prelude::{Arc, Mutex, Pod, Result, Vec, VmReader, errno};

/// The location and lazily initialized shared indices of an inode's xattrs.
#[derive(Debug)]
pub(in erofs) struct Xattrs {
    /// Absolute image byte offset of the inode-local xattr region.
    start_bytes: usize,
    /// Byte length of the body header, shared indices, inline entries, and padding.
    ///
    /// Zero means the inode has no xattr region.
    local_size_bytes: usize,
    /// Shared indices cached after successful initialization.
    ///
    /// `None` represents an uninitialized state, including after a failed attempt.
    initialized: Mutex<Option<Arc<InitializedXattrs>>>,
}

impl Xattrs {
    /// Describes the local region without reading its contents.
    pub(super) fn new(start_bytes: usize, xattr_icount: u16) -> Self {
        Self {
            start_bytes,
            local_size_bytes: xattr::inline_xattr_size_bytes(xattr_icount),
            initialized: Mutex::new(None),
        }
    }

    /// Reads the first matching value, or returns its length for an empty writer.
    pub(in erofs) fn read(
        &self,
        cache: &MetadataCache,
        super_block: &SuperBlock,
        namespace: ShortXattrNamespace,
        suffix: &[u8],
        writer: &mut VmWriter,
    ) -> Result<usize> {
        if self.local_size_bytes == 0 {
            return Err(errno!(ENODATA));
        }
        let mut name_bytes = [0; u8::MAX as usize];
        let result = self.scan_entries(cache, super_block, |entry| {
            let name_len_bytes = usize::from(entry.header.name_len_bytes());
            if entry.header.name_index() != namespace.index() || name_len_bytes != suffix.len() {
                return Ok(None);
            }
            let name = &mut name_bytes[..name_len_bytes];
            if !name.is_empty() {
                cache.read(
                    entry.name_start_bytes,
                    &mut VmWriter::from(&mut *name).to_fallible(),
                )?;
            }
            if name != suffix {
                return Ok(None);
            }
            let value_len_bytes = usize::from(entry.header.value_size_bytes());
            if writer.avail() == 0 || value_len_bytes == 0 {
                return Ok(Some(value_len_bytes));
            }
            if writer.avail() < value_len_bytes {
                return Err(errno!(ERANGE));
            }
            writer.limit(value_len_bytes);
            cache.read(entry.name_start_bytes + name_len_bytes, writer)?;
            Ok(Some(value_len_bytes))
        })?;
        result.ok_or_else(|| errno!(ENODATA))
    }

    /// Lists visible names in stored order, or counts their bytes for an empty writer.
    pub(in erofs) fn list_names(
        &self,
        cache: &MetadataCache,
        super_block: &SuperBlock,
        can_list_fn: impl Fn(ShortXattrNamespace) -> bool,
        writer: &mut VmWriter,
    ) -> Result<usize> {
        if self.local_size_bytes == 0 {
            return Ok(0);
        }
        let count_only = writer.avail() == 0;
        let mut total_bytes = 0;
        self.scan_entries(cache, super_block, |entry| {
            let Some(namespace) = ShortXattrNamespace::from_index(entry.header.name_index()) else {
                return Ok(None);
            };
            if !can_list_fn(namespace) {
                return Ok(None);
            }
            let prefix = namespace.prefix().as_bytes();
            let name_len_bytes = usize::from(entry.header.name_len_bytes());
            let full_name_len_bytes = prefix.len() + name_len_bytes + 1;
            if !count_only {
                if writer.avail() < full_name_len_bytes {
                    return Err(errno!(ERANGE));
                }
                writer.write_fallible(&mut VmReader::from(prefix))?;
                if name_len_bytes != 0 {
                    {
                        let mut name_writer = writer.clone_exclusive();
                        name_writer.limit(name_len_bytes);
                        cache.read(entry.name_start_bytes, &mut name_writer)?;
                    }
                    writer.skip(name_len_bytes);
                }
                writer.write_fallible(&mut VmReader::from(&[0][..]))?;
            }
            total_bytes += full_name_len_bytes;
            Ok(None)
        })?;
        Ok(total_bytes)
    }

    pub(super) const fn local_size_bytes(&self) -> usize {
        self.local_size_bytes
    }

    /// Visits inline entries and then shared entries until a visitor returns a result.
    fn scan_entries(
        &self,
        cache: &MetadataCache,
        super_block: &SuperBlock,
        mut visit_fn: impl FnMut(Entry) -> Result<Option<usize>>,
    ) -> Result<Option<usize>> {
        let initialized = self.initialize(cache, super_block)?;
        let mut cursor_bytes = self.start_bytes
            + xattr::BODY_HEADER_SIZE_BYTES
            + initialized.shared_indices.len() * size_of::<u32>();
        let region_end_bytes = self.start_bytes + self.local_size_bytes;
        while cursor_bytes < region_end_bytes {
            let entry = read_entry(cache, cursor_bytes)?;
            let entry_size_bytes = xattr::aligned_entry_size_bytes(&entry.header);
            if entry_size_bytes > region_end_bytes - cursor_bytes {
                return Err(errno!(EUCLEAN));
            }
            if let Some(result) = visit_fn(entry)? {
                return Ok(Some(result));
            }
            cursor_bytes += entry_size_bytes;
        }
        let shared_start_bytes =
            super_block.xattr_blkaddr() as usize * super_block.block_size_bytes();
        for &index in &initialized.shared_indices {
            let entry = read_entry(
                cache,
                shared_start_bytes + index as usize * size_of::<u32>(),
            )?;
            if let Some(result) = visit_fn(entry)? {
                return Ok(Some(result));
            }
        }
        Ok(None)
    }

    /// Publishes shared indices after the complete array has been read successfully.
    fn initialize(
        &self,
        cache: &MetadataCache,
        super_block: &SuperBlock,
    ) -> Result<Arc<InitializedXattrs>> {
        let mut initialized = self.initialized.lock();
        if let Some(initialized) = initialized.as_ref() {
            return Ok(initialized.clone());
        }
        if self.local_size_bytes == xattr::BODY_HEADER_SIZE_BYTES {
            return Err(errno!(EOPNOTSUPP));
        }
        let mut header_bytes = [0; xattr::BODY_HEADER_SIZE_BYTES];
        cache.read(
            self.start_bytes,
            &mut VmWriter::from(&mut header_bytes[..]).to_fallible(),
        )?;
        let header = RawXattrBodyHeader::from_bytes(&header_bytes);
        let shared_count = usize::from(header.shared_count());
        let shared_indices_end_bytes =
            xattr::BODY_HEADER_SIZE_BYTES + shared_count * size_of::<u32>();
        if shared_indices_end_bytes > self.local_size_bytes {
            return Err(errno!(EUCLEAN));
        }
        if shared_count != 0 && super_block.has_metabox_xattrs() {
            return Err(errno!(EOPNOTSUPP));
        }
        let mut shared_indices = Vec::with_capacity(shared_count);
        for index in 0..shared_count {
            let mut index_bytes = [0; size_of::<u32>()];
            cache.read(
                self.start_bytes + xattr::BODY_HEADER_SIZE_BYTES + index * size_of::<u32>(),
                &mut VmWriter::from(&mut index_bytes[..]).to_fallible(),
            )?;
            shared_indices.push(u32::from_le_bytes(index_bytes));
        }
        let result = Arc::new(InitializedXattrs { shared_indices });
        *initialized = Some(result.clone());
        Ok(result)
    }
}

#[derive(Debug)]
struct InitializedXattrs {
    shared_indices: Vec<u32>,
}

struct Entry {
    header: RawXattrEntryHeader,
    name_start_bytes: usize,
}

fn read_entry(cache: &MetadataCache, start_bytes: usize) -> Result<Entry> {
    let mut header_bytes = [0; xattr::ENTRY_HEADER_SIZE_BYTES];
    cache.read(
        start_bytes,
        &mut VmWriter::from(&mut header_bytes[..]).to_fallible(),
    )?;
    Ok(Entry {
        header: RawXattrEntryHeader::from_bytes(&header_bytes),
        name_start_bytes: start_bytes + xattr::ENTRY_HEADER_SIZE_BYTES,
    })
}
