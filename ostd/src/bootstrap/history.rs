// SPDX-License-Identifier: MPL-2.0

//! Type-level histories of bootstrap steps.

use core::marker::PhantomData;

use super::{BootstrapStep, Condition, step::StepSpec};

/// A type-level list of the steps that have run on the current CPU.
///
/// The list starts with a [`CpuRole`] and grows with [`After`].
/// For example, `After<After<Bsp, A>, B>` means that
/// the step `A` and then the step `B` have run on the BSP.
///
/// Types carry the list from one step to the next, but they cannot be computed on.
/// So each history also has the same list as a constant, [`Self::RECORD`],
/// on which the ordering rules are evaluated.
pub(crate) trait History: 'static {
    /// The history as a value.
    const RECORD: &'static Record;
}

/// The history `H` followed by the step `S`.
pub(crate) struct After<H, S>(PhantomData<(H, S)>);

impl<H: History, S: BootstrapStep> History for After<H, S> {
    const RECORD: &'static Record = &Record::Step {
        past: H::RECORD,
        step: &StepSpec::of::<S>(),
    };
}

/// The role that a CPU plays in the bootstrap phase.
///
/// A role is also the history in which no steps have run.
pub(crate) trait CpuRole: History {}

/// A [`History`] as a value.
pub(crate) enum Record {
    /// The start of the bootstrap phase on the BSP.
    BspStart { initial: &'static [Condition] },
    /// The start of the bootstrap phase on an AP.
    ApStart {
        /// The global conditions that must hold when the BSP boots the AP.
        inherited: &'static [Condition],
        /// The conditions that hold because of how the AP is booted.
        initial: &'static [Condition],
    },
    /// A step that has run.
    Step {
        past: &'static Record,
        step: &'static StepSpec,
    },
}

impl Record {
    pub(super) const fn is_on_bsp(&self) -> bool {
        let mut record = self;
        loop {
            match record {
                Self::BspStart { .. } => return true,
                Self::ApStart { .. } => return false,
                Self::Step { past, .. } => record = past,
            }
        }
    }

    /// Returns whether `condition` has ever held.
    pub(super) const fn has_ever_held(&self, condition: &Condition) -> bool {
        let mut record = self;
        loop {
            match record {
                Self::BspStart { initial } => return condition.is_in(initial),
                Self::ApStart { inherited, initial } => {
                    return condition.is_in(inherited) || condition.is_in(initial);
                }
                Self::Step { past, step } => {
                    if condition.is_in(step.will_add) {
                        return true;
                    }
                    record = past;
                }
            }
        }
    }

    /// Returns whether `condition` holds after all the steps.
    pub(super) const fn holds(&self, condition: &Condition) -> bool {
        // No condition is added again after it is removed, so the order does not matter.
        self.has_ever_held(condition) && !self.has_been_removed(condition)
    }

    const fn has_been_removed(&self, condition: &Condition) -> bool {
        let mut record = self;
        while let Self::Step { past, step } = record {
            if condition.is_in(step.will_remove) {
                return true;
            }
            record = past;
        }
        false
    }
}
