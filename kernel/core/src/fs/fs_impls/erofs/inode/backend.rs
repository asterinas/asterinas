// SPDX-License-Identifier: MPL-2.0

//! [`PageCacheBackend`] implementation for [`ErofsInode`].
//!
//! This module fills logical cache pages according to the inode's data layout
//! and rejects writes with `EROFS`:
//! - **Flat layouts**: consecutive full data blocks are submitted together to
//!   `ImageDevice`, while partial EOF blocks are submitted individually and
//!   inline tails are copied from `MetadataCache` and zero-padded.
//! - **Compressed layouts**: pages are split at extent boundaries.
//!   Pure hole pages are zeroed immediately.
//!   [`OutputPageTask`] tracks the data fragments registered with
//!   `PclusterManager` one extent at a time.
//!   For a new pcluster processing round, the calling thread handles demand
//!   reads and readahead with ready inputs.
//!   Readahead uses a worker for pending inputs.
//!   Fragments that join an existing round run on the thread already selected for it.

use core::{mem, ops::Range};

use io_util::{IoError, batch::IoBatch};
use ostd::mm::{self, io::util::HasVmReaderWriter};

use super::{
    super::{
        compressed::{
            DispatchMode, PclusterBatch,
            mapping::CompressedExtent,
            output::{OutputPageFragment, OutputPageTask},
        },
        fs::Erofs,
        meta::MetadataCache,
    },
    ErofsInode,
    desc::{FlatPageMapping, InodeDesc},
};
use crate::{
    prelude::{Arc, Result, Vec, errno},
    vm::page_cache::{ErrorRecord, LockedCachePage, PageCacheBackend, PageRun},
};

impl PageCacheBackend for ErofsInode {
    fn read_page_async(
        &self,
        idx: usize,
        locked_page: LockedCachePage,
        io_batch: &mut IoBatch,
    ) -> Result<()> {
        let fs = self.file_system()?;
        let desc = self.inode_desc();
        if desc.compressed_layout().is_some() {
            return self.read_compressed_page_async(&fs, idx, locked_page, io_batch);
        }

        let mapping = desc.map_flat_page(idx)?;
        Self::read_flat_page_async(&fs, mapping, locked_page, io_batch)
    }

    fn read_pages_async(&self, pages: PageRun<'_>, io_batch: &mut IoBatch) -> Result<()> {
        let fs = self.file_system()?;
        let desc = self.inode_desc();
        if desc.compressed_layout().is_some() {
            return self.read_compressed_pages_async(&fs, pages, io_batch);
        }

        self.read_flat_pages_async(&fs, pages, io_batch)
    }

    fn write_page_async(
        &self,
        _idx: usize,
        _locked_page: LockedCachePage,
        _io_batch: &mut IoBatch,
    ) -> Result<()> {
        Err(errno!(EROFS))
    }

    fn fs_error_record(&self) -> &Arc<ErrorRecord> {
        &self.fs_error_record
    }
}

impl ErofsInode {
    /// Reads a flat page from a data block or inline metadata.
    ///
    /// Block reads are submitted asynchronously when the device has a full
    /// page at the mapped offset, even if the file ends within that page.
    /// A partial page at the end of the device is read synchronously
    /// and padded with zeros.
    /// Inline reads copy the data and zero the page tail before returning.
    fn read_flat_page_async(
        fs: &Erofs,
        mapping: FlatPageMapping,
        locked_page: LockedCachePage,
        io_batch: &mut IoBatch,
    ) -> Result<()> {
        match mapping {
            FlatPageMapping::Block {
                device_offset,
                valid_len: page_valid_len,
            } => fs.device().read_flat_plain_page_async(
                device_offset,
                page_valid_len,
                locked_page,
                io_batch,
            ),
            FlatPageMapping::Inline { offset, len } => {
                let mut writer = locked_page.writer();
                fs.metadata_cache().read_to_writer(
                    offset,
                    &mut writer.clone_exclusive().to_fallible(),
                    len,
                )?;
                writer.skip(len).fill_zeros(mm::PAGE_SIZE - len);
                locked_page.set_initialized();
                Ok(())
            }
        }
    }

