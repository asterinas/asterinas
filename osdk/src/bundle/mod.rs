// SPDX-License-Identifier: MPL-2.0

pub mod bin;
pub mod file;
pub mod vm_image;

use std::{
    path::{Path, PathBuf},
    process::{self, ExitStatus},
    time::SystemTime,
};

use self::{
    bin::{AsterBin, AsterBinType},
    file::{BundleFile, Initramfs},
    vm_image::{AsterVmImage, AsterVmImageType},
};
use crate::{
    config::{
        Config,
        scheme::{ActionChoice, BootMethod, BootProtocol},
    },
    error::Errno,
    error_msg,
    qemu::{self, BootSource, EmptyCmdline},
    util::DirGuard,
};

/// The osdk bundle artifact that stores as `bundle` directory.
///
/// This `Bundle` struct is used to track a bundle on a filesystem. Every modification to the bundle
/// would result in file system writes. But the bundle will not be removed from the file system when
/// the `Bundle` is dropped.
pub struct Bundle {
    manifest: BundleManifest,
    path: PathBuf,
}

/// The osdk bundle artifact manifest that stores as `bundle.toml`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct BundleManifest {
    pub initramfs: Option<Initramfs>,
    pub aster_bin: Option<AsterBin>,
    pub vm_image: Option<AsterVmImage>,
    pub config: Config,
    pub action: ActionChoice,
    pub last_modified: SystemTime,
}

impl Bundle {
    /// This function creates a new `Bundle` without adding any files.
    pub fn new(path: impl AsRef<Path>, config: &Config, action: ActionChoice) -> Self {
        std::fs::create_dir_all(path.as_ref()).unwrap();
        let config_initramfs = match action {
            ActionChoice::Run => config.run.boot.initramfs.as_ref(),
            ActionChoice::Test => config.test.boot.initramfs.as_ref(),
        };
        let initramfs = if let Some(ref initramfs) = config_initramfs {
            if !initramfs.exists() {
                error_msg!("initramfs file not found: {}", initramfs.display());
                process::exit(Errno::BuildCrate as _);
            }
            Some(Initramfs::new(initramfs).copy_to(&path))
        } else {
            None
        };
        let mut created = Self {
            manifest: BundleManifest {
                initramfs,
                aster_bin: None,
                vm_image: None,
                config: config.clone(),
                action,
                last_modified: SystemTime::now(),
            },
            path: path.as_ref().to_path_buf(),
        };
        created.write_manifest_to_fs();
        created
    }

    // Load the bundle from the file system. If the bundle does not exist or have inconsistencies,
    // it will return `None`.
    pub fn load(path: impl AsRef<Path>) -> Option<Self> {
        let manifest_file_path = path.as_ref().join("bundle.toml");
        let manifest_file_content = std::fs::read_to_string(manifest_file_path).ok()?;
        let manifest: BundleManifest = toml::from_str(&manifest_file_content).ok()?;

        let _dir_guard = DirGuard::change_dir(&path);

        if let Some(aster_bin) = &manifest.aster_bin
            && !aster_bin.validate()
        {
            return None;
        }
        if let Some(vm_image) = &manifest.vm_image
            && !vm_image.validate()
        {
            return None;
        }
        if let Some(initramfs) = &manifest.initramfs
            && !initramfs.validate()
        {
            return None;
        }

        Some(Self {
            manifest,
            path: path.as_ref().to_path_buf(),
        })
    }

