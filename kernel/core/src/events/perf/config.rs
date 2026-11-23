// SPDX-License-Identifier: MPL-2.0

//! Describes the event and execution modes requested by a thread.

/// A hardware performance event to count.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Event {
    /// Processor clock cycles.
    CpuCycles,
    /// Retired architectural instructions.
    Instructions,
}

/// The execution privilege levels included in a hardware event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CountingScope {
    /// User-mode execution only.
    User,
    /// Kernel-mode execution only.
    Kernel,
    /// Both user-mode and kernel-mode execution.
    UserAndKernel,
}

/// A hardware event and its requested privilege-level filter.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct EventConfig {
    event: Event,
    scope: CountingScope,
}

impl EventConfig {
    /// Creates a configuration for an event and execution scope.
    pub(crate) const fn new(event: Event, scope: CountingScope) -> Self {
        Self { event, scope }
    }

    /// Returns the hardware event to measure.
    pub(crate) const fn event(&self) -> Event {
        self.event
    }

    /// Returns the execution modes to include in the count.
    pub(super) const fn scope(&self) -> CountingScope {
        self.scope
    }

    /// Returns whether execution in kernel mode is counted.
    pub(crate) const fn is_kernel_counted(&self) -> bool {
        matches!(
            self.scope,
            CountingScope::Kernel | CountingScope::UserAndKernel
        )
    }
}
