// SPDX-License-Identifier: MPL-2.0

//! Mapper manager and block-major ownership.

use alloc::sync::Arc;

use aster_block::{MajorIdOwner, allocate_major};

use crate::DmError;

/// The Device Mapper manager for the current boot session.
///
/// Identity indexes and minor allocation are introduced with device identities.
pub struct DmManager {
    major: Arc<MajorIdOwner>,
}

impl DmManager {
    /// Creates a manager and dynamically allocates a block major.
    pub fn new() -> Result<Self, DmError> {
        let major = Arc::new(allocate_major("device-mapper").map_err(|_| DmError::MajorExhausted)?);
        Ok(Self { major })
    }

    /// Returns the dynamic block major used by this manager.
    pub fn major(&self) -> u16 {
        self.major.get().get()
    }
}