    /// Checks whether this bundle can boot the requested action without a rebuild.
    ///
    /// QEMU settings are intentionally excluded because each launch resolves them fresh.
    pub fn can_run_with_config(&self, config: &Config, action: ActionChoice) -> Result<(), String> {
        // If built for testing, better not to run it. Vice versa.
        if self.manifest.action != action {
            return Err(format!(
                "The bundle is built for {:?}",
                self.manifest.action
            ));
        }

        let self_action = match self.manifest.action {
            ActionChoice::Run => &self.manifest.config.run,
            ActionChoice::Test => &self.manifest.config.test,
        };
        let config_action = match action {
            ActionChoice::Run => &config.run,
            ActionChoice::Test => &config.test,
        };

        if self.manifest.config.target_arch != config.target_arch
            || self_action.boot.method != config_action.boot.method
            || self_action.grub != config_action.grub
            || self_action.build != config_action.build
            || self_action.boot.kcmdline != config_action.boot.kcmdline
        {
            return Err("The bundle is not compatible with the run configuration".to_owned());
        }

        // Checkout if the files on disk supports the boot method
        match config_action.boot.method {
            BootMethod::VmmDirect => {
                if self.manifest.aster_bin.is_none() {
                    return Err("Kernel ELF is required for direct ELF booting".to_owned());
                };

                // Validate the kernel binary type against the configured boot protocol.
                // This prevents reusing an incompatible binary (e.g. ELF vs. `bzImage`) when
                // switching boot methods (for example, from a Grub ISO to `vmm-direct`),
                // which would otherwise cause boot failures.
                let aster_bin_type = self.manifest.aster_bin.as_ref().unwrap().typ();
                let expects_linux = matches!(aster_bin_type, AsterBinType::BzImage(_));
                let actual_linux = config_action.grub.boot_protocol == BootProtocol::Linux;
                if expects_linux != actual_linux {
                    return Err(
                        "The boot protocol is not compatible with the kernel binary".to_owned()
                    );
                }
            }
            BootMethod::GrubRescueIso => {
                let Some(ref vm_image) = self.manifest.vm_image else {
                    return Err("VM image is required for QEMU booting".to_owned());
                };
                if !matches!(vm_image.typ(), AsterVmImageType::GrubIso(_)) {
                    return Err("VM image in the bundle is not a Grub ISO image".to_owned());
                }
            }
            BootMethod::GrubQcow2 => {
                let Some(ref vm_image) = self.manifest.vm_image else {
                    return Err("VM image is required for QEMU booting".to_owned());
                };
                if !matches!(vm_image.typ(), AsterVmImageType::Qcow2(_)) {
                    return Err("VM image in the bundle is not a Qcow2 image".to_owned());
                }
            }
        }

        // Compare the initramfs.
        let initramfs_err =
            "The initramfs in the bundle is different from the one in the run configuration"
                .to_owned();
        match (&self.manifest.initramfs, &config_action.boot.initramfs) {
            (Some(initramfs), Some(initramfs_path)) => {
                let config_initramfs = Initramfs::new(initramfs_path);
                if initramfs.size() != config_initramfs.size()
                    || initramfs.modified_time() < config_initramfs.modified_time()
                {
                    return Err(initramfs_err);
                }
            }
            (None, None) => {}
            _ => {
                return Err(initramfs_err);
            }
        };

        Ok(())
    }

    pub fn last_modified_time(&self) -> SystemTime {
        self.manifest.last_modified
    }

    /// Boots the bundle and returns on guest success.
    ///
    /// Exits OSDK with 1 on a reported guest failure and 2 on an unknown result.
    /// Use [`Self::run_qemu_and_wait`] to inspect QEMU's raw [`ExitStatus`].
    pub fn run(&self, config: &Config, action: ActionChoice) {
        qemu::check_qemu_exit_status(self.run_qemu_and_wait(config, action));
    }

