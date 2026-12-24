// SPDX-License-Identifier: MPL-2.0

//! LSM hook points.

mod alien_access;
mod capability;
mod exec;

pub(crate) use alien_access::{AlienAccessContext, on_alien_access};
pub use capability::{CapableContext, on_capable};
pub(crate) use exec::{ExecCredsFromFileContext, on_exec_creds_from_file};

use crate::{prelude::*, process::credentials::ExecCred};

pub(super) trait LsmAlienAccessHook: Sync {
    /// Handles an alien access attempt.
    fn on_alien_access(&self, _context: &AlienAccessContext) -> Result<()> {
        Ok(())
    }
}

pub(super) trait LsmExecHook: Sync {
    /// Prepares or checks credentials derived from the final executable during `execve`.
    fn on_exec_creds_from_file(
        &self,
        _context: &ExecCredsFromFileContext,
        _exec_cred: &mut ExecCred,
    ) -> Result<()> {
        Ok(())
    }
}

pub(super) trait LsmCapabilityHook: Sync {
    /// Checks whether a thread holds a capability in a user namespace.
    fn on_capable(&self, _context: &CapableContext) -> Result<()> {
        Ok(())
    }
}
