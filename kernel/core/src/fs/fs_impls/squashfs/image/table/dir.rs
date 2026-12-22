// SPDX-License-Identifier: MPL-2.0

//! Walking a directory's content into entries.
//!
//! A directory's content is a byte range of the directory table starting at the position
//! the inode states; an index may move that start forward to a later directory header.

#![short_vis_path::add(squashfs)]

use ostd::mm::VmIo;

use super::super::{
    super::format::{
        DirectReadRecord,
        block::METADATA_BLOCK_SIZE,
        dir::{
            DirEntryHeader, DirHeader, DirIndexEntryHeader, MAX_ENTRIES_PER_HEADER, MAX_NAME_LEN,
        },
        inode::{DirInode, InodeKind, InodeRef, LDirInode, MAX_DIR_ENTRY_TYPE},
        metadata_ref::MetadataRef,
    },
    ReadContext,
    metadata::MetadataReader,
};
use crate::{prelude::*, vm::page_cache::PageCache};

/// The external offset of the synthesized `.` entry, which the walk reports when it visits it.
pub(in squashfs) const DOT_ENTRY_OFFSET: usize = 1;

/// The external offset just past the two synthesized entries, where the image's own entries
/// begin.
pub(in squashfs) const OWN_ENTRIES_OFFSET: usize = 3;

/// A directory entry: its inode reference, inode number, kind, and raw name bytes.
pub(in squashfs) struct DirEntry {
    inode_ref: InodeRef,
    inode_number: u64,
    kind: Option<InodeKind>,
    name: Vec<u8>,
}

impl DirEntry {
    pub(in squashfs) fn inode_ref(&self) -> InodeRef {
        self.inode_ref
    }

    pub(in squashfs) fn inode_number(&self) -> u64 {
        self.inode_number
    }

    pub(in squashfs) fn kind(&self) -> Option<InodeKind> {
        self.kind
    }

    pub(in squashfs) fn name(&self) -> &[u8] {
        &self.name
    }
}

/// How a walk reports a damaged directory stream.
#[derive(Clone, Copy)]
pub(super) enum DirWalkMode {
    /// A damaged stream is `EIO`.
    Lookup,
    /// A damaged stream ends the listing without an error.
    Readdir,
}

/// A cursor that walks one directory's content, one entry per call.
pub(in squashfs) struct DirCursor<'a> {
    reader: DirReader<'a>,
    remaining: usize,
    consumed: usize,
    /// The external offset at or before which entries are already consumed.
    resume_at: usize,
    /// How the walk reports a damaged stream.
    mode: DirWalkMode,
    /// The directory header currently being walked, if any.
    header: Option<DirHeader>,
    /// The number of entries in the current header that have not been read yet.
    entries_left: u32,
    /// The bound on the inode numbers an entry may refer to.
    inodes: u32,
}

impl<'a> DirCursor<'a> {
    pub(super) fn new(
        context: ReadContext<'a>,
        inode: &DirInode,
        start: usize,
        mode: DirWalkMode,
    ) -> Result<Self> {
        let dir_start = resolve_dir_start(
            context,
            inode.directory_table_offset(),
            inode.in_block_offset(),
        )?;
        Ok(Self::from_reader(
            context,
            DirReader::Metadata(MetadataReader::new(context, dir_start)),
            u32::from(inode.stored_size_plus_dot_entries()),
            start,
            mode,
        ))
    }

    /// Returns a cursor that starts at the header the directory index selects.
    ///
    /// In [`DirWalkMode::Readdir`], a point whose directory data cannot be read ends the walk
    /// with `Ok(None)` instead of failing it; in [`DirWalkMode::Lookup`], the failure surfaces as
    /// `EIO` on the next read.
    pub(super) fn new_indexed(
        context: ReadContext<'a>,
        inode: &'a LDirInode,
        index_position: MetadataRef,
        start: usize,
        mode: DirWalkMode,
        cache: Option<&'a PageCache>,
    ) -> Result<Self> {
        let mut cursor = Self::from_extended(context, inode, index_position, start, mode, cache)?;

        // The caller's offset counts the three bytes of `.` and `..`, which the index
        // does not cover.
        if start > OWN_ENTRIES_OFFSET {
            cursor.seek_index(
                context,
                inode,
                index_position,
                DirIndexSeek::Offset(start - OWN_ENTRIES_OFFSET),
            );
        }

        Ok(cursor)
    }

