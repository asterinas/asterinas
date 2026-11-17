// SPDX-License-Identifier: MPL-2.0

//! NVMe namespaces as block devices.
//!
//! BIOs are staged in [`BioRequestSingleQueue`] and drained by
//! [`WholeDisk::handle_requests`] in the kernel registry's per-device kthread.

use alloc::{boxed::Box, format, string::String, sync::Arc};

use aster_block::{
    BlockDeviceKind, BlockDeviceMeta, SECTOR_SIZE, WholeDisk,
    bio::{BioEnqueueError, BioType, SubmittedBio, bio_segment_pool_init},
    request_queue::BioRequestSingleQueue,
};
use device_id::{DeviceId, MinorId};
use ostd::debug;

use super::NvmeDeviceError;
use crate::{NVME_BLOCK_MAJOR_ID, class::NvmeControllerDevice};

#[derive(Debug)]
pub(super) struct NamespaceInfo {
    /// Namespace ID reported by the controller.
    pub id: u32,
    /// Total number of logical blocks (NSZE).
    pub nsze: u64,
}

/// Logical block size in bytes (`2^LBADS` from the active LBA format).
///
/// For now this must match [`SECTOR_SIZE`] so the block layer and NVMe LBAs align.
pub(super) const LBA_SIZE: usize = SECTOR_SIZE;

/// An NVMe namespace exposed as a block device.
#[derive(Debug)]
struct NvmeNamespace {
    controller: Arc<NvmeControllerDevice>,
    info: NamespaceInfo,
    queue: BioRequestSingleQueue,
    name: String,
    id: DeviceId,
}

/// Registers a discovered namespace as a block device.
pub(super) fn register(
    controller: Arc<NvmeControllerDevice>,
    index: u32,
    info: NamespaceInfo,
) -> Result<(), NvmeDeviceError> {
    let name = formatted_device_name(index, info.id);
    let id = {
        // Use the allocated major ID for the NVMe device
        let major_id = NVME_BLOCK_MAJOR_ID.get().unwrap().get();
        DeviceId::new(major_id, MinorId::new(index * aster_block::DEVICE_MINORS))
    };
    let namespace = NvmeNamespace {
        controller: controller.clone(),
        info,
        queue: BioRequestSingleQueue::new(),
        name,
        id,
    };
    let block_device = aster_block::block_device_builder(Box::new(namespace))
        .parent(controller)
        .build();

    aster_device::add_device(&block_device)
        .map_err(|_| NvmeDeviceError::BlockDeviceRegisterFailed)?;

    bio_segment_pool_init();
    Ok(())
}

fn formatted_device_name(index: u32, nsid: u32) -> String {
    format!("nvme{}n{}", index, nsid)
}

impl aster_block::AnyBlockDevice for NvmeNamespace {
    fn enqueue(&self, bio: SubmittedBio) -> Result<(), BioEnqueueError> {
        self.queue.enqueue(bio)
    }

    fn metadata(&self) -> BlockDeviceMeta {
        const { assert!(LBA_SIZE == SECTOR_SIZE) };
        let sectors = self.info.nsze;

        BlockDeviceMeta {
            max_nr_segments_per_bio: self.queue.max_nr_segments_per_bio(),
            nr_sectors: sectors as usize,
        }
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn id(&self) -> DeviceId {
        self.id
    }

    fn kind(&self) -> BlockDeviceKind<'_> {
        BlockDeviceKind::Disk(self)
    }
}

impl WholeDisk for NvmeNamespace {
    fn handle_requests(&self) -> Option<()> {
        let request = self.queue.dequeue();
        debug!("Handle Request: {:?}", request);
        match request.type_() {
            BioType::Read => self.controller.read(self.info.id, request),
            BioType::Write => self.controller.write(self.info.id, request),
            BioType::Flush => self.controller.flush(self.info.id, request),
        }
        Some(())
    }
}

#[cfg(ktest)]
mod test {
    use alloc::{sync::Arc, vec::Vec};

    use aster_block::{
        BLOCK_SIZE, WholeDisk,
        bio::{Bio, BioDirection, BioSegment},
        id::{Bid, Sid},
    };
    use io_util::batch::IoBatch;
    use ostd::{
        info,
        mm::{FrameAllocOptions, VmIo, VmReader, io::util::HasVmReaderWriter},
        prelude::ktest,
    };

    use super::{BioType, NvmeNamespace};

    const TEST_CHAR: u8 = b'B';
    const TEST_BUF_LENGTH: usize = 8192;

    #[ktest]
    fn initialize() {
        ensure_initialized();
    }

