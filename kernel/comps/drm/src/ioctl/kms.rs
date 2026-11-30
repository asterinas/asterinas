// SPDX-License-Identifier: MPL-2.0

use alloc::{sync::Arc, vec, vec::Vec};

use aster_core::prelude::*;
use aster_util::fixed_str::FixedCStr;
use int_to_c_enum::TryFromInt;
use ostd::mm::VmIo;
use ostd_pod::Pod;
use zerocopy::IntoBytes;

use crate::{
    device::DrmFeatures,
    file::{DrmClientCaps, DrmFile},
    ioctl::ioctl_defs,
    kms::{
        display_mode::{DrmDisplayMode, DrmModeInfo},
        modeset::{
            atomic::{DrmAtomicRequest, DrmAtomicState},
            connector::DrmConnectorState,
            crtc::DrmCrtcState,
            plane::DrmPlaneState,
        },
        objects::{
            DrmKmsObjectType, KmsObjectId, KmsObjectIndex,
            connector::DrmConnector,
            crtc::vblank::{DrmVblankRequest, DrmVblankResponse, MAX_PASSED_DISTANCE},
            encoder::DrmEncoder,
            framebuffer::{DrmFramebuffer, DrmFramebufferFlags},
            plane::DrmPlaneType,
            property::{
                DRM_PROP_NAME_LEN, DrmPropertyAttachments, DrmPropertyFlags, DrmPropertyValueType,
                blob::DrmPropertyBlob,
            },
        },
        pixel_format::DrmPixelFormat,
    },
    utils::{DrmCrtcRect, DrmFixedPoint, DrmPixelRect, DrmSize, DrmSourceRect},
};

impl DrmFile {
    pub(super) fn drm_set_client_cap(&self, cmd: ioctl_defs::SetClientCap) -> Result<i32> {
        /// DRM client capabilities accepted by `DRM_IOCTL_SET_CLIENT_CAP`.
        ///
        /// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/drm/drm.h#L791>.
        #[repr(u64)]
        #[derive(Debug, TryFromInt)]
        enum DrmSetCapability {
            Stereo3D = 0x1,
            UniversalPlane = 0x2,
            Atomic = 0x3,
            AspectRatio = 0x4,
            WritebackConnectors = 0x5,
            CursorPlaneHotspot = 0x6,
        }

        let args: DrmSetClientCap = cmd.read()?;

        let Ok(cap) = DrmSetCapability::try_from(args.capability) else {
            return Err(errno!(EINVAL, "the DRM client capability is unknown"));
        };

        match cap {
            DrmSetCapability::Stereo3D => self.set_client_caps(
                DrmClientCaps::STEREO_3D,
                parse_boolean_capability(args.value)?,
            ),
            DrmSetCapability::UniversalPlane => self.set_client_caps(
                DrmClientCaps::UNIVERSAL_PLANES,
                parse_boolean_capability(args.value)?,
            ),
            DrmSetCapability::Atomic => self.set_client_caps(
                DrmClientCaps::ATOMIC | DrmClientCaps::UNIVERSAL_PLANES,
                parse_boolean_capability(args.value)?,
            ),
            DrmSetCapability::AspectRatio => self.set_client_caps(
                DrmClientCaps::ASPECT_RATIO,
                parse_boolean_capability(args.value)?,
            ),
            DrmSetCapability::WritebackConnectors => {
                if !self.has_client_caps(DrmClientCaps::ATOMIC) {
                    return Err(errno!(
                        EINVAL,
                        "the atomic DRM client capability must be enabled before writeback connectors"
                    ));
                }

                self.set_client_caps(
                    DrmClientCaps::WRITEBACK_CONNECTORS,
                    parse_boolean_capability(args.value)?,
                );
            }
            DrmSetCapability::CursorPlaneHotspot => {
                if !self.device().has_features(DrmFeatures::CURSOR_HOTSPOT) {
                    return Err(errno!(
                        EOPNOTSUPP,
                        "the DRM device lacks cursor hotspot support"
                    ));
                }

                if !self.has_client_caps(DrmClientCaps::ATOMIC) {
                    return Err(errno!(
                        EINVAL,
                        "the atomic DRM client capability must be enabled before cursor hotspots"
                    ));
                }

                self.set_client_caps(
                    DrmClientCaps::CURSOR_PLANE_HOTSPOT,
                    parse_boolean_capability(args.value)?,
                );
            }
        }
        Ok(0)
    }

