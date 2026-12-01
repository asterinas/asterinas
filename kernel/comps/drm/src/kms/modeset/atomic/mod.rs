// SPDX-License-Identifier: MPL-2.0

use alloc::{
    collections::BTreeMap,
    sync::{Arc, Weak},
    vec::Vec,
};

use aster_core::prelude::*;

use crate::{
    device::DrmDevice,
    kms::{
        DrmKmsOps,
        display_mode::DrmDisplayMode,
        modeset::{
            KmsModesetState, connector::DrmConnectorState, crtc::DrmCrtcState, plane::DrmPlaneState,
        },
        objects::{
            KmsObjectId, KmsObjectIndex, KmsObjectStore, KmsStaticObjects,
            crtc::DrmCrtc,
            plane::DrmPlaneType,
            property::{DrmStandardProperty, KmsObjectPropValue, blob::DrmPropertyBlob},
        },
    },
    utils::{DrmCrtcRect, DrmFixedPoint, DrmRect, DrmSize},
};

mod refresh_dirty_fb;
pub mod set_crtc;

/// Driver callbacks for atomic KMS updates.
pub trait DrmAtomicOps: DrmDevice + DrmKmsOps {
    /// Validates the pending update against the current modeset state and hardware constraints.
    ///
    /// Stores any derived configuration in `atomic_state` for the commit phase.
    fn atomic_check(
        &self,
        modeset_state: &KmsModesetState,
        object_store: &KmsObjectStore,
        atomic_state: &mut DrmAtomicState,
    ) -> Result<()>;

    /// Publishes the validated update as the current software modeset state.
    ///
    /// Completes any fallible preparation before updating `modeset_state`.
    fn atomic_commit(
        &self,
        modeset_state: &mut KmsModesetState,
        object_store: &KmsObjectStore,
        atomic_state: &DrmAtomicState,
    ) -> Result<()>;

    /// Applies the committed modeset state to the display hardware.
    ///
    /// Runs after [`Self::atomic_commit`] succeeds and handles hardware update
    /// errors internally.
    fn atomic_commit_tail(&self, modeset_state: &KmsModesetState, object_store: &KmsObjectStore);
}

#[derive(Debug, Default)]
pub struct DrmAtomicState {
    crtc_states: BTreeMap<KmsObjectIndex, DrmCrtcState>,
    plane_states: BTreeMap<KmsObjectIndex, DrmPlaneState>,
    connector_states: BTreeMap<KmsObjectIndex, DrmConnectorState>,
    needs_modeset: bool,
}

