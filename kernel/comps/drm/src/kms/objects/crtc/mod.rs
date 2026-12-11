// SPDX-License-Identifier: MPL-2.0

use alloc::sync::{Arc, Weak};
use core::num::NonZeroU32;

use aster_core::prelude::*;

use self::vblank::DrmVblank;
use crate::kms::{
    DrmKmsOps,
    objects::{
        KmsObjectId, KmsObjectIndex, OwnedKmsObjectId, plane::DrmPlane,
        property::DrmPropertyAttachments,
    },
};

pub mod vblank;
mod vblank_timer;

/// A display pipeline that scans out planes using a display mode.
#[derive(Debug)]
pub struct DrmCrtc {
    id: OwnedKmsObjectId,
    index: KmsObjectIndex,
    config: DrmCrtcConfig,
    properties: DrmPropertyAttachments,
    vblank: Arc<DrmVblank>,
}

impl DrmCrtc {
    pub(super) fn new(
        id: OwnedKmsObjectId,
        index: KmsObjectIndex,
        config: DrmCrtcConfig,
        properties: DrmPropertyAttachments,
        vblank_refresh_hz: Option<NonZeroU32>,
    ) -> Self {
        Self {
            id,
            index,
            config,
            properties,
            vblank: DrmVblank::new(vblank_refresh_hz),
        }
    }

    pub(crate) fn id(&self) -> KmsObjectId {
        self.id.value()
    }

    pub(crate) fn index(&self) -> KmsObjectIndex {
        self.index
    }

    pub(crate) fn gamma_size(&self) -> u32 {
        self.config.gamma_size
    }

    pub(crate) fn primary_plane(&self) -> &Weak<DrmPlane> {
        &self.config.primary_plane
    }

    pub(crate) fn properties(&self) -> &DrmPropertyAttachments {
        &self.properties
    }

    pub(crate) fn vblank(&self) -> &Arc<DrmVblank> {
        &self.vblank
    }

    pub(crate) fn enable_vblank(&self, kms_ops: &dyn DrmKmsOps) -> Result<()> {
        self.vblank.enable();
        if let Err(error) = kms_ops.enable_vblank(self) {
            self.vblank.disable();
            return Err(error);
        }

        Ok(())
    }

    pub(crate) fn disable_vblank(&self, kms_ops: &dyn DrmKmsOps) {
        kms_ops.disable_vblank(self);
        self.vblank.disable();
    }
}

/// Immutable configuration of a DRM CRTC.
#[derive(Debug)]
pub(super) struct DrmCrtcConfig {
    pub gamma_size: u32,
    pub primary_plane: Weak<DrmPlane>,
    #[expect(dead_code)]
    pub cursor_plane: Weak<DrmPlane>,
}