    /// Submits consecutive full blocks together and reads any tail page separately.
    fn read_flat_pages_async(
        &self,
        fs: &Erofs,
        mut pages: PageRun<'_>,
        io_batch: &mut IoBatch,
    ) -> Result<()> {
        let desc = self.inode_desc();
        let start_idx = pages.start_idx();
        let page_count = pages.len();

        // Only the last file page can map to inline data or a partial block.
        let last_idx = start_idx + page_count - 1;
        let last_mapping = desc.map_flat_page(last_idx)?;
        let has_tail = match last_mapping {
            FlatPageMapping::Inline { .. } => true,
            FlatPageMapping::Block {
                valid_len: page_valid_len,
                ..
            } => page_valid_len < mm::PAGE_SIZE,
        };

        let full_page_count = if has_tail { page_count - 1 } else { page_count };
        if full_page_count > 0
            && let FlatPageMapping::Block { device_offset, .. } = desc.map_flat_page(start_idx)?
        {
            fs.device().read_flat_plain_pages_async(
                device_offset,
                &mut pages,
                full_page_count,
                io_batch,
            )?;
        }

        if has_tail && let Some(locked_page) = pages.next() {
            Self::read_flat_page_async(fs, last_mapping, locked_page, io_batch)?;
        }
        Ok(())
    }

    /// Prepares a single-page read and dispatches pending pclusters.
    fn read_compressed_page_async(
        &self,
        fs: &Erofs,
        page_idx: usize,
        locked_page: LockedCachePage,
        io_batch: &mut IoBatch,
    ) -> Result<()> {
        let mut batch = PclusterBatch::new();
        let result = self.prepare_compressed_page(fs, page_idx, locked_page, io_batch, &mut batch);

        // Dispatch pending pclusters before returning the preparation result.
        batch.dispatch(DispatchMode::Foreground);
        result
    }

    /// Prepares a single page by zero-filling holes and registering fragments with pclusters.
    fn prepare_compressed_page(
        &self,
        fs: &Erofs,
        page_idx: usize,
        locked_page: LockedCachePage,
        io_batch: &mut IoBatch,
        batch: &mut PclusterBatch,
    ) -> Result<()> {
        let desc = self.inode_desc();
        let cache = fs.metadata_cache();
        let page_offset = page_idx * mm::PAGE_SIZE;
        let mut extent = CompressedExtent::map(desc, cache, page_offset)?;
        let page_valid_len = mm::PAGE_SIZE.min(desc.size() - page_offset);
        let page_end = page_offset + page_valid_len;
        let Some(mut cursor) = zero_leading_hole(
            desc,
            cache,
            &locked_page,
            &mut extent,
            page_offset..page_end,
        )?
        else {
            return Ok(());
        };

        // Track page completion and register each fragment with its pcluster.
        let task = OutputPageTask::new(locked_page, page_valid_len);
        io_batch.push(task.completion());
        while let CompressedExtent::Mapped(mapping) = &extent {
            let extent_range = mapping.file_range();
            let fragment_end = extent_range.end.min(page_end);
            let output_fragment = OutputPageFragment::new(
                task.clone(),
                cursor - extent_range.start,
                cursor - page_offset,
                fragment_end - cursor,
            );
            cursor = fragment_end;
            if cursor == page_end {
                task.finish_preparation(Ok(()));
                return fs
                    .pcluster_manager()
                    .register_extent(mapping, [output_fragment], batch);
            }

            let next_extent = fs
                .pcluster_manager()
                .register_extent(mapping, [output_fragment], batch)
                .and_then(|()| CompressedExtent::map(desc, cache, cursor));
            extent = match next_extent {
                Ok(extent) => extent,
                Err(error) => {
                    task.finish_preparation(Err(IoError::Failed));
                    return Err(error);
                }
            };
        }

        // Zero-fill the trailing hole in this page.
        let zero_start = cursor - page_offset;
        task.zero_range(zero_start..page_valid_len);
        task.finish_preparation(Ok(()));
        Ok(())
    }

    /// Prepares a multi-page read and dispatches pending pclusters.
    fn read_compressed_pages_async(
        &self,
        fs: &Erofs,
        pages: PageRun<'_>,
        io_batch: &mut IoBatch,
    ) -> Result<()> {
        let mut batch = PclusterBatch::new();
        let result = self.prepare_compressed_pages(fs, pages, io_batch, &mut batch);

        batch.dispatch(DispatchMode::ForegroundIfReady);
        result
    }

