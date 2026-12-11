// SPDX-License-Identifier: MPL-2.0

//! A simpledrm driver backed by the bootloader-provided framebuffer.
//!
//! It obtains framebuffer information from `aster-framebuffer` and registers
//! the resulting DRM device with `aster-drm`.

#![no_std]
#![deny(unsafe_code)]

extern crate alloc;

// Set this crate's log prefix for `ostd::log`.
macro_rules! __log_prefix {
    () => {
        "simpledrm: "
    };
}

use alloc::{boxed::Box, sync::Arc, vec};
use core::{any::Any, fmt::Debug};

use aster_core::{device::fb, prelude::*};
use aster_device::{
    bus::Driver,
    common::{self, Attr},
};
use aster_drm::{
    device::{DrmDevice, DrmFeatures},
    gem::{DrmGemOps, object::DrmGemObject, shmem::DrmGemShmemBackend},
    kms::{
        DrmKms, DrmKmsOps, KmsModeConfig,
        display_info::{DrmDisplayInfo, SubpixelOrder},
        display_mode::DrmDisplayMode,
        objects::{
            KmsObjectIndex,
            builder::KmsObjectStoreBuilder,
            connector::{
                DrmConnector, DrmConnectorProbeState, DrmConnectorStatus, DrmConnectorType,
            },
            encoder::DrmEncoderType,
            framebuffer::DrmFramebuffer,
            plane::DrmPlaneType,
        },
        pixel_format::DrmPixelFormat,
    },
    utils::{DrmRect, DrmSize},
};
use aster_framebuffer::{device::FramebufferDevice, framebuffer::FrameBuffer, pixel::PixelFormat};
use aster_platform::{PlatformBus, PlatformBusDevice};
use component::{ComponentInitError, init_component};

const SIMPLEDRM_NAME: &str = "simpledrm";
const SIMPLEDRM_DESC: &str = "DRM driver for simple-framebuffer platform devices";

#[init_component(process)]
fn init() -> Result<(), ComponentInitError> {
    aster_platform::register_driver(Box::new(SimpleDrmDriver))
        .map_err(|_| ComponentInitError::Unknown)?;
    Ok(())
}

struct SimpleDrmDriver;

impl Driver<PlatformBus> for SimpleDrmDriver {
    fn name(&self) -> &str {
        FramebufferDevice::NAME
    }

    fn match_data(&self) -> &str {
        self.name()
    }

    fn on_probe(&self, parent: &Arc<PlatformBusDevice>) -> common::Result<()> {
        let payload: &dyn Any = parent.payload().as_ref();
        let desc = payload
            .downcast_ref::<FramebufferDevice>()
            .ok_or(common::Error::NoDriver)?;

        let framebuffer = desc
            .framebuffer()
            .map_err(|err| probe_error(err, "cannot initialize boot framebuffer"))?;
        // TODO: Set up DRM-backed fbdev emulation after registering the DRM device.
        let fb = fb::register(parent.clone(), framebuffer.clone())
            .map_err(|err| probe_error(err, "cannot register fbdev device"))?;

        let device = match SimpleDrmDevice::new(framebuffer) {
            Ok(device) => device,
            Err(err) => {
                fb::unregister(&fb);
                return Err(probe_error(err, "cannot create DRM device"));
            }
        };
        if let Err(err) = aster_drm::register_device(parent.clone(), Arc::new(device)) {
            fb::unregister(&fb);
            return Err(probe_error(err, "cannot register DRM device"));
        }

        Ok(())
    }

    fn on_release(&self, _parent: &Arc<PlatformBusDevice>) {
        // FIXME: Implement removal of the boot display.
        panic!("simpledrm driver removal is not supported");
    }

    fn dev_attrs(&self) -> &'static [Attr<PlatformBusDevice>] {
        &[]
    }

    fn suppress_bind_attrs(&self) -> bool {
        true
    }
}

fn probe_error(err: impl Debug, err_msg: &str) -> common::Error {
    ostd::error!("{err_msg}: {err:?}");
    common::Error::ProbeFailed
}

#[derive(Debug)]
struct SimpleDrmDevice {
    boot_framebuffer: Arc<FrameBuffer>,
    features: DrmFeatures,
    pixel_format: DrmPixelFormat,
    kms: DrmKms,
}

impl SimpleDrmDevice {
    fn new(boot_framebuffer: Arc<FrameBuffer>) -> Result<Self> {
        let mut builder = KmsObjectStoreBuilder::default();
        let pixel_format = match boot_framebuffer.pixel_format() {
            PixelFormat::BgrReserved => DrmPixelFormat::XRGB8888,
            format => {
                // TODO: Derive the exact DRM format once framebuffer initialization
                // preserves the complete boot framebuffer layout.
                //
                // Until then, advertise XRGB8888 so simpledrm remains available for
                // KMS query tests. This may not match the actual framebuffer layout.
                ostd::warn!(
                    "Boot framebuffer format {:?} has no DRM mapping; assuming XRGB8888",
                    format
                );
                DrmPixelFormat::XRGB8888
            }
        };
        let primary = builder.add_plane(DrmPlaneType::Primary, vec![pixel_format])?;
        let crtc = builder.add_crtc(0, primary, None)?;
        let encoder = builder.add_encoder(DrmEncoderType::Virtual)?;
        let connector = builder.add_connector(DrmConnectorType::Virtual)?;

        builder.attach_plane_to_crtc(primary, crtc)?;
        builder.attach_encoder_to_crtc(encoder, crtc)?;
        builder.attach_connector_to_encoder(connector, encoder)?;

        let width = u32::try_from(boot_framebuffer.width())?;
        let height = u32::try_from(boot_framebuffer.height())?;

        let mode_config = KmsModeConfig::new(DrmSize::new(1, 1), DrmSize::new(width, height))?
            .set_shadow_buffer();
        let kms = DrmKms::new(mode_config, builder.build()?);

        Ok(Self {
            boot_framebuffer,
            features: DrmFeatures::empty(),
            pixel_format,
            kms,
        })
    }