impl DrmAtomicState {
    /// Builds a pending atomic state from the requested property updates.
    pub(crate) fn build_from_requests(
        modeset_state: &KmsModesetState,
        object_store: &KmsObjectStore,
        atomic_requests: &[DrmAtomicRequest],
    ) -> Result<Self> {
        let objects = object_store.static_objects();

        let mut atomic_state = Self::default();
        let mut pending_crtc_states: BTreeMap<KmsObjectIndex, PendingCrtcState> = BTreeMap::new();
        let mut pending_connector_states: BTreeMap<KmsObjectIndex, PendingConnectorState> =
            BTreeMap::new();

        for request in atomic_requests {
            if let Some(crtc) = objects.lookup_crtc_by_id(request.object_id) {
                let index = crtc.index();
                let crtc_state = pending_crtc_states.entry(crtc.index()).or_insert_with(|| {
                    let crtc_state = modeset_state.crtc_state(index);
                    PendingCrtcState {
                        mode_blob: crtc_state.mode_blob().cloned(),
                        is_active: crtc_state.is_active(),
                    }
                });

                let crtc_props = crtc.properties();
                // Apply request.object_props to crtc_state.
                for (prop_id, prop_value) in &request.object_props {
                    let attachment = crtc_props
                        .attachments()
                        .iter()
                        .find(|attachment| attachment.property().id() == *prop_id)
                        .ok_or_else(|| {
                            errno!(ENOENT, "the property is not attached to the CRTC")
                        })?;
                    let property = attachment.property();

                    if property.is_immutable() {
                        return Err(errno!(EINVAL, "TODO: the property is immutable"));
                    }

                    let standard_property = objects
                        .standard_property_from_id(property.id())
                        .ok_or(Errno::ENOENT)?;

                    match standard_property {
                        DrmStandardProperty::Active => {
                            crtc_state.is_active = match *prop_value {
                                0 => false,
                                1 => true,
                                _ => {
                                    return Err(errno!(
                                        EINVAL,
                                        "the CRTC active value must be 0 or 1"
                                    ));
                                }
                            };
                        }
                        DrmStandardProperty::ModeId => {
                            let blob_id = u32::try_from(*prop_value).map_err(|_| Errno::EINVAL)?;
                            if blob_id == 0 {
                                crtc_state.mode_blob = None;
                            } else {
                                let blob = object_store
                                    .lookup_property_blob(blob_id)
                                    .ok_or(Errno::ENOENT)?;
                                DrmDisplayMode::try_from(blob.as_ref())?;
                                crtc_state.mode_blob = Some(blob);
                            }
                        }
                        _ => {
                            return Err(errno!(EINVAL, "TODO"));
                        }
                    }
                }

                continue;
            }

            if let Some(plane) = objects.lookup_plane_by_id(request.object_id) {
                let plane_state = atomic_state
                    .plane_states
                    .entry(plane.index())
                    .or_insert_with(|| modeset_state.plane_state(plane.index()).clone());

                let mut source_rect = plane_state.source_rect();
                let mut crtc_rect = plane_state.crtc_rect();
                let mut framebuffer = plane_state.framebuffer().cloned();
                let mut plane_crtc = plane_state.crtc().clone();

                let plane_props = plane.properties();
                for (prop_id, prop_value) in &request.object_props {
                    let attachment = plane_props
                        .attachments()
                        .iter()
                        .find(|attachment| attachment.property().id() == *prop_id)
                        .ok_or_else(|| {
                            errno!(ENOENT, "the property is not attached to the plane")
                        })?;
                    let property = attachment.property();

                    if property.is_immutable() {
                        return Err(errno!(EINVAL, "the property is immutable"));
                    }

                    let standard_property = objects
                        .standard_property_from_id(property.id())
                        .ok_or(Errno::ENOENT)?;

                    match standard_property {
                        DrmStandardProperty::SrcX => {
                            let value = u32::try_from(*prop_value).map_err(|_| Errno::EINVAL)?;
                            source_rect.set_x(DrmFixedPoint::from_raw(value));
                        }
                        DrmStandardProperty::SrcY => {
                            let value = u32::try_from(*prop_value).map_err(|_| Errno::EINVAL)?;
                            source_rect.set_y(DrmFixedPoint::from_raw(value));
                        }
                        DrmStandardProperty::SrcW => {
                            let value = u32::try_from(*prop_value).map_err(|_| Errno::EINVAL)?;
                            source_rect.set_width(DrmFixedPoint::from_raw(value));
                        }
                        DrmStandardProperty::SrcH => {
                            let value = u32::try_from(*prop_value).map_err(|_| Errno::EINVAL)?;
                            source_rect.set_height(DrmFixedPoint::from_raw(value));
                        }
                        DrmStandardProperty::CrtcX => {
                            let value =
                                i32::try_from(*prop_value as i64).map_err(|_| Errno::EINVAL)?;
                            crtc_rect.set_x(value);
                        }
                        DrmStandardProperty::CrtcY => {
                            let value =
                                i32::try_from(*prop_value as i64).map_err(|_| Errno::EINVAL)?;
                            crtc_rect.set_y(value);
                        }
                        DrmStandardProperty::CrtcW => {
                            let value = u32::try_from(*prop_value).map_err(|_| Errno::EINVAL)?;
                            crtc_rect.set_width(value);
                        }
                        DrmStandardProperty::CrtcH => {
                            let value = u32::try_from(*prop_value).map_err(|_| Errno::EINVAL)?;
                            crtc_rect.set_height(value);
                        }
                        DrmStandardProperty::FbId => {
                            let framebuffer_id =
                                u32::try_from(*prop_value).map_err(|_| Errno::EINVAL)?;
                            framebuffer = if framebuffer_id == 0 {
                                None
                            } else {
                                Some(
                                    object_store
                                        .dynamic_objects()
                                        .lock()
                                        .lookup_framebuffer(framebuffer_id)
                                        .ok_or(Errno::ENOENT)?,
                                )
                            };
                        }
                        DrmStandardProperty::CrtcId => {
                            let crtc_id = u32::try_from(*prop_value).map_err(|_| Errno::EINVAL)?;
                            plane_crtc = if crtc_id == 0 {
                                Weak::new()
                            } else {
                                let crtc =
                                    objects.lookup_crtc_by_id(crtc_id).ok_or(Errno::ENOENT)?;
                                Arc::downgrade(crtc)
                            };
                        }
                        _ => {
                            return Err(errno!(
                                EINVAL,
                                "the property is not supported for atomic plane updates",
                            ));
                        }
                    }
                }

                *plane_state = DrmPlaneState::new(source_rect, crtc_rect, framebuffer, plane_crtc);
                continue;
            }

            if let Some(connector) = objects.lookup_connector_by_id(request.object_id) {
                let connector_state = pending_connector_states
                    .entry(connector.index())
                    .or_insert_with(|| {
                        let connector_state = modeset_state.connector_state(connector.index());
                        let crtc = connector_state.crtc().clone();

                        PendingConnectorState { crtc }
                    });

                let connector_props = connector.properties();
                for (prop_id, prop_value) in &request.object_props {
                    let attachment = connector_props
                        .attachments()
                        .iter()
                        .find(|attachment| attachment.property().id() == *prop_id)
                        .ok_or_else(|| {
                            errno!(ENOENT, "the property is not attached to the connector")
                        })?;
                    let property = attachment.property();

                    if property.is_immutable() {
                        return Err(errno!(EINVAL, "the property is immutable"));
                    }

                    let standard_property = objects
                        .standard_property_from_id(property.id())
                        .ok_or(Errno::ENOENT)?;

                    match standard_property {
                        DrmStandardProperty::CrtcId => {
                            let crtc_id = u32::try_from(*prop_value).map_err(|_| Errno::EINVAL)?;
                            connector_state.crtc = if crtc_id == 0 {
                                Weak::new()
                            } else {
                                let crtc =
                                    objects.lookup_crtc_by_id(crtc_id).ok_or(Errno::ENOENT)?;
                                Arc::downgrade(crtc)
                            };
                        }
                        _ => {
                            return Err(errno!(
                                EINVAL,
                                "the property is not supported for atomic connector updates",
                            ));
                        }
                    }
                }

                continue;
            }

            return Err(errno!(ENOENT, "the atomic KMS object does not exist"));
        }

        // Requires a display mode for each active CRTC.
        for (crtc_index, pending_crtc_state) in pending_crtc_states.iter() {
            if pending_crtc_state.is_active && pending_crtc_state.mode_blob.is_none() {
                return Err(errno!(EINVAL, "an active CRTC must have a display mode"));
            }

            let new_crtc_state = match &pending_crtc_state.mode_blob {
                Some(mode_blob) => DrmCrtcState::new(
                    mode_blob.clone(),
                    DrmDisplayMode::try_from(mode_blob.as_ref())?,
                    pending_crtc_state.is_active,
                ),
                None => DrmCrtcState::default(),
            };
            atomic_state.crtc_states.insert(*crtc_index, new_crtc_state);
        }

        // Requires framebuffer and CRTC bindings to be set or cleared together.
        // Validates format, rectangle bounds, and CRTC compatibility and transitions.
        for (plane_index, new_plane_state) in atomic_state.plane_states.iter() {
            let crtc = new_plane_state.crtc().upgrade();
            match (new_plane_state.framebuffer(), crtc.as_ref()) {
                (None, None) => continue,
                (Some(framebuffer), Some(crtc)) => {
                    let plane = objects.lookup_plane_by_index(*plane_index).unwrap();

                    if !plane.possible_crtcs()[crtc.index().get()] {
                        return Err(errno!(EINVAL, "the plane cannot be attached to the CRTC"));
                    }

                    if !plane.pixel_formats().contains(&framebuffer.pixel_format()) {
                        return Err(errno!(
                            EINVAL,
                            "the framebuffer format is not supported by the plane",
                        ));
                    }

                    if !new_plane_state
                        .source_rect()
                        .is_within_pixel_rect(DrmRect::new(
                            0,
                            0,
                            framebuffer.size().width(),
                            framebuffer.size().height(),
                        ))
                    {
                        return Err(errno!(
                            EINVAL,
                            "the plane source rectangle exceeds the framebuffer",
                        ));
                    }

                    // Keep the destination dimensions and far edges within the signed
                    // 32-bit range. Use i64 to compute the edges without overflow.
                    let crtc_rect = new_plane_state.crtc_rect();
                    let right = i64::from(crtc_rect.x()) + i64::from(crtc_rect.width());
                    let bottom = i64::from(crtc_rect.y()) + i64::from(crtc_rect.height());

                    if crtc_rect.width() > i32::MAX as u32
                        || crtc_rect.height() > i32::MAX as u32
                        || right > i64::from(i32::MAX)
                        || bottom > i64::from(i32::MAX)
                    {
                        return Err(errno!(
                            ERANGE,
                            "the plane destination rectangle exceeds the signed coordinate range"
                        ));
                    }

                    // Require the plane to be detached before moving it to another CRTC.
                    let old_plane_state = modeset_state.plane_state(plane.index());
                    let old_crtc = old_plane_state.crtc().upgrade();
                    let new_crtc = new_plane_state.crtc().upgrade();

                    if let (Some(old_crtc), Some(new_crtc)) = (&old_crtc, &new_crtc)
                        && !Arc::ptr_eq(old_crtc, new_crtc)
                    {
                        return Err(errno!(EINVAL, "a plane cannot switch CRTCs directly"));
                    }
                }
                _ => {
                    return Err(errno!(
                        EINVAL,
                        "the plane must have both a framebuffer and a CRTC",
                    ));
                }
            }
        }

        // Require each attached connector's target CRTC to have a display mode
        // in the resulting state.
        for (connector_index, connector_state) in pending_connector_states.iter() {
            let Some(crtc) = connector_state.crtc.upgrade() else {
                atomic_state
                    .connector_states
                    .insert(*connector_index, DrmConnectorState::default());
                continue;
            };

            let has_mode = match pending_crtc_states.get(&crtc.index()) {
                Some(crtc_state) => crtc_state.mode_blob.is_some(),
                None => modeset_state
                    .crtc_state(crtc.index())
                    .display_mode()
                    .is_some(),
            };

            if !has_mode {
                return Err(errno!(
                    EINVAL,
                    "the connector is attached to a CRTC without a display mode",
                ));
            }

            // Leave the encoder unset until atomic_check selects it while validating
            // the connector-to-CRTC route.
            atomic_state.connector_states.insert(
                *connector_index,
                DrmConnectorState::new(Arc::downgrade(&crtc), Weak::new()),
            );
        }

        Ok(atomic_state)
    }

