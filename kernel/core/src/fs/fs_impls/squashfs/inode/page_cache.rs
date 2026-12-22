// SPDX-License-Identifier: MPL-2.0

//! The page cache backend for regular files and large indexed directories.

use io_util::batch::IoBatch;
use ostd::mm::{VmIo, VmIoFill, io::util::HasVmReaderWriter};
use smallvec::SmallVec;

use super::{
    super::{
        fs::Squashfs,
        image::{BlockListCursor, BlockListStart, DataBlockDescriptor, DataBlockKind, ReadContext},
    },
    SquashfsInode,
};
use crate::{
    prelude::*,
    vm::page_cache::{ErrorRecord, LockedCachePage, PageCacheBackend, PageRun},
};

/// Inline stack capacity in pages for `SmallVec` buffering in `fill_pages_from_slice`.
///
/// Matches the typical 32-page page-cache readahead batch so common reads avoid heap allocation;
/// larger single-block runs spill onto the heap automatically rather than hitting a hard cap.
const INLINE_BLOCK_PAGES: usize = 32;

impl PageCacheBackend for SquashfsInode {
    fn fs_error_record(&self) -> &Arc<ErrorRecord> {
        &self.fs_error_record
    }

    fn read_page_async(
        &self,
        idx: usize,
        locked_page: LockedCachePage,
        _io_batch: &mut IoBatch,
    ) -> Result<()> {
        if self.type_impl().is_directory() {
            return self.read_dir_page(idx, locked_page);
        }
        self.read_page_range(idx, 1, &mut core::iter::once(locked_page))
    }

    fn read_pages_async(&self, pages: PageRun<'_>, _io_batch: &mut IoBatch) -> Result<()> {
        if self.type_impl().is_directory() {
            unreachable!("directory page cache does not use readahead");
        }
        let start_page_idx = pages.start_idx();
        let total_pages = pages.len();
        let mut pages = pages;
        self.read_page_range(start_page_idx, total_pages, &mut pages)
    }

    fn write_page_async(
        &self,
        _idx: usize,
        _locked_page: LockedCachePage,
        _io_batch: &mut IoBatch,
    ) -> Result<()> {
        Err(errno!(EROFS, "the filesystem is read-only"))
    }
}

impl SquashfsInode {
    /// Fills `total_pages` consecutive locked cache pages starting at `start_page_idx`.
    fn read_page_range(
        &self,
        start_page_idx: usize,
        total_pages: usize,
        pages: &mut impl Iterator<Item = LockedCachePage>,
    ) -> Result<()> {
        let file = self.record().file();
        let fs = self.mount();
        let context = fs.read_context();
        let block_size = context.image().super_block().block_size();
        let pages_per_block = block_size / PAGE_SIZE;
        let file_size = file.file_size() as usize;
        let total_file_pages = file_size.div_ceil(PAGE_SIZE);
        debug_assert!(
            total_pages > 0
                && start_page_idx
                    .checked_add(total_pages)
                    .is_some_and(|end| end <= total_file_pages),
            "the page cache asks for a valid non-empty page range inside the file"
        );

        let block_count = file.data_block_count(block_size);
        let first_block = start_page_idx / pages_per_block;
        let mut cursor = if first_block < block_count {
            let block_list = BlockListStart::new(
                block_count,
                file.block_list_position(),
                file.data_block_start(),
            );
            Some(self.open_block_cursor(
                context,
                &fs,
                &block_list,
                file.last_block_expected_len(block_size),
                first_block,
            )?)
        } else {
            None
        };

        let mut cur_page_idx = start_page_idx;
        let mut remaining_pages = total_pages;
        while remaining_pages > 0 {
            let block_idx = cur_page_idx / pages_per_block;

            if block_idx >= block_count {
                debug_assert_eq!(
                    block_idx, block_count,
                    "a fragment tail starts right after the last data block"
                );
                let offset_in_block_bytes = (cur_page_idx % pages_per_block) * PAGE_SIZE;
                let len_bytes =
                    (file_size - cur_page_idx * PAGE_SIZE).min(remaining_pages * PAGE_SIZE);
                self.read_fragment_pages(
                    &fs,
                    context,
                    offset_in_block_bytes,
                    remaining_pages,
                    len_bytes,
                    pages,
                )?;
                break;
            }

            let block = cursor
                .as_mut()
                .expect("a block index before block_count has an open cursor")
                .next_block()?
                .expect("the cursor advances with block_count, so this block is in the list");
            let in_block = InBlockRange::from_page_range(
                cur_page_idx,
                remaining_pages,
                pages_per_block,
                block.expected_len(),
            );

            match block.kind() {
                DataBlockKind::Sparse => zero_pages(pages, in_block.page_count)?,
                DataBlockKind::ZeroLength => {
                    return Err(errno!(
                        EIO,
                        "the block list entry states a zero-length stored block"
                    ));
                }
                DataBlockKind::Stored => read_stored_block(context, &block, &in_block, pages)?,
            }

            cur_page_idx += in_block.page_count;
            remaining_pages -= in_block.page_count;
        }

        Ok(())
    }

