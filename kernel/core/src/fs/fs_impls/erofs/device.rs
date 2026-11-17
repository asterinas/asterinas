// SPDX-License-Identifier: MPL-2.0

//! Shared access to the block device backing an EROFS image.
//!
//! [`ImageDevice`] backs separate caches for metadata and block-backed pcluster
//! inputs. Flat file data blocks are read directly into the inode's cache.
//! Input prefetches and flat file reads submit consecutive full blocks together.
//! A partial device page is read synchronously and padded with zeros.
//! A file can end earlier, so file reads also zero the bytes beyond EOF.

use core::ops::Deref;

use aster_block::{
    AnyBlockDevice, BlockDevice, BlockDeviceExt,
    bio::{BioCompleteFn, BioDirection, BioSegment, BioStatus},
    id::Bid,
};
use device_id::DeviceId;
use io_util::batch::IoBatch;
use ostd::mm::{self, Segment, VmIo, io::util::HasVmReaderWriter};

use crate::{
    prelude::{Arc, Box, Result, errno, vec},
    vm::page_cache::{
        BlockAsPageCacheBackend, ErrorRecord, LockedCachePage, PageCache, PageCacheBackend, PageRun,
    },
};

/// The image device and page-cache backend shared by one EROFS instance.
#[derive(Debug)]
pub(super) struct ImageDevice {
    /// Block device used for page reads.
    device: Arc<BlockDevice>,
    /// Total device capacity in bytes.
    device_size: usize,
    /// Writeback error record shared by this filesystem's cache backends.
    fs_error_record: Arc<ErrorRecord>,
}

impl ImageDevice {
    pub(super) fn new(device: Arc<BlockDevice>) -> Result<Self> {
        let nr_sectors = device.metadata().nr_sectors;
        let device_size = nr_sectors
            .checked_mul(aster_block::SECTOR_SIZE)
            .ok_or_else(|| errno!(EOVERFLOW, "erofs block device capacity overflows bytes"))?;
        // VMO allocation rounds up to a full page. Keep the unrounded size for range checks.
        device_size
            .checked_next_multiple_of(mm::PAGE_SIZE)
            .ok_or_else(|| errno!(EOVERFLOW, "erofs block device capacity overflows page size"))?;
        Ok(Self {
            device,
            device_size,
            fs_error_record: Arc::new(ErrorRecord::default()),
        })
    }

    /// Creates an independent cache of image pages backed by this device.
    ///
    /// The cache holds only a weak reference to the device. Callers must keep
    /// a strong reference alive as long as the cache can initiate reads.
    pub(super) fn new_page_cache(self: &Arc<Self>) -> Result<PageCache> {
        PageCache::new_with_backend(self.device_size, Arc::downgrade(self) as _)
    }

    pub(super) fn id(&self) -> DeviceId {
        self.device.id()
    }

    pub(super) fn fs_error_record(&self) -> &Arc<ErrorRecord> {
        &self.fs_error_record
    }

    /// Reads one page at `device_offset` into `locked_page`, zero-filling bytes beyond `valid_len`.
    ///
    /// `device_offset` must be page-aligned and `valid_len` must be in `1..=PAGE_SIZE`.
    pub(super) fn read_flat_plain_page_async(
        &self,
        device_offset: usize,
        valid_len: usize,
        locked_page: LockedCachePage,
        io_batch: &mut IoBatch,
    ) -> Result<()> {
        self.check_range(device_offset, valid_len)?;

        let page_idx = device_offset / mm::PAGE_SIZE;
        if valid_len == mm::PAGE_SIZE {
            return self.read_page_async(page_idx, locked_page, io_batch);
        }

        let bio_segment = BioSegment::new_from_segment(
            Segment::from(locked_page.deref().clone()).into(),
            BioDirection::FromDevice,
        );
        let complete_fn = Box::new(move |status| {
            if status != BioStatus::Complete {
                return;
            }
            locked_page
                .writer()
                .skip(valid_len)
                .fill_zeros(mm::PAGE_SIZE - valid_len);
            locked_page.set_initialized();
        });
        self.submit_read_bio(page_idx, bio_segment, complete_fn, io_batch)
    }