    fn ensure_initialized() {
        aster_block::init_for_ktest();

        if aster_block::collect_all().is_empty() {
            component::init_all(
                component::InitStage::Bootstrap,
                component::parse_metadata!(),
            )
            .unwrap();
        }
    }

    #[ktest]
    fn write_then_read() {
        ensure_initialized();

        let device = match aster_block::collect_all()
            .into_iter()
            .find(|d| d.name() == "nvme0n1")
        {
            Some(device) => device,
            None => {
                info!("Skip nvme ktest: NVMe device not found");
                return;
            }
        };
        let device_arc = Arc::clone(&device);

        let namespace_device = device_arc
            .downcast_ref::<NvmeNamespace>()
            .expect("Failed to downcast device");

        let mut write_batch = IoBatch::with_capacity(1);
        create_and_submit_bio(
            namespace_device,
            &mut write_batch,
            BioDirection::ToDevice,
            &[TEST_BUF_LENGTH / BLOCK_SIZE],
            TEST_CHAR,
        );
        namespace_device.handle_requests().unwrap();
        write_batch.wait_all().unwrap();

        let mut read_batch = IoBatch::with_capacity(1);
        let read_bio_segment = create_and_submit_bio(
            namespace_device,
            &mut read_batch,
            BioDirection::FromDevice,
            &[TEST_BUF_LENGTH / BLOCK_SIZE],
            TEST_CHAR,
        )[0]
        .clone();
        namespace_device.handle_requests().unwrap();
        read_batch.wait_all().unwrap();

        let mut read_buf = [0u8; TEST_BUF_LENGTH];
        read_bio_segment
            .dma_slice()
            .read_bytes(0, &mut read_buf)
            .unwrap();
        assert!(read_buf.iter().all(|&x| x == TEST_CHAR));
    }

    /// Submits one bio built from many single-page segments so the driver must issue
    /// multiple NVMe commands for that bio.
    #[ktest]
    fn multi_segment_bio_uses_queue_depth() {
        ensure_initialized();

        let device = match aster_block::collect_all()
            .into_iter()
            .find(|d| d.name() == "nvme0n1")
        {
            Some(device) => device,
            None => {
                info!("Skip nvme ktest: NVMe device not found");
                return;
            }
        };

        let namespace_device = device
            .downcast_ref::<NvmeNamespace>()
            .expect("Failed to downcast device");
        namespace_device.controller.stats().reset_stats();

        const NR_SEGMENTS: usize = 16;

        let mut write_batch = IoBatch::with_capacity(1);
        create_and_submit_bio(
            namespace_device,
            &mut write_batch,
            BioDirection::ToDevice,
            &[1; NR_SEGMENTS],
            TEST_CHAR,
        );
        namespace_device.handle_requests().unwrap();
        write_batch.wait_all().unwrap();

        let peak = namespace_device.controller.stats().max_in_flight();
        assert!(
            peak >= NR_SEGMENTS as u64,
            "expected at least {} in-flight commands at once, got peak {}",
            NR_SEGMENTS,
            peak
        );
    }

    /// Builds and submits one bio whose segments have the given page counts.
    ///
    /// - `&[n]`: one contiguous segment of `n` pages (basic R/W).
    /// - `&[1, 1, ...]`: many single-page segments (exercises multi-command depth).
    fn create_and_submit_bio(
        device: &NvmeNamespace,
        io_batch: &mut IoBatch,
        direction: BioDirection,
        segment_nblocks: &[usize],
        val: u8,
    ) -> Vec<BioSegment> {
        let bio_type = match direction {
            BioDirection::ToDevice => BioType::Write,
            BioDirection::FromDevice => BioType::Read,
        };

        let mut bio_segments = Vec::with_capacity(segment_nblocks.len());
        for &nblocks in segment_nblocks {
            let segment = FrameAllocOptions::new()
                .zeroed(false)
                .alloc_segment(nblocks)
                .unwrap();

            if direction == BioDirection::ToDevice {
                let mut writer = segment.writer();
                let fill_buf = [val; BLOCK_SIZE];
                for _ in 0..nblocks {
                    let mut reader = VmReader::from(fill_buf.as_slice());
                    writer.write(&mut reader);
                }
            }

            bio_segments.push(BioSegment::new_from_segment(segment.into(), direction));
        }

        let bio = Bio::new(
            bio_type,
            Sid::from(Bid::from_offset(0)),
            bio_segments.clone(),
            None,
        );
        bio.submit(device, io_batch).unwrap();

        bio_segments
    }
}