    /// Opens a block list cursor positioned at `first_block` via a single `meta_index` lookup.
    fn open_block_cursor<'a>(
        &self,
        context: ReadContext<'a>,
        fs: &Squashfs,
        block_list: &BlockListStart,
        last_expected_len: usize,
        first_block: usize,
    ) -> Result<BlockListCursor<'a>> {
        let start = fs.meta_index().position(
            self.record().header().inode_number(),
            block_list,
            first_block,
            context,
        )?;
        let mut cursor = BlockListCursor::new(context, block_list, last_expected_len, start);

        let mut current = start.map(|point| point.data_block_index()).unwrap_or(0);
        debug_assert!(
            current <= first_block,
            "the index point lies at or before the target"
        );
        while current < first_block {
            cursor.next_block()?;
            current += 1;
        }
        Ok(cursor)
    }

    /// Reads `count` pages from the file's fragment tail under one fragment-block hold.
    fn read_fragment_pages(
        &self,
        fs: &Squashfs,
        context: ReadContext<'_>,
        offset_in_block_bytes: usize,
        count: usize,
        sub_bytes: usize,
        pages: &mut impl Iterator<Item = LockedCachePage>,
    ) -> Result<()> {
        let file = self.record().file();
        let fragment_block = fs.fragments().lookup(file.fragment_index(), context)?;
        let hold = fragment_block.load(context)?;
        let decoded = hold.decoded_bytes();

        let range = (file.fragment_in_block_offset() as usize)
            .checked_add(offset_in_block_bytes)
            .and_then(|start| start.checked_add(sub_bytes).map(|end| start..end))
            .ok_or_else(|| errno!(EIO, "the fragment slice overflows"))?;
        let slice = decoded
            .get(range)
            .ok_or_else(|| errno!(EIO, "the fragment slice runs past the decoded block"))?;

        fill_pages_from_slice(pages, count, slice)
    }

    /// Fills one directory page-cache page from the decoded directory stream.
    fn read_dir_page(&self, idx: usize, locked_page: LockedCachePage) -> Result<()> {
        let dir = self.dir_body();
        let content_len = dir.content_len();
        debug_assert!(
            idx < content_len.div_ceil(PAGE_SIZE),
            "the page index lies within the directory content"
        );
        let page_offset = idx * PAGE_SIZE;
        let to_read = PAGE_SIZE.min(content_len - page_offset);
        let mut buf = vec![0u8; to_read];
        dir.read_bytes_at(self.mount().read_context(), page_offset, &mut buf)?;
        fill_pages_from_slice(&mut core::iter::once(locked_page), 1, &buf)
    }
}

/// Describes the contiguous range of one data block covered by a page run.
struct InBlockRange {
    offset_bytes: usize,
    page_count: usize,
    len_bytes: usize,
}

/// Selects how a stored data block reaches cache pages.
enum ReadRoute {
    BypassCompressed,
    BypassUncompressed,
    Cached,
}

impl InBlockRange {
    /// Computes the range covered within the current data block by a page run.
    fn from_page_range(
        cur_page_idx: usize,
        remaining_pages: usize,
        pages_per_block: usize,
        block_expected_len: usize,
    ) -> Self {
        let offset_in_block_pages = cur_page_idx % pages_per_block;
        let offset_bytes = offset_in_block_pages * PAGE_SIZE;
        let block_valid_pages = block_expected_len.div_ceil(PAGE_SIZE);
        debug_assert!(
            offset_in_block_pages < block_valid_pages,
            "the page index lies within the block's valid pages"
        );
        let page_count = remaining_pages.min(block_valid_pages - offset_in_block_pages);
        let len_bytes = (block_expected_len - offset_bytes).min(page_count * PAGE_SIZE);
        Self {
            offset_bytes,
            page_count,
            len_bytes,
        }
    }

