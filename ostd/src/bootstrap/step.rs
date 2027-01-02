// SPDX-License-Identifier: MPL-2.0

//! Bootstrap steps and the rules for ordering them.

use super::{Condition, history::Record};
use crate::smp;

/// A step in the bootstrap phase.
///
/// A step is the crate-visible initialization API of a module.
/// The type that implements this trait carries the inputs of the step, if any.
/// It must own them (hence the `'static` bound)
/// because the type becomes a part of the [`History`].
///
/// See the [module-level documentation](super) for how to write a step.
///
/// # Safety
///
/// The associated constants must describe [`Self::run_once`] correctly:
///
/// 1. `REQUIRED_CONDS` and `CONFLICTING_CONDS` must include
///    every condition that `run_once` relies on for safety,
///    except those that are ensured by the inputs that the step carries.
/// 2. When `run_once` returns,
///    all of `WILL_ADD_CONDS` must hold,
///    and they must continue to hold until a step that removes them runs.
/// 3. `WILL_ADD_CONDS` must include every condition
///    that may become true due to `run_once`.
///    Otherwise, steps that conflict with the condition would not be rejected.
/// 4. `WILL_REMOVE_CONDS` must include every condition
///    that may no longer be true due to `run_once`.
///
/// [`History`]: super::History
pub(crate) unsafe trait BootstrapStep: Sized + 'static {
    /// The value produced by the step, typically for a later step to consume.
    type Output;

    /// The path of the type, which is shown in error messages.
    const NAME: &'static str;

    /// The conditions that must hold when the step runs.
    const REQUIRED_CONDS: &'static [Condition];
    /// The conditions that must _not_ hold when the step runs.
    const CONFLICTING_CONDS: &'static [Condition] = &[];
    /// The conditions that the step makes true.
    const WILL_ADD_CONDS: &'static [Condition];
    /// The conditions that the step makes false.
    const WILL_REMOVE_CONDS: &'static [Condition] = &[];

    /// Runs the step.
    ///
    /// # Safety
    ///
    /// This method must only be called by [`BootstrapCtx`],
    /// which guarantees that
    /// 1. all of `REQUIRED_CONDS` and none of `CONFLICTING_CONDS` hold, and
    /// 2. the step runs at most once on each CPU, and
    ///    at most once in total if it adds or removes a global condition.
    ///
    /// [`BootstrapCtx`]: super::BootstrapCtx
    unsafe fn run_once(self) -> Self::Output;
}

/// The conditions declared by a [`BootstrapStep`].
pub(crate) struct StepSpec {
    pub(super) name: &'static str,
    pub(super) required: &'static [Condition],
    pub(super) conflicting: &'static [Condition],
    pub(super) will_add: &'static [Condition],
    pub(super) will_remove: &'static [Condition],
}

impl StepSpec {
    pub(super) const fn of<S: BootstrapStep>() -> Self {
        Self {
            name: S::NAME,
            required: S::REQUIRED_CONDS,
            conflicting: S::CONFLICTING_CONDS,
            will_add: S::WILL_ADD_CONDS,
            will_remove: S::WILL_REMOVE_CONDS,
        }
    }

    /// Fails the compilation if the step cannot run after the steps in `past`.
    pub(super) const fn assert_can_follow(&self, past: &Record) {
        if let Err(violation) = self.check(past) {
            let subject = Message::new().push("the step `").push(self.name).push("`");
            violation.fail(subject.as_str());
        }
    }

    /// Checks whether the step can run after the steps in `past`.
    //
    // The rules about added and removed conditions imply that no step runs twice.
    // A step must add or remove some condition.
    // If it adds one, the second run would add the same condition again.
    // If it removes one, the second run would remove a condition that no longer holds.
    pub(super) const fn check(&self, past: &Record) -> Result<(), Violation> {
        if let Err(violation) = check_conditions(past, self.required, self.conflicting) {
            return Err(violation);
        }

        if self.will_add.is_empty() && self.will_remove.is_empty() {
            return Err(Violation::NoEffect);
        }

        let mut i = 0;
        while i < self.will_add.len() {
            let condition = &self.will_add[i];
            if past.has_ever_held(condition) {
                return Err(Violation::AddedAgain(*condition));
            }
            if condition.is_global() && !past.is_on_bsp() {
                return Err(Violation::GlobalChangeOnAp(*condition));
            }
            i += 1;
        }

        let mut i = 0;
        while i < self.will_remove.len() {
            let condition = &self.will_remove[i];
            if !past.holds(condition) {
                return Err(Violation::RemovedButNotHolding(*condition));
            }
            // Once APs are booted, they may be relying on any global condition.
            if condition.is_global()
                && (!past.is_on_bsp()
                    || past.holds(&smp::APS_BOOTED)
                    || smp::APS_BOOTED.is_in(self.will_add))
            {
                return Err(Violation::GlobalRemovedAfterSmp(*condition));
            }
            i += 1;
        }

        Ok(())
    }

    /// Returns whether an effect of the step is necessary for the step `later` to run.
    //
    // No other step has the same effect
    // because no condition is added twice, not even after it is removed.
    const fn is_needed_by(&self, later: &Self) -> bool {
        has_common(self.will_add, later.required)
            || has_common(self.will_remove, later.conflicting)
            // A step also needs the conditions that it removes to hold.
            || has_common(self.will_add, later.will_remove)
    }

    /// Returns whether an effect of the step is necessary
    /// for any of the last `num_steps` steps in `end`.
    const fn is_needed_by_last_steps(&self, end: &Record, num_steps: usize) -> bool {
        let mut record = end;
        let mut i = 0;
        while i < num_steps
            && let Record::Step { past, step } = record
        {
            if self.is_needed_by(step) {
                return true;
            }
            record = past;
            i += 1;
        }
        false
    }
}

