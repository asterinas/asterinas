// SPDX-License-Identifier: MPL-2.0

//! Direct boot tests with and without an OSDK project.

use std::{
    ffi::OsStr,
    fs,
    os::unix::{
        ffi::OsStrExt,
        fs::{self as unix_fs, PermissionsExt},
    },
    path::Path,
};

use assert_cmd::Command;

use crate::util::{self, exit_code};

const KERNEL: &str = "guest kernel";

/// Exit status returned by GNU `timeout(1)` when the command times out.
const TIMEOUT_EXIT_CODE: i32 = 124;

fn kernel_dir() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join(KERNEL), "kernel").unwrap();
    tmp
}

fn script(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn prebuilt(dir: &Path) -> Command {
    prebuilt_with_timeout(dir, "15s")
}

fn prebuilt_with_timeout(dir: &Path, limit: &str) -> Command {
    // Use `--foreground` (see `timeout(1)`) so only OSDK receives the signal.
    // A second `SIGTERM` could interrupt cleanup before OSDK reaps QEMU.
    let mut cmd = Command::new(which::which("timeout").unwrap());
    cmd.current_dir(dir)
        .args([
            "--foreground",
            "--kill-after=5s",
            limit,
            env!("CARGO_BIN_EXE_cargo-osdk"),
        ])
        .args(["osdk", "run-prebuilt", "--kernel", KERNEL]);
    cmd
}

fn record_args(dir: &Path) {
    script(&dir.join("fake"), r#"printf '%s\n' "$@""#);
}

fn with_kernel(dir: &Path, args: &str) -> String {
    format!("{args}-kernel\n{}\n", dir.join(KERNEL).display())
}

fn with_empty_cmdline(dir: &Path, args: &str) -> String {
    format!("{}-append\n--\n", with_kernel(dir, args))
}

#[test]
fn standalone_kernel() {
    let tmp = kernel_dir();
    let dir = tmp.path();
    for tool in ["cargo", "rustc", "addr2line"] {
        script(&dir.join(tool), ": > unexpected; exit 1");
    }
    let qemu = dir.join("qemu-system-x86_64");
    script(&qemu, r#"printf '%s\n' "$@"; exit 33"#);

    for args in [
        ["--target-arch", "x86_64"],
        ["--qemu-exe", "qemu-system-x86_64"],
    ] {
        prebuilt(dir)
            .env("PATH", dir)
            .env("OSDK_TARGET_ARCH", "unsupported")
            .args(args)
            .assert()
            .success()
            .stdout(with_kernel(dir, ""));
    }
    prebuilt(dir)
        .env("PATH", dir)
        .env("OSDK_TARGET_ARCH", "x86_64")
        .arg("--qemu-args=-name -kernel")
        .assert()
        .success()
        .stdout(with_kernel(dir, "-name\n-kernel\n"));
    for arch in [OsStr::new("unsupported"), OsStr::from_bytes(b"x86_64\xff")] {
        let output = prebuilt(dir)
            .env("OSDK_TARGET_ARCH", arch)
            .assert()
            .code(exit_code::PARSE_METADATA);
        assert!(
            String::from_utf8_lossy(&output.get_output().stderr)
                .contains("unsupported target architecture")
        );
    }
    fs::write(dir.join("OSDK.toml"), "qemu.path = 'qemu-system-x86_64'").unwrap();
    prebuilt(dir)
        .env("PATH", dir)
        .env("OSDK_TARGET_ARCH", "")
        .assert()
        .success()
        .stdout(with_empty_cmdline(dir, ""));
    assert!(!dir.join("unexpected").exists());
}

#[test]
fn resolve_tools_in_caller_dir_and_run_in_manifest_dir() {
    let tmp = kernel_dir();
    let dir = tmp.path();
    fs::create_dir(dir.join("vm")).unwrap();
    fs::write(dir.join("vm/OSDK.toml"), r#"qemu.args = '-name "$(pwd)"'"#).unwrap();
    script(
        &dir.join("qemu-system-x86_64"),
        r#"pwd; printf '%s\n' "$@""#,
    );
    let mut cmd = prebuilt(dir);
    cmd.env("PATH", ".")
        .args(["--target-arch", "x86_64", "--manifest-path", "vm/OSDK.toml"]);
    cmd.assert().code(exit_code::EXECUTABLE_NOT_FOUND);

    unix_fs::symlink(which::which("bash").unwrap(), dir.join("bash")).unwrap();
    let vm = dir.join("vm");
    cmd.assert().success().stdout(with_empty_cmdline(
        dir,
        &format!("{0}\n-name\n{0}\n", vm.display()),
    ));
}

#[test]
fn expand_only_the_selected_run_arguments() {
    let tmp = kernel_dir();
    let dir = tmp.path();
    record_args(dir);
    fs::write(
        dir.join("OSDK.toml"),
        r#"[qemu]
args = "$(touch unexpected)"
[run.qemu]
args = '-m 1G -smp 2 -name "${GUEST:-$(touch fallback; exit 7)}"'
[test.qemu]
args = "$(touch unexpected)"
"#,
    )
    .unwrap();
    fake_qemu(dir)
        .env("GUEST", "my kernel")
        .assert()
        .success()
        .stdout(with_empty_cmdline(
            dir,
            "-m\n1G\n-smp\n2\n-name\nmy kernel\n",
        ));
    assert!(!dir.join("fallback").exists());
    assert!(!dir.join("unexpected").exists());

    fake_qemu(dir)
        .env_remove("GUEST")
        .assert()
        .code(exit_code::PARSE_METADATA);
    assert!(dir.join("fallback").exists());

    // The last substitution succeeds, so Bash reports success despite `false`.
    fs::write(
        dir.join("OSDK.toml"),
        "qemu.args = '$(false) $(echo -m 2G)'",
    )
    .unwrap();
    fake_qemu(dir)
        .assert()
        .success()
        .stdout(with_empty_cmdline(dir, "-m\n2G\n"));
}

#[test]
fn expansion_preserves_quoted_values_and_commands() {
    let tmp = kernel_dir();
    let dir = tmp.path();
    record_args(dir);
    for (template, expected) in [
        (r#"-name "guest \"$NAME\"""#, r#"guest "with spaces""#),
        (r#"$(printf '%s' "-name \"my guest\"")"#, "my guest"),
        (r"-name 'guest\\path'", r"guest\path"),
        (r"-name '$NAME\\path'", r"with spaces\path"),
    ] {
        fs::write(
            dir.join("OSDK.toml"),
            format!("qemu.args = '''{template}'''"),
        )
        .unwrap();
        fake_qemu(dir)
            .env("NAME", "with spaces")
            .assert()
            .success()
            .stdout(with_empty_cmdline(dir, &format!("-name\n{expected}\n")));
    }
}

#[test]
fn tdx_template_keeps_json_and_line_continuations() {
    let tmp = kernel_dir();
    let dir = tmp.path();
    record_args(dir);
    let template = include_str!("../util/scheme.tdx.template");
    for (manifest, memory) in [
        (template.to_owned(), "8G"),
        (template.replace("-m 8G", "-m $MEM"), "5G"),
    ] {
        fs::write(dir.join("OSDK.toml"), manifest).unwrap();
        let output = fake_qemu(dir)
            .args(["--scheme", "tdx"])
            .env("MEM", "5G")
            .assert()
            .success();
        let stdout = String::from_utf8_lossy(&output.get_output().stdout);
        let words: Vec<_> = stdout.lines().collect();
        assert!(!words.contains(&""));
        assert!(words.windows(2).any(|pair| pair == ["-m", memory]));
        let index = words.iter().position(|word| *word == "-object").unwrap();
        let object: serde_json::Value = serde_json::from_str(words[index + 1]).unwrap();
        assert_eq!(object["qom-type"], "tdx-guest");
        assert_eq!(object["id"], "tdx0");
    }
}

#[test]
fn direct_boot_matches_run() {
    let tmp = tempfile::tempdir().unwrap();
    util::cargo_osdk(["new", "--kernel", "guest"])
        .current_dir(tmp.path())
        .assert()
        .success();
    let dir = tmp.path().join("guest");
    util::edit_config_files(&dir);
    fs::write(
        dir.join("OSDK.toml"),
        r#"
[boot]
method = "vmm-direct"
initramfs = "image"
[scheme.vm.run.qemu]
path = "record"
args = "-readconfig defaults.cfg -net nic -vga std -m 1G"
with_daemons = [{ path = "daemon" }]
"#,
    )
    .unwrap();
    fs::write(dir.join("image"), "initramfs").unwrap();
    script(&dir.join("daemon"), "pwd >> daemons");
    script(
        &dir.join("record"),
        r#"{ pwd; printf '%s\n' "$@"; } > argv; exit 33"#,
    );
    let launch_fn = |command: &str| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_cargo-osdk"));
        cmd.current_dir(&dir)
            .env_remove("CARGO_TARGET_DIR")
            .args(["osdk", command, "--scheme", "vm"])
            .args(["--qemu-args=-net none", "--qemu-args=-vga none"])
            .arg("--qemu-args=-m 2G");
        cmd
    };

    launch_fn("run").assert().success();
    let argv = dir.join("argv");
    let project = fs::read_to_string(&argv).unwrap();
    let kernel = dir.join("target/osdk/guest/guest-osdk-bin.elf");
    assert_eq!(
        project,
        format!(
            "{0}\n-readconfig\ndefaults.cfg\n-net\nnone\n-vga\nnone\n-m\n2G\n\
             -kernel\n{1}\n-initrd\n{0}/image\n-append\n--\n",
            dir.display(),
            kernel.display()
        )
    );
    fs::remove_file(&argv).unwrap();
    launch_fn("run-prebuilt")
        .arg("--kernel")
        .arg(kernel)
        .assert()
        .success();
    assert_eq!(fs::read_to_string(argv).unwrap(), project);
    assert_eq!(
        fs::read_to_string(dir.join("daemons")).unwrap(),
        format!("{0}\n{0}\n", dir.display())
    );
}

#[test]
fn inherit_run_boot_settings_independently() {
    let tmp = kernel_dir();
    let dir = tmp.path();
    record_args(dir);
    let config = dir.join("config");
    fs::create_dir(&config).unwrap();
    fs::write(config.join("image"), "cpio").unwrap();
    fs::write(
        config.join("OSDK.toml"),
        r#"
[boot]
method = "grub-rescue-iso"
kcmd_args = ["console=tty0"]
initramfs = "image"
[run.boot]
init_args = ["sh", "-l"]
[test.boot]
initramfs = "unused"
[scheme.vm.boot]
kcmd_args = ["quiet"]
init_args = []
[scheme.vm.run.boot]
init_args = ["script"]
[scheme.vm.run.qemu]
args = "-bios firmware"
"#,
    )
    .unwrap();
    let launch_fn = |args: &[&str]| {
        fake_qemu(dir)
            .args(["--manifest-path", "config/OSDK.toml", "--scheme", "vm"])
            .args(args)
            .assert()
            .success()
    };
    let kernel = with_kernel(dir, "-bios\nfirmware\n");
    let initrd = format!("-initrd\n{}\n", config.join("image").display());
    let inherited = "-append\nconsole=tty0 quiet -- sh -l script\n";
    launch_fn(&[]).stdout(format!("{kernel}{initrd}{inherited}"));
    launch_fn(&["--no-initramfs"]).stdout(format!("{kernel}{inherited}"));
    launch_fn(&["--kcmd-args=console=ttyS0", "--init-args=a b"]).stdout(format!(
        "{kernel}{initrd}-append\nconsole=ttyS0 quiet -- sh -l script a b\n"
    ));
    launch_fn(&["--no-default-boot-args"]).stdout(format!("{kernel}{initrd}"));
    launch_fn(&["--no-default-boot-args", "--init-args=a b"])
        .stdout(format!("{kernel}{initrd}-append\n-- a b\n"));
}

#[test]
fn skip_manifest_args_and_override_initramfs() {
    let tmp = kernel_dir();
    let dir = tmp.path();
    let config = dir.join("config");
    fs::create_dir(&config).unwrap();
    fs::write(dir.join("initial ramdisk"), "initrd").unwrap();
    script(&config.join("fake qemu"), r#"pwd; printf '%s\n' "$@""#);
    fs::write(
        config.join("OSDK.toml"),
        r#"
[boot]
method = "grub-rescue-iso"
initramfs = "missing"
[run.boot]
init_args = ["sh", "-l"]
[grub]
grub_mkrescue = "missing"
[qemu]
path = "fake qemu"
args = "$(touch unexpected)"
with_daemons = [{ path = "missing" }]
[run.qemu]
args = "-m 4G"
log_file = "missing"
[test.qemu]
args = "$(touch unexpected)"
[scheme.vm.qemu]
args = "-m 8G"
[scheme.vm.run.qemu]
args = "$(cat args)"
with_daemons = []
"#,
    )
    .unwrap();
    fs::write(config.join("args"), "-m 1G -serial stdio -serial file:log").unwrap();
    let append = "console=ttyS0 rdinit=/benchmark/common/bench_runner.sh quiet -- fio linux";
    prebuilt(dir)
        .args(["--manifest-path", "config/OSDK.toml", "--scheme", "vm"])
        .args(["--initramfs", "initial ramdisk", "--no-default-boot-args"])
        .args([
            "--kcmd-args=console=ttyS0",
            "--kcmd-args=rdinit=/benchmark/common/bench_runner.sh",
            "--kcmd-args=quiet",
            "--init-args=fio linux",
        ])
        .arg("--qemu-args=-m 2G")
        .assert()
        .success()
        .stdout(format!(
            "{}\n-serial\nstdio\n-serial\nfile:log\n-m\n2G\n-kernel\n{}\n-initrd\n{}\n-append\n{append}\n",
            config.display(),
            dir.join(KERNEL).display(),
            dir.join("initial ramdisk").display(),
        ));
    assert!(!config.join("unexpected").exists());
}

#[test]
fn disk_root_without_an_initramfs() {
    let tmp = kernel_dir();
    let dir = tmp.path();
    record_args(dir);
    fs::write(
        dir.join("OSDK.toml"),
        r#"
[boot]
method = "grub-rescue-iso"
initramfs = "unused"
[run.boot]
kcmd_args = ["SHELL=/bin/sh"]
init_args = ["sh", "-l"]
[qemu]
args = "-cpu max -serial stdio"
[run.qemu]
args = "-cpu host -serial file:kernel.log -serial stdio -drive file=root.ext4,snapshot=on"
"#,
    )
    .unwrap();
    let append =
        "root=/dev/vdd rootfstype=ext4 rw rootwait init=/init console=ttyS0,115200 panic=-1 --";
    let hardware = "-cpu\nhost\n-serial\nfile:kernel.log\n-serial\nstdio\n-drive\nfile=root.ext4,snapshot=on\n";
    fake_qemu(dir)
        .args(["--no-default-boot-args", "--no-initramfs"])
        .args([
            "--kcmd-args=root=/dev/vdd",
            "--kcmd-args=rootfstype=ext4",
            "--kcmd-args=rw",
            "--kcmd-args=rootwait",
            "--kcmd-args=init=/init",
            "--kcmd-args=console=ttyS0,115200",
            "--kcmd-args=panic=-1",
        ])
        .assert()
        .success()
        .stdout(format!("{}-append\n{append}\n", with_kernel(dir, hardware)));
    fake_qemu(dir)
        .args(["--no-default-boot-args", "--no-initramfs"])
        .assert()
        .success()
        .stdout(with_kernel(dir, hardware));
    fake_qemu(dir)
        .arg("--no-default-boot-args")
        .assert()
        .code(exit_code::GET_METADATA);
    fake_qemu(dir)
        .args(["--initramfs", KERNEL, "--no-initramfs"])
        .assert()
        .code(exit_code::CLI_USAGE);
}

fn fake_qemu(dir: &Path) -> Command {
    let mut cmd = prebuilt(dir);
    cmd.args(["--qemu-exe", "fake"]);
    cmd
}

#[test]
fn merge_individual_qemu_options() {
    let tmp = kernel_dir();
    let dir = tmp.path();
    record_args(dir);
    fake_qemu(dir)
        .args(["--qemu-args=-m 2G -smp 2", "--qemu-args=-m 3G"])
        .assert()
        .success()
        .stdout(with_kernel(dir, "-smp\n2\n-m\n3G\n"));

    fs::write(
        dir.join("OSDK.toml"),
        "qemu.args = '-nic user -name -kernel -m 1G -smp 1 -serial file:old'",
    )
    .unwrap();
    fake_qemu(dir)
        .arg("--qemu-args=-nic none -m 2G -smp 3 -machine 'q35,firmware=a b'")
        .arg("--qemu-args=-serial file:kernel.log -serial stdio")
        .assert()
        .success()
        .stdout(with_empty_cmdline(
            dir,
            "-name\n-kernel\n-nic\nnone\n-m\n2G\n-smp\n3\n-machine\nq35,firmware=a b\n\
             -serial\nfile:kernel.log\n-serial\nstdio\n",
        ));
}

#[test]
fn preserve_grouped_options_and_values() {
    let tmp = kernel_dir();
    let dir = tmp.path();
    record_args(dir);
    for (group, expected) in [
        (
            "-serial stdio -serial file:log",
            "-serial\nstdio\n-serial\nfile:log\n",
        ),
        (
            "-name -device -nographic -m 1G",
            "-name\n-device\n-nographic\n-m\n1G\n",
        ),
        (
            "-no-user-config -name -kernel",
            "-no-user-config\n-name\n-kernel\n",
        ),
        ("-bios -kernel", "-bios\n-kernel\n"),
        ("-no-hpet", "-no-hpet\n"),
        ("-future-switch", "-future-switch\n"),
        ("'guest disk.img' -m 2G", "guest disk.img\n-m\n2G\n"),
        (
            "disk.img -readconfig vm.cfg",
            "disk.img\n-readconfig\nvm.cfg\n",
        ),
        (
            "-drive if=none,id=disk -device virtio-blk-pci,drive=disk",
            "-drive\nif=none,id=disk\n-device\nvirtio-blk-pci,drive=disk\n",
        ),
    ] {
        fake_qemu(dir)
            .arg(format!("--qemu-args={group}"))
            .assert()
            .success()
            .stdout(with_kernel(dir, expected));
    }
    fake_qemu(dir)
        .args([
            "--qemu-args=--m 1G --device a --device b -cdrom -m",
            "--qemu-args=-m 2G",
        ])
        .assert()
        .success()
        .stdout(with_kernel(
            dir,
            "--device\na\n--device\nb\n-cdrom\n-m\n-m\n2G\n",
        ));
}

#[test]
fn append_quoted_memory_backends_and_numa_nodes() {
    let tmp = kernel_dir();
    let dir = tmp.path();
    record_args(dir);
    let backend = "-object memory-backend-memfd,id=mem0,size=1G -numa node,memdev=mem0";
    fs::write(dir.join("OSDK.toml"), format!("qemu.args = '{backend}'")).unwrap();
    let object = r#"{ "qom-type": "memory-backend-memfd", "id": "mem1", "size": "1G" }"#;
    fake_qemu(dir)
        .arg(format!(
            "--qemu-args=-object '{object}' -numa node,memdev=mem1"
        ))
        .assert()
        .success()
        .stdout(with_empty_cmdline(
            dir,
            &format!(
                "-object\nmemory-backend-memfd,id=mem0,size=1G\n-numa\nnode,memdev=mem0\n\
                 -object\n{object}\n-numa\nnode,memdev=mem1\n"
            ),
        ));
}

#[test]
fn reject_incomplete_or_conflicting_qemu_options() {
    let tmp = kernel_dir();
    let dir = tmp.path();
    script(&dir.join("fake"), "touch started");
    let manifest = dir.join("OSDK.toml");
    for option in [
        "-cdrom",
        "-m",
        "-bios",
        "-readconfig",
        "--drive",
        "-device",
        "-chardev",
        "-netdev",
        "-numa",
        "disk.img -kernel other",
        "disk.img -daemonize",
        "-bios -name -kernel other",
        "-d -name -daemonize",
        "-no-hpet -daemonize",
        "-no-acpi --initrd other",
    ] {
        fake_qemu(dir)
            .arg(format!("--qemu-args={option}"))
            .assert()
            .code(exit_code::PARSE_METADATA);
        fs::write(&manifest, format!("qemu.args = '{option}'")).unwrap();
        fake_qemu(dir).assert().code(exit_code::PARSE_METADATA);
        fs::remove_file(&manifest).unwrap();
    }
    assert!(!dir.join("started").exists());
}

#[test]
fn invalid_inputs_do_not_start_qemu() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    script(&dir.join("fake"), "touch started");
    let missing = fake_qemu(dir).assert().code(exit_code::GET_METADATA);
    assert!(String::from_utf8_lossy(&missing.get_output().stderr).contains("cannot resolve"));
    fs::write(dir.join(KERNEL), "kernel").unwrap();
    let directory = fake_qemu(dir)
        .args(["--initramfs", "."])
        .assert()
        .code(exit_code::GET_METADATA);
    assert!(String::from_utf8_lossy(&directory.get_output().stderr).contains("not a regular file"));
    for (option, code) in [
        ("--initramfs", exit_code::GET_METADATA),
        ("--manifest-path", exit_code::GET_METADATA),
        ("--scheme", exit_code::PARSE_METADATA),
    ] {
        fake_qemu(dir).args([option, "missing"]).assert().code(code);
    }
    prebuilt(dir)
        .args(["--qemu-exe", "missing"])
        .assert()
        .code(exit_code::EXECUTABLE_NOT_FOUND);
    for arg in [
        "-name",
        "-kernel other",
        "-m 1G --initrd hidden",
        "-append=conflict",
        "-daemonize",
    ] {
        fake_qemu(dir)
            .arg(format!("--qemu-args={arg}"))
            .assert()
            .code(exit_code::PARSE_METADATA);
    }
    assert!(!dir.join("started").exists());
}

#[test]
fn invalid_manifest_does_not_start_qemu() {
    let tmp = kernel_dir();
    let dir = tmp.path();
    script(&dir.join("fake"), "touch started");
    fs::write(dir.join("invalid-args"), b"-name guest-\xff").unwrap();
    for args in [
        "$(cat invalid-args)",
        "-append hidden",
        "-m 512M -smp $((8 / 0))",
        "-m 2G \\",
        "-m $MEM \\",
        "$(exit 1)",
        "$(set -e; false; echo -m 2G)",
        "$(echo -m 1G) $(exit 7)",
    ] {
        fs::write(dir.join("OSDK.toml"), format!("qemu.args = '{args}'")).unwrap();
        fake_qemu(dir)
            .env("MEM", "2G")
            .assert()
            .code(exit_code::PARSE_METADATA);
    }
    // All entry points use the same manifest schema, even for an unused field.
    fs::write(dir.join("OSDK.toml"), "test.qemu.with_monitor = 'invalid'").unwrap();
    fake_qemu(dir).assert().code(exit_code::PARSE_METADATA);
    fs::remove_file(dir.join("OSDK.toml")).unwrap();
    fake_qemu(dir)
        .args(["--manifest-path", "/dev/null"])
        .assert()
        .code(exit_code::GET_METADATA);
    unix_fs::symlink("missing", dir.join("OSDK.toml")).unwrap();
    fake_qemu(dir).assert().code(exit_code::GET_METADATA);
    assert!(!dir.join("started").exists());
}

#[test]
fn qemu_status_and_cleanup() {
    let tmp = kernel_dir();
    let dir = tmp.path();
    let qemu = dir.join("fake");
    // QEMU's own exit code 1 is ambiguous. A guest failure is encoded as 65.
    for (body, expected) in [
        ("exit 0", exit_code::SUCCESS),
        ("exit 1", exit_code::UNKNOWN_QEMU_STATUS),
        ("exit 7", exit_code::UNKNOWN_QEMU_STATUS),
        ("exit 32", exit_code::UNKNOWN_QEMU_STATUS),
        ("exit 64", exit_code::UNKNOWN_QEMU_STATUS),
        ("kill -TERM $$", exit_code::UNKNOWN_QEMU_STATUS),
    ] {
        script(&qemu, body);
        fake_qemu(dir).assert().code(expected);
    }

    let vm = dir.join("vm");
    fs::create_dir(&vm).unwrap();
    fs::write(
        vm.join("OSDK.toml"),
        r#"qemu.with_daemons = [{ path = "unused" }]"#,
    )
    .unwrap();
    // Like `run`, resolve the CLI daemon from the manifest, not the caller.
    script(&dir.join("daemon"), "exit 1");
    let daemon = vm.join("daemon");
    let with_daemon_fn = || {
        let mut cmd = fake_qemu(dir);
        cmd.args([
            "--manifest-path",
            "vm/OSDK.toml",
            "--qemu-with-daemon=daemon",
        ]);
        cmd
    };
    script(&daemon, r#"trap 'touch stopped; exit' TERM; sleep 10"#);
    script(&qemu, "exit 65");
    with_daemon_fn().assert().code(exit_code::GUEST_FAILURE);
    assert!(vm.join("stopped").exists());
    fs::remove_file(vm.join("stopped")).unwrap();

    script(&qemu, "kill -TERM $PPID; exec sleep 10");
    with_daemon_fn().assert().code(exit_code::INTERRUPTED);
    assert!(vm.join("stopped").exists());

    script(&daemon, "while [ ! -f pid ]; do sleep 0.05; done; exit 1");
    script(&qemu, "echo $$ > pid; exec sleep 10");
    with_daemon_fn().assert().code(exit_code::EXECUTE_COMMAND);
    assert_qemu_stopped(&vm);
}

#[test]
fn monitor_quits_on_shutdown_without_inspecting_guest_logs() {
    let tmp = kernel_dir();
    let dir = tmp.path();
    let sockets = dir.join("monitor,tmp");
    fs::create_dir(&sockets).unwrap();
    fs::write(
        dir.join("OSDK.toml"),
        "qemu.with_monitor = true\nqemu.log_file = 'guest.log'",
    )
    .unwrap();
    // Either log check would change the sequence of monitor commands.
    fs::write(
        dir.join("guest.log"),
        "#### Coverage: 0x100 16\nSBI system_reset cannot shut down the underlying machine\n",
    )
    .unwrap();
    script(
        &dir.join("fake"),
        r#"exec python3 - "$@" <<'PY'
import os, socket, sys

arg = sys.argv[sys.argv.index("-monitor") + 1]
assert arg.startswith("unix:") and arg.endswith(",server,nowait")
assert "monitor,,tmp" in arg
path = arg[len("unix:"):-len(",server,nowait")].replace(",,", ",")
assert os.stat(os.path.dirname(path)).st_mode & 0o777 == 0o700
assert not os.path.lexists(path)
with socket.socket(socket.AF_UNIX) as server:
    server.settimeout(5)
    server.bind(path)
    server.listen()
    peer, _ = server.accept()
    peer.settimeout(5)
    with peer, peer.makefile("rb") as commands:
        for status in (b"running", b"paused (shutdown)"):
            assert commands.readline() == b"info status\n"
            peer.sendall(b"VM status: " + status + b"\r\n")
        assert commands.readline() == b"quit\n"
PY"#,
    );
    fake_qemu(dir)
        .env("TMPDIR", &sockets)
        .arg("--target-arch=riscv64")
        .assert()
        .success();
    assert_eq!(fs::read_dir(&sockets).unwrap().count(), 0);
}

#[test]
fn monitor_directory_is_removed_on_launch_failure() {
    let tmp = kernel_dir();
    let dir = tmp.path();
    let sockets = dir.join("sockets");
    fs::create_dir(&sockets).unwrap();
    fs::write(dir.join("OSDK.toml"), "qemu.with_monitor = true").unwrap();
    // Fail during spawn, then after spawn but before the monitor accepts connections.
    for script in ["#!/missing-interpreter\n", "#!/bin/sh\nexit 1\n"] {
        let exe = dir.join("fake");
        fs::write(&exe, script).unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        fake_qemu(dir)
            .env("TMPDIR", &sockets)
            .assert()
            .code(exit_code::EXECUTE_COMMAND);
        assert_eq!(fs::read_dir(&sockets).unwrap().count(), 0);
    }
}

fn assert_qemu_stopped(dir: &Path) {
    let pid: u32 = fs::read_to_string(dir.join("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(!Path::new("/proc").join(pid.to_string()).exists());
}

#[test]
fn timeout_stops_qemu() {
    let tmp = kernel_dir();
    let dir = tmp.path();
    // If the child kept the output pipes open, the test could wait for
    // `sleep` to finish and miss a leak in `assert_qemu_stopped`.
    script(
        &dir.join("fake"),
        "trap '' TERM; echo $$ > pid; exec sleep 10 >/dev/null 2>&1",
    );
    prebuilt_with_timeout(dir, "1s")
        .args(["--qemu-exe", "fake"])
        .assert()
        .code(TIMEOUT_EXIT_CODE);
    assert_qemu_stopped(dir);
}

#[test]
fn boot_read_only_kernel_without_toolchain() {
    if util::is_tdx_enabled() {
        eprintln!("Skipping direct kernel boot under Intel TDX");
        return;
    }

    let build = tempfile::tempdir().unwrap();
    util::cargo_osdk(["new", "--kernel", "hello"])
        .current_dir(build.path())
        .assert()
        .success();
    let project = build.path().join("hello");
    util::edit_config_files(&project);
    util::cargo_osdk([
        "build",
        "--boot-method",
        "vmm-direct",
        "--target-arch",
        "x86_64",
    ])
    .current_dir(&project)
    .env_remove("CARGO_TARGET_DIR")
    .assert()
    .success();

    // Make any rebuild fail, then launch the copied ELF outside the project.
    fs::write(project.join("src/lib.rs"), r#"compile_error!("rebuilt");"#).unwrap();
    let run = tempfile::tempdir().unwrap();
    let dir = run.path();
    let kernel = dir.join(KERNEL);
    let elf = project.join("target/osdk/hello/hello-osdk-bin.elf");
    fs::copy(&elf, &kernel).unwrap();
    fs::set_permissions(&kernel, fs::Permissions::from_mode(0o444)).unwrap();
    // The explicit kernel must win over a machine default from a QEMU config.
    fs::write(dir.join("vm.cfg"), "[machine]\nkernel = \"missing\"\n").unwrap();
    fs::write(
        dir.join("OSDK.toml"),
        r#"[run.qemu]
args = "-readconfig vm.cfg -machine q35,kernel-irqchip=split -cpu Icelake-Server,+x2apic -m 512M -nographic -no-reboot -device isa-debug-exit,iobase=0xf4,iosize=0x04"
"#,
    )
    .unwrap();
    let qemu = "qemu-system-x86_64";
    unix_fs::symlink(which::which(qemu).unwrap(), dir.join(qemu)).unwrap();

    let output = prebuilt_with_timeout(dir, "120s")
        .env("PATH", dir)
        .arg("--target-arch=x86_64")
        .assert()
        .success();
    util::assert_stdout_contains_msg(output.get_output(), "Hello world from guest kernel!");
    assert!(fs::read(&elf).unwrap() == fs::read(&kernel).unwrap());
    assert!(!dir.join("target").exists());
}
