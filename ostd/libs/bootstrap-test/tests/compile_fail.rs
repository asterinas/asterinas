// SPDX-License-Identifier: MPL-2.0

//! Compiles each incorrect bootstrap sequence in `src/lib.rs` and checks the error.

use std::{env, path::Path, process::Command};

/// The source file, relative to the root of this crate.
const SOURCE: &str = "src/lib.rs";

/// Checks that the compiler rejects the sequence `case` with an error that contains `message`.
#[track_caller]
fn assert_rejected(case: &str, message: &str) {
    let stderr = compile(Some(case)).expect_err("the sequence should be rejected");

    assert!(stderr.contains("error[E0080]"), "{stderr}");
    assert!(stderr.contains(message), "{stderr}");

    // The error should point at the line of the sequence that is wrong.
    let (_, note) = stderr
        .rsplit_once("the above error was encountered while instantiating")
        .unwrap_or_else(|| panic!("{stderr}"));
    assert!(note.contains(&format!("--> {SOURCE}:")), "{stderr}");
}

/// Compiles the sequence `case` or, if it is `None`, the correct sequences.
///
/// The compiler must generate code.
/// Otherwise, the ordering is not checked.
fn compile(case: Option<&str>) -> Result<(), String> {
    let object_file =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{}.o", case.unwrap_or("correct")));

    let mut command = Command::new(env::var_os("RUSTC").unwrap_or("rustc".into()));
    command
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["--crate-type=lib", "--edition=2024", "--emit=obj"])
        .args(["--allow=warnings", "--color=never"])
        .arg("-o")
        .arg(object_file)
        .arg(SOURCE);
    if let Some(case) = case {
        command.args(["--cfg", "case", "--cfg", &format!("case=\"{case}\"")]);
    }

    let output = command.output().unwrap();
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8(output.stderr).unwrap())
    }
}

#[test]
fn correct_order_is_accepted() {
    compile(None).unwrap();
}

macro_rules! rejected {
    ($($case:ident: $message:expr;)*) => {
        $(
            #[test]
            fn $case() {
                assert_rejected(stringify!($case), $message);
            }
        )*
    };
}

rejected! {
    required_condition_does_not_hold:
        "the step `InitFoo` requires the condition `EARLY_FOO`, which does not hold";
    required_condition_is_removed:
        "the step `UseEarlyFoo` requires the condition `EARLY_FOO`, which does not hold";
    step_with_output_is_misordered:
        "the step `InitFoo` requires the condition `EARLY_FOO`, which does not hold";
    conflicting_condition_holds:
        "the step `InitFoo` conflicts with the condition `LOCAL_FOO`, which holds";
    step_runs_twice:
        "the step `InitEarlyFoo` adds the condition `EARLY_FOO`, \
         which has already been added";
    step_has_no_effect:
        "the step `DoNothing` must add or remove at least one condition";
    removed_condition_does_not_hold:
        "the step `RemoveFoo` removes the condition `FOO`, which does not hold";
    ap_adds_global_condition:
        "the step `InitEarlyFoo` runs on an AP, \
         so it cannot add the global condition `EARLY_FOO`";
    ap_conflicts_with_global_condition:
        "the step `AvoidFooOnAp` runs on an AP, \
         so it cannot conflict with the global condition `FOO`";
    global_condition_is_removed_after_smp:
        "the step `RemoveFoo` cannot remove the global condition `FOO` \
         because APs may rely on it";
    last_step_is_missing:
        "the step `InitLocalFoo` could be removed unnoticed because no later step needs its effects";
    last_step_is_not_last:
        "the step `Finalize` could be removed unnoticed because no later step needs its effects";
    step_is_unneeded:
        "the step `AddUnneeded` could be removed unnoticed because no later step needs its effects";
}