    /// Boots this bundle and returns QEMU's raw [`ExitStatus`].
    ///
    /// Unlike [`Self::run`], nonzero QEMU statuses are returned to the caller.
    /// When a guest log is configured,
    /// this also runs [`crate::util::trace_panic_from_log`] after QEMU and its daemons stop
    /// (which exits OSDK if `addr2line` is missing).
    /// Exits OSDK if the bundle is incompatible or [`crate::qemu::run`] fails.
    pub(crate) fn run_qemu_and_wait(&self, config: &Config, action: ActionChoice) -> ExitStatus {
        match self.can_run_with_config(config, action) {
            Ok(()) => {}
            Err(msg) => {
                error_msg!("{}", msg);
                std::process::exit(Errno::RunBundle as _);
            }
        }
        let action = match action {
            ActionChoice::Run => &config.run,
            ActionChoice::Test => &config.test,
        };

        let boot = match action.boot.method {
            BootMethod::VmmDirect => BootSource::kernel(
                self.path
                    .join(self.manifest.aster_bin.as_ref().unwrap().path()),
                &action.boot,
                EmptyCmdline::EmitSeparator,
            ),
            BootMethod::GrubRescueIso => {
                let vm_image = self.manifest.vm_image.as_ref().unwrap();
                assert!(matches!(vm_image.typ(), AsterVmImageType::GrubIso(_)));
                let bootdev_opts = action
                    .qemu
                    .bootdev_append_options
                    .as_deref()
                    .unwrap_or(",index=2,media=cdrom");
                BootSource::Drive(format!(
                    "file={},format=raw{}",
                    self.path.join(vm_image.path()).to_string_lossy(),
                    bootdev_opts,
                ))
            }
            BootMethod::GrubQcow2 => {
                let vm_image = self.manifest.vm_image.as_ref().unwrap();
                assert!(matches!(vm_image.typ(), AsterVmImageType::Qcow2(_)));
                // FIXME: this doesn't work for regular QEMU, but may work for TDX.
                let bootdev_opts = action
                    .qemu
                    .bootdev_append_options
                    .as_deref()
                    .unwrap_or(",if=virtio");
                BootSource::Drive(format!(
                    "file={},format=qcow2{}",
                    self.path.join(vm_image.path()).to_string_lossy(),
                    bootdev_opts,
                ))
            }
        };

        let monitor = action.qemu.with_monitor.then(|| qemu::MonitorConfig {
            log: action.qemu.log_file.as_ref().map(|log| qemu::MonitorLog {
                arch: config.target_arch,
                path: config.work_dir.join(log),
            }),
        });
        let status = qemu::run(&action.qemu, &config.work_dir, boot, monitor);

        // Reap QEMU and its daemons first; `trace_panic_from_log` exits OSDK if `addr2line` is missing.
        if let Some(log) = &action.qemu.log_file
            && let Some(aster_bin) = &self.manifest.aster_bin
        {
            crate::util::trace_panic_from_log(
                &config.work_dir.join(log),
                self.path.join(aster_bin.path()),
            );
        }
        status
    }

    /// Move the vm_image into the bundle.
    pub fn consume_vm_image(&mut self, vm_image: AsterVmImage) {
        if self.manifest.vm_image.is_some() {
            panic!("vm_image already exists");
        }
        self.manifest.vm_image = Some(vm_image.copy_to(&self.path));
        self.write_manifest_to_fs();
    }

    /// Move the aster_bin into the bundle.
    pub fn consume_aster_bin(&mut self, aster_bin: AsterBin) {
        if self.manifest.aster_bin.is_some() {
            panic!("aster_bin already exists");
        }
        self.manifest.aster_bin = Some(aster_bin.copy_to(&self.path));
        self.write_manifest_to_fs();
    }

    fn write_manifest_to_fs(&mut self) {
        self.manifest.last_modified = SystemTime::now();
        let manifest_file_content = toml::to_string(&self.manifest).unwrap();
        let manifest_file_path = self.path.join("bundle.toml");
        std::fs::write(manifest_file_path, manifest_file_content).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::{bin::AsterElfMeta, *};
    use crate::{
        arch::Arch,
        cli::BuildArgs,
        config::{Operation, scheme::Scheme},
    };

    #[test]
    fn bundle_reuse_depends_on_target_not_qemu_options() {
        let tmp = tempfile::tempdir().unwrap();
        let args = BuildArgs::parse_from(["build", "--target-arch", "x86_64"]);
        let mut config = Config::new(
            &Scheme::default(),
            &args.common_args,
            Operation::Build(args.action()),
        );
        let mut bundle = Bundle::new(tmp.path().join("bundle"), &config, args.action());
        let elf = tmp.path().join("kernel");
        std::fs::write(&elf, b"guest").unwrap();
        bundle.consume_aster_bin(AsterBin::new(
            elf,
            config.target_arch,
            AsterBinType::Elf(AsterElfMeta {
                has_linux_header: false,
                has_pvh_header: false,
                has_multiboot_header: true,
                has_multiboot2_header: true,
            }),
            "0.1.0".into(),
            false,
        ));

        config.run.qemu.path = "another-qemu".into();
        config.run.qemu.args = "-m 2G".into();
        bundle.can_run_with_config(&config, args.action()).unwrap();
        config.target_arch = Arch::RiscV64;
        assert!(bundle.can_run_with_config(&config, args.action()).is_err());
    }
}
