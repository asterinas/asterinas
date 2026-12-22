// SPDX-License-Identifier: MPL-2.0

//! Listing and fetching one inode's extended attributes from the xattr data area.
//!
//! An inode names a group through the xattr id table; the group's records follow each other
//! in the data area until its entry count is used up, with no separator.
//! This module walks that run twice, once to list names and once to find one name's value,
//! reading through [`MetadataReader`] and keeping no name or value after the call.
//! The count is the only bound: a count past the records runs to the chain's end, where the
//! read fails with EIO.
//!
//! # The xattr id table
//!
//! An inode names its attributes by an index into this table.
//! A 16-byte header states the xattr data area's position and the entry count, then an
//! array of 8-byte absolute positions names the metadata blocks that hold the sixteen-byte
//! id entries, `METADATA_BLOCK_SIZE / size_of::<XattrIdEntry>()` to a block.
//! A superblock position of `NO_TABLE_START` means no table.
//! Loading checks the header and index against each other and the image's stored length
//! before any entry is read.

#![short_vis_path::add(squashfs)]

use alloc::vec::Vec;

use super::super::{
    super::format::{
        block::METADATA_BLOCK_SIZE,
        metadata_ref::MetadataRef,
        superblock::{ImageOffset, NO_TABLE_START},
        xattr::{
            XATTR_SECURITY_PREFIX, XATTR_TRUSTED_PREFIX, XattrEntryHeader, XattrIdEntry,
            XattrIdTableHeader, XattrRef, XattrValueHeader,
        },
    },
    Image, ReadContext,
    metadata::MetadataReader,
};
use crate::prelude::*;

/// The bytes one index position of the xattr id table occupies on the image.
const XATTR_INDEX_ENTRY_SIZE: usize = size_of::<ImageOffset>();

/// How many id entries one metadata block holds.
const XATTR_ID_ENTRIES_PER_BLOCK: usize = METADATA_BLOCK_SIZE / size_of::<XattrIdEntry>();

/// The first value length that no longer fits the `int` the VFS returns.
///
/// The limit guards the return conversion rather than the format, whose stored length is a
/// 32-bit field.
const XATTR_VALUE_LEN_LIMIT: usize = 1 << 31;

/// The chunk every stored-byte copy reads through.
const STORED_COPY_CHUNK: usize = 512;

/// The xattr id table: where each inode's group of extended attributes begins.
///
/// Loading reads the header and the block positions once; a lookup walks the one block that
/// holds the inode's id entry.
pub(in squashfs) struct XattrIdTable {
    /// The positions of the metadata blocks that hold the id entries, in image order.
    index: Vec<ImageOffset>,
    /// Always `index[0]`: cached at load so `lookup` needs no `expect`, and it
    /// bounds the xattr data area.
    first_block: ImageOffset,
    /// The xattr data area's absolute start, which out-of-line values count from.
    xattr_table_start: ImageOffset,
    /// How many id entries the table holds, one per inode with extended attributes.
    xattr_ids: u32,
}

impl XattrIdTable {
    /// Reads the xattr id table at mount: the header, then the positions of the blocks that
    /// hold the id entries.
    ///
    /// A superblock position of `NO_TABLE_START` yields `None`.
    /// The positions must lie before the table and at most one stored block apart, and the
    /// index must end at the image's stored length, so no later read can leave the image.
    pub(in squashfs) fn load(image: &Image) -> Result<Option<Self>> {
        let super_block = image.super_block();
        let table_start = super_block.xattr_id_table_start();
        if table_start == NO_TABLE_START {
            return Ok(None);
        }

        let mut header_bytes = [0u8; size_of::<XattrIdTableHeader>()];
        image.read_exact_at(table_start, &mut header_bytes)?;
        let header = XattrIdTableHeader::decode(&header_bytes)
            .ok_or_else(|| errno!(EINVAL, "the xattr id table header states no id entry"))?;
        let xattr_table_start = header.xattr_table_start();
        let xattr_ids = header.xattr_ids();

        // One index position per block of 16-byte id entries; the multiplication is 64-bit
        // so a large id count cannot wrap before the length is checked.
        let id_entry_size = u64::try_from(size_of::<XattrIdEntry>())
            .expect("an id entry's size in bytes fits the image's offset type");
        let metadata_block_size = u64::try_from(METADATA_BLOCK_SIZE)
            .expect("a metadata block's size in bytes fits the image's offset type");
        let id_bytes = u64::from(xattr_ids) * id_entry_size;
        let block_count = usize::try_from(id_bytes.div_ceil(metadata_block_size))
            .expect("one index position per metadata block fits usize");
        let index_len = block_count * XATTR_INDEX_ENTRY_SIZE;

        let index_start = table_start
            .checked_add(
                u64::try_from(size_of::<XattrIdTableHeader>())
                    .expect("the header's size in bytes fits the image's offset type"),
            )
            .expect("the header read leaves the index inside the image");
        let index_len_u64 = u64::try_from(index_len)
            .expect("the index length in bytes fits the image's offset type");
        if index_start.checked_add(index_len_u64) != Some(super_block.stored_bytes()) {
            return Err(errno!(
                EINVAL,
                "the xattr id index does not reach the image's stored length"
            ));
        }

        let index = super::read_offset_index(image, index_start, block_count)?;
        super::validate_block_index(&index, table_start)?;
        let first_block = *index
            .first()
            .expect("a table with id entries has at least one index position");
        if xattr_table_start >= first_block {
            return Err(errno!(
                EINVAL,
                "the xattr data area does not start before the first id block"
            ));
        }

        Ok(Some(Self {
            index,
            first_block,
            xattr_table_start,
            xattr_ids,
        }))
    }

