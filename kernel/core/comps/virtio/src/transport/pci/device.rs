// SPDX-License-Identifier: MPL-2.0

use alloc::{boxed::Box, sync::Arc};
use core::fmt::Debug;

use aster_device::common::Error;
use aster_pci::{bus::PciDevice, cfg_space::BarAccess};
use aster_util::{field_ptr, safe_ptr::SafePtr};
use ostd::{
    info,
    io::IoMem,
    irq::IrqCallbackFunction,
    mm::{HasDaddr, HasSize, dma::DmaCoherent},
    warn,
};

use super::{
    VirtioPciInterrupt,
    capability::VirtioPciCapability,
    common_cfg::{VirtioPciCfgU64Ext, VirtioPciCommonCfg},
    intx::IsrRegister,
};
use crate::{
    VirtioDeviceType,
    queue::{AvailRing, Descriptor, UsedRing},
    transport::{DeviceStatus, QueueNotifier, VirtioTransport, VirtioTransportError},
};

struct VirtioPciNotify {
    multiplier: usize,
    region: IoMem,
}

pub(super) struct VirtioPciModernTransport {
    device_type: VirtioDeviceType,
    common_device: Arc<PciDevice>,
    common_cfg: SafePtr<VirtioPciCommonCfg, IoMem>,
    device_cfg: Option<IoMem>,
    notify: VirtioPciNotify,
    interrupt: VirtioPciInterrupt,
}

impl Debug for VirtioPciModernTransport {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("PCIVirtioModernDevice")
            .field("common_device", &self.common_device)
            .finish()
    }
}

impl VirtioTransport for VirtioPciModernTransport {
    fn device_type(&self) -> VirtioDeviceType {
        self.device_type
    }

    fn set_queue(
        &mut self,
        idx: u16,
        queue_size: u16,
        descriptor_ptr: &SafePtr<Descriptor, Arc<DmaCoherent>>,
        avail_ring_ptr: &SafePtr<AvailRing, Arc<DmaCoherent>>,
        used_ring_ptr: &SafePtr<UsedRing, Arc<DmaCoherent>>,
    ) -> Result<(), VirtioTransportError> {
        if idx >= self.num_queues() {
            return Err(VirtioTransportError::InvalidArgs);
        }
        field_ptr!(&self.common_cfg, VirtioPciCommonCfg, queue_select)
            .write_once(&idx)
            .unwrap();
        debug_assert_eq!(
            field_ptr!(&self.common_cfg, VirtioPciCommonCfg, queue_select)
                .read_once()
                .unwrap(),
            idx
        );

        field_ptr!(&self.common_cfg, VirtioPciCommonCfg, queue_size)
            .write_once(&queue_size)
            .unwrap();

        field_ptr!(&self.common_cfg, VirtioPciCommonCfg, queue_desc)
            .write_u64(descriptor_ptr.daddr() as u64)
            .unwrap();
        field_ptr!(&self.common_cfg, VirtioPciCommonCfg, queue_driver)
            .write_u64(avail_ring_ptr.daddr() as u64)
            .unwrap();
        field_ptr!(&self.common_cfg, VirtioPciCommonCfg, queue_device)
            .write_u64(used_ring_ptr.daddr() as u64)
            .unwrap();

        // Enable queue
        field_ptr!(&self.common_cfg, VirtioPciCommonCfg, queue_enable)
            .write_once(&1u16)
            .unwrap();
        Ok(())
    }

    fn queue_notifier(&self, index: u16) -> Result<QueueNotifier, VirtioTransportError> {
        if index >= self.num_queues() {
            return Err(VirtioTransportError::InvalidArgs);
        }
        field_ptr!(&self.common_cfg, VirtioPciCommonCfg, queue_select)
            .write_once(&index)
            .map_err(|_| VirtioTransportError::DeviceStatusError)?;
        let notify_off = field_ptr!(&self.common_cfg, VirtioPciCommonCfg, queue_notify_off)
            .read_once()
            .map_err(|_| VirtioTransportError::DeviceStatusError)?;
        let offset = usize::from(notify_off)
            .checked_mul(self.notify.multiplier)
            .ok_or(VirtioTransportError::InvalidArgs)?;
        if size_of::<u16>() > self.notify.region.size().saturating_sub(offset) {
            return Err(VirtioTransportError::InvalidArgs);
        }
        Ok(QueueNotifier::Pci(SafePtr::new(
            self.notify.region.clone(),
            offset,
        )))
    }

    fn num_queues(&self) -> u16 {
        field_ptr!(&self.common_cfg, VirtioPciCommonCfg, num_queues)
            .read_once()
            .unwrap()
    }

    fn device_config_mem(&self) -> Option<IoMem> {
        self.device_cfg.clone()
    }

    fn device_config_bar(&self) -> Option<(BarAccess, usize)> {
        None
    }

    fn read_device_features(&self) -> u64 {
        // select low
        field_ptr!(&self.common_cfg, VirtioPciCommonCfg, device_feature_select)
            .write_once(&0u32)
            .unwrap();
        let device_feature_low = field_ptr!(&self.common_cfg, VirtioPciCommonCfg, device_features)
            .read_once()
            .unwrap();
        // select high
        field_ptr!(&self.common_cfg, VirtioPciCommonCfg, device_feature_select)
            .write_once(&1u32)
            .unwrap();
        let device_feature_high = field_ptr!(&self.common_cfg, VirtioPciCommonCfg, device_features)
            .read_once()
            .unwrap() as u64;
        (device_feature_high << 32) | device_feature_low as u64
    }