    /// Prepares consecutive pages by zero-filling holes and registering fragments with pclusters.
    fn prepare_compressed_pages(
        &self,
        fs: &Erofs,
        pages: PageRun<'_>,
        io_batch: &mut IoBatch,
        batch: &mut PclusterBatch,
    ) -> Result<()> {
        let desc = self.inode_desc();
        let cache = fs.metadata_cache();
        let start_idx = pages.start_idx();
        let mut extent = CompressedExtent::map(desc, cache, start_idx * mm::PAGE_SIZE)?;
        let read_end = ((start_idx + pages.len()) * mm::PAGE_SIZE).min(desc.size());
        let mut output_fragments = Vec::new();

        // Reuse the current extent across pages and collect its output fragments.
        'pages: for (delta_idx, locked_page) in pages.enumerate() {
            let page_offset = (start_idx + delta_idx) * mm::PAGE_SIZE;
            if extent.file_range().end <= page_offset {
                extent = CompressedExtent::map(desc, cache, page_offset)?;
            }
            let page_valid_len = mm::PAGE_SIZE.min(desc.size() - page_offset);
            let page_end = page_offset + page_valid_len;
            let Some(mut cursor) = zero_leading_hole(
                desc,
                cache,
                &locked_page,
                &mut extent,
                page_offset..page_end,
            )?
            else {
                continue;
            };

            let task = OutputPageTask::new(locked_page, page_valid_len);
            io_batch.push(task.completion());
            while let CompressedExtent::Mapped(mapping) = &extent {
                let extent_range = mapping.file_range();
                let fragment_end = extent_range.end.min(page_end);
                let output_fragment = OutputPageFragment::new(
                    task.clone(),
                    cursor - extent_range.start,
                    cursor - page_offset,
                    fragment_end - cursor,
                );
                output_fragments.push(output_fragment);
                cursor = fragment_end;
                if cursor == page_end {
                    task.finish_preparation(Ok(()));

                    // Register the collected fragments when the extent or the read request ends.
                    if cursor == extent_range.end || cursor == read_end {
                        fs.pcluster_manager().register_extent(
                            mapping,
                            mem::take(&mut output_fragments),
                            batch,
                        )?;
                    }
                    continue 'pages;
                }

                // Register this extent before mapping the rest of the page.
                let next_extent = fs
                    .pcluster_manager()
                    .register_extent(mapping, mem::take(&mut output_fragments), batch)
                    .and_then(|()| CompressedExtent::map(desc, cache, cursor));
                extent = match next_extent {
                    Ok(extent) => extent,
                    Err(error) => {
                        task.finish_preparation(Err(IoError::Failed));
                        return Err(error);
                    }
                };
            }

            // Zero-fill the trailing hole in this page.
            let zero_start = cursor - page_offset;
            task.zero_range(zero_start..page_valid_len);
            task.finish_preparation(Ok(()));
        }
        Ok(())
    }
}

/// Zeroes any leading hole and returns the file offset of the first data byte.
///
/// Updates `extent` when the hole ends within the page.
/// Returns `None` after completing a page covered entirely by holes.
fn zero_leading_hole(
    desc: &InodeDesc,
    cache: &MetadataCache,
    locked_page: &LockedCachePage,
    extent: &mut CompressedExtent,
    page_range: Range<usize>,
) -> Result<Option<usize>> {
    let CompressedExtent::Hole(hole_range) = extent else {
        return Ok(Some(page_range.start));
    };

    let hole_end = hole_range.end;
    if hole_end < page_range.end {
        *extent = CompressedExtent::map(desc, cache, hole_end)?;
        if matches!(extent, CompressedExtent::Mapped(_)) {
            locked_page.writer().fill_zeros(hole_end - page_range.start);
            return Ok(Some(hole_end));
        }
    }

    // Each page has at most one extent boundary, so two holes cover the whole page.
    locked_page.writer().fill_zeros(mm::PAGE_SIZE);
    locked_page.set_initialized();
    Ok(None)
}
