// SPDX-License-Identifier: MPL-2.0

use std::fs::{self, File};

use super::*;

#[test]
fn deserialize_toml_manifest() {
    let content = include_str!("OSDK.toml.full");
    let toml_manifest: manifest::TomlManifest = toml::from_str(content).unwrap();
    let type_ = toml_manifest.project_type.unwrap();
    assert!(type_ == manifest::ProjectType::Kernel);
}

#[test]
fn conditional_manifest() {
    let tmp_file = "/tmp/osdk_test_file";
    File::create(tmp_file).unwrap();

    let toml_manifest: manifest::TomlManifest = {
        let content = include_str!("OSDK.toml.full");
        toml::from_str(content).unwrap()
    };

    // Default scheme
    let scheme = toml_manifest.get_scheme(None::<String>);
    assert!(
        scheme
            .qemu
            .as_ref()
            .unwrap()
            .args
            .as_ref()
            .unwrap()
            .contains(&String::from("-machine q35",))
    );
    assert_eq!(
        scheme.qemu.as_ref().unwrap().log_file.as_deref(),
        Some(Path::new("qemu-serial.log"))
    );

    // Managed daemon scheme
    let daemon = &scheme.qemu.as_ref().unwrap().with_daemons.as_ref().unwrap()[0];
    assert_eq!(daemon.path, Path::new("test-service"));
    assert_eq!(daemon.args, ["--test"]);

    // Iommu
    let mut scheme = toml_manifest.get_scheme(Some("iommu".to_owned())).clone();
    scheme.inherit(&toml_manifest.default_scheme);
    assert!(
        scheme
            .qemu
            .as_ref()
            .unwrap()
            .args
            .as_ref()
            .unwrap()
            .contains(&String::from("-device ioh3420,id=pcie.0,chassis=1",))
    );
    assert_eq!(
        scheme.qemu.as_ref().unwrap().log_file.as_deref(),
        Some(Path::new("qemu-serial.log"))
    );
    let daemon = &scheme.qemu.as_ref().unwrap().with_daemons.as_ref().unwrap()[0];
    assert_eq!(daemon.path, Path::new("test-service"));
    assert_eq!(daemon.args, ["--test"]);

    // Tdx
    let scheme = toml_manifest.get_scheme(Some("tdx".to_owned()));
    assert_eq!(
        scheme.qemu.as_ref().unwrap().path.as_ref().unwrap(),
        &PathBuf::from(tmp_file)
    );

    fs::remove_file(tmp_file).unwrap();
}

#[test]
fn parse_quoted_daemon_arguments() {
    let command = "/path/to/service --name 'hello world' --mode test";
    let parts = shlex::split(command).unwrap();

    assert_eq!(
        parts,
        [
            "/path/to/service",
            "--name",
            "hello world",
            "--mode",
            "test",
        ]
    );
}

#[test]
fn run_and_test_inherit_qemu_settings_by_field() {
    let defaults = r#"
qemu.path = "qemu"
qemu.with_monitor = true
qemu.with_daemons = [{ path = "daemon" }]
qemu.args = "-m 1G"
run.qemu.args = "-m 2G"
test.qemu.args = "-m 3G"
scheme.vm.qemu.args = "-m 4G"
scheme.vm.run.qemu.args = "-m 5G"
scheme.vm.run.qemu.with_daemons = []
scheme.vm.test.qemu.with_monitor = false
"#;
    let mut manifest: manifest::TomlManifest = toml::from_str(defaults).unwrap();
    manifest.default_scheme.work_dir = Some("project".into());
    manifest.apply_inheritance();
    for (name, run_args, test_args) in [(None, "-m 2G", "-m 3G"), (Some("vm"), "-m 5G", "-m 4G")] {
        let scheme = manifest.get_scheme(name);
        assert_eq!(scheme.work_dir.as_deref(), Some(Path::new("project")));
        assert_eq!(scheme.qemu.as_ref().unwrap().with_monitor, Some(true));
        let run = scheme.run.as_ref().unwrap().qemu.as_ref().unwrap();
        let test = scheme.test.as_ref().unwrap().qemu.as_ref().unwrap();
        assert_eq!(run.args.as_deref(), Some(run_args));
        assert_eq!(test.args.as_deref(), Some(test_args));
        assert_eq!(run.path.as_deref(), Some(Path::new("qemu")));
        assert_eq!(test.path, run.path);
        assert_eq!(run.with_monitor, Some(true));
        assert_eq!(test.with_monitor, Some(name.is_none()));
        assert_eq!(
            run.with_daemons.as_ref().unwrap().is_empty(),
            name.is_some()
        );
        assert_eq!(
            test.with_daemons.as_ref().unwrap()[0].path,
            Path::new("daemon")
        );
    }
}

#[test]
fn only_the_selected_action_expands_qemu_args() {
    use clap::Parser;
    use scheme::ActionChoice;

    let tmp = tempfile::tempdir().unwrap();
    let mut manifest: manifest::TomlManifest = toml::from_str(
        r#"
[boot]
kcmd_args = ["base"]
[grub]
grub_mkrescue = "missing-and-unneeded-for-direct-boot"
[run.qemu]
args = "$(echo run >> actions; echo -m 1G -net nic)"
[test.qemu]
args = "$(echo test >> actions; echo -m 2G -net nic)"
"#,
    )
    .unwrap();
    manifest.default_scheme.work_dir = Some(tmp.path().to_owned());
    manifest.apply_inheritance();

    let args = crate::cli::RunArgs::parse_from([
        "run",
        "--target-arch",
        "x86_64",
        "--qemu-args=-net none",
    ]);
    let run = Config::new(
        &manifest.default_scheme,
        &args.common_args,
        Operation::Launch(ActionChoice::Run),
    );
    assert_eq!(run.run.qemu.argv(), ["-m", "1G", "-net", "none"]);
    assert_eq!(run.run.boot.kcmdline, ["base", "--"]);
    let test = Config::new(
        &manifest.default_scheme,
        &args.common_args,
        Operation::Launch(ActionChoice::Test),
    );
    assert_eq!(test.test.qemu.argv(), ["-m", "2G", "-net", "none"]);
    assert_eq!(
        fs::read_to_string(tmp.path().join("actions")).unwrap(),
        "run\ntest\n"
    );
}
