// SPDX-License-Identifier: MPL-2.0

//! Tests for the Device Mapper control device.

use nixos_test_framework::*;

nixos_test_main!();

#[nixos_test]
fn dmsetup_version(nixos_shell: &mut Session) -> Result<(), Error> {
    nixos_shell.run_cmd_and_expect_regex(
        "dmsetup version",
        &Regex::new(r"Driver\s+version:\s+4\.48\.0").unwrap(),
    )?;
    Ok(())
}
