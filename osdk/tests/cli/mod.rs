// SPDX-License-Identifier: MPL-2.0

use std::{
    fs,
    path::{Path, PathBuf},
};

use crate::util::*;

#[test]
fn cli_help_message() {
    let output = cargo_osdk(["-h"]).output().unwrap();
    assert_success(&output);
    assert_stdout_contains_msg(&output, "cargo osdk <COMMAND>");
}

#[test]
fn cli_new_help_message() {
    let output = cargo_osdk(["new", "-h"]).output().unwrap();
    assert_success(&output);
    assert_stdout_contains_msg(&output, "cargo osdk new [OPTIONS] <name>");
}

#[test]
fn cli_build_help_message() {
    let output = cargo_osdk(["build", "-h"]).output().unwrap();
    assert_success(&output);
    assert_stdout_contains_msg(&output, "cargo osdk build [OPTIONS]");
}

#[test]
fn cli_run_help_message() {
    let output = cargo_osdk(["run", "-h"]).output().unwrap();
    assert_success(&output);
    assert_stdout_contains_msg(&output, "cargo osdk run [OPTIONS]");
}

#[test]
fn project_commands_require_cargo_before_expanding_qemu_args() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(
        dir.join("OSDK.toml"),
        "qemu.args = '$(touch unexpected; exit 1)'",
    )
    .unwrap();

    for command in ["run", "build", "test"] {
        cargo_osdk([command])
            .current_dir(dir)
            .assert()
            .code(exit_code::GET_METADATA);
        assert!(!dir.join("unexpected").exists());
    }
}

#[test]
fn only_a_missing_local_manifest_uses_the_workspace() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    create_workspace(root.to_str().unwrap(), &["member"]);
    fs::write(
        root.join("OSDK.toml"),
        "qemu.args = '$(touch marker; exit 1)'\n[scheme.tdx]\n",
    )
    .unwrap();
    let member = root.join("member");
    fs::create_dir_all(member.join("src")).unwrap();
    fs::write(member.join("src/lib.rs"), "").unwrap();
    fs::write(
        member.join("Cargo.toml"),
        "[package]\nname = 'member'\nversion = '0.1.0'\nedition = '2024'\n",
    )
    .unwrap();

    let local = member.join("OSDK.toml");
    let marker = root.join("marker");
    fs::create_dir(&local).unwrap();
    cargo_osdk(["run"])
        .current_dir(&member)
        .assert()
        .code(exit_code::GET_METADATA);
    assert!(!marker.exists());

    fs::remove_dir(&local).unwrap();
    std::os::unix::fs::symlink("missing", &local).unwrap();
    cargo_osdk(["run"])
        .current_dir(&member)
        .assert()
        .code(exit_code::GET_METADATA);
    assert!(!marker.exists());

    fs::remove_file(local).unwrap();
    cargo_osdk(["run"])
        .current_dir(&member)
        .assert()
        .code(exit_code::PARSE_METADATA);
    assert!(marker.exists());
}

fn kernel_project(dir: &Path) -> PathBuf {
    cargo_osdk(["new", "--kernel", "guest"])
        .current_dir(dir)
        .assert()
        .success();
    let guest = dir.join("guest");
    edit_config_files(&guest);
    guest
}

#[test]
fn build_does_not_prepare_qemu() {
    let tmp = tempfile::tempdir().unwrap();
    let guest = kernel_project(tmp.path());
    fs::write(
        guest.join("OSDK.toml"),
        r#"
boot.method = "vmm-direct"
run.qemu.args = "$(echo run >> calls; exit 7)"
test.qemu.args = "$(echo test >> calls; exit 7)"
[scheme.tdx]
"#,
    )
    .unwrap();
    cargo_osdk(["build"]).current_dir(&guest).assert().success();
    cargo_osdk(["build", "--for-test", "--qemu-with-daemon=missing"])
        .current_dir(&guest)
        .assert()
        .success();
    let calls = guest.join("calls");
    assert!(!calls.exists());

    for command in ["run", "test"] {
        cargo_osdk([command])
            .current_dir(&guest)
            .assert()
            .code(exit_code::PARSE_METADATA);
    }
    assert_eq!(fs::read_to_string(calls).unwrap(), "run\ntest\n");
}

#[test]
fn project_reports_invalid_default_architecture() {
    let dir = tempfile::tempdir().unwrap();
    let guest = kernel_project(dir.path());
    let output = cargo_osdk(["run"])
        .env("OSDK_TARGET_ARCH", "unsupported")
        .current_dir(guest)
        .assert()
        .code(exit_code::PARSE_METADATA);
    assert!(
        String::from_utf8_lossy(&output.get_output().stderr)
            .contains("unsupported target architecture")
    );
}

#[test]
fn cli_run_rejects_invalid_qemu_args() {
    let dir = tempfile::tempdir().unwrap();
    let guest = kernel_project(dir.path());
    for (args, error) in [
        (&["--qemu-args=-kernel other"][..], "conflicts with"),
        (&["--qemu-args=-m 256M -kernel other"], "conflicts with"),
        (&["--qemu-args=-cdrom"], "missing value"),
        (
            &["--qemu-args=-name", "--qemu-args=-bios -kernel other"],
            "missing value",
        ),
    ] {
        let output = cargo_osdk(["run", "--boot-method", "vmm-direct"])
            .args(args)
            .current_dir(&guest)
            .assert()
            .code(exit_code::PARSE_METADATA);
        assert!(String::from_utf8_lossy(&output.get_output().stderr).contains(error));
    }
}

#[test]
fn cli_run_prebuilt() {
    let output = cargo_osdk(["run-prebuilt", "--help"]).output().unwrap();
    assert_success(&output);
    assert_stdout_contains_msg(&output, "cargo osdk run-prebuilt [OPTIONS] --kernel <PATH>");
    for flag in ["--no-default-boot-args", "--no-initramfs"] {
        assert_stdout_contains_msg(&output, flag);
        for command in ["run", "test", "build"] {
            cargo_osdk([command, flag])
                .assert()
                .code(exit_code::CLI_USAGE);
        }
    }
    cargo_osdk(["run-prebuilt"])
        .assert()
        .code(exit_code::CLI_USAGE);
    for flag in ["--release", "--display-grub-menu", "--coverage"] {
        cargo_osdk(["run-prebuilt", "--kernel", "kernel", flag])
            .assert()
            .code(exit_code::CLI_USAGE);
    }
}

#[test]
fn cli_test_help_message() {
    let output = cargo_osdk(["test", "-h"]).output().unwrap();
    assert_success(&output);
    assert_stdout_contains_msg(&output, "cargo osdk test [OPTIONS] [TESTNAME]");
}

#[test]
fn cli_check_help_message() {
    let output = cargo_osdk(["check", "-h"]).output().unwrap();
    assert_success(&output);
    assert_stdout_contains_msg(&output, "cargo osdk check");
}

#[test]
fn cli_clippy_help_message() {
    let output = cargo_osdk(["clippy", "-h"]).output().unwrap();
    assert_success(&output);
    assert_stdout_contains_msg(&output, "cargo osdk clippy");
}

#[test]
fn cli_new_crate_with_hyphen() {
    let output = cargo_osdk(["new", "--kernel", "my-first-os"])
        .output()
        .unwrap();
    assert_success(&output);
    assert!(fs::metadata("my-first-os").is_ok());
    let _ = fs::remove_dir_all("my-first-os");
}