    /// Returns a lookup cursor positioned by the directory index for `name`.
    pub(super) fn new_indexed_for_name(
        context: ReadContext<'a>,
        inode: &'a LDirInode,
        index_position: MetadataRef,
        name: &[u8],
        cache: Option<&'a PageCache>,
    ) -> Result<Self> {
        let mut cursor = Self::from_extended(
            context,
            inode,
            index_position,
            OWN_ENTRIES_OFFSET,
            DirWalkMode::Lookup,
            cache,
        )?;

        cursor.seek_index(context, inode, index_position, DirIndexSeek::Name(name));

        Ok(cursor)
    }

    /// Returns the walk's position as the caller numbers it: `.` and `..` occupy the first
    /// three bytes, so the stored content starts at position 3.
    pub(in squashfs) fn position(&self) -> usize {
        self.consumed + OWN_ENTRIES_OFFSET
    }

    /// Returns the next entry, or `None` at the content's end or at a damaged stream that the
    /// mode ends the walk at.
    pub(in squashfs) fn next_entry(&mut self) -> Result<Option<DirEntry>> {
        loop {
            // Resume inside the current header; read a new one once its entries ran out.
            let header = match self.header {
                Some(header) => header,
                None => {
                    if self.remaining == 0 {
                        return Ok(None);
                    }
                    if self.remaining < size_of::<DirHeader>() {
                        return self.on_damage(errno!(
                            EIO,
                            "the directory content ends inside a directory header"
                        ));
                    }

                    let header: DirHeader = match self.reader.read_val() {
                        Ok(header) => header,
                        Err(error) => return self.on_damage(error),
                    };
                    self.remaining -= size_of::<DirHeader>();
                    self.consumed += size_of::<DirHeader>();

                    let count = header.entry_count();
                    if count > MAX_ENTRIES_PER_HEADER {
                        return self.on_damage(errno!(
                            EIO,
                            "the directory header covers more entries than the format allows"
                        ));
                    }
                    self.header = Some(header);
                    self.entries_left = count;
                    header
                }
            };

            if self.remaining < size_of::<DirEntryHeader>() {
                return self.on_damage(errno!(EIO, "the directory content ends inside an entry"));
            }

            let entry_header: DirEntryHeader = match self.reader.read_val() {
                Ok(entry_header) => entry_header,
                Err(error) => return self.on_damage(error),
            };
            self.remaining -= size_of::<DirEntryHeader>();
            self.consumed += size_of::<DirEntryHeader>();

            let name_len = entry_header.name_len();
            if name_len > MAX_NAME_LEN {
                return self.on_damage(errno!(
                    EIO,
                    "the entry name is longer than the format allows"
                ));
            }
            if self.remaining < name_len {
                return self.on_damage(errno!(
                    EIO,
                    "the directory content ends inside an entry name"
                ));
            }

            let mut name_bytes = vec![0u8; name_len];
            if let Err(error) = self.reader.read_exact(&mut name_bytes) {
                return self.on_damage(error);
            }
            self.remaining -= name_len;
            self.consumed += name_len;

            self.entries_left -= 1;
            if self.entries_left == 0 {
                self.header = None;
            }

            let entry_type = entry_header.entry_type();
            let kind = if entry_type > MAX_DIR_ENTRY_TYPE {
                // Only a listing needs the entry's type; a lookup reads the name
                // and the inode reference alone.
                match self.mode {
                    DirWalkMode::Lookup => None,
                    DirWalkMode::Readdir => return Ok(None),
                }
            } else {
                InodeKind::from_dir_entry_type(entry_type)
            };

            // Skip the entries the caller has already consumed.
            if self.position() <= self.resume_at {
                continue;
            }

            let inode_ref = InodeRef::from_parts(
                u64::from(header.inode_table_offset()),
                entry_header.in_block_offset(),
            )
            .expect("a 32-bit table offset fits the 48-bit reference");
            let inode_number = i64::from(header.first_entry_inode_number())
                + i64::from(entry_header.inode_number_delta());
            if inode_number < 1 || inode_number > i64::from(self.inodes) {
                return self
                    .on_damage(errno!(EIO, "the entry's inode number is outside the image"));
            }
            let inode_number = inode_number as u64;

            return Ok(Some(DirEntry {
                inode_ref,
                inode_number,
                kind,
                name: name_bytes,
            }));
        }
    }

