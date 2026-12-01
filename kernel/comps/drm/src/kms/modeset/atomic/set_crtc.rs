// SPDX-License-Identifier: MPL-2.0

use alloc::{sync::Arc, vec, vec::Vec};

use aster_core::prelude::*;

use super::{DrmAtomicRequest, DrmAtomicState};
use crate::{
    kms::{
        display_mode::DrmDisplayMode,
        modeset::KmsModesetState,
        objects::{
            KmsObjectStore,
            connector::DrmConnector,
            crtc::DrmCrtc,
            framebuffer::DrmFramebuffer,
            property::{DrmStandardProperty, blob::DrmPropertyBlob},
        },
    },
    utils::DrmFixedPoint,
};

/// The scanout and connector configuration requested by SETCRTC.
pub struct KmsSetCrtcConfig {
    mode_blob: Arc<DrmPropertyBlob>,
    framebuffer: Arc<DrmFramebuffer>,
    x: u32,
    y: u32,
    connectors: Vec<Arc<DrmConnector>>,
}

impl KmsSetCrtcConfig {
    pub(crate) fn new(
        mode_blob: Arc<DrmPropertyBlob>,
        framebuffer: Arc<DrmFramebuffer>,
        x: u32,
        y: u32,
        connectors: Vec<Arc<DrmConnector>>,
    ) -> Self {
        Self {
            mode_blob,
            framebuffer,
            x,
            y,
            connectors,
        }
    }
}

impl DrmAtomicState {
    pub fn build_from_set_crtc_requests(
        modeset_state: &KmsModesetState,
        object_store: &KmsObjectStore,
        crtc: &Arc<DrmCrtc>,
        set_crtc_config: Option<&KmsSetCrtcConfig>,
    ) -> Result<Self> {
        let static_objects = object_store.static_objects();

        let primary_plane = crtc.primary_plane().upgrade().ok_or(Errno::ENOENT)?;
        let crtc_id = u64::from(crtc.id());
        let mode_id = set_crtc_config.map_or(0, |config| u64::from(config.mode_blob.id()));
        let fb_id = set_crtc_config.map_or(0, |config| u64::from(config.framebuffer.id()));
        let plane_crtc_id = set_crtc_config.map_or(0, |_| crtc_id);
        let (x, y, width, height) = if let Some(config) = set_crtc_config {
            let mode = DrmDisplayMode::try_from(config.mode_blob.as_ref())?;
            (config.x, config.y, mode.hdisplay(), mode.vdisplay())
        } else {
            (0, 0, 0, 0)
        };
        let source_value =
            |pixels| DrmFixedPoint::try_from_integer(pixels).map(|value| u64::from(value.raw()));

        let mut requests = vec![
            DrmAtomicRequest::from_standard_properties(
                static_objects,
                crtc.id(),
                &[
                    (DrmStandardProperty::ModeId, mode_id),
                    (
                        DrmStandardProperty::Active,
                        u64::from(set_crtc_config.is_some()),
                    ),
                ],
            )?,
            DrmAtomicRequest::from_standard_properties(
                static_objects,
                primary_plane.id(),
                &[
                    (DrmStandardProperty::FbId, fb_id),
                    (DrmStandardProperty::CrtcId, plane_crtc_id),
                    (DrmStandardProperty::SrcX, source_value(x)?),
                    (DrmStandardProperty::SrcY, source_value(y)?),
                    (DrmStandardProperty::SrcW, source_value(width)?),
                    (DrmStandardProperty::SrcH, source_value(height)?),
                    (DrmStandardProperty::CrtcX, 0),
                    (DrmStandardProperty::CrtcY, 0),
                    (DrmStandardProperty::CrtcW, u64::from(width)),
                    (DrmStandardProperty::CrtcH, u64::from(height)),
                ],
            )?,
        ];

        // SETCRTC supplies the complete connector list for this CRTC.
        let connectors = set_crtc_config.map_or(&[][..], |config| config.connectors.as_slice());
        let crtc_ref = Arc::downgrade(crtc);
        for connector in static_objects.connectors() {
            let new_crtc_id = if connectors
                .iter()
                .any(|requested| Arc::ptr_eq(requested, connector))
            {
                crtc_id
            } else if modeset_state
                .connector_state(connector.index())
                .crtc()
                .ptr_eq(&crtc_ref)
            {
                0
            } else {
                continue;
            };
            requests.push(DrmAtomicRequest::from_standard_properties(
                static_objects,
                connector.id(),
                &[(DrmStandardProperty::CrtcId, new_crtc_id)],
            )?);
        }

        Self::build_from_requests(modeset_state, object_store, &requests)
    }
}