    /// Returns whether the range covers the entire data block.
    fn is_full_block(&self, block_expected_len: usize) -> bool {
        self.offset_bytes == 0 && self.len_bytes == block_expected_len
    }

    /// Chooses the read route for a stored block from block coverage and compression state.
    fn read_route(&self, block: &DataBlockDescriptor) -> ReadRoute {
        match (
            self.is_full_block(block.expected_len()),
            block.is_uncompressed(),
        ) {
            (true, false) => ReadRoute::BypassCompressed,
            (_, true) => ReadRoute::BypassUncompressed,
            (false, false) => ReadRoute::Cached,
        }
    }
}

/// Reads one stored data block through the selected route into consecutive cache pages.
fn read_stored_block(
    context: ReadContext<'_>,
    block: &DataBlockDescriptor,
    in_block: &InBlockRange,
    pages: &mut impl Iterator<Item = LockedCachePage>,
) -> Result<()> {
    match in_block.read_route(block) {
        ReadRoute::BypassCompressed => {
            let decoded = block.read_direct(context)?;
            debug_assert_eq!(
                in_block.offset_bytes, 0,
                "a full-block bypass starts at byte zero"
            );
            debug_assert_eq!(
                in_block.len_bytes,
                decoded.len(),
                "a full-block bypass covers the decoded block"
            );
            fill_pages_from_slice(pages, in_block.page_count, &decoded)?;
        }
        ReadRoute::BypassUncompressed if in_block.page_count == 1 => {
            let page = pages
                .next()
                .expect("the page iterator matches the declared run length");
            let mut writer = page.writer().to_fallible();
            writer.limit(in_block.len_bytes);
            block.read_uncompressed_range(context, in_block.offset_bytes, &mut writer)?;
            if in_block.len_bytes < PAGE_SIZE {
                page.fill_zeros(in_block.len_bytes, PAGE_SIZE - in_block.len_bytes)?;
            }
            page.set_up_to_date();
        }
        ReadRoute::BypassUncompressed => {
            let mut buf = vec![0u8; in_block.len_bytes];
            block.read_uncompressed_range(
                context,
                in_block.offset_bytes,
                &mut VmWriter::from(buf.as_mut_slice()).to_fallible(),
            )?;
            fill_pages_from_slice(pages, in_block.page_count, &buf)?;
        }
        ReadRoute::Cached => {
            let hold = block.load(context)?;
            let slice = hold
                .decoded_bytes()
                .get(in_block.offset_bytes..in_block.offset_bytes + in_block.len_bytes)
                .expect("the cached block matches its expected length");
            fill_pages_from_slice(pages, in_block.page_count, slice)?;
        }
    }
    Ok(())
}

/// Writes `data` across `count` consecutive locked cache pages and marks them up to date.
fn fill_pages_from_slice(
    pages: &mut impl Iterator<Item = LockedCachePage>,
    count: usize,
    data: &[u8],
) -> Result<()> {
    debug_assert!(count > 0, "a slice fill covers at least one page");
    debug_assert_eq!(
        count,
        data.len().div_ceil(PAGE_SIZE),
        "the slice length matches the page count"
    );

    let mut batch: SmallVec<[LockedCachePage; INLINE_BLOCK_PAGES]> = SmallVec::with_capacity(count);
    for i in 0..count {
        let page = pages
            .next()
            .expect("the page iterator matches the declared run length");
        let start = i * PAGE_SIZE;
        let page_len = (data.len() - start).min(PAGE_SIZE);
        page.write_bytes(0, &data[start..start + page_len])?;
        if page_len < PAGE_SIZE {
            page.fill_zeros(page_len, PAGE_SIZE - page_len)?;
        }
        batch.push(page);
    }

    // Mark up to date only after every page succeeds, then drop each to wake waiters early.
    for page in batch {
        page.set_up_to_date();
    }
    Ok(())
}

/// Zeros `count` consecutive locked cache pages for a sparse block and marks each up to date.
fn zero_pages(pages: &mut impl Iterator<Item = LockedCachePage>, count: usize) -> Result<()> {
    debug_assert!(count > 0, "a zero fill covers at least one page");
    for _ in 0..count {
        let page = pages
            .next()
            .expect("the page iterator matches the declared run length");
        page.fill_zeros(0, PAGE_SIZE)?;
        page.set_up_to_date();
    }
    Ok(())
}
