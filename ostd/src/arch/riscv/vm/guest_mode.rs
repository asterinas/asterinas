// SPDX-License-Identifier: MPL-2.0

use crate::{
    Error,
    arch::cpu::extension::{IsaExtensions, has_extensions},
    prelude::*,
};

/// An execution object that ensures the existence of the hypervisor extension.
pub(crate) struct ArchGuestMode {}

impl ArchGuestMode {
    /// Creates a guest execution object without entering a guest.
    pub(crate) fn new() -> Result<Self> {
        if !has_extensions(IsaExtensions::H) {
            return Err(Error::NotEnoughResources);
        }
        Ok(Self {})
    }
}
