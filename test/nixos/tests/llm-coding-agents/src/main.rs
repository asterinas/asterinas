// SPDX-License-Identifier: MPL-2.0

//! The test suite for LLM coding agents on Asterinas NixOS.
//!
//! See `test/nixos/README.md#documentation-maintenance` for sync requirements
//! between this test suite and the corresponding "Verified Usage" book section.

use nixos_test_framework::*;

nixos_test_main!();

// ============================================================================
// LLM Coding Agents - Codex
// ============================================================================

#[nixos_test]
fn codex_full_suite(nixos_shell: &mut Session) -> Result<(), Error> {
    // One case per line: `<binary-id> | <test-name>`. Lines starting with `#`
    // are disabled. The list matches what `cargo nextest list` outputs.
    const CODEX_CASES: &str = include_str!("../codex/testcases/all.txt");

    let mut failures = Vec::new();
    let mut ran = 0;

    for (lineno, line) in CODEX_CASES.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        let Some((binary_id, test_name)) = line.split_once('|') else {
            failures.push((
                format!("line {}: malformed case `{line}`", lineno + 1),
                Error::Protocol {
                    reason: "expected `<binary-id> | <test-name>`".to_string(),
                    got: line.to_string(),
                },
            ));
            continue;
        };

        // Listed cases are meant to run even when marked #[ignore].
        let command = format!(
            "cargo nextest run --run-ignored=all \
             --config-file /opt/codex-tests/nextest.toml \
             --binaries-metadata /opt/codex-tests/archive/target/nextest/binaries-metadata.json \
             --cargo-metadata /opt/codex-tests/archive/target/nextest/cargo-metadata.json \
             --target-dir-remap /opt/codex-tests/archive/target \
             --workspace-remap /opt/codex-tests/src/codex-rs \
             -E 'binary_id(={binary_id}) & test(={test_name})' \
             --no-fail-fast",
            binary_id = binary_id.trim(),
            test_name = test_name.trim(),
        );
        ran += 1;

        if let Err(error) = nixos_shell.run_cmd_and_expect(&command, "1 passed") {
            failures.push((line.to_string(), error));
        }
    }

    if ran == 0 {
        return Err(Error::Protocol {
            reason: "no enabled codex cases in testcases/all.txt".to_string(),
            got: CODEX_CASES.to_string(),
        });
    }

    if !failures.is_empty() {
        return Err(Error::Aggregated {
            summary: format!("codex_full_suite: {ran} case(s) run"),
            collections: failures,
        });
    }

    Ok(())
}