    /// Finds the group of extended attributes that an inode's xattr index names.
    ///
    /// The index is bounds-checked against the header's count, and the group's reference must
    /// land in the xattr data area before the first id block.
    pub(in squashfs) fn lookup(
        &self,
        xattr_index: u32,
        context: ReadContext<'_>,
    ) -> Result<XattrGroup> {
        if xattr_index >= self.xattr_ids {
            return Err(errno!(
                EINVAL,
                "the xattr index is past the id table's count"
            ));
        }

        let id_index = usize::try_from(xattr_index).expect("an xattr index fits usize");
        let block_position = *self
            .index
            .get(id_index / XATTR_ID_ENTRIES_PER_BLOCK)
            .expect("an xattr index below the count names a loaded block");
        let in_block_offset = (id_index % XATTR_ID_ENTRIES_PER_BLOCK) * size_of::<XattrIdEntry>();
        let entry_position = MetadataRef::new(block_position, in_block_offset)
            .expect("an id entry offset is below the decoded block");

        let mut entry_bytes = [0u8; size_of::<XattrIdEntry>()];
        MetadataReader::read_at(context, entry_position, &mut entry_bytes)?;
        let entry = XattrIdEntry::decode(&entry_bytes).expect("an id entry is sixteen bytes");

        let entry_list_position = entry
            .xattr()
            .to_metadata_ref(self.xattr_table_start)
            .ok_or_else(|| errno!(EIO, "the xattr reference does not resolve"))?;
        if entry_list_position.block_position() < self.xattr_table_start
            || entry_list_position.block_position() >= self.first_block
        {
            return Err(errno!(
                EINVAL,
                "the xattr reference does not point into the xattr data area"
            ));
        }

        Ok(XattrGroup {
            entry_list_position,
            xattr_table_start: self.xattr_table_start,
            entry_count: entry.entry_count(),
            stored_xattr_len: entry.stored_xattr_len(),
        })
    }
}

/// One inode's run of xattr records in the data area.
#[derive(Clone, Copy, Debug)]
pub(in squashfs) struct XattrGroup {
    entry_list_position: MetadataRef,
    /// The xattr data area's absolute start, which out-of-line references count from.
    xattr_table_start: ImageOffset,
    entry_count: u32,
    stored_xattr_len: u32,
}

impl XattrGroup {
    /// Returns the stored byte length of the group's records, which counts toward the inode's
    /// allocated sectors.
    pub(in squashfs) fn stored_xattr_len(&self) -> u32 {
        self.stored_xattr_len
    }

    fn entry_list_position(&self) -> MetadataRef {
        self.entry_list_position
    }

    /// Returns the xattr data area's absolute start.
    fn xattr_table_start(&self) -> ImageOffset {
        self.xattr_table_start
    }

    fn entry_count(&self) -> u32 {
        self.entry_count
    }
}

/// The namespace decision a listing applies: which prefixes it makes visible.
///
/// It keeps the namespace decision above this layer: the VFS passes one namespace
/// per call, and a caller without `CAP_SYS_ADMIN` must not see `trusted.*`.
#[derive(Clone, Copy, Debug)]
pub(in squashfs) enum XattrVisibility {
    /// The visible namespaces when `trusted.*` is withheld: `user.*` and `security.*`.
    User,
    /// Every namespace is visible.
    Trusted,
    /// Only `security.*` (disk prefix 2) is visible.
    Security,
}

/// A walk over one inode's xattr group for a listing or a single value, borrowing the mount's
/// metadata read path for one call, so no name or value outlives the call.
pub(in squashfs) struct XattrGroupReader<'a> {
    group: XattrGroup,
    context: ReadContext<'a>,
}

impl<'a> XattrGroupReader<'a> {
    /// Binds one group to the mount's read path.
    pub(in squashfs) fn new(group: XattrGroup, context: ReadContext<'a>) -> Self {
        Self { group, context }
    }

