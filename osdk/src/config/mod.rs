// SPDX-License-Identifier: MPL-2.0

//! Project build, boot, and QEMU configuration.
//!
//! This module defines [`Config`] and [`Operation`],
//! while [`manifest`] loads `OSDK.toml` and [`scheme`] holds the layered schema types.
//! Call [`Config::new`] with a [`Scheme`] returned by [`manifest::TomlManifest::get_scheme`].
//!
//! [`Config`] holds both `run` and `test` fields because the bundle format records both,
//! but [`Config::new`] resolves only the action selected by [`Operation`]
//! so an unused action does not require files or tools for that mode:
//!
//! - [`Operation::Build`] resolves boot and GRUB settings for the selected action,
//!   skipping `qemu.args` shell expansion and QEMU/daemon path checks.
//! - [`Operation::Launch`] also resolves QEMU settings,
//!   evaluating `qemu.args` with Bash in [`Config::work_dir`] (use only trusted manifests).
//!
//! For a prebuilt kernel,
//! load the manifest with [`manifest::TomlManifest::load_standalone`]
//! and resolve the scheme's `run` settings directly without constructing a project [`Config`].

pub mod manifest;
pub mod scheme;
pub mod unix_args;

#[cfg(test)]
mod test;

use std::{
    env,
    path::{Path, PathBuf},
    process,
};

use linux_bzimage_builder::PayloadEncoding;
use scheme::{
    Action, ActionChoice, ActionScheme, BootMethod, BootProtocol, Build, KernelSource, Scheme,
};

use crate::{
    arch::{self, Arch},
    cli::CommonArgs,
    error::Errno,
    error_msg,
};

/// The project action to prepare and whether it resolves QEMU launch settings.
pub(crate) enum Operation {
    Build(ActionChoice),
    Launch(ActionChoice),
}

/// Resolved project settings for one invocation of OSDK.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Config {
    pub work_dir: PathBuf,
    pub target_arch: Arch,
    pub build: Build,
    pub run: Action,
    pub test: Action,
}

impl Config {
    /// Resolves the selected project action with command-line overrides.
    ///
    /// `scheme` must already have its inheritance resolved
    /// (as returned by [`manifest::TomlManifest::get_scheme`]);
    /// otherwise action-level settings miss global and parent defaults.
    /// Uses `scheme.work_dir` as [`Config::work_dir`], falling back to the current directory.
    ///
    /// See [`crate::config`] for how [`Operation::Build`] and [`Operation::Launch`]
    /// differ in resolving the selected action.
    /// Invalid initramfs or active GRUB paths under [`Operation::Build`],
    /// and additionally invalid QEMU/daemon paths or rejected QEMU options under [`Operation::Launch`],
    /// exit OSDK immediately.
    ///
    /// # Panics
    ///
    /// Panics if the selected action sets a non-[`PayloadEncoding::Raw`] encoding
    /// when `boot_protocol` is not [`BootProtocol::Linux`].
    pub(crate) fn new(scheme: &Scheme, common_args: &CommonArgs, operation: Operation) -> Self {
        let (selected, needs_vm) = match operation {
            Operation::Build(action) => (action, false),
            Operation::Launch(action) => (action, true),
        };
        let target_arch = common_args
            .target_arch
            .unwrap_or_else(arch::get_default_arch);
        let build = {
            let mut build = scheme.build.clone().unwrap_or_default().finalize();
            build.apply_common_args(common_args);
            build
        };
        let work_dir = scheme
            .work_dir
            .clone()
            .unwrap_or_else(|| env::current_dir().unwrap());
        // The bundle format requires both actions, but the unused one may
        // name files or tools that are not installed on this host.
        let resolve_action_fn = |action: &Option<ActionScheme>, choice| {
            let mut settings = action.clone().unwrap_or_default();
            if choice != selected {
                return settings.finalize(target_arch);
            }
            apply_boot_args(&mut settings, common_args, &work_dir);
            if needs_vm {
                prepare_qemu(&mut settings, common_args, &work_dir);
            }
            let mut action = settings.finalize(target_arch);
            apply_args_after_finalize(&mut action, common_args);
            action
        };
        Self {
            run: resolve_action_fn(&scheme.run, ActionChoice::Run),
            test: resolve_action_fn(&scheme.test, ActionChoice::Test),
            work_dir,
            target_arch,
            build,
        }
    }
}

fn apply_boot_args(action: &mut ActionScheme, args: &CommonArgs, work_dir: &Path) {
    let resolve_fn = |path: &Path| {
        work_dir.join(path).canonicalize().unwrap_or_else(|err| {
            error_msg!("cannot resolve {}: {err}", path.display());
            process::exit(Errno::GetMetadata as _);
        })
    };
    let boot = action.boot.get_or_insert_default();
    boot.apply_args(&args.boot, work_dir);
    if let Some(method) = args.boot_method {
        boot.method = Some(method);
    }

    let grub = action.grub.get_or_insert_default();
    if boot.method.unwrap_or_default() != BootMethod::VmmDirect
        && let Some(path) = args.grub_mkrescue.as_ref().or(grub.grub_mkrescue.as_ref())
    {
        grub.grub_mkrescue = Some(resolve_fn(path));
    }
    if let Some(protocol) = args.grub_boot_protocol {
        grub.boot_protocol = Some(protocol);
    }
}

fn prepare_qemu(action: &mut ActionScheme, args: &CommonArgs, work_dir: &Path) {
    let qemu = action.qemu.get_or_insert_default();
    qemu.apply_args(&args.qemu, work_dir, KernelSource::Project);
    if let Some(options) = &args.bootdev_append_options {
        qemu.bootdev_append_options = Some(options.clone());
    }
    // The monitor needs the buffer address from the log. Keep the VM
    // paused at shutdown so QEMU can save that memory before it exits.
    if args.coverage && qemu.log_file.is_some() {
        qemu.args.get_or_insert_default().push_str(" --no-shutdown");
        qemu.with_monitor = Some(true);
    }
}

fn apply_args_after_finalize(action: &mut Action, args: &CommonArgs) {
    action.build.apply_common_args(args);
    if action.grub.boot_protocol != BootProtocol::Linux
        && action.build.encoding != PayloadEncoding::Raw
    {
        panic!(
            "The encoding format is not allowed to be specified if the boot protocol is not {:#?}",
            BootProtocol::Linux
        );
    }
    if args.display_grub_menu {
        action.grub.display_grub_menu = true;
    }
}
