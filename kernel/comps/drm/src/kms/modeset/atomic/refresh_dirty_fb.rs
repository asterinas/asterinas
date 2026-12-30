// SPDX-License-Identifier: MPL-2.0

use alloc::{sync::Arc, vec::Vec};

use aster_core::prelude::*;

use super::{DrmAtomicRequest, DrmAtomicState};
use crate::kms::{
    modeset::KmsModesetState,
    objects::{KmsObjectStore, framebuffer::DrmFramebuffer, property::DrmStandardProperty},
};

impl DrmAtomicState {
    pub fn build_from_refresh_dirty_fb(
        modeset_state: &KmsModesetState,
        object_store: &KmsObjectStore,
        framebuffer: &Arc<DrmFramebuffer>,
    ) -> Result<Option<Self>> {
        let static_objects = object_store.static_objects();
        let mut requests = Vec::new();

        for plane in static_objects.planes() {
            let plane_state = modeset_state.plane_state(plane.index());
            let Some(current_framebuffer) = plane_state.framebuffer() else {
                continue;
            };
            if !Arc::ptr_eq(current_framebuffer, framebuffer) {
                continue;
            }

            // Reapply the existing binding so the commit refreshes its pixel contents.
            requests.push(DrmAtomicRequest::from_standard_properties(
                static_objects,
                plane.id(),
                &[(DrmStandardProperty::FbId, u64::from(framebuffer.id()))],
            )?);
        }

        if requests.is_empty() {
            return Ok(None);
        }

        Self::build_from_requests(modeset_state, object_store, &requests).map(Some)
    }
}