    /// Reads the remaining full blocks starting at `device_offset`.
    ///
    /// `device_offset` must be page-aligned.
    pub(super) fn read_flat_plain_pages_async(
        &self,
        device_offset: usize,
        pages: &mut PageRun<'_>,
        page_count: usize,
        io_batch: &mut IoBatch,
    ) -> Result<()> {
        self.check_range(device_offset, page_count * mm::PAGE_SIZE)?;
        pages.submit_contiguous_read_pages(
            self.device.block_payload(),
            Bid::from_offset(device_offset),
            page_count,
            io_batch,
        )
    }

    /// Returns `EUCLEAN` if the requested image range extends beyond the block device.
    pub(super) fn check_range(&self, offset: usize, len: usize) -> Result<()> {
        if offset
            .checked_add(len)
            .is_none_or(|end| end > self.device_size)
        {
            ostd::error!(
                "erofs image range at {} with length {} exceeds the backing device",
                offset,
                len,
            );
            return Err(errno!(EUCLEAN));
        }
        Ok(())
    }

    /// Returns the page's device byte offset and the length available before the device ends.
    fn page_offset_and_len(&self, page_idx: usize) -> Result<(usize, usize)> {
        let page_count = self.device_size.div_ceil(mm::PAGE_SIZE);
        if page_idx >= page_count {
            return Err(errno!(EINVAL));
        }
        let page_offset = page_idx * mm::PAGE_SIZE;
        Ok((
            page_offset,
            mm::PAGE_SIZE.min(self.device_size - page_offset),
        ))
    }
}

impl BlockAsPageCacheBackend for ImageDevice {
    fn fs_error_record(&self) -> &Arc<ErrorRecord> {
        self.fs_error_record()
    }

    fn submit_read_bio(
        &self,
        idx: usize,
        bio_segment: BioSegment,
        complete_fn: BioCompleteFn,
        io_batch: &mut IoBatch,
    ) -> Result<()> {
        let (page_offset, valid_len) = self.page_offset_and_len(idx)?;
        if valid_len == mm::PAGE_SIZE {
            self.device.read_blocks_async(
                Bid::from_offset(page_offset),
                vec![bio_segment],
                Some(complete_fn),
                io_batch,
            )?;
            return Ok(());
        }

        read_partial_device_page(
            self.device.block_payload(),
            page_offset,
            valid_len,
            &bio_segment,
        )?;
        drop(bio_segment);
        complete_fn(BioStatus::Complete);
        Ok(())
    }

    fn submit_read_page_run(&self, mut pages: PageRun<'_>, io_batch: &mut IoBatch) -> Result<()> {
        let start_idx = pages.start_idx();
        let page_count = pages.len();
        let last_idx = start_idx + page_count - 1;
        let (_, last_valid_len) = self.page_offset_and_len(last_idx)?;
        let has_tail = last_valid_len < mm::PAGE_SIZE;

        let full_page_count = if has_tail { page_count - 1 } else { page_count };
        if full_page_count > 0 {
            pages.submit_contiguous_read_pages(
                self.device.block_payload(),
                Bid::from_offset(start_idx * mm::PAGE_SIZE),
                full_page_count,
                io_batch,
            )?;
        }

        // The last device page may contain fewer than a page of valid sectors.
        if let Some(page) = pages.next() {
            self.read_page_async(last_idx, page, io_batch)?;
        }
        Ok(())
    }

    fn submit_write_bio(
        &self,
        _idx: usize,
        _bio_segment: BioSegment,
        _complete_fn: BioCompleteFn,
        _io_batch: &mut IoBatch,
    ) -> Result<()> {
        Err(errno!(EROFS))
    }
}

/// Reads the valid device tail and zero-fills the remainder of its cache page.
fn read_partial_device_page(
    device: &dyn AnyBlockDevice,
    offset: usize,
    valid_len: usize,
    segment: &BioSegment,
) -> Result<()> {
    let mut writer = segment.dma_slice().writer()?;
    let mut prefix = writer.clone_exclusive();
    prefix.limit(valid_len);
    device.read(offset, &mut prefix.to_fallible())?;
    writer.skip(valid_len).fill_zeros(mm::PAGE_SIZE - valid_len);
    Ok(())
}