    pub(super) fn drm_wait_vblank(&self, cmd: ioctl_defs::WaitVblank) -> Result<i32> {
        let mut args: DrmWaitVblank = cmd.read()?;
        let request = args.request();

        let kms_ops = self.device().as_kms_ops().unwrap();
        let static_objects = kms_ops.kms().object_store().static_objects();

        bitflags::bitflags! {
            /// `enum drm_vblank_seq_type` in Linux.
            ///
            /// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/drm/drm.h#L477-L487>.
            #[derive(Clone, Copy, Debug)]
            struct DrmWaitVblankFlags: u32 {
                // ABSOLUTE is encoded as zero. If RELATIVE is absent, the request is absolute.
                const RELATIVE       = 0x0000_0001;
                const EVENT          = 0x0400_0000;
                const FLIP           = 0x0800_0000;
                const NEXT_ON_MISS   = 0x1000_0000;
                const SECONDARY      = 0x2000_0000;
                const SIGNAL         = 0x4000_0000;

                const SUPPORTED = Self::RELATIVE.bits()
                    | Self::EVENT.bits()
                    | Self::NEXT_ON_MISS.bits()
                    | Self::SECONDARY.bits();
            }
        }

        const HIGH_CRTC_MASK: u32 = 0x0000_003e;
        const HIGH_CRTC_SHIFT: u32 = 1;
        let high_crtc_bits = request.type_ & HIGH_CRTC_MASK;
        let Some(mut flags) = DrmWaitVblankFlags::from_bits(request.type_ & !HIGH_CRTC_MASK) else {
            return Err(errno!(
                EINVAL,
                "the DRM vblank request contains invalid flags"
            ));
        };

        if !DrmWaitVblankFlags::SUPPORTED.contains(flags) {
            return Err(errno!(
                EINVAL,
                "the DRM vblank request contains unsupported flags"
            ));
        };

        // A nonzero high CRTC index takes precedence over the legacy SECONDARY flag.
        let high_crtc_index = high_crtc_bits >> HIGH_CRTC_SHIFT;
        let crtc_index = if high_crtc_index != 0 {
            KmsObjectIndex::new(high_crtc_index as usize)
        } else {
            KmsObjectIndex::new(flags.contains(DrmWaitVblankFlags::SECONDARY) as usize)
        };

        let crtc = static_objects
            .lookup_crtc_by_index(crtc_index)
            .cloned()
            .ok_or(Errno::EINVAL)?;
        let vblank = crtc.vblank();

        let current_sequence = vblank.sequence();
        let mut target_sequence = if flags.contains(DrmWaitVblankFlags::RELATIVE) {
            // Clears RELATIVE because the reply sequence is absolute, not a relative offset.
            flags.remove(DrmWaitVblankFlags::RELATIVE);
            current_sequence.wrapping_add(request.sequence as u64)
        } else {
            // The legacy UAPI supplies only the low 32 bits of an absolute sequence.
            // Reconstruct the nearest 64-bit target using a signed modular offset.
            let offset = request.sequence.wrapping_sub(current_sequence as u32) as i32;
            current_sequence.wrapping_add_signed(offset as i64)
        };

        // Honors NEXT_ON_MISS by moving an already reached target to the next vblank.
        if flags.contains(DrmWaitVblankFlags::NEXT_ON_MISS)
            && current_sequence.wrapping_sub(target_sequence) <= MAX_PASSED_DISTANCE
        {
            // Vblank sequences are modular counters; advancing past u64::MAX wraps to zero.
            target_sequence = current_sequence.wrapping_add(1);
            flags.remove(DrmWaitVblankFlags::NEXT_ON_MISS);
        }

        // Registers an asynchronous notification instead of blocking the ioctl caller.
        if flags.contains(DrmWaitVblankFlags::EVENT) {
            let vblank_event_len = size_of::<DrmVblankResponse>();
            // Reserves capacity before submission, which may complete the event immediately.
            let reservation = self
                .event_receiver()
                .reserve_event_space(vblank_event_len)?;

            let vblank_event = DrmVblankRequest::new(
                target_sequence,
                request.signal as u64,
                crtc.id(),
                reservation,
            );

            let reply_sequence = vblank.submit_request(vblank_event)?;
            *args.reply_mut() = DrmWaitVblankReply {
                type_: flags.bits() | high_crtc_bits,
                sequence: reply_sequence as u32,
                tval_sec: 0,
                tval_usec: 0,
            };
            cmd.write(&args)?;

            return Ok(0);
        }

        // Blocks until the target vblank sequence is reached, the CRTC is disabled,
        // a signal interrupts, or the wait times out.
        let wait_result = vblank.wait_target_sequence(target_sequence)?;

        *args.reply_mut() = DrmWaitVblankReply {
            type_: flags.bits() | high_crtc_bits,
            sequence: wait_result.sequence as u32,
            tval_sec: wait_result.timestamp.as_secs() as isize,
            tval_usec: wait_result.timestamp.subsec_micros() as isize,
        };
        cmd.write(&args)?;

        // Reports a timeout only after writing back the latest sequence and timestamp.
        if wait_result.has_timed_out {
            return Err(errno!(EBUSY, "the DRM vblank wait timed out"));
        }

        Ok(0)
    }

    pub(super) fn drm_mode_get_resources(&self, cmd: ioctl_defs::ModeGetResources) -> Result<i32> {
        cmd.with_data_ptr(|args_ptr| {
            let mut args: DrmModeGetResources = args_ptr.read()?;

            let kms_ops = self.device().as_kms_ops().unwrap();
            let kms = kms_ops.kms();
            let mode_config = kms.mode_config();
            let static_objects = kms.object_store().static_objects();

            let crtc_ids = static_objects.collect_sorted_crtc_ids();
            let encoder_ids = static_objects.collect_sorted_encoder_ids();
            let connector_ids = static_objects.collect_sorted_connector_ids();

            let framebuffer_ids = self.framebuffer_ids();

            copy_array_to_user(args_ptr.vm(), args.crtc_id_ptr, args.count_crtcs, &crtc_ids)?;
            copy_array_to_user(
                args_ptr.vm(),
                args.encoder_id_ptr,
                args.count_encoders,
                &encoder_ids,
            )?;
            copy_array_to_user(
                args_ptr.vm(),
                args.connector_id_ptr,
                args.count_connectors,
                &connector_ids,
            )?;
            copy_array_to_user(
                args_ptr.vm(),
                args.fb_id_ptr,
                args.count_fbs,
                &framebuffer_ids,
            )?;

            args.count_crtcs = crtc_ids.len() as u32;
            args.count_encoders = encoder_ids.len() as u32;
            args.count_connectors = connector_ids.len() as u32;
            args.count_fbs = framebuffer_ids.len() as u32;

            let min_size = mode_config.min_fb_size();
            let max_size = mode_config.max_fb_size();
            args.min_width = min_size.width();
            args.max_width = max_size.width();
            args.min_height = min_size.height();
            args.max_height = max_size.height();

            args_ptr.write(&args)?;

            Ok(())
        })?;

        Ok(0)
    }

    pub(super) fn drm_mode_get_crtc(&self, cmd: ioctl_defs::ModeGetCrtc) -> Result<i32> {
        let mut args: DrmModeCrtc = cmd.read()?;

        let kms_ops = self.device().as_kms_ops().unwrap();
        let kms = kms_ops.kms();
        let static_objects = kms.object_store().static_objects();

        let crtc = static_objects
            .lookup_crtc_by_id(args.crtc_id)
            .ok_or(Errno::ENOENT)?;
        args.gamma_size = crtc.gamma_size();

        let primary_plane = crtc.primary_plane().upgrade().ok_or(Errno::ENOENT)?;

        let modeset_state = kms.modeset_state().lock();
        let crtc_state = modeset_state.crtc_state(crtc.index());

        if let Some(mode) = crtc_state.display_mode() {
            args.mode = DrmModeInfo::try_from(mode)?;
            args.mode_valid = 1;
        } else {
            args.mode_valid = 0;
        };

        let plane_state = modeset_state.plane_state(primary_plane.index());
        let source_rect = plane_state.source_rect();
        args.x = source_rect.x().integer_part();
        args.y = source_rect.y().integer_part();

        let fb_id = plane_state
            .framebuffer()
            .map_or(0, |framebuffer| framebuffer.id());
        args.fb_id = fb_id;
        drop(modeset_state);

        cmd.write(&args)?;
        Ok(0)
    }