    fn write_driver_features(&mut self, features: u64) -> Result<(), VirtioTransportError> {
        let low = features as u32;
        let high = (features >> 32) as u32;
        field_ptr!(&self.common_cfg, VirtioPciCommonCfg, driver_feature_select)
            .write_once(&0u32)
            .unwrap();
        field_ptr!(&self.common_cfg, VirtioPciCommonCfg, driver_features)
            .write_once(&low)
            .unwrap();
        field_ptr!(&self.common_cfg, VirtioPciCommonCfg, driver_feature_select)
            .write_once(&1u32)
            .unwrap();
        field_ptr!(&self.common_cfg, VirtioPciCommonCfg, driver_features)
            .write_once(&high)
            .unwrap();
        Ok(())
    }

    fn read_device_status(&self) -> DeviceStatus {
        let status = field_ptr!(&self.common_cfg, VirtioPciCommonCfg, device_status)
            .read_once()
            .unwrap();
        DeviceStatus::from_bits(status).unwrap()
    }

    fn write_device_status(&mut self, status: DeviceStatus) -> Result<(), VirtioTransportError> {
        field_ptr!(&self.common_cfg, VirtioPciCommonCfg, device_status)
            .write_once(&(status.bits()))
            .unwrap();
        Ok(())
    }

    fn max_queue_size(&self, idx: u16) -> Result<u16, VirtioTransportError> {
        field_ptr!(&self.common_cfg, VirtioPciCommonCfg, queue_select)
            .write_once(&idx)
            .unwrap();
        debug_assert_eq!(
            field_ptr!(&self.common_cfg, VirtioPciCommonCfg, queue_select)
                .read_once()
                .unwrap(),
            idx
        );

        Ok(field_ptr!(&self.common_cfg, VirtioPciCommonCfg, queue_size)
            .read_once()
            .unwrap())
    }

    fn install_interrupt_callbacks(&mut self) {
        self.interrupt.install_callbacks();
    }

    fn register_queue_callback(
        &mut self,
        index: u16,
        func: Box<IrqCallbackFunction>,
        single_interrupt: bool,
    ) -> Result<(), VirtioTransportError> {
        if index >= self.num_queues() {
            return Err(VirtioTransportError::InvalidArgs);
        }
        self.interrupt
            .register_queue_callback(func, single_interrupt, |vector| {
                field_ptr!(&self.common_cfg, VirtioPciCommonCfg, queue_select)
                    .write_once(&index)
                    .map_err(|_| VirtioTransportError::DeviceStatusError)?;
                let register = field_ptr!(&self.common_cfg, VirtioPciCommonCfg, queue_msix_vector);
                register
                    .write_once(&vector)
                    .map_err(|_| VirtioTransportError::DeviceStatusError)?;
                if register.read_once() != Ok(vector) {
                    return Err(VirtioTransportError::DeviceStatusError);
                }
                Ok(())
            })
    }

    fn register_cfg_callback(
        &mut self,
        func: Box<IrqCallbackFunction>,
    ) -> Result<(), VirtioTransportError> {
        self.interrupt.register_cfg_callback(func, |vector| {
            let register = field_ptr!(&self.common_cfg, VirtioPciCommonCfg, config_msix_vector);
            register
                .write_once(&vector)
                .map_err(|_| VirtioTransportError::DeviceStatusError)?;
            if register.read_once() != Ok(vector) {
                return Err(VirtioTransportError::DeviceStatusError);
            }
            Ok(())
        })
    }

    fn is_legacy_version(&self) -> bool {
        // TODO: Support legacy version
        false
    }
}

impl VirtioPciModernTransport {
    pub(super) fn new(common_device: Arc<PciDevice>) -> Result<Self, Error> {
        let device_id = common_device.device_id().device_id;
        let device_type_value = if device_id <= 0x1040 {
            device_id - 0x1000
        } else {
            device_id - 0x1040
        };

        let device_type = match VirtioDeviceType::try_from(device_type_value as u8) {
            Ok(device) => device,
            Err(_) => {
                warn!("Unrecognized virtio-pci device ID: {:x?}", device_id);
                return Err(Error::ProbeFailed);
            }
        };

        info!("Found device: {:?}", device_type);

        let mut notify = None;
        let mut common_cfg = None;
        let mut device_cfg = None;
        let mut isr_cfg = None;
        let vndr_caps = common_device.iter_vndr_capability();
        let bar_manager = common_device.bar_manager();
        for capability in vndr_caps.filter_map(|cap| VirtioPciCapability::parse(bar_manager, cap)) {
            match capability {
                VirtioPciCapability::Common(region) if common_cfg.is_none() => {
                    common_cfg = VirtioPciCommonCfg::new(region);
                }
                VirtioPciCapability::Notify { region, multiplier } if notify.is_none() => {
                    notify = Some(VirtioPciNotify { multiplier, region });
                }
                VirtioPciCapability::Isr(region) if isr_cfg.is_none() => {
                    isr_cfg = IsrRegister::new(BarAccess::Memory(region), 0);
                }
                VirtioPciCapability::Device(region) if device_cfg.is_none() => {
                    device_cfg = Some(region);
                }
                _ => {}
            }
        }
        let notify = notify.ok_or(Error::ResourceUnavailable)?;
        let common_cfg = common_cfg.ok_or(Error::ResourceUnavailable)?;

        let interrupt = VirtioPciInterrupt::new(&common_device, isr_cfg)?;

        Ok(Self {
            device_type,
            common_device,
            common_cfg,
            device_cfg,
            notify,
            interrupt,
        })
    }
}