    pub(crate) fn needs_modeset(&self) -> bool {
        self.needs_modeset
    }

    pub fn check(
        &mut self,
        modeset_state: &KmsModesetState,
        object_store: &KmsObjectStore,
        plane_limits: DrmPlaneCheckLimits,
        mode_limits: DrmModeCheckLimits,
    ) -> Result<()> {
        self.check_planes(modeset_state, object_store, plane_limits)?;
        self.check_crtc_primary_plane(modeset_state, object_store)?;
        self.check_crtc_mode_size(modeset_state, object_store, mode_limits)?;
        self.check_crtc_connectors(modeset_state, object_store)?;
        self.check_connector_routing(modeset_state, object_store)?;

        Ok(())
    }

    /// Checks the resulting plane states against the driver's limits.
    ///
    /// Checks every plane with a framebuffer, including unchanged planes affected
    /// by a CRTC update. The limits govern scaling on each axis, updates on disabled
    /// CRTCs, and whether a visible plane must cover the entire CRTC display area.
    fn check_planes(
        &self,
        modeset_state: &KmsModesetState,
        object_store: &KmsObjectStore,
        plane_limits: DrmPlaneCheckLimits,
    ) -> Result<()> {
        for plane in object_store.static_objects().planes() {
            let plane_state = match self.plane_states.get(&plane.index()) {
                Some(pending) => pending,
                None => modeset_state.plane_state(plane.index()),
            };

            if plane_state.framebuffer().is_none() {
                continue;
            }

            // A plane with a framebuffer always has a live CRTC.
            let crtc = plane_state.crtc().upgrade().unwrap();

            let display_mode = match self.crtc_states.get(&crtc.index()) {
                Some(pending) => pending.display_mode(),
                None => modeset_state.crtc_state(crtc.index()).display_mode(),
            };

            if display_mode.is_none() && !plane_limits.can_update_disabled_crtc {
                return Err(errno!(
                    EINVAL,
                    "the plane cannot be updated on a disabled CRTC",
                ));
            }

            let source_rect = plane_state.source_rect();
            let crtc_rect = plane_state.crtc_rect();

            // On each axis, multiply the 16.16 scale limits by the destination extent.
            // Compare against the 16.16 source extent directly to avoid division rounding.
            for (src, dst) in [
                (source_rect.width(), crtc_rect.width()),
                (source_rect.height(), crtc_rect.height()),
            ] {
                let src = u64::from(src.raw());
                let dst = u64::from(dst);
                let min = u64::from(plane_limits.min_scale) * dst;
                let max = u64::from(plane_limits.max_scale) * dst;

                if !(min..=max).contains(&src) {
                    return Err(errno!(ERANGE, "the plane scaling ratio is unsupported"));
                }
            }

            // If positioning is unsupported, a visible plane must cover the entire display area.
            if !plane_limits.can_position
                && let Some(mode) = display_mode
            {
                let display_area = DrmCrtcRect::new(0, 0, mode.hdisplay(), mode.vdisplay());
                let left = i64::from(crtc_rect.x());
                let top = i64::from(crtc_rect.y());
                let right = left + i64::from(crtc_rect.width());
                let bottom = top + i64::from(crtc_rect.height());
                let width = i64::from(display_area.width());
                let height = i64::from(display_area.height());

                // Intersect the plane with the display area. With x increasing rightward
                // and y increasing downward, the intersection needs left < right and top < bottom.
                let visible = left.max(0) < right.min(width) && top.max(0) < bottom.min(height);
                if visible && !crtc_rect.contains_rect(&display_area) {
                    return Err(errno!(
                        EINVAL,
                        "the plane must cover the entire CRTC display area"
                    ));
                }
            }
        }

        Ok(())
    }