    pub(super) fn drm_mode_set_crtc(&self, cmd: ioctl_defs::ModeSetCrtc) -> Result<i32> {
        let args: DrmModeCrtc = cmd.read()?;

        let kms_ops = self.device().as_kms_ops().unwrap();
        let kms = kms_ops.kms();
        let object_store = kms.object_store();
        let static_objects = object_store.static_objects();
        let dynamic_objects = object_store.dynamic_objects();

        // SETCRTC either configures a display mode or disables the CRTC and clears its state.
        // Enabling requires a framebuffer and connectors; disabling requires no connectors.
        let display_mode: Option<DrmDisplayMode> = (args.mode_valid != 0)
            .then(|| args.mode.try_into())
            .transpose()?;

        if display_mode.is_none() && args.count_connectors != 0 {
            return Err(errno!(EINVAL, "disabling a CRTC requires no connectors"));
        }

        if display_mode.is_some() && (args.count_connectors == 0 || args.fb_id == 0) {
            return Err(errno!(
                EINVAL,
                "enabling a CRTC requires connectors and a framebuffer"
            ));
        }

        // This check only prevents an excessively large allocation for the connector ID array below.
        let connector_count = static_objects.connectors().count();
        if args.count_connectors as usize > connector_count {
            return Err(errno!(EINVAL, "too many connectors for SETCRTC"));
        }

        let connector_ids = cmd.with_data_ptr(|args_ptr| {
            copy_array_from_user(
                args_ptr.vm(),
                args.set_connectors_ptr as usize,
                args.count_connectors as usize,
            )
        })?;

        let crtc = static_objects
            .lookup_crtc_by_id(args.crtc_id)
            .ok_or(Errno::ENOENT)?;
        let primary_plane = crtc.primary_plane().upgrade().ok_or(Errno::ENOENT)?;

        // Hold this lock for the rest of the ioctl to serialize state-dependent
        // validation, driver configuration, and state updates with other modesets.
        let mut modeset_state = kms.modeset_state().lock();
        let framebuffer = if display_mode.is_none() {
            None
        } else if args.fb_id == u32::MAX {
            // SETCRTC uses -1 to request the primary plane's currently bound framebuffer.
            let Some(framebuffer) = modeset_state
                .plane_state(primary_plane.index())
                .framebuffer()
                .cloned()
            else {
                return Err(errno!(
                    EINVAL,
                    "the CRTC has no current framebuffer to reuse"
                ));
            };
            Some(framebuffer)
        } else {
            Some(
                dynamic_objects
                    .lock()
                    .lookup_framebuffer(args.fb_id)
                    .ok_or(Errno::ENOENT)?,
            )
        };

        let source_rect = if let Some(mode) = display_mode {
            DrmSourceRect::new(
                DrmFixedPoint::try_from_integer(args.x)?,
                DrmFixedPoint::try_from_integer(args.y)?,
                DrmFixedPoint::try_from_integer(mode.hdisplay())?,
                DrmFixedPoint::try_from_integer(mode.vdisplay())?,
            )
        } else {
            DrmSourceRect::default()
        };
        let mut matched_connector_encoders: Vec<(&Arc<DrmConnector>, &Arc<DrmEncoder>)> =
            Vec::with_capacity(connector_ids.len());

        if display_mode.is_some() {
            // Validate the scanout format and bounds before changing the driver configuration.
            let framebuffer = framebuffer
                .as_ref()
                .expect("an enabled CRTC has a framebuffer");
            if !primary_plane
                .pixel_formats()
                .contains(&framebuffer.pixel_format())
            {
                return Err(errno!(
                    EINVAL,
                    "the DRM framebuffer format is unsupported by the primary plane"
                ));
            }

            let framebuffer_size = framebuffer.size();
            if !source_rect.is_within_pixel_rect(DrmPixelRect::new(
                0,
                0,
                framebuffer_size.width(),
                framebuffer_size.height(),
            )) {
                return Err(errno!(
                    EINVAL,
                    "the CRTC scanout rectangle exceeds the DRM framebuffer"
                ));
            }

            // Build the replacement routing without changing the current associations.
            let crtc_index = crtc.index().get();
            for connector_id in &connector_ids {
                let connector = static_objects
                    .lookup_connector_by_id(*connector_id)
                    .ok_or(Errno::ENOENT)?;

                if matched_connector_encoders
                    .iter()
                    .any(|(previously_matched_connector, _)| {
                        Arc::ptr_eq(previously_matched_connector, connector)
                    })
                {
                    return Err(errno!(EINVAL, "a DRM connector is specified twice"));
                }

                // Encoders may move from another CRTC, but each must be unique and
                // support cloning with every other encoder selected for this request.
                let Some(matched_encoder) =
                    connector
                        .possible_encoders()
                        .iter_ones()
                        .find_map(|encoder_index| {
                            let candidate_encoder = static_objects
                                .lookup_encoder_by_index(KmsObjectIndex::new(encoder_index))?;
                            if !candidate_encoder.possible_crtcs()[crtc_index] {
                                return None;
                            }
                            let compatible = matched_connector_encoders.iter().all(
                                |(_, previously_matched_encoder)| {
                                    !Arc::ptr_eq(candidate_encoder, previously_matched_encoder)
                                        && candidate_encoder.possible_clones()
                                            [previously_matched_encoder.index().get()]
                                        && previously_matched_encoder.possible_clones()
                                            [candidate_encoder.index().get()]
                                },
                            );
                            compatible.then_some(candidate_encoder)
                        })
                else {
                    return Err(errno!(
                        EINVAL,
                        "the connector has no encoder compatible with the requested routing"
                    ));
                };

                matched_connector_encoders.push((connector, matched_encoder));
            }
        }

        // Apply the driver configuration before publishing the matching core state.
        kms_ops.set_crtc(crtc.index(), framebuffer.as_deref(), source_rect)?;

        // Remove the previous routing before attaching the replacement connectors.
        let crtc_ref = Arc::downgrade(crtc);
        for connector in static_objects.connectors() {
            if modeset_state
                .connector_state(connector.index())
                .crtc()
                .ptr_eq(&crtc_ref)
            {
                modeset_state.set_connector_state(connector.index(), DrmConnectorState::default());
            }
        }

        if let Some(display_mode) = display_mode {
            if modeset_state
                .crtc_state(crtc.index())
                .display_mode()
                .is_none()
            {
                crtc.enable_vblank()?;
            }

            let blob_id = object_store.alloc_object_id()?;
            let mode_blob = Arc::new(DrmPropertyBlob::new_dynamic(
                blob_id,
                args.mode.as_bytes().into(),
                dynamic_objects,
            ));
            dynamic_objects.lock().add_property_blob(&mode_blob);

            modeset_state.set_crtc_state(
                crtc.index(),
                DrmCrtcState::new(mode_blob, display_mode, true),
            );
            modeset_state.set_plane_state(
                primary_plane.index(),
                DrmPlaneState::new(
                    source_rect,
                    DrmCrtcRect::new(0, 0, display_mode.hdisplay(), display_mode.vdisplay()),
                    framebuffer,
                    crtc_ref,
                ),
            );
            for (connector, encoder) in matched_connector_encoders {
                modeset_state.set_connector_state(
                    connector.index(),
                    DrmConnectorState::new(Arc::downgrade(crtc), Arc::downgrade(encoder)),
                );
            }
        } else {
            if modeset_state
                .crtc_state(crtc.index())
                .display_mode()
                .is_some()
            {
                crtc.disable_vblank();
            }
            modeset_state.set_crtc_state(crtc.index(), DrmCrtcState::default());
            modeset_state.set_plane_state(primary_plane.index(), DrmPlaneState::default());
        }

        Ok(0)
    }

