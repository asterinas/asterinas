// SPDX-License-Identifier: MPL-2.0

use alloc::sync::Arc;

use aster_core::{
    fs::{
        dma_buf::DmaBuf,
        file::{AccessMode, file_table::FdFlags},
    },
    prelude::*,
};
use ostd::mm::PAGE_SIZE;

use crate::{file::DrmFile, gem::prime::DrmPrimeBuffer, ioctl::ioctl_defs};

impl DrmFile {
    pub(super) fn drm_gem_close(&self, cmd: ioctl_defs::GemClose) -> Result<i32> {
        let args = cmd.read()?;
        self.remove_gem_object(args.handle)?;

        Ok(0)
    }

    pub(super) fn drm_prime_handle_to_fd(&self, cmd: ioctl_defs::PrimeHandleToFd) -> Result<i32> {
        bitflags::bitflags! {
            /// Flags accepted by `DRM_IOCTL_PRIME_HANDLE_TO_FD`.
            ///
            /// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/drm/drm.h#L884-L885>.
            #[derive(Clone, Copy, Debug)]
            struct DrmPrimeFlags: u32 {
                const RDWR    = AccessMode::O_RDWR as u32;
                const CLOEXEC = 1 << 19; // O_CLOEXEC
            }
        }

        let mut args = cmd.read()?;
        let flags = DrmPrimeFlags::from_bits(args.flags)
            .ok_or_else(|| errno!(EINVAL, "the PRIME export flags are invalid"))?;
        let access_mode = if flags.contains(DrmPrimeFlags::RDWR) {
            AccessMode::O_RDWR
        } else {
            AccessMode::O_RDONLY
        };
        let fd_flags = if flags.contains(DrmPrimeFlags::CLOEXEC) {
            FdFlags::CLOEXEC
        } else {
            FdFlags::empty()
        };

        let gem_object = self.lookup_gem_object(args.handle)?;
        let dma_buffer: Arc<dyn DmaBuf> = Arc::new(DrmPrimeBuffer::new(gem_object)?);
        args.fd = dma_buffer.into_fd(access_mode, fd_flags)?;

        cmd.write(&args)?;
        Ok(0)
    }

    pub(super) fn drm_prime_fd_to_handle(&self, cmd: ioctl_defs::PrimeFdToHandle) -> Result<i32> {
        let mut args = cmd.read()?;
        let dma_buffer = <dyn DmaBuf>::from_fd(args.fd)?;

        let buffer = dma_buffer
            .downcast_ref::<DrmPrimeBuffer>()
            .ok_or_else(|| errno!(EINVAL, "the dma-buf was not exported by DRM"))?;

        // TODO: Compare the exporting and importing DRM devices before supporting multiple devices.
        // Reuse the original GEM object for same-device imports.
        // For cross-device imports, look up an existing handle by dma-buf identity
        // before asking the target driver to create a local GEM object.
        args.handle = self.get_or_add_gem_handle(buffer.object())?;

        cmd.write(&args)?;
        Ok(0)
    }

    pub(super) fn drm_mode_create_dumb(&self, cmd: ioctl_defs::ModeCreateDumb) -> Result<i32> {
        let mut args = cmd.read()?;

        if args.width == 0 || args.height == 0 || args.bpp == 0 {
            return Err(errno!(
                EINVAL,
                "the dumb-buffer dimensions and bits per pixel must be nonzero"
            ));
        }

        let bits_per_row = u64::from(args.width) * u64::from(args.bpp);
        let Ok(pitch) = u32::try_from(bits_per_row.div_ceil(8)) else {
            return Err(errno!(EINVAL, "the dumb-buffer pitch overflows u32"));
        };

        // Linux rejects dumb buffers whose page-aligned size does not fit in `u32`,
        // even though the UAPI exposes the resulting size as `u64`.
        let Some(size) = pitch
            .checked_mul(args.height)
            .and_then(|size| size.checked_next_multiple_of(PAGE_SIZE as u32))
        else {
            return Err(errno!(
                EINVAL,
                "the page-aligned dumb-buffer size overflows u32"
            ));
        };

        let gem_ops = self.device().as_gem_ops().ok_or(Errno::EOPNOTSUPP)?;
        let gem_object = gem_ops.create_dumb(size as usize)?;

        args.pitch = pitch;
        args.size = gem_object.size() as u64;

        args.handle = self.add_gem_object(gem_object)?;
        if let Err(err) = cmd.write(&args) {
            let _ = self.remove_gem_object(args.handle);
            return Err(err);
        }

        Ok(0)
    }

    pub(super) fn drm_mode_map_dumb(&self, cmd: ioctl_defs::ModeMapDumb) -> Result<i32> {
        let mut args = cmd.read()?;
        args.offset = self.map_gem_handle(args.handle)?;
        cmd.write(&args)?;

        Ok(0)
    }

    pub(super) fn drm_mode_destroy_dumb(&self, cmd: ioctl_defs::ModeDestroyDumb) -> Result<i32> {
        let args = cmd.read()?;
        self.remove_gem_object(args.handle)?;

        Ok(0)
    }
}

/// `struct drm_gem_close` in Linux.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/drm/drm.h#L600-L605>.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(super) struct DrmGemClose {
    handle: u32,
    pad: u32,
}

/// `struct drm_prime_handle` in Linux.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.18/source/include/uapi/drm/drm.h#L915-L925>.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(super) struct DrmPrimeHandle {
    handle: u32,
    flags: u32,
    fd: i32,
}

/// `struct drm_mode_create_dumb` in Linux.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/drm/drm_mode.h#L1057-L1079>.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(super) struct DrmModeCreateDumb {
    height: u32,
    width: u32,
    bpp: u32,
    flags: u32,
    handle: u32,
    pitch: u32,
    size: u64,
}

/// `struct drm_mode_map_dumb` in Linux.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/drm/drm_mode.h#L1081-L1092>.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(super) struct DrmModeMapDumb {
    handle: u32,
    pad: u32,
    offset: u64,
}

/// `struct drm_mode_destroy_dumb` in Linux.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/drm/drm_mode.h#L1094-L1096>.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(super) struct DrmModeDestroyDumb {
    handle: u32,
}
