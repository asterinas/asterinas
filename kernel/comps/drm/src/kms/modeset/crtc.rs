// SPDX-License-Identifier: MPL-2.0

use alloc::sync::Arc;

use crate::kms::{display_mode::DrmDisplayMode, objects::property::blob::DrmPropertyBlob};

#[derive(Clone, Debug, Default)]
pub(crate) struct DrmCrtcState {
    enable_state: CrtcEnableState,
    // TODO: Add CRTC properties, such as color-management state.
}

impl DrmCrtcState {
    pub(crate) fn new(
        mode_blob: Arc<DrmPropertyBlob>,
        display_mode: DrmDisplayMode,
        is_active: bool,
    ) -> Self {
        Self {
            enable_state: CrtcEnableState::Enabled {
                mode_blob,
                display_mode,
                is_active,
            },
        }
    }

    pub(crate) fn display_mode(&self) -> Option<DrmDisplayMode> {
        match self.enable_state {
            CrtcEnableState::Disabled => None,
            CrtcEnableState::Enabled { display_mode, .. } => Some(display_mode),
        }
    }
}

/// The CRTC's enable state, requiring a mode when enabled and preventing activity when disabled.
#[derive(Clone, Debug, Default)]
enum CrtcEnableState {
    #[default]
    Disabled,
    Enabled {
        mode_blob: Arc<DrmPropertyBlob>,
        display_mode: DrmDisplayMode,
        #[expect(dead_code)]
        is_active: bool,
    },
}
