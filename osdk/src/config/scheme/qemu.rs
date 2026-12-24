// SPDX-License-Identifier: MPL-2.0

//! QEMU configuration, argument expansion, and command-line override merging.
//!
//! This module defines [`QemuScheme`], [`Qemu`], [`KernelSource`], and [`DaemonScheme`],
//! feeding resolved settings to [`crate::qemu::run`] and host daemon specs
//! to [`crate::daemon::DaemonSupervisor`].
//! For an active launch, start from an inherited [`QemuScheme`],
//! call [`QemuScheme::apply_args`] once, and finish with [`QemuScheme::finalize`].
//!
//! `qemu.args` templates are evaluated with Bash under unquoted here-document rules
//! (see bash(1)), so command substitutions run even inside single quotes;
//! use only trusted manifests and skip [`QemuScheme::apply_args`] for builds or unselected actions.
//! Passing `-kernel`, `-initrd`, or `-append` conflicts with [`crate::qemu::BootSource`]
//! and exits OSDK.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    process,
};

use crate::{
    arch::{self, Arch},
    cli::QemuArgs,
    error::Errno,
    error_msg, util,
};

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct QemuScheme {
    /// The additional arguments for running QEMU, in the form of raw
    /// command line arguments.
    pub args: Option<String>,
    /// The additional qemu argument after the `-drive` option for the
    /// boot device, in the form of raw command line arguments, comma
    /// included. For example, `",if=virtio,media=disk,index=2"`.
    /// The `format` and the `file` options are not allowed to set.
    ///
    /// This option only works with [`super::BootMethod::GrubQcow2`] and
    /// [`super::BootMethod::GrubRescueIso`].
    ///
    /// This option exist because different firmwares may need
    /// different interface types for the boot drive.
    ///
    /// See <https://www.qemu.org/docs/master/system/invocation.html>
    /// for details about `-drive` option.
    pub bootdev_append_options: Option<String>,
    /// The path of qemu
    pub path: Option<PathBuf>,
    /// Whether to run QEMU as daemon and connect to it in monitor mode.
    pub with_monitor: Option<bool>,
    /// The QEMU output log used for panic translation and coverage collection.
    /// Relative paths are resolved from the OSDK working directory.
    pub log_file: Option<PathBuf>,
    /// Host daemons and their arguments to run for the duration of QEMU.
    pub with_daemons: Option<Vec<DaemonScheme>>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Qemu {
    pub args: String,
    /// This finalized config has a unorthodox `Option` because
    /// we cannot provide a default value for it. The default
    /// value is determined by the final running routine
    /// [`crate::bundle::Bundle::run`].
    pub bootdev_append_options: Option<String>,
    pub path: PathBuf,
    /// Whether to run QEMU as daemon and connect to it in monitor mode.
    pub with_monitor: bool,
    /// The QEMU output log used for panic translation and coverage collection.
    pub log_file: Option<PathBuf>,
    /// Host daemons and their arguments to run for the duration of QEMU.
    #[serde(default)]
    pub with_daemons: Vec<DaemonScheme>,
}

impl Default for Qemu {
    fn default() -> Self {
        QemuScheme::default().finalize(arch::get_default_arch)
    }
}

/// Launch context selecting preflight path checks and forbidden QEMU flags.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum KernelSource {
    /// A Cargo project kernel, checking explicit QEMU and daemon paths before the build starts.
    Project,
    /// A prebuilt kernel file, deferring missing-executable checks to launch
    /// and rejecting `-daemonize` so OSDK can wait for QEMU to exit.
    Prebuilt,
}

impl Qemu {
    /// Splits the finalized QEMU argument string into individual words without running Bash.
    ///
    /// Exits OSDK if `self.args` contains invalid shell quoting.
    pub(crate) fn argv(&self) -> Vec<String> {
        split_args(&self.args)
    }
}