    /// Lists the names visible under `visibility` and returns the bytes written.
    ///
    /// `User` hides `trusted.*`, `Trusted` keeps every prefix, and `Security` keeps only
    /// `security.*`.
    ///
    /// A writer with no space at the start of the call receives nothing and the
    /// return value is the total length the names need; any other writer too small
    /// for the next name fails with `ERANGE` before that name is written.
    pub(in squashfs) fn list(
        &self,
        visibility: XattrVisibility,
        writer: &mut VmWriter,
    ) -> Result<usize> {
        let size_query = writer.avail() == 0;
        let mut reader = MetadataReader::new(self.context, self.group.entry_list_position());
        let mut total = 0;

        for _ in 0..self.group.entry_count() {
            let header = Self::next_entry_header(&mut reader)?;
            let name = Self::next_entry_name(&mut reader, &header)?;

            if let Some(prefix) = header.prefix_name().filter(|_| !header.has_reserved_bits())
                && match visibility {
                    XattrVisibility::User => prefix != XATTR_TRUSTED_PREFIX,
                    XattrVisibility::Trusted => true,
                    XattrVisibility::Security => prefix == XATTR_SECURITY_PREFIX,
                }
            {
                let needed = prefix.len() + name.len() + 1;
                if size_query {
                    total += needed;
                } else if needed > writer.avail() {
                    return Err(errno!(ERANGE, "the xattr list buffer is too small"));
                } else {
                    writer.write_fallible(&mut VmReader::from(prefix.as_bytes()))?;
                    writer.write_fallible(&mut VmReader::from(name.as_slice()))?;
                    writer.write_val(&0u8)?;
                    total += needed;
                }
            }

            // Both the skipped and the visible entries consume the value, or the next
            // entry would start inside it.
            let value_header = Self::next_value_header(&mut reader)?;
            reader.skip(value_header.stored_value_len())?;
        }

        Ok(total)
    }

    /// Writes one attribute's value and returns its length.
    ///
    /// A writer with no space receives nothing and the return value is the value's
    /// length; a writer too small for the value fails with `ERANGE`.
    pub(in squashfs) fn get(&self, full_name: &str, writer: &mut VmWriter) -> Result<usize> {
        // The VFS hands over a full name whose first component is the prefix.
        let prefix_len = full_name.find('.').map_or(full_name.len(), |dot| dot + 1);
        let (prefix, bare_name) = full_name.split_at(prefix_len);

        let mut reader = MetadataReader::new(self.context, self.group.entry_list_position());

        for _ in 0..self.group.entry_count() {
            let header = Self::next_entry_header(&mut reader)?;
            let name = Self::next_entry_name(&mut reader, &header)?;
            let value_header = Self::next_value_header(&mut reader)?;

            // The reserved bits do not hide an entry from this walk; only the prefix
            // and the bare name are compared.
            let matched =
                header.prefix_name() == Some(prefix) && name.as_slice() == bare_name.as_bytes();
            if !matched {
                reader.skip(value_header.stored_value_len())?;
                continue;
            }

            let (value_position, value_len) = if header.is_out_of_line() {
                let reference: XattrRef = reader.read_val()?;
                let position = reference
                    .to_metadata_ref(self.group.xattr_table_start())
                    .ok_or_else(|| errno!(EIO, "the out-of-line reference does not resolve"))?;

                let mut value_reader = MetadataReader::new(self.context, position);
                let value_header = Self::next_value_header(&mut value_reader)?;
                (value_reader.position(), value_header.stored_value_len())
            } else {
                (reader.position(), value_header.stored_value_len())
            };

            if value_len >= XATTR_VALUE_LEN_LIMIT {
                return Err(errno!(EIO, "the xattr value does not fit an int"));
            }
            if writer.avail() == 0 {
                return Ok(value_len);
            }
            if value_len > writer.avail() {
                return Err(errno!(ERANGE, "the xattr value buffer is too small"));
            }

            let mut value_reader = MetadataReader::new(self.context, value_position);
            copy_stored_bytes(&mut value_reader, writer, value_len)?;
            return Ok(value_len);
        }

        Err(errno!(ENODATA, "the attribute is not in the group"))
    }

    /// Reads the next attribute's entry header.
    fn next_entry_header(reader: &mut MetadataReader<'_>) -> Result<XattrEntryHeader> {
        reader.read_val()
    }

    /// Reads the next attribute's stored name bytes.
    fn next_entry_name(
        reader: &mut MetadataReader<'_>,
        header: &XattrEntryHeader,
    ) -> Result<Vec<u8>> {
        let mut name = vec![0u8; header.stored_name_len()];
        reader.read_exact(&mut name)?;
        Ok(name)
    }

    /// Reads the next value header.
    fn next_value_header(reader: &mut MetadataReader<'_>) -> Result<XattrValueHeader> {
        reader.read_val()
    }
}

/// Copies `len` stored bytes from `reader` into `writer` in `STORED_COPY_CHUNK`-byte chunks.
///
/// A value length is 32 bits and may reach 4 GiB, so it never sizes an allocation; a name
/// length is 16 bits and bounded by the entry header, so it may.
fn copy_stored_bytes(
    reader: &mut MetadataReader<'_>,
    writer: &mut VmWriter<'_>,
    len: usize,
) -> Result<()> {
    let mut chunk = [0u8; STORED_COPY_CHUNK];
    let mut remaining = len;
    while remaining > 0 {
        let take = remaining.min(STORED_COPY_CHUNK);
        reader.read_exact(&mut chunk[..take])?;
        writer.write_fallible(&mut VmReader::from(&chunk[..take]))?;
        remaining -= take;
    }
    Ok(())
}
