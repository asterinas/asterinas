// SPDX-License-Identifier: MPL-2.0

//! Bootstrap sequences that the compiler must accept or reject.
//!
//! The ordering rules themselves are covered by the unit tests in `ostd::bootstrap`,
//! which evaluate them at run time.
//! This crate ensures that a violation of the rules really fails the compilation,
//! with an error that names the step and points at the sequence.
//!
//! The sequence is selected by `cfg(case = "...")`.
//! A plain build of this crate compiles only the correct sequences.
//! `tests/compile_fail.rs` compiles this file again for each incorrect sequence.

#![no_std]
#![expect(dead_code)]

#[path = "../../../src/bootstrap/mod.rs"]
mod bootstrap;

mod smp {
    use crate::bootstrap::Condition;

    pub(crate) const APS_BOOTED: Condition = Condition::global("smp::APS_BOOTED");
}

use bootstrap::{BootstrapCtx, BootstrapStep, Condition, CpuRole, History, Record};
use smp::APS_BOOTED;

const EARLY_FOO: Condition = Condition::global("EARLY_FOO");
const FOO: Condition = Condition::global("FOO");
const INHERITED: Condition = Condition::global("INHERITED");
const DONE: Condition = Condition::global("DONE");
const LOCAL_FOO: Condition = Condition::per_cpu("LOCAL_FOO");
const LOCAL_DONE: Condition = Condition::per_cpu("LOCAL_DONE");

enum Bsp {}

impl History for Bsp {
    const RECORD: &'static Record = &Record::BspStart { initial: &[] };
}

impl CpuRole for Bsp {}

enum Ap {}

impl History for Ap {
    const RECORD: &'static Record = &Record::ApStart {
        inherited: &[INHERITED],
        initial: &[APS_BOOTED],
    };
}

impl CpuRole for Ap {}

fn start_on_bsp() -> BootstrapCtx<Bsp> {
    // SAFETY: The sequences in this crate are only compiled. They never run.
    unsafe { BootstrapCtx::new_once() }
}

fn start_on_ap() -> BootstrapCtx<Ap> {
    // SAFETY: The sequences in this crate are only compiled. They never run.
    unsafe { BootstrapCtx::new_once() }
}

macro_rules! define_step {
    ($name:ident, [$($required:expr),*], [$($conflicting:expr),*], [$($will_add:expr),*], [$($will_remove:expr),*]) => {
        struct $name;

        // SAFETY: The step does nothing. The conditions do not say anything about real state.
        unsafe impl BootstrapStep for $name {
            type Output = ();

            const NAME: &'static str = stringify!($name);
            const REQUIRED_CONDS: &'static [Condition] = &[$($required),*];
            const CONFLICTING_CONDS: &'static [Condition] = &[$($conflicting),*];
            const WILL_ADD_CONDS: &'static [Condition] = &[$($will_add),*];
            const WILL_REMOVE_CONDS: &'static [Condition] = &[$($will_remove),*];

            unsafe fn run_once(self) {}
        }
    };
}

// The correct sequence on the BSP.
define_step!(InitEarlyFoo, [], [], [EARLY_FOO], []);
define_step!(InitFoo, [EARLY_FOO], [LOCAL_FOO], [FOO], [EARLY_FOO]);
define_step!(InitLocalFoo, [FOO], [], [LOCAL_FOO], []);
define_step!(BootAps, [FOO], [], [APS_BOOTED], []);
define_step!(Finalize, [LOCAL_FOO, APS_BOOTED], [], [DONE], []);

// The correct sequence on APs.
define_step!(FinalizeOnAp, [INHERITED, APS_BOOTED], [], [LOCAL_DONE], []);

// Steps that appear only in incorrect sequences.
define_step!(DoNothing, [], [], [], []);
define_step!(AddUnneeded, [], [], [LOCAL_DONE], []);
define_step!(RemoveFoo, [], [], [], [FOO]);
define_step!(AvoidFooOnAp, [], [FOO], [LOCAL_FOO], []);

#[cfg(not(case))]
pub fn correct_order() {
    let ctx = start_on_bsp()
        .run_once(InitEarlyFoo)
        .run_once(InitFoo)
        .run_once(InitLocalFoo)
        .run_once(BootAps)
        .run_once(Finalize);
    ctx.finish();

    start_on_ap().run_once(FinalizeOnAp).finish();
}

#[cfg(case = "required_condition_does_not_hold")]
pub fn incorrect_order() {
    let _ = start_on_bsp().run_once(InitFoo);
}

#[cfg(case = "required_condition_is_removed")]
pub fn incorrect_order() {
    define_step!(UseEarlyFoo, [EARLY_FOO], [], [LOCAL_FOO], []);
    let _ = start_on_bsp()
        .run_once(InitEarlyFoo)
        .run_once(InitFoo)
        .run_once(UseEarlyFoo);
}

#[cfg(case = "step_with_output_is_misordered")]
pub fn incorrect_order() {
    let _ = start_on_bsp().run_once_with_output(InitFoo);
}

#[cfg(case = "conflicting_condition_holds")]
pub fn incorrect_order() {
    define_step!(InitLocalFooTooEarly, [], [], [LOCAL_FOO], []);
    let _ = start_on_bsp()
        .run_once(InitEarlyFoo)
        .run_once(InitLocalFooTooEarly)
        .run_once(InitFoo);
}

#[cfg(case = "step_runs_twice")]
pub fn incorrect_order() {
    let _ = start_on_bsp().run_once(InitEarlyFoo).run_once(InitEarlyFoo);
}

#[cfg(case = "step_has_no_effect")]
pub fn incorrect_order() {
    let _ = start_on_bsp().run_once(DoNothing);
}

#[cfg(case = "removed_condition_does_not_hold")]
pub fn incorrect_order() {
    let _ = start_on_bsp().run_once(RemoveFoo);
}

#[cfg(case = "ap_adds_global_condition")]
pub fn incorrect_order() {
    let _ = start_on_ap().run_once(InitEarlyFoo);
}

#[cfg(case = "ap_conflicts_with_global_condition")]
pub fn incorrect_order() {
    let _ = start_on_ap().run_once(AvoidFooOnAp);
}

#[cfg(case = "global_condition_is_removed_after_smp")]
pub fn incorrect_order() {
    let _ = start_on_bsp()
        .run_once(InitEarlyFoo)
        .run_once(InitFoo)
        .run_once(BootAps)
        .run_once(RemoveFoo);
}

#[cfg(case = "last_step_is_missing")]
pub fn incorrect_order() {
    let ctx = start_on_bsp()
        .run_once(InitEarlyFoo)
        .run_once(InitFoo)
        .run_once(InitLocalFoo)
        .run_once(BootAps);
    ctx.finish();
}

#[cfg(case = "last_step_is_not_last")]
pub fn incorrect_order() {
    let ctx = start_on_bsp()
        .run_once(InitEarlyFoo)
        .run_once(InitFoo)
        .run_once(InitLocalFoo)
        .run_once(BootAps)
        .run_once(Finalize)
        .run_once(AddUnneeded);
    ctx.finish();
}

#[cfg(case = "step_is_unneeded")]
pub fn incorrect_order() {
    let ctx = start_on_bsp()
        .run_once(InitEarlyFoo)
        .run_once(InitFoo)
        .run_once(InitLocalFoo)
        .run_once(AddUnneeded)
        .run_once(BootAps)
        .run_once(Finalize);
    ctx.finish();
}