    /// Checks that every enabled CRTC has a primary plane attached.
    ///
    /// Drivers whose hardware requires a primary plane for an enabled CRTC
    /// should call this helper. This is not a requirement for all DRM devices.
    fn check_crtc_primary_plane(
        &self,
        modeset_state: &KmsModesetState,
        object_store: &KmsObjectStore,
    ) -> Result<()> {
        let mut crtcs_with_primary_planes = 0u32;

        for plane in object_store.static_objects().planes() {
            if plane.type_() != DrmPlaneType::Primary {
                continue;
            }

            let plane_state = match self.plane_states.get(&plane.index()) {
                Some(pending) => pending,
                None => modeset_state.plane_state(plane.index()),
            };

            if let Some(crtc) = plane_state.crtc().upgrade() {
                crtcs_with_primary_planes |= 1u32 << crtc.index().get();
            }
        }

        for crtc in object_store.static_objects().crtcs() {
            let is_enabled = match self.crtc_states.get(&crtc.index()) {
                Some(pending) => pending.is_enabled(),
                None => modeset_state.crtc_state(crtc.index()).is_enabled(),
            };

            if !is_enabled {
                continue;
            }

            let has_primary_plane = crtcs_with_primary_planes & (1u32 << crtc.index().get()) != 0;

            if !has_primary_plane {
                return Err(errno!(EINVAL, "an enabled CRTC must have a primary plane"));
            }
        }

        Ok(())
    }

