// SPDX-License-Identifier: MPL-2.0

//! Tests for the ordering rules.
//!
//! In real use, the rules are evaluated at compile time.
//! The tests evaluate the same rules at run time so that violations can be observed.

use super::{
    BootstrapStep, Condition, History,
    history::{After, CpuRole, Record},
    step::{StepSpec, Violation, check_end},
};
use crate::{prelude::ktest, smp::APS_BOOTED};

const FOO: Condition = Condition::global("FOO");
const BAR: Condition = Condition::global("BAR");
const INHERITED: Condition = Condition::global("INHERITED");
const LOCAL: Condition = Condition::per_cpu("LOCAL");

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

macro_rules! define_step {
    ($name:ident, [$($required:expr),*], [$($conflicting:expr),*], [$($will_add:expr),*], [$($will_remove:expr),*]) => {
        struct $name;

        // SAFETY: The step is never run.
        unsafe impl BootstrapStep for $name {
            type Output = ();

            const NAME: &'static str = stringify!($name);
            const REQUIRED_CONDS: &'static [Condition] = &[$($required),*];
            const CONFLICTING_CONDS: &'static [Condition] = &[$($conflicting),*];
            const WILL_ADD_CONDS: &'static [Condition] = &[$($will_add),*];
            const WILL_REMOVE_CONDS: &'static [Condition] = &[$($will_remove),*];

            unsafe fn run_once(self) {
                unreachable!()
            }
        }
    };
}

define_step!(AddFoo, [], [], [FOO], []);
define_step!(AddFooAgain, [], [], [FOO], []);
define_step!(UseFoo, [FOO], [], [BAR], []);
define_step!(AvoidFoo, [], [FOO], [BAR], []);
define_step!(RemoveFoo, [], [], [], [FOO]);
define_step!(AvoidFooLocally, [], [FOO], [LOCAL], []);
define_step!(AvoidInherited, [], [INHERITED], [LOCAL], []);
define_step!(DoNothing, [], [], [], []);
define_step!(AddLocal, [], [], [LOCAL], []);
define_step!(RemoveLocal, [], [], [], [LOCAL]);
define_step!(BootAps, [], [], [APS_BOOTED], []);
define_step!(BootApsAndRemoveFoo, [], [], [APS_BOOTED], [FOO]);
define_step!(RemoveInherited, [], [], [], [INHERITED]);

fn check<H: History, S: BootstrapStep>() -> Result<(), Violation> {
    StepSpec::of::<S>().check(H::RECORD)
}

#[ktest]
fn required_condition_must_hold() {
    assert!(matches!(
        check::<Bsp, UseFoo>(),
        Err(Violation::Unmet(condition)) if condition.is(&FOO)
    ));
    assert!(check::<After<Bsp, AddFoo>, UseFoo>().is_ok());
}

#[ktest]
fn condition_holds_until_removed() {
    type Kept = After<After<Bsp, AddFoo>, AddLocal>;
    assert!(check::<Kept, UseFoo>().is_ok());

    type Removed = After<Kept, RemoveFoo>;
    assert!(matches!(
        check::<Removed, UseFoo>(),
        Err(Violation::Unmet(condition)) if condition.is(&FOO)
    ));
}

#[ktest]
fn conflicting_condition_must_not_hold() {
    assert!(check::<Bsp, AvoidFoo>().is_ok());
    assert!(matches!(
        check::<After<Bsp, AddFoo>, AvoidFoo>(),
        Err(Violation::Conflicting(condition)) if condition.is(&FOO)
    ));
    assert!(check::<After<After<Bsp, AddFoo>, RemoveFoo>, AvoidFoo>().is_ok());
}

#[ktest]
fn step_cannot_run_twice() {
    type Added = After<Bsp, AddFoo>;
    assert!(matches!(
        check::<Added, AddFoo>(),
        Err(Violation::AddedAgain(condition)) if condition.is(&FOO)
    ));

    type Removed = After<Added, RemoveFoo>;
    assert!(matches!(
        check::<Removed, AddFoo>(),
        Err(Violation::AddedAgain(condition)) if condition.is(&FOO)
    ));
    assert!(matches!(
        check::<Removed, RemoveFoo>(),
        Err(Violation::RemovedButNotHolding(condition)) if condition.is(&FOO)
    ));
}

#[ktest]
fn condition_cannot_be_added_by_two_steps() {
    assert!(matches!(
        check::<After<Bsp, AddFoo>, AddFooAgain>(),
        Err(Violation::AddedAgain(condition)) if condition.is(&FOO)
    ));
}

#[ktest]
fn step_must_have_effect() {
    assert!(matches!(
        check::<Bsp, DoNothing>(),
        Err(Violation::NoEffect)
    ));
}