impl QemuScheme {
    /// Resolves executable paths, evaluates `qemu.args`, and merges command-line overrides.
    ///
    /// Pass the manifest directory as `work_dir` (or the caller's directory without a manifest).
    /// Relative paths are asymmetric:
    /// `--qemu-exe` resolves from the caller's directory,
    /// whereas manifest `qemu.path`, manifest daemons, and `--qemu-with-daemon`
    /// resolve from `work_dir` so workspace-relative daemon scripts still resolve
    /// when OSDK is invoked from a member crate directory.
    ///
    /// Evaluates `self.args` in `work_dir` (see the [module docs](self) for shell-expansion
    /// and boot-option rules), while each `--qemu-args` group is applied as a unit
    /// so options in the same group do not replace each other.
    /// See [`KernelSource`] for `source`-specific path checks and forbidden flags.
    /// Unresolvable paths, rejected options, or failed argument expansion exit OSDK.
    pub(crate) fn apply_args(&mut self, args: &QemuArgs, work_dir: &Path, source: KernelSource) {
        let resolve_fn = |path: &Path| {
            // Following symlinks would change `argv[0]` for programs that
            // select their behavior by the name used to invoke them.
            std::path::absolute(path)
                .and_then(|path| {
                    if source == KernelSource::Project {
                        path.metadata()?;
                    }
                    Ok(path)
                })
                .unwrap_or_else(|err| {
                    error_msg!("cannot resolve {}: {err}", path.display());
                    process::exit(Errno::GetMetadata as _);
                })
        };
        self.path = match &args.exe {
            Some(path) => Some(resolve_fn(path)),
            None => self
                .path
                .take()
                .map(|path| resolve_fn(&work_dir.join(path))),
        };
        if !args.daemons.is_empty() {
            self.with_daemons = Some(parse_daemons(&args.daemons));
        }
        if let Some(daemons) = &mut self.with_daemons {
            for daemon in daemons {
                daemon.path = resolve_fn(&work_dir.join(&daemon.path));
            }
        }
        let manifest_args = self
            .args
            .as_deref()
            .map(|args| eval_args(work_dir, args))
            .unwrap_or_default();
        self.args = Some(merge_args(&manifest_args, &args.args, source));
    }

    pub fn inherit(&mut self, from: &Self) {
        if self.args.is_none() {
            self.args.clone_from(&from.args);
        }
        if self.path.is_none() {
            self.path.clone_from(&from.path);
        }
        if self.with_monitor.is_none() {
            self.with_monitor.clone_from(&from.with_monitor);
        }
        if self.log_file.is_none() {
            self.log_file.clone_from(&from.log_file);
        }
        if self.with_daemons.is_none() {
            self.with_daemons.clone_from(&from.with_daemons);
        }
    }