    /// Checks the display mode size of each configured CRTC in the resulting state.
    fn check_crtc_mode_size(
        &self,
        modeset_state: &KmsModesetState,
        object_store: &KmsObjectStore,
        mode_limits: DrmModeCheckLimits,
    ) -> Result<()> {
        for crtc in object_store.static_objects().crtcs() {
            let display_mode = match self.crtc_states.get(&crtc.index()) {
                Some(pending) => pending.display_mode(),
                None => modeset_state.crtc_state(crtc.index()).display_mode(),
            };

            let Some(display_mode) = display_mode else {
                // Disabled CRTCs have no mode to validate.
                continue;
            };

            let mode_size = DrmSize::new(display_mode.hdisplay(), display_mode.vdisplay());

            if !mode_size.is_within(
                mode_limits.min_size.width()..=mode_limits.max_size.width(),
                mode_limits.min_size.height()..=mode_limits.max_size.height(),
            ) {
                return Err(errno!(EINVAL, "the display mode size is unsupported"));
            }
        }

        Ok(())
    }

    /// Checks that each CRTC is enabled exactly when it has a connector attached.
    ///
    /// Marks the atomic state as requiring a modeset
    /// if a CRTC's display mode or active state changes.
    fn check_crtc_connectors(
        &mut self,
        modeset_state: &KmsModesetState,
        object_store: &KmsObjectStore,
    ) -> Result<()> {
        let mut crtcs_with_connectors = 0u32;

        for connector in object_store.static_objects().connectors() {
            let final_crtc =
                if let Some(pending_state) = self.connector_states.get(&connector.index()) {
                    pending_state.crtc().upgrade()
                } else {
                    let old_state = modeset_state.connector_state(connector.index());
                    old_state.crtc().upgrade()
                };

            if let Some(crtc) = final_crtc {
                crtcs_with_connectors |= 1u32 << crtc.index().get();
            }
        }
        for crtc in object_store.static_objects().crtcs() {
            let is_enabled = if let Some(pending_state) = self.crtc_states.get(&crtc.index()) {
                let old_state = modeset_state.crtc_state(crtc.index());

                let mode_changed = match (old_state.display_mode(), pending_state.display_mode()) {
                    (Some(old), Some(new)) => !old.is_equivalent(&new),
                    (None, None) => false,
                    _ => true,
                };

                self.needs_modeset |=
                    mode_changed || old_state.is_active() != pending_state.is_active();

                pending_state.is_enabled()
            } else {
                modeset_state.crtc_state(crtc.index()).is_enabled()
            };

            let has_connectors = crtcs_with_connectors & (1u32 << crtc.index().get()) != 0;

            if is_enabled != has_connectors {
                return Err(errno!(
                    EINVAL,
                    "the CRTC enable state does not match its connector bindings"
                ));
            }
        }

        Ok(())
    }

