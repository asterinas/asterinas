// SPDX-License-Identifier: MPL-2.0

//! Describes PMU events, filters, capabilities, and errors.

/// A hardware performance event to count.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Event {
    /// Processor clock cycles.
    CpuCycles,
    /// Retired architectural instructions.
    Instructions,
}

/// The execution privilege levels included in a hardware event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CountingScope {
    /// User-mode execution only.
    User,
    /// Kernel-mode execution only.
    Kernel,
    /// Both user-mode and kernel-mode execution.
    UserAndKernel,
}

/// A hardware event and its requested privilege-level filter.
///
/// Pass the configuration to [`super::configure`] to reserve a counter on the current CPU.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EventConfig {
    event: Event,
    scope: CountingScope,
}

impl EventConfig {
    /// Creates a configuration for an event and execution scope.
    pub const fn new(event: Event, scope: CountingScope) -> Self {
        Self { event, scope }
    }

    /// Returns the hardware event to measure.
    pub const fn event(&self) -> Event {
        self.event
    }

    /// Returns whether execution in user mode is counted.
    pub const fn is_user_counted(&self) -> bool {
        matches!(
            self.scope,
            CountingScope::User | CountingScope::UserAndKernel
        )
    }

    /// Returns whether execution in kernel mode is counted.
    pub const fn is_kernel_counted(&self) -> bool {
        matches!(
            self.scope,
            CountingScope::Kernel | CountingScope::UserAndKernel
        )
    }
}

/// The detected hardware PMU interface.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BackendKind {
    /// Intel architectural PMU (fixed and general-purpose counters).
    IntelArchitectural,
    /// AMD core performance counters.
    AmdCore,
}

/// A summary of the PMU capabilities detected on one logical CPU.
///
/// Use [`super::capabilities`] after initialization to query hardware support.
#[derive(Clone, Copy, Debug)]
pub struct PmuCaps {
    pub(crate) backend: BackendKind,
    pub(crate) counters: usize,
    pub(crate) width_bits: u8,
    pub(crate) supports_cycles: bool,
    pub(crate) supports_instructions: bool,
}

impl PmuCaps {
    /// Returns the detected hardware PMU interface.
    pub const fn backend(&self) -> BackendKind {
        self.backend
    }

    /// Returns the number of detected hardware counters on this CPU.
    ///
    /// This includes counters currently in use.
    pub const fn counters(&self) -> usize {
        self.counters
    }

    /// Reports whether the backend has a counter mapping for this event.
    ///
    /// Configuring a supported event can still fail if compatible hardware counters are busy.
    pub const fn supports_event(&self, event: Event) -> bool {
        match event {
            Event::CpuCycles => self.supports_cycles,
            Event::Instructions => self.supports_instructions,
        }
    }

    /// Returns the minimum bit width of the detected hardware counters.
    ///
    /// Returns zero when no counters were detected.
    /// Use [`super::counter_width`] for a particular allocation.
    pub const fn width_bits(&self) -> u8 {
        self.width_bits
    }
}

/// A failure returned by a PMU operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PmuError {
    /// The PMU is uninitialized or unsupported on this CPU.
    Unsupported,
    /// The requested event has no supported hardware mapping.
    UnsupportedEvent,
    /// No managed counter resource is free for the event.
    NoCounter,
    /// A handle was accessed from a CPU other than its owner.
    WrongCpu,
    /// The counter allocation has ended or is in an invalid state.
    InvalidHandle,
    /// The CPU reported inconsistent PMU capabilities.
    HardwareFault,
}

/// A specialized result type for PMU operations.
pub type Result<T> = core::result::Result<T, PmuError>;