    /// Builds a cursor over an extended directory's content, backed by `cache` when present.
    fn from_extended(
        context: ReadContext<'a>,
        inode: &'a LDirInode,
        index_position: MetadataRef,
        start: usize,
        mode: DirWalkMode,
        cache: Option<&'a PageCache>,
    ) -> Result<Self> {
        let dir_start = resolve_dir_start(
            context,
            inode.directory_table_offset(),
            inode.in_block_offset(),
        )?;
        let reader = match cache {
            Some(cache) => DirReader::Cached {
                cache,
                offset: 0,
                context,
                inode,
                index_position,
            },
            None => DirReader::Metadata(MetadataReader::new(context, dir_start)),
        };

        Ok(Self::from_reader(
            context,
            reader,
            inode.stored_size_plus_dot_entries(),
            start,
            mode,
        ))
    }

    /// Builds a cursor over a directory's content from an initialized stream reader.
    ///
    /// The content is three bytes shorter than the stated length, which counts the `.` and `..`
    /// names that the walk synthesizes.
    fn from_reader(
        context: ReadContext<'a>,
        reader: DirReader<'a>,
        stored_size_plus_dot_entries: u32,
        start: usize,
        mode: DirWalkMode,
    ) -> Self {
        let content_len =
            (stored_size_plus_dot_entries as usize).saturating_sub(OWN_ENTRIES_OFFSET);

        Self {
            reader,
            remaining: content_len,
            consumed: 0,
            resume_at: start,
            mode,
            header: None,
            entries_left: 0,
            inodes: context.image().super_block().inodes(),
        }
    }

    /// Advances the cursor to the last directory header matching `seek`, if any.
    fn seek_index(
        &mut self,
        context: ReadContext<'a>,
        inode: &LDirInode,
        index_position: MetadataRef,
        seek: DirIndexSeek<'_>,
    ) {
        let Some((index, point)) = select_dir_index(context, inode, index_position, seek) else {
            return;
        };

        // Re-base the walk: `remaining` still holds the full content length here,
        // so subtract the index and update the reader.
        self.consumed = index;
        self.remaining = self.remaining.saturating_sub(index);
        match &mut self.reader {
            DirReader::Metadata(reader) => {
                *reader = MetadataReader::new(context, point);
                if matches!(self.mode, DirWalkMode::Readdir)
                    && self.remaining > 0
                    && !MetadataReader::contains(context, point)
                {
                    self.remaining = 0;
                }
            }
            DirReader::Cached { offset, .. } => {
                *offset = index;
            }
        }
    }

    /// Ends a readdir walk with `Ok(None)` on `EIO`, and propagates all other errors.
    fn on_damage(&self, error: Error) -> Result<Option<DirEntry>> {
        match self.mode {
            DirWalkMode::Lookup => Err(error),
            DirWalkMode::Readdir if error.error() == Errno::EIO => Ok(None),
            DirWalkMode::Readdir => Err(error),
        }
    }
}

/// Reads `out.len()` directory bytes starting at logical byte `offset`.
pub(super) fn read_bytes_at(
    context: ReadContext<'_>,
    inode: &LDirInode,
    index_position: MetadataRef,
    offset: usize,
    out: &mut [u8],
) -> Result<()> {
    open_reader_at(context, inode, index_position, offset)?.read_exact(out)
}

/// Reads directory bytes from a metadata stream or a cached extended directory.
enum DirReader<'a> {
    Metadata(MetadataReader<'a>),
    Cached {
        cache: &'a PageCache,
        offset: usize,
        context: ReadContext<'a>,
        inode: &'a LDirInode,
        index_position: MetadataRef,
    },
}