const fn has_common(some: &[Condition], others: &[Condition]) -> bool {
    let mut i = 0;
    while i < some.len() {
        if some[i].is_in(others) {
            return true;
        }
        i += 1;
    }
    false
}

/// Checks that all conditions in `required` and none in `conflicting` hold.
///
/// On an AP, `conflicting` must not contain any global conditions.
const fn check_conditions(
    past: &Record,
    required: &[Condition],
    conflicting: &[Condition],
) -> Result<(), Violation> {
    let mut i = 0;
    while i < required.len() {
        if !past.holds(&required[i]) {
            return Err(Violation::Unmet(required[i]));
        }
        i += 1;
    }

    let mut i = 0;
    while i < conflicting.len() {
        if past.holds(&conflicting[i]) {
            return Err(Violation::Conflicting(conflicting[i]));
        }
        // The BSP may be adding the condition right now,
        // which the history of an AP does not tell.
        if conflicting[i].is_global() && !past.is_on_bsp() {
            return Err(Violation::GlobalConflictOnAp(conflicting[i]));
        }
        i += 1;
    }

    Ok(())
}

/// Checks the history of a CPU at the end of the bootstrap phase.
///
/// The effects of every step must be needed by a later step.
/// Otherwise, the step could be lost unnoticed.
/// The last step is an exception since there are no later steps.
pub(super) const fn check_end(end: &Record) -> Result<(), Violation> {
    let mut record = end;
    let mut num_later_steps = 0;
    while let Record::Step { past, step } = record {
        if num_later_steps > 0 && !step.is_needed_by_last_steps(end, num_later_steps) {
            return Err(Violation::Unneeded(step.name));
        }
        record = past;
        num_later_steps += 1;
    }

    Ok(())
}

/// The reason why the steps are ordered incorrectly.
#[derive(Clone, Copy, Debug)]
pub(super) enum Violation {
    /// A required condition does not hold.
    Unmet(Condition),
    /// A conflicting condition holds.
    Conflicting(Condition),
    /// A global condition is conflicting on an AP, which cannot tell whether it holds.
    GlobalConflictOnAp(Condition),
    /// The step neither adds nor removes a condition.
    NoEffect,
    /// A condition to add has already been added.
    AddedAgain(Condition),
    /// A condition to remove does not hold.
    RemovedButNotHolding(Condition),
    /// A global condition is added on an AP.
    GlobalChangeOnAp(Condition),
    /// A global condition is removed when APs may be relying on it.
    GlobalRemovedAfterSmp(Condition),
    /// The effects of the step with the given name, which is not the last one,
    /// are not needed by any later step.
    Unneeded(&'static str),
}

impl Violation {
    /// Fails the compilation with a message that describes the violation.
    ///
    /// The `subject` is what violates the rules, unless the violation itself names a step.
    pub(super) const fn fail(&self, subject: &str) -> ! {
        let (before, name, after) = match self {
            Self::Unmet(condition) => (
                " requires the condition `",
                condition.name(),
                "`, which does not hold",
            ),
            Self::Conflicting(condition) => (
                " conflicts with the condition `",
                condition.name(),
                "`, which holds",
            ),
            Self::GlobalConflictOnAp(condition) => (
                " runs on an AP, so it cannot conflict with the global condition `",
                condition.name(),
                "`",
            ),
            Self::NoEffect => (" must add or remove at least one condition", "", ""),
            Self::AddedAgain(condition) => (
                " adds the condition `",
                condition.name(),
                "`, which has already been added; is the step run twice?",
            ),
            Self::RemovedButNotHolding(condition) => (
                " removes the condition `",
                condition.name(),
                "`, which does not hold",
            ),
            Self::GlobalChangeOnAp(condition) => (
                " runs on an AP, so it cannot add the global condition `",
                condition.name(),
                "`",
            ),
            Self::GlobalRemovedAfterSmp(condition) => (
                " cannot remove the global condition `",
                condition.name(),
                "` because APs may rely on it",
            ),
            Self::Unneeded(step) => (
                "the step `",
                *step,
                "` could be removed unnoticed because no later step needs its effects",
            ),
        };
        let subject = match self {
            Self::Unneeded(_) => "",
            _ => subject,
        };

        Message::new()
            .push(subject)
            .push(before)
            .push(name)
            .push(after)
            .fail()
    }
}

/// A string builder for panic messages in constant evaluation.
//
// `panic!` in constants accepts nothing more complex than `panic!("{}", some_str)`.
struct Message {
    bytes: [u8; Self::CAPACITY],
    len: usize,
}

impl Message {
    const CAPACITY: usize = 256;

    const fn new() -> Self {
        Self {
            bytes: [0; Self::CAPACITY],
            len: 0,
        }
    }

    /// Appends `text`, which will be truncated if there is not enough space.
    const fn push(mut self, text: &str) -> Self {
        let text = text.as_bytes();
        let mut i = 0;
        while i < text.len() && self.len < Self::CAPACITY {
            self.bytes[self.len] = text[i];
            self.len += 1;
            i += 1;
        }
        self
    }

    const fn as_str(&self) -> &str {
        match core::str::from_utf8(self.bytes.split_at(self.len).0) {
            Ok(message) => message,
            Err(_) => "the bootstrap steps are ordered incorrectly",
        }
    }

    const fn fail(&self) -> ! {
        panic!("{}", self.as_str())
    }
}
