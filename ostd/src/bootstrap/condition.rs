// SPDX-License-Identifier: MPL-2.0

//! Conditions, the vocabulary for specifying steps.

use core::panic::Location;

/// A condition that may or may not hold at a given point of the bootstrap phase.
///
/// A condition is declared as a constant in the module whose state it is about.
/// Its doc comment states the condition precisely
/// because the comment is what both the steps that add the condition
/// and the steps that require it are checked against by reviewers.
///
/// ```ignore
/// /// The global heap allocator is ready,
/// /// so `Box`, `Vec`, `Arc`, and the like can be used.
/// pub(crate) const HEAP_READY: Condition = Condition::global("mm::heap::HEAP_READY");
/// ```
///
/// # Identity
///
/// A condition is identified by its name and the source location of its declaration.
/// So modules can declare conditions independently,
/// without numbering them in a central registry
/// and without the risk of two conditions being confused with each other.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Condition {
    name: &'static str,
    scope: ConditionScope,
    declared_at: &'static Location<'static>,
}

/// The scope of the state that a [`Condition`] is about.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ConditionScope {
    /// The state is shared by all CPUs.
    Global,
    /// Each CPU has its own copy of the state.
    PerCpu,
}

impl Condition {
    /// Declares a condition about the state shared by all CPUs.
    ///
    /// The `name` should be the path of the constant being declared.
    #[track_caller]
    pub(crate) const fn global(name: &'static str) -> Self {
        Self {
            name,
            scope: ConditionScope::Global,
            declared_at: Location::caller(),
        }
    }

    /// Declares a condition about the state of the current CPU.
    ///
    /// The `name` should be the path of the constant being declared.
    #[track_caller]
    pub(crate) const fn per_cpu(name: &'static str) -> Self {
        Self {
            name,
            scope: ConditionScope::PerCpu,
            declared_at: Location::caller(),
        }
    }

    pub(super) const fn name(&self) -> &'static str {
        self.name
    }

    pub(crate) const fn is_global(&self) -> bool {
        matches!(self.scope, ConditionScope::Global)
    }

    /// Returns whether `self` and `other` are the same condition.
    //
    // This is not `PartialEq` because trait methods cannot be called in constants.
    pub(super) const fn is(&self, other: &Self) -> bool {
        self.declared_at.line() == other.declared_at.line()
            && self.declared_at.column() == other.declared_at.column()
            && is_str_eq(self.declared_at.file(), other.declared_at.file())
            && is_str_eq(self.name, other.name)
    }

    /// Returns whether `conditions` contain `self`.
    pub(super) const fn is_in(&self, conditions: &[Self]) -> bool {
        let mut i = 0;
        while i < conditions.len() {
            if self.is(&conditions[i]) {
                return true;
            }
            i += 1;
        }
        false
    }

    /// Concatenates two lists of conditions.
    ///
    /// The caller must specify `N` as the total length,
    /// since it cannot be computed from the arguments in the signature.
    pub(crate) const fn concat<const N: usize>(first: &[Self], second: &[Self]) -> [Self; N] {
        assert!(N > 0 && N == first.len() + second.len());

        let mut conditions = [if first.is_empty() {
            second[0]
        } else {
            first[0]
        }; N];
        let mut i = 0;
        while i < N {
            conditions[i] = if i < first.len() {
                first[i]
            } else {
                second[i - first.len()]
            };
            i += 1;
        }
        conditions
    }
}

const fn is_str_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }

    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}