    pub(super) fn drm_mode_get_encoder(&self, cmd: ioctl_defs::ModeGetEncoder) -> Result<i32> {
        let mut args: DrmModeGetEncoder = cmd.read()?;

        let kms_ops = self.device().as_kms_ops().unwrap();
        let kms = kms_ops.kms();
        let static_objects = kms.object_store().static_objects();

        let encoder = static_objects
            .lookup_encoder_by_id(args.encoder_id)
            .ok_or(Errno::ENOENT)?;

        args.crtc_id = {
            let modeset_state = kms.modeset_state().lock();
            let encoder_ref = Arc::downgrade(encoder);
            let mut crtc_id = 0;

            for connector in static_objects.connectors() {
                let connector_state = modeset_state.connector_state(connector.index());

                if !connector_state.encoder().ptr_eq(&encoder_ref) {
                    continue;
                }

                if let Some(crtc) = connector_state.crtc().upgrade() {
                    crtc_id = crtc.id();
                }

                break;
            }

            crtc_id
        };
        args.encoder_type = encoder.type_() as u32;
        args.possible_crtcs = encoder.possible_crtcs().as_raw_slice()[0];
        args.possible_clones = encoder.possible_clones().as_raw_slice()[0];

        cmd.write(&args)?;
        Ok(0)
    }

    pub(super) fn drm_mode_get_connector(&self, cmd: ioctl_defs::ModeGetConnector) -> Result<i32> {
        cmd.with_data_ptr(|args_ptr| {
            let mut args: DrmModeGetConnector = args_ptr.read()?;

            let kms_ops = self.device().as_kms_ops().unwrap();
            let kms = kms_ops.kms();
            let static_objects = kms.object_store().static_objects();

            // Linux treats `GETCONNECTOR` with `count_modes == 0` as a forced probe request.
            // Only the DRM master is allowed to refresh the connector state in this path;
            // non-master callers fall back to a read-only query.
            if args.count_modes == 0 && self.is_master() {
                let connector = static_objects
                    .lookup_connector_by_id(args.connector_id)
                    .cloned()
                    .ok_or(Errno::ENOENT)?;
                let probe_state = kms_ops.probe_connector(&connector)?;
                connector.update_probe_state(probe_state);
            }

            let connector = static_objects
                .lookup_connector_by_id(args.connector_id)
                .ok_or(Errno::ENOENT)?;
            args.connector_type = connector.type_() as u32;
            args.connector_type_id = connector.type_index();
            args.encoder_id = kms
                .modeset_state()
                .lock()
                .connector_state(connector.index())
                .encoder()
                .upgrade()
                .map_or(0, |encoder| encoder.id());

            let possible_encoders = connector.possible_encoders();
            let mut encoder_ids = Vec::with_capacity(possible_encoders.count_ones());
            for index in possible_encoders.iter_ones() {
                let encoder_index = KmsObjectIndex::new(index);
                let encoder_id = static_objects
                    .lookup_encoder_by_index(encoder_index)
                    .map(|encoder| encoder.id())
                    .ok_or(Errno::ENOENT)?;

                encoder_ids.push(encoder_id);
            }

            let (prop_ids, prop_values) = self.visible_property_values(connector.properties());

            let mode_info = {
                let probe_state = connector.probe_state().lock();
                let display_info = probe_state.display_info();
                args.connection = probe_state.status() as u32;
                args.mm_width = display_info.mm_width();
                args.mm_height = display_info.mm_height();
                args.subpixel = display_info.subpixel_order();

                probe_state
                    .display_modes()
                    .iter()
                    .copied()
                    .map(DrmModeInfo::try_from)
                    .collect::<Result<Vec<_>>>()?
            };

            copy_array_to_user(args_ptr.vm(), args.modes_ptr, args.count_modes, &mode_info)?;
            copy_array_to_user(args_ptr.vm(), args.props_ptr, args.count_props, &prop_ids)?;
            copy_array_to_user(
                args_ptr.vm(),
                args.prop_values_ptr,
                args.count_props,
                &prop_values,
            )?;
            copy_array_to_user(
                args_ptr.vm(),
                args.encoders_ptr,
                args.count_encoders,
                &encoder_ids,
            )?;

            args.count_encoders = encoder_ids.len() as u32;
            args.count_modes = mode_info.len() as u32;
            args.count_props = prop_ids.len() as u32;

            args_ptr.write(&args)?;
            Ok(())
        })?;

        Ok(0)
    }

    pub(super) fn drm_mode_get_property(&self, cmd: ioctl_defs::ModeGetProperty) -> Result<i32> {
        let mut args: DrmModeGetProperty = cmd.read()?;

        cmd.with_data_ptr(|args_ptr| {
            let kms_ops = self.device().as_kms_ops().unwrap();
            let static_objects = kms_ops.kms().object_store().static_objects();

            let property = static_objects
                .lookup_property(args.prop_id)
                .ok_or(Errno::ENOENT)?;

            let values = match property.value_type() {
                DrmPropertyValueType::Range { min, max } => vec![*min, *max],
                DrmPropertyValueType::SignedRange { min, max } => {
                    vec![*min as u64, *max as u64]
                }
                DrmPropertyValueType::Enum(entries) | DrmPropertyValueType::Bitmask(entries) => {
                    entries.iter().map(|entry| entry.value()).collect()
                }
                DrmPropertyValueType::Object(object_type) => vec![*object_type as u64],
                DrmPropertyValueType::Plain | DrmPropertyValueType::Blob => vec![],
            };
            let enum_entries = match property.value_type() {
                DrmPropertyValueType::Enum(entries) | DrmPropertyValueType::Bitmask(entries) => {
                    entries.to_vec()
                }
                _ => Vec::new(),
            };

            args.name = *property.name();
            args.flags = property.flags().bits();

            copy_array_to_user(args_ptr.vm(), args.values_ptr, args.count_values, &values)?;
            copy_array_to_user(
                args_ptr.vm(),
                args.enum_blob_ptr,
                args.count_enum_blobs,
                &enum_entries,
            )?;

            args.count_values = values.len() as u32;
            args.count_enum_blobs = enum_entries.len() as u32;

            args_ptr.write(&args)?;
            Ok(())
        })?;

        Ok(0)
    }

