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
use crate::{
    fs::vfs::xattr::XATTR_NAME_MAX_LEN,
    prelude::{Arc, Result, RwMutex, VmReader, errno, vec},
};

/// The location and lazily initialized shared indices of an inode's xattrs.
#[derive(Debug)]
pub(in erofs) struct Xattrs {
    /// Absolute image byte offset of the inode-local xattr region.
    start_offset: usize,
    /// Byte length of the body header, shared indices, inline entries, and padding.
    ///
    /// Zero means the inode has no xattr region.
    local_size: usize,
    /// Shared indices cached after the first successful load.
    ///
    /// `None` means the shared indices have not yet been loaded (including after a failed attempt).
    shared_indices: RwMutex<Option<Arc<[u32]>>>,
}

impl Xattrs {
    /// Describes the local region without reading its contents.
    pub(super) fn new(start_offset: usize, xattr_icount: u16) -> Self {
        Self {
            start_offset,
            local_size: xattr::inline_xattr_size(xattr_icount),
            shared_indices: RwMutex::new(None),
        }
    }

    /// Reads the value of the first xattr matching `(namespace, name_suffix)` into `writer`,
    /// returning the value length in bytes.
    ///
    /// If `writer` has zero available space, this only queries and returns the value length
    /// without reading the value bytes.
    pub(in erofs) fn read(
        &self,
        cache: &MetadataCache,
        super_block: &SuperBlock,
        namespace: ShortXattrNamespace,
        name_suffix: &[u8],
        writer: &mut VmWriter,
    ) -> Result<usize> {
        if self.local_size == 0 {
            return Err(errno!(ENODATA));
        }

        let mut suffix_buf = [0; u8::MAX as usize];
        let matched_len =
            self.scan_entries(cache, super_block, |header, suffix_payload_offset| {
                // Fast-reject entries whose namespace or suffix length does not match.
                let suffix_len = usize::from(header.name_suffix_len());
                if header.name_prefix_index() != namespace.index()
                    || suffix_len != name_suffix.len()
                {
                    return Ok(None);
                }

                // Read and compare the stored name suffix.
                let entry_suffix = &mut suffix_buf[..suffix_len];
                if !entry_suffix.is_empty() {
                    cache.read_bytes(suffix_payload_offset, entry_suffix)?;
                }
                if entry_suffix != name_suffix {
                    return Ok(None);
                }

                // Size-query mode or empty value: return length without reading.
                let value_len = usize::from(header.value_size());
                if writer.avail() == 0 || value_len == 0 {
                    return Ok(Some(value_len));
                }
                if writer.avail() < value_len {
                    return Err(errno!(ERANGE));
                }

                // Copy the value payload (immediately following the name suffix) into `writer`.
                cache.read_to_writer(suffix_payload_offset + suffix_len, writer, value_len)?;
                Ok(Some(value_len))
            })?;

        matched_len.ok_or_else(|| errno!(ENODATA))
    }

    /// Lists visible xattr names as NUL-terminated strings in stored order, returning the total
    /// length in bytes.
    ///
    /// A size query validates the same names without writing them. Neither path reads values.
    pub(in erofs) fn list_names(
        &self,
        cache: &MetadataCache,
        super_block: &SuperBlock,
        can_list_fn: impl Fn(ShortXattrNamespace) -> bool,
        writer: &mut VmWriter,
    ) -> Result<usize> {
        if self.local_size == 0 {
            return Ok(0);
        }

        let query_size_only = writer.avail() == 0;
        let mut suffix_buf = [0; XATTR_NAME_MAX_LEN];
        let mut total_len = 0;
        self.scan_entries(cache, super_block, |header, suffix_payload_offset| {
            let Some(namespace) = ShortXattrNamespace::from_index(header.name_prefix_index())
            else {
                return Ok(None);
            };
            if !can_list_fn(namespace) {
                return Ok(None);
            }

            let prefix = namespace.prefix().as_bytes();
            let suffix_len = usize::from(header.name_suffix_len());
            let name_len = prefix.len() + suffix_len;
            if name_len > XATTR_NAME_MAX_LEN
                || (namespace == ShortXattrNamespace::DefaultAcl && suffix_len != 0)
            {
                return Err(errno!(EUCLEAN));
            }

            let suffix = &mut suffix_buf[..suffix_len];
            if !suffix.is_empty() {
                cache.read_bytes(suffix_payload_offset, suffix)?;
                if suffix.contains(&0) {
                    return Err(errno!(EUCLEAN));
                }
            }

            let full_name_len = name_len + 1;
            total_len += full_name_len;

            if query_size_only {
                return Ok(None);
            }

            if writer.avail() < full_name_len {
                return Err(errno!(ERANGE));
            }
            writer.write_fallible(&mut VmReader::from(prefix))?;
            if !suffix.is_empty() {
                writer.write_fallible(&mut VmReader::from(&*suffix))?;
            }
            writer.write_fallible(&mut VmReader::from(&[0][..]))?;
            Ok(None)
        })?;

        Ok(total_len)
    }