    /// Checks and resolves connector-to-CRTC routes and records the selected encoders.
    ///
    /// Each updated connector that remains attached must have exactly one possible
    /// encoder, and that encoder must support the requested CRTC. Unchanged
    /// connectors keep their encoder assignments and participate in conflict checks.
    ///
    /// A change to a connector's CRTC or encoder marks the atomic state as requiring
    /// a modeset.
    fn check_connector_routing(
        &mut self,
        modeset_state: &KmsModesetState,
        object_store: &KmsObjectStore,
    ) -> Result<()> {
        let mut connector_encoders = BTreeMap::new();
        let mut used_encoders = 0u32;
        for connector in object_store.static_objects().connectors() {
            let encoder = if let Some(pending) = self.connector_states.get(&connector.index()) {
                let Some(crtc) = pending.crtc().upgrade() else {
                    // The connector will be detached.
                    continue;
                };

                // TODO: driver-specific selection
                // See <'https://elixir.bootlin.com/linux/v6.17/source/drivers/gpu/drm/drm_atomic_helper.c#L128'>

                // Requires a single possible encoder.
                let mut candidates = connector.possible_encoders().iter_ones();
                let Some(encoder_index) = candidates.next() else {
                    return Err(errno!(EINVAL, "the connector has no possible encoder"));
                };

                if candidates.next().is_some() {
                    return Err(errno!(
                        EINVAL,
                        "multiple possible encoders require driver encoder selection"
                    ));
                }

                let encoder = object_store
                    .static_objects()
                    .lookup_encoder_by_index(KmsObjectIndex::new(encoder_index))
                    .unwrap();

                if !encoder.possible_crtcs()[crtc.index().get()] {
                    return Err(errno!(
                        EINVAL,
                        "the encoder cannot be attached to the requested CRTC"
                    ));
                }

                encoder.clone()
            } else {
                // Preserve the route of an unchanged connector.
                let current = modeset_state.connector_state(connector.index());
                let Some(encoder) = current.encoder().upgrade() else {
                    continue;
                };

                encoder
            };

            let encoder_mask = 1u32 << encoder.index().get();

            if used_encoders & encoder_mask != 0 {
                return Err(errno!(
                    EINVAL,
                    "an encoder cannot be assigned to multiple connectors"
                ));
            }

            used_encoders |= encoder_mask;
            connector_encoders.insert(connector.index(), encoder);
        }

        for (connector_index, pending) in &mut self.connector_states {
            let current = modeset_state.connector_state(*connector_index);

            let new_encoder = match connector_encoders.get(connector_index) {
                Some(encoder) => Arc::downgrade(encoder),
                None => Weak::new(),
            };

            let crtc_changed = !current.crtc().ptr_eq(pending.crtc());
            let encoder_changed = !current.encoder().ptr_eq(&new_encoder);

            self.needs_modeset |= crtc_changed || encoder_changed;

            pending.set_encoder(new_encoder);
        }

        // TODO: Validate encoder clone compatibility when supporting multiple
        // encoders on the same CRTC.
        Ok(())
    }

