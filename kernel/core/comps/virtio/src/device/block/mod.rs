// SPDX-License-Identifier: MPL-2.0

pub mod device;

use core::mem::offset_of;

use aster_block::SECTOR_SIZE;
use aster_util::safe_ptr::SafePtr;
use bitflags::bitflags;
use int_to_c_enum::TryFromInt;
use ostd_pod::FromZeros;

use crate::transport::{ConfigManager, VirtioTransport, VirtioTransportError};

pub const DEVICE_NAME: &str = "Virtio-Block";

bitflags! {
    /// features for virtio block device
    #[derive(Clone, Copy, Debug)]
    struct BlockFeatures: u64 {
        const BARRIER       = 1 << 0;
        const SIZE_MAX      = 1 << 1;
        const SEG_MAX       = 1 << 2;
        const GEOMETRY      = 1 << 4;
        const RO            = 1 << 5;
        const BLK_SIZE      = 1 << 6;
        const SCSI          = 1 << 7;
        const FLUSH         = 1 << 9;
        const TOPOLOGY      = 1 << 10;
        const CONFIG_WCE    = 1 << 11;
        const MQ            = 1 << 12;
        const DISCARD       = 1 << 13;
        const WRITE_ZEROES  = 1 << 14;

        const ALL_SUPPORTED = Self::BLK_SIZE.bits() | Self::FLUSH.bits();
    }
}

impl BlockFeatures {
    pub(super) fn negotiated_with_device(device_features: u64) -> Self {
        BlockFeatures::from_bits_truncate(device_features) & Self::ALL_SUPPORTED
    }
}

#[repr(u32)]
#[derive(Clone, Copy, Debug, TryFromInt)]
enum ReqType {
    In = 0,
    Out = 1,
    Flush = 4,
    GetId = 8,
    Discard = 11,
    WriteZeroes = 13,
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, TryFromInt)]
enum RespStatus {
    /// Ok.
    Ok = 0,
    /// IoErr.
    IoErr = 1,
    /// Unsupported yet.
    Unsupported = 2,
    /// Not ready.
    _NotReady = 3,
}

#[padding_struct]
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
struct VirtioBlockConfig {
    /// The number of 512-byte sectors.
    capacity: u64,
    /// The maximum segment size.
    size_max: u32,
    /// The maximum number of segments.
    seg_max: u32,
    /// The geometry of the device.
    geometry: VirtioBlockGeometry,
    /// The block size. If `logical_block_size` is not given in qemu cmdline,
    /// `blk_size` will be set to sector size (512 bytes) by default.
    blk_size: u32,
    /// The topology of the device.
    topology: VirtioBlockTopology,
    /// Writeback mode.
    writeback: u8,
    unused0: u8,
    /// The number of virtqueues.
    num_queues: u16,
    /// The maximum discard sectors for one segment.
    max_discard_sectors: u32,
    /// The maximum number of discard segments in a discard command.
    max_discard_seg: u32,
    /// Discard commands must be aligned to this number of sectors.
    discard_sector_alignment: u32,
    /// The maximum number of write zeroes sectors in one segment.
    max_write_zeroes_sectors: u32,
    /// The maximum number of segments in a write zeroes command.
    max_write_zeroes_seg: u32,
    /// Set if a write zeroes command may result in the
    /// deallocation of one or more of the sectors.
    write_zeros_may_unmap: u8,
    unused1: [u8; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
struct VirtioBlockGeometry {
    cylinders: u16,
    heads: u8,
    sectors: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
struct VirtioBlockTopology {
    /// Exponent for physical block per logical block.
    physical_block_exp: u8,
    /// Alignment offset in logical blocks.
    alignment_offset: u8,
    /// Minimum I/O size without performance penalty in logical blocks.
    min_io_size: u16,
    /// Optimal sustained I/O size in logical blocks.
    opt_io_size: u32,
}

impl VirtioBlockConfig {
    pub(self) fn new_manager(transport: &dyn VirtioTransport) -> ConfigManager<Self> {
        let safe_ptr = transport
            .device_config_mem()
            .map(|mem| SafePtr::new(mem, 0));
        let bar_space = transport.device_config_bar();

        ConfigManager::new(safe_ptr, bar_space)
    }

    pub(self) const fn sector_size() -> usize {
        SECTOR_SIZE
    }
}

impl ConfigManager<VirtioBlockConfig> {
    fn read_config(
        &self,
        transport: &dyn VirtioTransport,
    ) -> Result<VirtioBlockConfig, VirtioTransportError> {
        let mut blk_config = VirtioBlockConfig::new_zeroed();
        blk_config.capacity = self.capacity_sectors(transport)?;
        blk_config.size_max = self.read_once(offset_of!(VirtioBlockConfig, size_max))?;
        blk_config.seg_max = self.read_once(offset_of!(VirtioBlockConfig, seg_max))?;
        let geometry = offset_of!(VirtioBlockConfig, geometry);
        blk_config.geometry.cylinders =
            self.read_once(geometry + offset_of!(VirtioBlockGeometry, cylinders))?;
        blk_config.geometry.heads =
            self.read_once(geometry + offset_of!(VirtioBlockGeometry, heads))?;
        blk_config.geometry.sectors =
            self.read_once(geometry + offset_of!(VirtioBlockGeometry, sectors))?;
        blk_config.blk_size = self.read_once(offset_of!(VirtioBlockConfig, blk_size))?;

        if self.is_modern() {
            // TODO: read more field if modern interface exists.
        }

        Ok(blk_config)
    }

    fn capacity_sectors(
        &self,
        transport: &dyn VirtioTransport,
    ) -> Result<u64, VirtioTransportError> {
        read_stable_capacity(
            || transport.config_generation(),
            || {
                let offset = offset_of!(VirtioBlockConfig, capacity);
                let low = self.read_once::<u32>(offset)?;
                let high = self.read_once::<u32>(offset + size_of::<u32>())?;
                Ok((u64::from(high) << 32) | u64::from(low))
            },
        )
    }
}

/// Reads a consistent snapshot of the device capacity.
///
/// A resize can occur between reads of the two 32-bit halves of the capacity.
/// Both callbacks must refer to the same device throughout the call,
/// and each call to `read_fn` must sample the full 64-bit capacity.
///
/// The function retries inconsistent samples without a limit.
/// Callers should avoid holding a spin lock or running in interrupt context.
///
/// Returns the first error from `read_fn` immediately.
fn read_stable_capacity(
    mut generation_fn: impl FnMut() -> Option<u32>,
    mut read_fn: impl FnMut() -> Result<u64, VirtioTransportError>,
) -> Result<u64, VirtioTransportError> {
    let mut generation = generation_fn();
    loop {
        let capacity = read_fn()?;
        let stable = match generation {
            Some(before) => {
                generation = generation_fn();
                generation == Some(before)
            }
            None => capacity == read_fn()?,
        };
        if stable {
            return Ok(capacity);
        }
    }
}