#[ktest]
fn inherited_conditions_hold_on_ap() {
    define_step!(UseInherited, [INHERITED, APS_BOOTED], [], [LOCAL], []);
    assert!(check::<Ap, UseInherited>().is_ok());
    assert!(matches!(
        check::<Bsp, UseInherited>(),
        Err(Violation::Unmet(condition)) if condition.is(&INHERITED)
    ));
}

#[ktest]
fn ap_cannot_change_global_conditions() {
    assert!(matches!(
        check::<Ap, AddFoo>(),
        Err(Violation::GlobalChangeOnAp(condition)) if condition.is(&FOO)
    ));
    assert!(matches!(
        check::<Ap, RemoveInherited>(),
        Err(Violation::GlobalRemovedAfterSmp(condition)) if condition.is(&INHERITED)
    ));
    // This does not depend on whether the history mentions `APS_BOOTED`.
    let record = Record::ApStart {
        inherited: &[INHERITED],
        initial: &[],
    };
    assert!(matches!(
        StepSpec::of::<RemoveInherited>().check(&record),
        Err(Violation::GlobalRemovedAfterSmp(condition)) if condition.is(&INHERITED)
    ));

    assert!(check::<Ap, AddLocal>().is_ok());
    assert!(check::<After<Ap, AddLocal>, RemoveLocal>().is_ok());
}

#[ktest]
fn ap_cannot_conflict_with_global_conditions() {
    assert!(matches!(
        check::<Ap, AvoidFooLocally>(),
        Err(Violation::GlobalConflictOnAp(condition)) if condition.is(&FOO)
    ));
    assert!(matches!(
        check::<Ap, AvoidInherited>(),
        Err(Violation::Conflicting(condition)) if condition.is(&INHERITED)
    ));
}

#[ktest]
fn bsp_cannot_remove_global_conditions_after_smp() {
    type BeforeSmp = After<After<Bsp, AddFoo>, AddLocal>;
    assert!(check::<BeforeSmp, RemoveFoo>().is_ok());
    assert!(matches!(
        check::<BeforeSmp, BootApsAndRemoveFoo>(),
        Err(Violation::GlobalRemovedAfterSmp(condition)) if condition.is(&FOO)
    ));

    type AfterSmp = After<BeforeSmp, BootAps>;
    assert!(matches!(
        check::<AfterSmp, RemoveFoo>(),
        Err(Violation::GlobalRemovedAfterSmp(condition)) if condition.is(&FOO)
    ));
    assert!(check::<AfterSmp, RemoveLocal>().is_ok());
}

#[ktest]
fn unneeded_step_is_detected_at_the_end() {
    // An added condition must be required or removed.
    type Unused = After<After<Bsp, AddFoo>, AddLocal>;
    assert!(matches!(
        check_end(Unused::RECORD),
        Err(Violation::Unneeded("AddFoo"))
    ));
    assert!(check_end(<After<After<Bsp, AddFoo>, UseFoo>>::RECORD).is_ok());
    assert!(check_end(<After<After<Bsp, AddFoo>, RemoveFoo>>::RECORD).is_ok());

    // A removed condition must be conflicting, but not only for an earlier step.
    type Removed = After<After<After<Bsp, AvoidFooLocally>, AddFoo>, RemoveFoo>;
    define_step!(UseLocal, [LOCAL], [], [BAR], []);
    assert!(matches!(
        check_end(<After<Removed, UseLocal>>::RECORD),
        Err(Violation::Unneeded("RemoveFoo"))
    ));
    define_step!(UseLocalAndAvoidFoo, [LOCAL], [FOO], [BAR], []);
    assert!(check_end(<After<Removed, UseLocalAndAvoidFoo>>::RECORD).is_ok());
}

#[ktest]
fn only_last_step_can_be_unneeded() {
    type Done = After<After<Bsp, AddFoo>, UseFoo>;
    assert!(check_end(Done::RECORD).is_ok());
    assert!(matches!(
        check_end(<After<Done, AddLocal>>::RECORD),
        Err(Violation::Unneeded("UseFoo"))
    ));
}

#[ktest]
fn conditions_with_same_name_are_different() {
    const FOO_ELSEWHERE: Condition = Condition::global("FOO");

    assert!(FOO.is(&FOO));
    assert!(!FOO.is(&FOO_ELSEWHERE));
}

#[ktest]
fn concat_keeps_order() {
    let conditions: [Condition; 3] = Condition::concat(&[FOO, BAR], &[LOCAL]);
    assert!(conditions[0].is(&FOO) && conditions[1].is(&BAR) && conditions[2].is(&LOCAL));

    let conditions: [Condition; 1] = Condition::concat(&[], &[LOCAL]);
    assert!(conditions[0].is(&LOCAL));
}