    /// Applies the pending update to the current modeset state.
    pub fn commit(
        &self,
        modeset_state: &mut KmsModesetState,
        object_store: &KmsObjectStore,
    ) -> Result<()> {
        for (crtc_index, new_crtc_state) in self.crtc_states.iter() {
            let old_state = modeset_state.crtc_state(*crtc_index);
            let crtc = object_store
                .static_objects()
                .lookup_crtc_by_index(*crtc_index)
                .unwrap();

            match (old_state.is_active(), new_crtc_state.is_active()) {
                (false, true) => {
                    crtc.enable_vblank()?;
                }
                (true, false) => {
                    crtc.disable_vblank();
                }
                _ => {}
            }
        }

        for (crtc_index, new_crtc_state) in self.crtc_states.iter() {
            modeset_state.set_crtc_state(*crtc_index, new_crtc_state.clone());
        }

        for (plane_index, new_plane_state) in self.plane_states.iter() {
            modeset_state.set_plane_state(*plane_index, new_plane_state.clone());
        }

        for (connector_index, new_connector_state) in self.connector_states.iter() {
            modeset_state.set_connector_state(*connector_index, new_connector_state.clone());
        }

        Ok(())
    }
}

/// Driver limits for validating plane updates during an atomic commit.
pub struct DrmPlaneCheckLimits {
    /// Inclusive minimum source-to-destination size ratio per axis, in unsigned 16.16.
    min_scale: u32,
    /// Inclusive maximum source-to-destination size ratio per axis, in unsigned 16.16.
    max_scale: u32,
    /// Allows a visible plane to cover only part of the CRTC display area.
    can_position: bool,
    /// Allows a plane with a framebuffer to target a disabled CRTC.
    can_update_disabled_crtc: bool,
}

impl DrmPlaneCheckLimits {
    pub fn new(
        min_scale: u32,
        max_scale: u32,
        can_position: bool,
        can_update_disabled_crtc: bool,
    ) -> Self {
        Self {
            min_scale,
            max_scale,
            can_position,
            can_update_disabled_crtc,
        }
    }
}

/// Driver limits for the visible dimensions of a CRTC display mode.
pub struct DrmModeCheckLimits {
    min_size: DrmSize,
    max_size: DrmSize,
}

impl DrmModeCheckLimits {
    pub fn new(min_size: DrmSize, max_size: DrmSize) -> Self {
        Self { min_size, max_size }
    }
}

#[derive(Debug)]
pub(crate) struct DrmAtomicRequest {
    object_id: u32,
    object_props: Vec<(u32, KmsObjectPropValue)>,
}

impl DrmAtomicRequest {
    pub(crate) fn new(object_id: u32, object_props: Vec<(u32, KmsObjectPropValue)>) -> Self {
        Self {
            object_id,
            object_props,
        }
    }

    fn from_standard_properties(
        static_objects: &KmsStaticObjects,
        object_id: KmsObjectId,
        properties: &[(DrmStandardProperty, KmsObjectPropValue)],
    ) -> Result<Self> {
        let mut object_props = Vec::with_capacity(properties.len());
        for &(standard, value) in properties {
            let id = static_objects
                .lookup_standard_property(standard)
                .ok_or(Errno::ENOENT)?
                .id();

            object_props.push((id, value));
        }

        Ok(Self::new(object_id, object_props))
    }
}

#[derive(Clone, Debug, Default)]
struct PendingCrtcState {
    mode_blob: Option<Arc<DrmPropertyBlob>>,
    is_active: bool,
}

#[derive(Clone, Debug, Default)]
struct PendingConnectorState {
    crtc: Weak<DrmCrtc>,
}