    pub(super) fn drm_mode_get_blob(&self, cmd: ioctl_defs::ModeGetPropBlob) -> Result<i32> {
        let mut args: DrmModeGetBlob = cmd.read()?;

        cmd.with_data_ptr(|args_ptr| {
            let kms_ops = self.device().as_kms_ops().unwrap();
            let blob = kms_ops
                .kms()
                .object_store()
                .lookup_property_blob(args.blob_id)
                .ok_or(Errno::ENOENT)?;

            let data = blob.data();
            if args.length != 0 && !data.is_empty() {
                if args.data == 0 {
                    return Err(errno!(EFAULT, "the DRM blob output pointer is null"));
                }

                let write_len = core::cmp::min(args.length as usize, data.len());
                args_ptr
                    .vm()
                    .write_bytes(args.data as usize, &data[..write_len])?;
            }

            args.length = blob.len() as u32;
            args_ptr.write(&args)?;
            Ok(())
        })?;

        Ok(0)
    }

    pub(super) fn drm_mode_add_fb(&self, cmd: ioctl_defs::ModeAddFb) -> Result<i32> {
        let mut args: DrmModeFbCmd = cmd.read()?;

        let kms_ops = self.device().as_kms_ops().unwrap();
        let kms = kms_ops.kms();
        let mode_config = kms.mode_config();
        let object_store = kms.object_store();
        let static_objects = object_store.static_objects();
        let dynamic_objects = object_store.dynamic_objects();

        let min_size = mode_config.min_fb_size();
        let max_size = mode_config.max_fb_size();
        let size = DrmSize::new(args.width, args.height);

        if !size.is_within(
            min_size.width()..=max_size.width(),
            min_size.height()..=max_size.height(),
        ) {
            return Err(errno!(
                EINVAL,
                "the DRM framebuffer dimensions are outside the supported range"
            ));
        }

        let pixel_format = DrmPixelFormat::try_from((args.bpp, args.depth))?;
        let supports_pixel_format = static_objects
            .planes()
            .any(|plane| plane.pixel_formats().contains(&pixel_format));
        if !supports_pixel_format {
            return Err(errno!(
                EINVAL,
                "no DRM plane supports the framebuffer pixel format"
            ));
        }

        let gem_object = self.lookup_gem_object(args.handle)?;
        let fb_id = object_store.alloc_object_id()?;
        let framebuffer = Arc::new(DrmFramebuffer::new(
            fb_id,
            size,
            pixel_format,
            DrmFramebufferFlags::empty(),
            args.pitch,
            0,
            0,
            gem_object,
            dynamic_objects,
        )?);

        args.fb_id = framebuffer.id();
        cmd.write(&args)?;

        dynamic_objects.lock().add_framebuffer(&framebuffer);
        self.add_framebuffer(framebuffer);

        Ok(0)
    }

    pub(super) fn drm_mode_rm_fb(&self, cmd: ioctl_defs::ModeRmFb) -> Result<i32> {
        let fb_id: KmsObjectId = cmd.read()?;
        // TODO: Disable the affected display paths through the driver
        // and synchronize the CRTC and routing states as needed.
        let _ = self.remove_framebuffer(fb_id)?;
        Ok(0)
    }

    pub(super) fn drm_mode_dirty_fb(&self, cmd: ioctl_defs::ModeDirtyFb) -> Result<i32> {
        // TODO: Honor dirtyfb flags, color, and clip rectangles. For now,
        // treat every dirtyfb request as a whole-framebuffer refresh.
        let args: DrmModeFbDirtyCmd = cmd.read()?;

        let kms_ops = self.device().as_kms_ops().unwrap();
        let kms = kms_ops.kms();
        let object_store = kms.object_store();
        let static_objects = object_store.static_objects();
        let dynamic_objects = object_store.dynamic_objects();

        if (args.num_clips == 0) != (args.clips_ptr == 0) {
            return Err(errno!(
                EINVAL,
                "the DRM clip count and pointer are inconsistent"
            ));
        }
        if args.flags & DrmModeFbDirtyFlags::ANNOTATE_COPY.bits() != 0
            && !args.num_clips.is_multiple_of(2)
        {
            return Err(errno!(
                EINVAL,
                "DRM copy annotation requires pairs of clip rectangles"
            ));
        }
        const DRM_MODE_FB_DIRTY_MAX_CLIPS: u32 = 256;
        if args.num_clips > DRM_MODE_FB_DIRTY_MAX_CLIPS {
            return Err(errno!(EINVAL, "too many DRM clip rectangles"));
        }

        // Validate userspace access even though the refresh covers the whole framebuffer.
        cmd.with_data_ptr(|args_ptr| {
            copy_array_from_user::<DrmClipRect>(
                args_ptr.vm(),
                args.clips_ptr as usize,
                args.num_clips as usize,
            )
            .map(drop)
        })?;

        let framebuffer = dynamic_objects
            .lock()
            .lookup_framebuffer(args.fb_id)
            .ok_or(Errno::ENOENT)?;

        let modeset_state = kms.modeset_state().lock();
        let source_rects = static_objects
            .planes()
            .filter_map(|plane| {
                let plane_state = modeset_state.plane_state(plane.index());
                plane_state
                    .framebuffer()
                    .is_some_and(|current| Arc::ptr_eq(current, &framebuffer))
                    .then_some(plane_state.source_rect())
            })
            .collect::<Vec<_>>();

        kms_ops.refresh_dirty_fb(&framebuffer, &source_rects)?;

        Ok(0)
    }

