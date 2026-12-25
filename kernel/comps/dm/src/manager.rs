// SPDX-License-Identifier: MPL-2.0

//! Mapper manager and block-major ownership.

use aster_block::{MajorIdOwner, allocate_major};

use crate::DmError;

/// The Device Mapper manager for the current boot session.
///
/// Identity indexes and minor allocation are introduced with device identities.
pub struct DmManager {
    /// Keeps the `device-mapper` block major reserved for this manager's lifetime.
    #[expect(dead_code)]
    major: MajorIdOwner,
}

impl DmManager {
    /// Creates a manager and dynamically allocates a block major.
    pub fn new() -> Result<Self, DmError> {
        let major = allocate_major("device-mapper").map_err(|_| DmError::MajorExhausted)?;
        Ok(Self { major })
    }
}