    fn flush_framebuffer(&self, framebuffer: &DrmFramebuffer, source_rect: DrmRect) -> Result<()> {
        if framebuffer.pixel_format() != self.pixel_format {
            return Err(errno!(
                EINVAL,
                "the DRM framebuffer format is not supported by simpledrm"
            ));
        }

        let framebuffer_size = framebuffer.size();
        let framebuffer_rect =
            DrmRect::new(0, 0, framebuffer_size.width(), framebuffer_size.height());
        if !framebuffer_rect.contains_rect(&source_rect) {
            return Err(errno!(
                EINVAL,
                "the simpledrm scanout rectangle exceeds the DRM framebuffer"
            ));
        }

        let output_width = self.boot_framebuffer.width();
        let output_height = self.boot_framebuffer.height();
        if source_rect.width() as usize != output_width
            || source_rect.height() as usize != output_height
        {
            return Err(errno!(
                EINVAL,
                "the simpledrm scanout size does not match the physical framebuffer"
            ));
        }

        let bytes_per_pixel = framebuffer.pixel_format().bytes_per_pixel();
        let row_len = output_width
            .checked_mul(bytes_per_pixel)
            .ok_or(Errno::EOVERFLOW)?;
        let destination_pitch = self.boot_framebuffer.line_size();
        if row_len > destination_pitch {
            return Err(errno!(
                EINVAL,
                "the simpledrm scanout row exceeds the physical framebuffer pitch"
            ));
        }

        let source_pitch = framebuffer.pitch() as usize;
        let framebuffer_offset = framebuffer.offset() as usize;
        let source_x = source_rect.x() as usize;
        let source_y = source_rect.y() as usize;

        let source_x_bytes = source_x
            .checked_mul(bytes_per_pixel)
            .ok_or(Errno::EOVERFLOW)?;
        let mut row = vec![0; row_len];

        for row_index in 0..output_height {
            let source_offset =
                framebuffer_offset + (source_y + row_index) * source_pitch + source_x_bytes;
            framebuffer
                .gem_object()
                .read_bytes(source_offset, row.as_mut_slice())?;
            let destination_offset = row_index * destination_pitch;
            self.boot_framebuffer
                .write_bytes_at(destination_offset, row.as_slice())?;
        }

        Ok(())
    }
}

impl DrmDevice for SimpleDrmDevice {
    fn name(&self) -> &str {
        SIMPLEDRM_NAME
    }

    fn desc(&self) -> &str {
        SIMPLEDRM_DESC
    }

    fn features(&self) -> DrmFeatures {
        self.features
    }

    fn as_gem_ops(&self) -> Option<&dyn DrmGemOps> {
        Some(self)
    }

    fn as_kms_ops(&self) -> Option<&dyn DrmKmsOps> {
        Some(self)
    }
}

impl DrmGemOps for SimpleDrmDevice {
    fn create_dumb(&self, size: usize) -> Result<Arc<DrmGemObject>> {
        DrmGemShmemBackend::new_object(size)
    }
}

impl DrmKmsOps for SimpleDrmDevice {
    fn kms(&self) -> &DrmKms {
        &self.kms
    }

    fn probe_connector(&self, _connector: &DrmConnector) -> Result<DrmConnectorProbeState> {
        const SIMPLEDRM_VREFRESH_HZ: u32 = 60;
        const SIMPLEDRM_ASSUMED_DPI: u32 = 96;

        let width = u32::try_from(self.boot_framebuffer.width())?;
        let height = u32::try_from(self.boot_framebuffer.height())?;
        let resolution = DrmSize::new(width, height);

        let display_mode = DrmDisplayMode::from_size(resolution, SIMPLEDRM_VREFRESH_HZ)?;
        // `simpledrm` only has the boot framebuffer's pixel geometry here,
        // so it relies on the shared physical-size fallback path.
        let display_info =
            DrmDisplayInfo::from_dpi(resolution, SIMPLEDRM_ASSUMED_DPI, SubpixelOrder::Unknown)?;
        Ok(DrmConnectorProbeState::new(
            DrmConnectorStatus::Connected,
            vec![display_mode],
            display_info,
        ))
    }

    fn set_crtc(
        &self,
        _crtc_index: KmsObjectIndex,
        framebuffer: Option<&DrmFramebuffer>,
        source_rect: DrmRect,
    ) -> Result<()> {
        // simpledrm has a single CRTC backed by the boot framebuffer, so the CRTC index is unused.
        // With no framebuffer, there is nothing to copy to the firmware framebuffer.
        // simpledrm cannot turn off the firmware display, so the last image remains visible
        // while the DRM core clears its state.
        if let Some(framebuffer) = framebuffer {
            self.flush_framebuffer(framebuffer, source_rect)?;
        }
        Ok(())
    }

    fn refresh_dirty_fb(
        &self,
        framebuffer: &DrmFramebuffer,
        source_rects: &[DrmRect],
    ) -> Result<()> {
        for source_rect in source_rects {
            self.flush_framebuffer(framebuffer, *source_rect)?;
        }

        Ok(())
    }
}
