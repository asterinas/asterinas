// SPDX-License-Identifier: MPL-2.0

//! Block-device page reads for EROFS raw-image caches.
//!
//! [`RawPageBackend`] fills metadata, plain file-data, and pcluster-input pages.
//! Partial device-tail and file-EOF pages contain the available bytes followed by zeros.

use core::ops::Deref;

use aster_block::{
    BlockDevice,
    bio::{BioCompleteFn, BioDirection, BioSegment, BioStatus},
    id::Bid,
};
use io_util::batch::IoBatch;
use ostd::mm::{self, Segment, VmIo, io::util::HasVmReaderWriter};

use crate::{
    prelude::{Arc, Box, Result, errno, vec},
    vm::page_cache::{BlockAsPageCacheBackend, LockedCachePage, PageCacheBackend},
};

/// A page-cache backend over the raw bytes of a block device.
#[derive(Debug)]
pub(super) struct RawPageBackend {
    /// Block device used for page reads.
    device: Arc<dyn BlockDevice>,
    /// Total device capacity in bytes.
    capacity_bytes: usize,
    /// Page-aligned capacity used by raw-image page caches.
    page_cache_capacity_bytes: usize,
}

impl BlockAsPageCacheBackend for RawPageBackend {
    fn submit_read_bio(
        &self,
        index: usize,
        segment: BioSegment,
        complete_fn: BioCompleteFn,
        batch: &mut IoBatch,
    ) -> Result<()> {
        let (start_bytes, valid_bytes) = self.page_offset_and_len(index)?;
        if valid_bytes == mm::PAGE_SIZE {
            self.device.read_blocks_async(
                Bid::from_offset(start_bytes),
                vec![segment],
                Some(complete_fn),
                batch,
            )?;
            return Ok(());
        }

        read_partial_device_page(self.device.as_ref(), start_bytes, valid_bytes, &segment)?;
        drop(segment);
        complete_fn(BioStatus::Complete);
        Ok(())
    }

    fn submit_write_bio(
        &self,
        _index: usize,
        _segment: BioSegment,
        _complete_fn: BioCompleteFn,
        _batch: &mut IoBatch,
    ) -> Result<()> {
        Err(errno!(EROFS))
    }
}

impl RawPageBackend {
    pub(super) fn new(device: Arc<dyn BlockDevice>) -> Result<Self> {
        let nr_sectors = device.metadata().nr_sectors;
        let capacity_bytes = nr_sectors
            .checked_mul(aster_block::SECTOR_SIZE)
            .ok_or_else(|| errno!(EOVERFLOW, "erofs block device capacity overflows bytes"))?;
        let page_cache_capacity_bytes = capacity_bytes
            .checked_next_multiple_of(mm::PAGE_SIZE)
            .ok_or_else(|| errno!(EOVERFLOW, "erofs block device capacity overflows page size"))?;
        Ok(Self {
            device,
            capacity_bytes,
            page_cache_capacity_bytes,
        })
    }

    pub(super) fn page_cache_capacity_bytes(&self) -> usize {
        self.page_cache_capacity_bytes
    }

    /// Submits a file page and zero-fills bytes beyond the file's EOF.
    pub(super) fn read_file_page_async(
        &self,
        device_start_bytes: usize,
        file_valid_bytes: usize,
        locked_page: LockedCachePage,
        batch: &mut IoBatch,
    ) -> Result<()> {
        self.check_image_range(device_start_bytes, file_valid_bytes)?;
        if file_valid_bytes == mm::PAGE_SIZE {
            return self.read_page_async(device_start_bytes / mm::PAGE_SIZE, locked_page, batch);
        }

        let bio_segment = BioSegment::new_from_segment(
            Segment::from(locked_page.deref().clone()).into(),
            BioDirection::FromDevice,
        );
        let complete_fn = Box::new(move |status| {
            match status {
                BioStatus::Zeros => {
                    locked_page.writer().fill_zeros(mm::PAGE_SIZE);
                }
                BioStatus::Complete => {
                    locked_page
                        .writer()
                        .skip(file_valid_bytes)
                        .fill_zeros(mm::PAGE_SIZE - file_valid_bytes);
                }
                _ => return,
            }
            locked_page.set_up_to_date();
        });
        self.submit_read_bio(
            device_start_bytes / mm::PAGE_SIZE,
            bio_segment,
            complete_fn,
            batch,
        )
    }

    /// Returns `EUCLEAN` if the requested image range extends beyond the block device.
    pub(super) fn check_image_range(&self, offset_bytes: usize, length_bytes: usize) -> Result<()> {
        let end_bytes = offset_bytes.checked_add(length_bytes).ok_or_else(|| {
            ostd::error!(
                "erofs image range at {} with length {} exceeds the backing device",
                offset_bytes,
                length_bytes,
            );
            errno!(EUCLEAN)
        })?;
        if end_bytes > self.capacity_bytes {
            ostd::error!(
                "erofs image range at {} with length {} exceeds the backing device",
                offset_bytes,
                length_bytes,
            );
            return Err(errno!(EUCLEAN));
        }
        Ok(())
    }

    /// Returns the block device used for page reads.
    pub(super) fn block_device(&self) -> &dyn BlockDevice {
        self.device.as_ref()
    }

    fn page_offset_and_len(&self, index: usize) -> Result<(usize, usize)> {
        let nr_pages = self.capacity_bytes.div_ceil(mm::PAGE_SIZE);
        if index >= nr_pages {
            return Err(errno!(EINVAL));
        }
        let start_bytes = index * mm::PAGE_SIZE;
        Ok((
            start_bytes,
            mm::PAGE_SIZE.min(self.capacity_bytes - start_bytes),
        ))
    }
}

/// Reads the valid device tail and zero-fills the remainder of its cache page.
fn read_partial_device_page(
    device: &dyn BlockDevice,
    start_bytes: usize,
    valid_bytes: usize,
    segment: &BioSegment,
) -> Result<()> {
    let mut writer = segment.dma_slice().writer()?;
    writer.limit(valid_bytes);
    device.read(start_bytes, &mut writer.to_fallible())?;
    segment
        .dma_slice()
        .writer()?
        .skip(valid_bytes)
        .fill_zeros(mm::PAGE_SIZE - valid_bytes);
    Ok(())
}
