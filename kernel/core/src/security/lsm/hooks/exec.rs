// SPDX-License-Identifier: MPL-2.0

//! Hooks for `execve` security checks and credential preparation.
//!
//! Linux names the corresponding LSM hooks with the `bprm_` prefix after `struct linux_binprm`,
//! while Asterinas uses `exec` terminology to match `execve` and `ExecCred`.

use super::super::modules;
use crate::{
    fs::vfs::path::Path,
    prelude::*,
    process::{UserNamespace, credentials::ExecCred, posix_thread::PosixThread},
};

/// Prepares and checks credentials derived from the final executable during `execve`.
///
/// Corresponds to Linux's `bprm_creds_from_file` LSM hook.
pub(crate) fn on_exec_creds_from_file(context: ExecCredsFromFileContext) -> Result<ExecCred> {
    let mut exec_cred = context.thread().credentials().new_exec_cred();
    for module in modules::active_modules() {
        module.on_exec_creds_from_file(&context, &mut exec_cred)?;
    }

    Ok(exec_cred)
}

/// The caller, user namespace, and final executable path for an `execve`.
pub(crate) struct ExecCredsFromFileContext<'a> {
    user_ns: &'a UserNamespace,
    thread: &'a PosixThread,
    path: &'a Path,
}

impl<'a> ExecCredsFromFileContext<'a> {
    /// Creates a context for [`on_exec_creds_from_file`].
    pub(crate) const fn new(
        user_ns: &'a UserNamespace,
        thread: &'a PosixThread,
        path: &'a Path,
    ) -> Self {
        Self {
            user_ns,
            thread,
            path,
        }
    }

    /// Returns the caller's current user namespace.
    pub(in super::super) const fn user_ns(&self) -> &UserNamespace {
        self.user_ns
    }

    /// Returns the thread requesting the `execve`.
    pub(in super::super) const fn thread(&self) -> &PosixThread {
        self.thread
    }

    /// Returns the final ELF path after resolving any shebang interpreters.
    pub(in super::super) const fn path(&self) -> &Path {
        self.path
    }
}