    pub(super) fn drm_mode_get_plane_resources(
        &self,
        cmd: ioctl_defs::ModeGetPlaneResources,
    ) -> Result<i32> {
        cmd.with_data_ptr(|args_ptr| {
            let mut args: DrmModeGetPlaneRes = args_ptr.read()?;

            let kms_ops = self.device().as_kms_ops().unwrap();
            let static_objects = kms_ops.kms().object_store().static_objects();

            let plane_ids = {
                let universal_planes = self.has_client_caps(DrmClientCaps::UNIVERSAL_PLANES);
                let mut planes = static_objects
                    .planes()
                    .filter(|plane| universal_planes || plane.type_() == DrmPlaneType::Overlay)
                    .collect::<Vec<_>>();
                planes.sort_unstable_by_key(|plane| plane.index());

                planes
                    .into_iter()
                    .map(|plane| plane.id())
                    .collect::<Vec<_>>()
            };

            copy_array_to_user(
                args_ptr.vm(),
                args.plane_id_ptr,
                args.count_planes,
                &plane_ids,
            )?;

            args.count_planes = plane_ids.len() as u32;

            args_ptr.write(&args)?;
            Ok(())
        })?;

        Ok(0)
    }

    pub(super) fn drm_mode_get_plane(&self, cmd: ioctl_defs::ModeGetPlane) -> Result<i32> {
        cmd.with_data_ptr(|args_ptr| {
            let mut args: DrmModeGetPlane = args_ptr.read()?;

            let kms_ops = self.device().as_kms_ops().unwrap();
            let kms = kms_ops.kms();
            let static_objects = kms.object_store().static_objects();

            let pixel_format = {
                let plane = static_objects
                    .lookup_plane_by_id(args.plane_id)
                    .ok_or(Errno::ENOENT)?;
                args.possible_crtcs = plane.possible_crtcs().as_raw_slice()[0];
                // `drm_mode_get_plane::gamma_size` is unused by Linux and must remain zero.
                args.gamma_size = 0;

                let modeset_state = kms.modeset_state().lock();
                let plane_state = modeset_state.plane_state(plane.index());
                args.crtc_id = plane_state.crtc().upgrade().map_or(0, |crtc| crtc.id());
                args.fb_id = plane_state
                    .framebuffer()
                    .map_or(0, |framebuffer| framebuffer.id());
                drop(modeset_state);

                plane
                    .pixel_formats()
                    .iter()
                    .copied()
                    .map(|format| format as u32)
                    .collect::<Vec<_>>()
            };

            copy_array_to_user(
                args_ptr.vm(),
                args.format_type_ptr,
                args.count_format_types,
                &pixel_format,
            )?;

            args.count_format_types = pixel_format.len() as u32;

            args_ptr.write(&args)?;
            Ok(())
        })?;

        Ok(0)
    }

    pub(super) fn drm_mode_object_get_props(
        &self,
        cmd: ioctl_defs::ModeObjectGetProps,
    ) -> Result<i32> {
        let mut args: DrmModeObjectGetProps = cmd.read()?;

        cmd.with_data_ptr(|args_ptr| {
            let kms_ops = self.device().as_kms_ops().unwrap();
            let static_objects = kms_ops.kms().object_store().static_objects();

            let object_type =
                DrmKmsObjectType::try_from(args.obj_type).map_err(|_| Errno::ENOENT)?;

            let properties = match object_type {
                DrmKmsObjectType::Plane => static_objects
                    .lookup_plane_by_id(args.obj_id)
                    .map(|plane| plane.properties()),
                DrmKmsObjectType::Crtc => static_objects
                    .lookup_crtc_by_id(args.obj_id)
                    .map(|crtc| crtc.properties()),
                DrmKmsObjectType::Connector => static_objects
                    .lookup_connector_by_id(args.obj_id)
                    .map(|connector| connector.properties()),
                DrmKmsObjectType::Encoder => {
                    if static_objects.lookup_encoder_by_id(args.obj_id).is_some() {
                        return Err(errno!(EINVAL, "the DRM encoder has no property table"));
                    }
                    None
                }
                DrmKmsObjectType::Any => {
                    static_objects.lookup_any_object_properties(args.obj_id)?
                }
                _ => None,
            }
            .ok_or_else(|| errno!(ENOENT, "the DRM object type does not match the object ID",))?;

            let (prop_ids, prop_values) = self.visible_property_values(properties);

            copy_array_to_user(args_ptr.vm(), args.props_ptr, args.count_props, &prop_ids)?;
            copy_array_to_user(
                args_ptr.vm(),
                args.prop_values_ptr,
                args.count_props,
                &prop_values,
            )?;

            args.count_props = prop_ids.len() as u32;
            args_ptr.write(&args)?;
            Ok(())
        })?;

        Ok(0)
    }