    /// Fills in defaults and returns finalized [`Qemu`] settings.
    ///
    /// Calls `default_arch_fn` only when no QEMU executable path was configured.
    /// Does not expand `args` or resolve relative paths on its own;
    /// see the [module docs](self) for the active-launch sequence.
    pub fn finalize(self, default_arch_fn: impl FnOnce() -> Arch) -> Qemu {
        Qemu {
            args: self.args.unwrap_or_default(),
            bootdev_append_options: self.bootdev_append_options,
            path: self
                .path
                .unwrap_or_else(|| default_arch_fn().system_qemu().into()),
            with_monitor: self.with_monitor.unwrap_or(false),
            log_file: self.log_file,
            with_daemons: self.with_daemons.unwrap_or_default(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct DaemonScheme {
    pub(crate) path: PathBuf,
    #[serde(default)]
    pub(crate) args: Vec<String>,
}

// Options known to take one value. The value is consumed even when it starts
// with `-` (as in `-name -kernel`), and omitting it is an error because a
// dangling option would swallow the `-kernel` that OSDK appends. Other
// single-value options still override by key when given a normal value.
const VALUE_OPTIONS: &[&str] = &[
    "-accel",
    "-bios",
    "-cdrom",
    "-cpu",
    "-d",
    "-display",
    "-gdb",
    "-m",
    "-machine",
    "-monitor",
    "-name",
    "-nic",
    "-readconfig",
    "-rtc",
    "-serial",
    "-smp",
    "-vga",
];

// Repeatable device, backend, and topology options that append instead of
// replacing earlier entries.
const MULTI_VALUE_OPTIONS: &[&str] = &[
    "-chardev", "-device", "-drive", "-netdev", "-numa", "-object",
];

fn merge_args(manifest: &str, groups: &[String], source: KernelSource) -> String {
    let parse_fn = |args| {
        parse_options(args, source).unwrap_or_else(|err| {
            error_msg!("{err}");
            process::exit(Errno::ParseMetadata as _);
        })
    };
    let mut options = parse_fn(manifest);
    // Older manifests escaped the JSON delimiters in `-object '{ \"id\": ... }'`.
    // Decode only that extra layer, never quotes in Bash commands or valid JSON.
    for opt in &mut options {
        if opt.name() == "-object"
            && let Some(value) = &mut opt.value
            && let Some(fields) = value.strip_prefix('{')
            && fields.trim_start().starts_with("\\\"")
        {
            *value = value.replace("\\\"", "\"");
        }
    }
    // A later CLI group can replace both serial ports added by an earlier group.
    // If the manifest itself repeats `-serial`, keep its ports and append new ones.
    let repeated: HashSet<String> = {
        let mut seen = HashSet::new();
        options
            .iter()
            .filter_map(QemuArg::override_key)
            .filter(|&key| !seen.insert(key))
            .map(str::to_owned)
            .collect()
    };
    for group in groups {
        let mut extra = parse_fn(group);
        // The parser can pair a switch with the positional disk that follows it.
        // Replacing `-nographic` in `-nographic root.img` would drop the disk too.
        extra.retain(|opt| {
            opt.value.is_some()
                || !opt.key.starts_with('-')
                || !options.iter().any(|old| old.name() == opt.name())
        });
        // Apply each CLI group as a unit so two serial ports in it never replace each other.
        {
            let replaced: HashSet<&str> = extra
                .iter()
                .filter_map(QemuArg::override_key)
                .filter(|&key| !repeated.contains(key))
                .collect();
            options.retain(|opt| opt.override_key().is_none_or(|key| !replaced.contains(key)));
        }
        options.extend(extra);
    }

    // The bundle stores a single string. Quote each word so paths containing
    // spaces stay intact when we split the string again at launch.
    let words = options
        .iter()
        .flat_map(|opt| std::iter::once(opt.key.as_str()).chain(opt.value.as_deref()));
    shlex::try_join(words).unwrap_or_else(|err| {
        error_msg!("invalid QEMU arguments: {err}");
        process::exit(Errno::ParseMetadata as _);
    })
}

struct QemuArg {
    key: String,
    value: Option<String>,
}

impl QemuArg {
    fn name(&self) -> &str {
        // Normalize aliases for comparison only. Forward the original spelling to QEMU.
        let key = if self.key.starts_with("--") {
            &self.key[1..]
        } else {
            &self.key
        };
        match key {
            "-M" => "-machine",
            key => key,
        }
    }

    fn override_key(&self) -> Option<&str> {
        let name = self.name();
        (name.starts_with('-') && !MULTI_VALUE_OPTIONS.contains(&name)).then_some(name)
    }

    fn check(&self, source: KernelSource) -> Result<(), String> {
        let name = self.name().split('=').next().unwrap();
        if matches!(name, "-kernel" | "-initrd" | "-append") {
            return Err(format!(
                "QEMU option `{}` conflicts with the kernel arguments",
                self.key
            ));
        }
        if name == "-daemonize" && source == KernelSource::Prebuilt {
            return Err("QEMU must stay in the foreground".into());
        }
        Ok(())
    }
}

fn split_args(args: &str) -> Vec<String> {
    shlex::split(args).unwrap_or_else(|| {
        error_msg!("failed to parse QEMU arguments: {args:?}");
        process::exit(Errno::ParseMetadata as _);
    })
}

fn parse_options(args: &str, source: KernelSource) -> Result<Vec<QemuArg>, String> {
    let mut words = split_args(args).into_iter().peekable();
    let mut options = Vec::new();
    while let Some(key) = words.next() {
        let mut option = QemuArg { key, value: None };
        let name = option.name();
        if VALUE_OPTIONS.contains(&name) || MULTI_VALUE_OPTIONS.contains(&name) {
            option.value = Some(
                words
                    .next()
                    .ok_or_else(|| format!("missing value for QEMU option `{}`", option.key))?,
            );
        } else if name.starts_with('-') {
            option.value = words.next_if(|word| !word.starts_with('-'));
        }
        option.check(source)?;
        options.push(option);
    }
    Ok(options)
}

fn parse_daemons(commands: &[String]) -> Vec<DaemonScheme> {
    commands
        .iter()
        .map(|command| {
            let mut parts = shlex::split(command).unwrap_or_else(|| {
                error_msg!("failed to parse QEMU daemon command `{command}`");
                process::exit(Errno::ParseMetadata as _);
            });
            if parts.is_empty() {
                error_msg!("QEMU daemon command cannot be empty");
                process::exit(Errno::ParseMetadata as _);
            }
            DaemonScheme {
                path: PathBuf::from(parts.remove(0)),
                args: parts,
            }
        })
        .collect()
}

fn eval_args(work_dir: &Path, template: &str) -> String {
    let needs_expansion =
        template.contains(['$', '`']) || template.contains("\\\n") || template.contains(r"\\");
    if !needs_expansion {
        return template.to_owned();
    }

    // In an unquoted here-document, even single quotes allow command substitution.
    // They reach shlex intact and group words only after expansion.
    // See bash(1), "Here Documents".
    let mut end = String::from("OSDK_QEMU_ARGS");
    while template.contains(&end) {
        end.push('_');
    }
    // The final dot prevents a trailing backslash from consuming the newline.
    // Save the last substitution's status before mapfile or printf can mask it.
    let script = format!(
        r#"{{ rc=$?; mapfile lines; printf '%s' "${{lines[@]}}"; exit "$rc"; }} <<{end}
{template}.
{end}"#
    );
    let output = util::new_command_checked_exists("bash")
        .current_dir(work_dir)
        .args(["-c", &script])
        .stderr(process::Stdio::inherit())
        .output()
        .unwrap_or_else(|err| {
            error_msg!("cannot evaluate QEMU arguments: {err}");
            process::exit(Errno::ExecuteCommand as _);
        });
    if !output.status.success() {
        error_msg!("failed to evaluate QEMU arguments: {}", output.status);
        process::exit(Errno::ParseMetadata as _);
    }
    let expanded = String::from_utf8(output.stdout).unwrap_or_else(|err| {
        error_msg!("invalid UTF-8 in QEMU arguments: {err}");
        process::exit(Errno::ParseMetadata as _);
    });
    expanded.strip_suffix(".\n").unwrap_or(&expanded).to_owned()
}

#[cfg(test)]
mod tests {
    use super::KernelSource;

    #[test]
    fn recognize_aliases_without_rewriting_argv() {
        let options = super::parse_options(
            "--no-reboot ---daemonize -M virt -display none",
            KernelSource::Prebuilt,
        )
        .unwrap();
        assert_eq!(options[0].name(), "-no-reboot");
        assert_eq!(options[0].key, "--no-reboot");
        assert_eq!(options[1].key, "---daemonize");
        assert_eq!(options[2].name(), "-machine");
        assert_eq!(options[2].key, "-M");
    }

    #[test]
    fn value_options_require_values_and_preserve_boundaries() {
        for required in [
            "-bios",
            "-cdrom",
            "-m",
            "-machine",
            "-name",
            "-readconfig",
            "-serial",
        ] {
            assert!(super::VALUE_OPTIONS.contains(&required));
        }
        for &option in super::VALUE_OPTIONS {
            let args = format!("{option} -name -daemonize");
            let result = super::parse_options(&args, KernelSource::Prebuilt);
            assert_eq!(
                result.err().as_deref(),
                Some("QEMU must stay in the foreground")
            );
            let result = super::parse_options(option, KernelSource::Prebuilt);
            assert_eq!(
                result.err(),
                Some(format!("missing value for QEMU option `{option}`"))
            );
        }
    }

    #[test]
    fn preserve_repeatable_options() {
        assert_eq!(
            super::MULTI_VALUE_OPTIONS,
            [
                "-chardev", "-device", "-drive", "-netdev", "-numa", "-object"
            ]
        );
        for &option in super::MULTI_VALUE_OPTIONS {
            let args = super::merge_args(
                &format!("{option} first"),
                &[format!("{option} second")],
                KernelSource::Prebuilt,
            );
            assert_eq!(
                super::split_args(&args),
                [option, "first", option, "second"]
            );
        }
    }

    #[test]
    fn replace_one_nic_but_keep_multiple_nics() {
        for (manifest, extra, expected) in [
            ("-nic user", "-nic none", "-nic none"),
            ("-nic user", "-nic tap -nic user", "-nic tap -nic user"),
            (
                "-nic user -nic tap",
                "-nic user",
                "-nic user -nic tap -nic user",
            ),
        ] {
            let args = super::merge_args(manifest, &[extra.into()], KernelSource::Project);
            assert_eq!(args, expected);
        }
        let ports = "-serial file:log -serial stdio";
        assert_eq!(
            super::merge_args(ports, &["-serial null".into()], KernelSource::Project),
            "-serial file:log -serial stdio -serial null"
        );
        assert_eq!(
            super::merge_args(
                "",
                &[ports.into(), "-serial null".into()],
                KernelSource::Project
            ),
            "-serial null"
        );
    }

    #[test]
    fn replace_single_values_without_regrouping_devices() {
        let manifest = "-machine q35 -net nic -drive file=a -vga std -device x -cdrom old.iso";
        let extra = ["-M virt -net none -vga none -cdrom new.iso -drive file=b".into()];
        for source in [KernelSource::Project, KernelSource::Prebuilt] {
            let args = super::merge_args(manifest, &extra, source);
            assert_eq!(
                super::split_args(&args),
                [
                    "-drive", "file=a", "-device", "x", "-M", "virt", "-net", "none", "-vga",
                    "none", "-cdrom", "new.iso", "-drive", "file=b",
                ]
            );
        }
    }

    #[test]
    fn repeating_a_switch_preserves_a_positional_disk() {
        let args = super::merge_args(
            "-nographic root.img -net nic",
            &["-nographic -net none".into()],
            KernelSource::Project,
        );
        assert_eq!(args, "-nographic root.img -net none");
    }

    #[test]
    fn bundle_preserves_quoted_values_and_option_order() {
        let object = r#"{ "qom-type": "tdx-guest", "id": "tdx0", "sept-ve-disable": true, "quote-generation-socket": { "type": "vsock", "cid": "1", "port": "4050" } }"#;
        let args = super::merge_args(
            &format!("-enable-kvm -object '{object}'"),
            &["-drive if=none,id=disk -m 4G".into()],
            KernelSource::Project,
        );
        assert_eq!(
            super::split_args(&args),
            [
                "-enable-kvm",
                "-object",
                object,
                "-drive",
                "if=none,id=disk",
                "-m",
                "4G",
            ]
        );
    }
}