    pub(super) const fn local_size(&self) -> usize {
        self.local_size
    }

    /// Visits inline entries and then shared entries until a visitor returns a result.
    fn scan_entries(
        &self,
        cache: &MetadataCache,
        super_block: &SuperBlock,
        mut visit_fn: impl FnMut(RawXattrEntryHeader, usize) -> Result<Option<usize>>,
    ) -> Result<Option<usize>> {
        let shared_indices = self.load_shared_indices(cache, super_block)?;

        let mut local_entry_offset =
            self.start_offset + xattr::BODY_HEADER_SIZE + shared_indices.len() * size_of::<u32>();
        let end_offset = self.start_offset + self.local_size;
        while local_entry_offset < end_offset {
            let header = cache.read_val::<RawXattrEntryHeader>(local_entry_offset)?;
            let entry_size = header.aligned_entry_size();
            if entry_size > end_offset - local_entry_offset {
                return Err(errno!(EUCLEAN));
            }
            if let Some(result) = visit_fn(header, local_entry_offset + xattr::ENTRY_HEADER_SIZE)? {
                return Ok(Some(result));
            }
            local_entry_offset += entry_size;
        }

        let shared_area_offset = super_block.xattr_blkaddr() as usize * super_block.block_size();
        for &shared_idx in shared_indices.iter() {
            let shared_entry_offset = shared_area_offset + shared_idx as usize * size_of::<u32>();
            let header = cache.read_val::<RawXattrEntryHeader>(shared_entry_offset)?;
            if let Some(result) = visit_fn(header, shared_entry_offset + xattr::ENTRY_HEADER_SIZE)?
            {
                return Ok(Some(result));
            }
        }

        Ok(None)
    }

    /// Loads and caches the shared index array from the inode-local xattr header.
    fn load_shared_indices(
        &self,
        cache: &MetadataCache,
        super_block: &SuperBlock,
    ) -> Result<Arc<[u32]>> {
        if self.local_size == xattr::BODY_HEADER_SIZE {
            return Err(errno!(EOPNOTSUPP));
        }

        if let Some(shared_indices) = self.shared_indices.read().as_ref() {
            return Ok(shared_indices.clone());
        }

        let mut guard = self.shared_indices.write();
        if let Some(shared_indices) = guard.as_ref() {
            return Ok(shared_indices.clone());
        }

        let header = cache.read_val::<RawXattrBodyHeader>(self.start_offset)?;
        let shared_count = usize::from(header.shared_count());
        let shared_indices_end = xattr::BODY_HEADER_SIZE + shared_count * size_of::<u32>();
        if shared_indices_end > self.local_size {
            return Err(errno!(EUCLEAN));
        }
        if shared_count != 0 && super_block.has_metabox_xattrs() {
            return Err(errno!(EOPNOTSUPP));
        }

        let shared_indices: Arc<[u32]> = if shared_count == 0 {
            Arc::from([])
        } else {
            let mut raw_indices = vec![[0u8; size_of::<u32>()]; shared_count];
            cache.read_bytes(
                self.start_offset + xattr::BODY_HEADER_SIZE,
                raw_indices.as_flattened_mut(),
            )?;
            raw_indices.into_iter().map(u32::from_le_bytes).collect()
        };

        *guard = Some(shared_indices.clone());
        Ok(shared_indices)
    }
}