    pub(super) fn drm_mode_atomic(&self, cmd: ioctl_defs::ModeAtomic) -> Result<i32> {
        if !self.has_client_caps(DrmClientCaps::ATOMIC) {
            return Err(errno!(
                EINVAL,
                "the atomic DRM client capability is not enabled"
            ));
        }

        bitflags::bitflags! {
            /// Flags accepted by `DRM_IOCTL_MODE_ATOMIC`.
            ///
            /// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/drm/drm_mode.h#L1098-L1150>.
            #[derive(Clone, Copy, Debug)]
            pub(crate) struct DrmModeAtomicFlags: u32 {
                const PAGE_FLIP_EVENT = 0x0001;
                const PAGE_FLIP_ASYNC = 0x0002;
                const TEST_ONLY      = 0x0100;
                const NONBLOCK       = 0x0200;
                const ALLOW_MODESET  = 0x0400;
            }
        }

        let args: DrmModeAtomic = cmd.read()?;

        let kms_ops = self.device().as_kms_ops().unwrap();
        let atomic_ops = kms_ops.as_atomic_ops().unwrap();
        let kms = kms_ops.kms();

        let flags = DrmModeAtomicFlags::from_bits(args.flags)
            .ok_or_else(|| errno!(EINVAL, "the atomic request has unknown flags"))?;

        if flags.contains(DrmModeAtomicFlags::TEST_ONLY | DrmModeAtomicFlags::PAGE_FLIP_EVENT) {
            return Err(errno!(
                EINVAL,
                "a test-only atomic commit cannot request a page flip event"
            ));
        }
        if args.reserved != 0 {
            return Err(errno!(EINVAL, "the atomic reserved field must be zero"));
        }
        if flags.contains(DrmModeAtomicFlags::NONBLOCK) {
            // TODO: Run the commit tail asynchronously for nonblocking commits.
            return Err(errno!(
                EOPNOTSUPP,
                "nonblocking atomic commits are not supported"
            ));
        }
        if flags
            .intersects(DrmModeAtomicFlags::PAGE_FLIP_EVENT | DrmModeAtomicFlags::PAGE_FLIP_ASYNC)
        {
            // TODO: Reserve page flip events before committing
            // and deliver them when the flip completes.
            return Err(errno!(
                EOPNOTSUPP,
                "atomic page flip events are not supported"
            ));
        }

        let mut atomic_requests = Vec::new();
        cmd.with_data_ptr(|args_ptr| {
            let object_ids = copy_array_from_user::<u32>(
                args_ptr.vm(),
                args.objs_ptr as usize,
                args.count_objs as usize,
            )?;
            let object_prop_counts = copy_array_from_user::<u32>(
                args_ptr.vm(),
                args.count_props_ptr as usize,
                args.count_objs as usize,
            )?;

            let mut prop_index = 0u32;
            for (object_id, prop_count) in object_ids.iter().zip(object_prop_counts) {
                let prop_id_ptr = (args.props_ptr as usize)
                    .checked_add((prop_index as usize) * size_of::<u32>())
                    .ok_or(Errno::EOVERFLOW)?;
                let prop_ids =
                    copy_array_from_user::<u32>(args_ptr.vm(), prop_id_ptr, prop_count as usize)?;

                let prop_value_ptr = (args.prop_values_ptr as usize)
                    .checked_add((prop_index as usize) * size_of::<u64>())
                    .ok_or(Errno::EOVERFLOW)?;
                let prop_values = copy_array_from_user::<u64>(
                    args_ptr.vm(),
                    prop_value_ptr,
                    prop_count as usize,
                )?;

                let object_props = prop_ids.into_iter().zip(prop_values).collect::<Vec<_>>();
                atomic_requests.push(DrmAtomicRequest::new(*object_id, object_props));

                prop_index = prop_index.checked_add(prop_count).ok_or(Errno::EOVERFLOW)?;
            }

            Ok(())
        })?;

        // Holds the modeset lock from state construction through the commit tail
        // so concurrent updates cannot change the state being validated or applied.
        let mut modeset_state = kms.modeset_state().lock();
        let object_store = kms.object_store();
        let mut atomic_state =
            DrmAtomicState::build_from_requests(&modeset_state, object_store, &atomic_requests)?;

        atomic_ops.atomic_check(&modeset_state, object_store, &mut atomic_state)?;

        if atomic_state.needs_modeset() && !flags.contains(DrmModeAtomicFlags::ALLOW_MODESET) {
            return Err(errno!(EINVAL, "the update requires ALLOW_MODESET"));
        }

        if flags.contains(DrmModeAtomicFlags::TEST_ONLY) {
            return Ok(0);
        }

        atomic_ops.atomic_commit(&mut modeset_state, object_store, &atomic_state)?;
        atomic_ops.atomic_commit_tail(&modeset_state, object_store);

        Ok(0)
    }

    pub(super) fn drm_mode_create_prop_blob(
        &self,
        cmd: ioctl_defs::ModeCreatePropBlob,
    ) -> Result<i32> {
        let mut args: DrmModeCreateBlob = cmd.read()?;

        if args.length == 0 || args.length > i32::MAX.cast_unsigned() {
            return Err(errno!(EINVAL, "the DRM blob length is invalid"));
        }

        cmd.with_data_ptr(|args_ptr| {
            let mut data = vec![0u8; args.length as usize];
            args_ptr.vm().read_bytes(args.data as usize, &mut data)?;

            let kms_ops = self.device().as_kms_ops().unwrap();
            let object_store = kms_ops.kms().object_store();

            let blob_id = object_store.alloc_object_id()?;
            let dynamic_objects = object_store.dynamic_objects();
            let prop_blob = DrmPropertyBlob::new_dynamic(blob_id, data.into(), dynamic_objects);

            args.blob_id = prop_blob.id();
            args_ptr.write(&args)?;

            let prop_blob = Arc::new(prop_blob);
            dynamic_objects.lock().add_property_blob(&prop_blob);
            self.add_property_blob(prop_blob);

            Ok(())
        })?;

        Ok(0)
    }

    pub(super) fn drm_mode_destroy_prop_blob(
        &self,
        cmd: ioctl_defs::ModeDestroyPropBlob,
    ) -> Result<i32> {
        let args: DrmModeDestroyBlob = cmd.read()?;
        let kms_ops = self.device().as_kms_ops().unwrap();
        let blob = kms_ops
            .kms()
            .object_store()
            .lookup_property_blob(args.blob_id)
            .ok_or_else(|| errno!(ENOENT, "the DRM property blob does not exist"))?;

        self.remove_property_blob(&blob)?;
        Ok(0)
    }

    fn visible_property_values(
        &self,
        properties: &DrmPropertyAttachments,
    ) -> (Vec<KmsObjectId>, Vec<u64>) {
        let mut prop_ids = Vec::new();
        let mut prop_values = Vec::new();

        for attachment in properties.attachments() {
            let property = attachment.property();
            let id = property.id();
            let value = attachment.value();

            if property.flags().contains(DrmPropertyFlags::ATOMIC)
                && !self.has_client_caps(DrmClientCaps::ATOMIC)
            {
                continue;
            }

            prop_ids.push(id);
            prop_values.push(value);
        }

        (prop_ids, prop_values)
    }
}

fn parse_boolean_capability(value: u64) -> Result<bool> {
    match value {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(errno!(
            EINVAL,
            "a boolean DRM client capability must be zero or one"
        )),
    }
}

fn copy_array_to_user<T: Pod>(
    userspace: &impl VmIo,
    user_ptr: u64,
    user_capacity: u32,
    values: &[T],
) -> Result<()> {
    let copy_count = core::cmp::min(user_capacity as usize, values.len());
    if copy_count == 0 {
        return Ok(());
    }
    if user_ptr == 0 {
        return Err(errno!(EFAULT, "the DRM userspace array pointer is null"));
    }

    userspace.write_slice(user_ptr as usize, &values[..copy_count])?;
    Ok(())
}

fn copy_array_from_user<T: Pod>(
    userspace: &impl VmIo,
    user_ptr: usize,
    count: usize,
) -> Result<Vec<T>> {
    if count == 0 {
        return Ok(Vec::new());
    }
    if user_ptr == 0 {
        return Err(errno!(EFAULT, "the DRM userspace array pointer is null"));
    }

    let mut values = vec![T::new_zeroed(); count];
    userspace.read_slice(user_ptr, values.as_mut_slice())?;

    Ok(values)
}

/// `struct drm_set_client_cap` in Linux.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/drm/drm.h#L879>.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(super) struct DrmSetClientCap {
    capability: u64,
    value: u64,
}

