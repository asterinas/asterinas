// SPDX-License-Identifier: MPL-2.0

use std::path::{Path, PathBuf};

use clap::ValueEnum;

use crate::{cli::BootArgs, config::unix_args, util};

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct BootScheme {
    /// Command line arguments for the guest kernel
    #[serde(default)]
    pub kcmd_args: Vec<String>,
    /// Command line arguments for the guest init process
    #[serde(default)]
    pub init_args: Vec<String>,
    /// The path of initramfs
    pub initramfs: Option<PathBuf>,
    /// The infrastructures used to boot the guest
    pub method: Option<BootMethod>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum BootMethod {
    /// Boot the kernel by making a rescue CD image.
    GrubRescueIso,
    /// Boot the kernel by making a Qcow2 image with Grub as the bootloader.
    GrubQcow2,
    /// Boot the kernel by supplying the kernel image directly to the VMM,
    /// without a GRUB boot device.
    #[default]
    VmmDirect,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Boot {
    pub kcmdline: Vec<String>,
    pub initramfs: Option<PathBuf>,
    pub method: BootMethod,
}

impl BootScheme {
    pub fn inherit(&mut self, from: &Self) {
        self.kcmd_args = {
            let mut kcmd_args = from.kcmd_args.clone();
            kcmd_args.extend(self.kcmd_args.clone());
            kcmd_args
        };
        self.init_args = {
            let mut init_args = from.init_args.clone();
            init_args.extend(self.init_args.clone());
            init_args
        };
        if self.initramfs.is_none() {
            self.initramfs.clone_from(&from.initramfs);
        }
        if self.method.is_none() {
            self.method = from.method;
        }
    }

    /// Applies command-line overrides and resolves the selected initramfs path.
    ///
    /// Each `--kcmd-args` entry replaces a single inherited `KEY=VALUE` for the same key,
    /// or appends if that key already appears multiple times in `self.kcmd_args`;
    /// each `--init-args` value is split on ASCII spaces and appended.
    /// An inherited `initramfs` path resolves relative to `work_dir`,
    /// whereas `args.initramfs` resolves relative to the caller's current directory.
    /// Exits OSDK if the selected initramfs is not a readable regular file.
    pub(crate) fn apply_args(&mut self, args: &BootArgs, work_dir: &Path) {
        unix_args::apply_kv_array(&mut self.kcmd_args, &args.kcmd_args, "=", &[]);
        for arg in &args.init_args {
            self.init_args.extend(arg.split(' ').map(str::to_owned));
        }
        self.initramfs = args
            .initramfs
            .clone()
            .or_else(|| self.initramfs.as_ref().map(|path| work_dir.join(path)))
            .map(|path| util::resolve_readable_file(&path));
    }

    pub fn finalize(self) -> Boot {
        let mut kcmdline = self.kcmd_args;
        kcmdline.push("--".to_owned());
        kcmdline.extend(self.init_args);
        Boot {
            kcmdline,
            initramfs: self.initramfs,
            method: self.method.unwrap_or(BootMethod::VmmDirect),
        }
    }
}