impl<'a> DirReader<'a> {
    /// Reads `out.len()` bytes from the current position and advances the reader.
    fn read_exact(&mut self, out: &mut [u8]) -> Result<()> {
        match self {
            Self::Metadata(reader) => reader.read_exact(out),
            Self::Cached {
                cache,
                offset,
                context,
                inode,
                index_position,
            } => match cache.read_bytes(*offset, out) {
                Ok(()) => {
                    *offset += out.len();
                    Ok(())
                }
                Err(ostd::Error::IoError) => {
                    // `*offset` stays unadvanced so a cross-page field re-reads in full on fallback.
                    let mut reader = open_reader_at(*context, inode, *index_position, *offset)?;
                    let result = reader.read_exact(out);
                    *self = Self::Metadata(reader);
                    result
                }
                Err(err) => Err(err.into()),
            },
        }
    }

    /// Reads a directly readable wire record from the current position and advances the reader.
    fn read_val<T: DirectReadRecord>(&mut self) -> Result<T> {
        let mut val = T::new_zeroed();
        self.read_exact(val.as_mut_bytes())?;
        Ok(val)
    }
}

/// Opens a metadata reader positioned at logical byte `target` using the index when possible.
fn open_reader_at<'a>(
    context: ReadContext<'a>,
    inode: &LDirInode,
    index_position: MetadataRef,
    target: usize,
) -> Result<MetadataReader<'a>> {
    let (start, skip_len) = if target > 0
        && let Some((index, point)) =
            select_dir_index(context, inode, index_position, DirIndexSeek::Offset(target))
    {
        (point, target - index)
    } else {
        let dir_start = resolve_dir_start(
            context,
            inode.directory_table_offset(),
            inode.in_block_offset(),
        )?;
        (dir_start, target)
    };
    let mut reader = MetadataReader::new(context, start);
    reader.skip(skip_len)?;
    Ok(reader)
}

/// Selects how a directory index scan locates the starting header.
enum DirIndexSeek<'a> {
    Offset(usize),
    Name(&'a [u8]),
}

/// Scans `inode`'s directory index and returns the last `(byte_offset, point)` matching `seek`.
fn select_dir_index(
    context: ReadContext<'_>,
    inode: &LDirInode,
    index_position: MetadataRef,
    seek: DirIndexSeek<'_>,
) -> Option<(usize, MetadataRef)> {
    let directory_table_start = context.image().super_block().directory_table_start();
    let mut reader = MetadataReader::new(context, index_position);
    let mut name_buf = [0u8; MAX_NAME_LEN];
    let mut selected: Option<(usize, u32)> = None;

    for _ in 0..usize::from(inode.index_count()) {
        let Ok(header) = reader.read_val::<DirIndexEntryHeader>() else {
            break;
        };
        let name_len = header.name_len();
        if name_len > MAX_NAME_LEN {
            break;
        }
        let index = header.index() as usize;
        match seek {
            DirIndexSeek::Offset(target) => {
                // Take the last index entry at or before the target; the first one past it
                // ends the search.
                if index > target {
                    break;
                }
                if reader.skip(name_len).is_err() {
                    break;
                }
            }
            DirIndexSeek::Name(target_name) => {
                if reader.read_exact(&mut name_buf[..name_len]).is_err() {
                    break;
                }
                // Take the last index entry whose name does not exceed the target.
                if &name_buf[..name_len] > target_name {
                    break;
                }
            }
        }
        selected = Some((index, header.start_block()));
    }

    let (index, start_block) = selected?;
    let point = directory_table_start
        .checked_add(u64::from(start_block))
        .and_then(|block_position| {
            let in_block_offset =
                (index + usize::from(inode.in_block_offset())) % METADATA_BLOCK_SIZE;
            MetadataRef::new(block_position, in_block_offset)
        })?;
    Some((index, point))
}

/// Resolves a directory's starting position in the directory table.
fn resolve_dir_start(
    context: ReadContext<'_>,
    directory_table_offset: u32,
    in_block_offset: u16,
) -> Result<MetadataRef> {
    MetadataRef::from_table_offset(
        directory_table_offset,
        in_block_offset,
        context.image().super_block().directory_table_start(),
    )
    .ok_or_else(|| errno!(EIO, "the directory offset is past its metadata block"))
}