/// `union drm_wait_vblank` in Linux.
///
/// The ioctl reads its input through `request` and writes its result through `reply`.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/drm/drm.h#L507-L515>.
#[pod_union]
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) union DrmWaitVblank {
    request: DrmWaitVblankRequest,
    reply: DrmWaitVblankReply,
}

/// `struct drm_wait_vblank_request` in Linux.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/drm/drm.h#L494-L498>.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(super) struct DrmWaitVblankRequest {
    type_: u32,
    sequence: u32,
    signal: usize,
}

/// `struct drm_wait_vblank_reply` in Linux.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/drm/drm.h#L500-L505>.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(super) struct DrmWaitVblankReply {
    type_: u32,
    sequence: u32,
    tval_sec: isize,
    tval_usec: isize,
}

/// `struct drm_mode_card_res` in Linux.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/drm/drm_mode.h#L262-L275>.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(super) struct DrmModeGetResources {
    fb_id_ptr: u64,
    crtc_id_ptr: u64,
    connector_id_ptr: u64,
    encoder_id_ptr: u64,

    count_fbs: u32,
    count_crtcs: u32,
    count_connectors: u32,
    count_encoders: u32,

    min_width: u32,
    max_width: u32,
    min_height: u32,
    max_height: u32,
}

/// `struct drm_mode_crtc` in Linux.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/drm/drm_mode.h#L277-L290>.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(super) struct DrmModeCrtc {
    set_connectors_ptr: u64,
    count_connectors: u32,

    crtc_id: KmsObjectId,
    fb_id: KmsObjectId,

    x: u32,
    y: u32,

    gamma_size: u32,
    mode_valid: u32,
    mode: DrmModeInfo,
}

/// `struct drm_mode_get_encoder` in Linux.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/drm/drm_mode.h#L375-L383>.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(super) struct DrmModeGetEncoder {
    encoder_id: KmsObjectId,
    encoder_type: u32,
    crtc_id: KmsObjectId,
    possible_crtcs: u32,
    possible_clones: u32,
}

/// `struct drm_mode_get_connector` in Linux.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/drm/drm_mode.h#L425-L516>.
#[padding_struct]
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(super) struct DrmModeGetConnector {
    encoders_ptr: u64,
    modes_ptr: u64,
    props_ptr: u64,
    prop_values_ptr: u64,

    count_modes: u32,
    count_props: u32,
    count_encoders: u32,

    encoder_id: KmsObjectId,
    connector_id: KmsObjectId,
    connector_type: u32,
    connector_type_id: u32,
    connection: u32,
    mm_width: u32,
    mm_height: u32,
    subpixel: u32,
}

/// `struct drm_mode_get_property` in Linux.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/drm/drm_mode.h#L559-L616>.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(super) struct DrmModeGetProperty {
    values_ptr: u64,
    enum_blob_ptr: u64,

    prop_id: KmsObjectId,
    flags: u32,
    name: FixedCStr<DRM_PROP_NAME_LEN>,

    count_values: u32,
    count_enum_blobs: u32,
}

/// `struct drm_mode_get_blob` in Linux.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/drm/drm_mode.h#L649-L653>.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(super) struct DrmModeGetBlob {
    blob_id: KmsObjectId,
    length: u32,
    data: u64,
}

/// `struct drm_mode_fb_cmd` in Linux.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/drm/drm_mode.h#L655-L664>.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(super) struct DrmModeFbCmd {
    fb_id: KmsObjectId,
    width: u32,
    height: u32,
    pitch: u32,
    bpp: u32,
    depth: u32,
    handle: u32,
}

/// `struct drm_clip_rect` in Linux.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/drm/drm.h>.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
struct DrmClipRect {
    x1: u16,
    y1: u16,
    x2: u16,
    y2: u16,
}

bitflags::bitflags! {
    /// Framebuffer damage annotation flags in `drm_mode_fb_dirty_cmd::flags`.
    ///
    /// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/drm/drm_mode.h#L738-L740>.
    #[derive(Clone, Copy, Debug)]
    struct DrmModeFbDirtyFlags: u32 {
        /// Indicates that pixels were copied between paired source and destination rectangles.
        /// Each pair must have matching dimensions, and `num_clips` must be even.
        const ANNOTATE_COPY = 0x01;
        /// Indicates that each clip rectangle was completely filled with the specified `color`.
        const ANNOTATE_FILL = 0x02;
    }
}

/// `struct drm_mode_fb_dirty_cmd` in Linux.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/drm/drm_mode.h#L744-L777>.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(super) struct DrmModeFbDirtyCmd {
    fb_id: KmsObjectId,
    flags: u32,
    color: u32,
    num_clips: u32,
    clips_ptr: u64,
}

/// `struct drm_mode_get_plane_res` in Linux.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/drm/drm_mode.h#L360-L363>.
#[padding_struct]
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(super) struct DrmModeGetPlaneRes {
    plane_id_ptr: u64,
    count_planes: u32,
}

/// `struct drm_mode_get_plane` in Linux.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/drm/drm_mode.h#L315-L358>.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(super) struct DrmModeGetPlane {
    plane_id: KmsObjectId,
    crtc_id: KmsObjectId,
    fb_id: KmsObjectId,
    possible_crtcs: u32,
    gamma_size: u32,
    count_format_types: u32,
    format_type_ptr: u64,
}

/// `struct drm_mode_obj_get_properties` in Linux.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/drm/drm_mode.h#L634-L640>.
#[padding_struct]
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(super) struct DrmModeObjectGetProps {
    props_ptr: u64,
    prop_values_ptr: u64,
    count_props: u32,
    obj_id: KmsObjectId,
    obj_type: u32,
}

/// `struct drm_mode_atomic` in Linux.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/drm/drm_mode.h#L1152-L1161>.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(super) struct DrmModeAtomic {
    flags: u32,
    count_objs: u32,
    objs_ptr: u64,
    count_props_ptr: u64,
    props_ptr: u64,
    prop_values_ptr: u64,
    reserved: u64,
    user_data: u64,
}

/// `struct drm_mode_create_blob` in Linux.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/drm/drm_mode.h#L1213-L1226>.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(super) struct DrmModeCreateBlob {
    data: u64,
    length: u32,
    blob_id: KmsObjectId,
}

/// `struct drm_mode_destroy_blob` in Linux.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/drm/drm_mode.h#L1228-L1242>.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(super) struct DrmModeDestroyBlob {
    blob_id: KmsObjectId,
}
