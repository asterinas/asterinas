// SPDX-License-Identifier: MPL-2.0

//! Enabled-time accounting during thread scheduling intervals.

/// Accumulates the time an event is enabled while its target is scheduled.
///
/// This includes scheduled time when a CPU filter or an unavailable counter prevents counting.
#[derive(Debug, Default)]
pub(super) struct ActiveTime {
    total: u64,
    since: Option<u64>,
}

impl ActiveTime {
    /// Returns the enabled time accounted for through the last update, in nanoseconds.
    pub(super) fn total(&self) -> u64 {
        self.total
    }
    /// Accounts for the preceding interval and records the new activity state.
    ///
    /// `now` is a monotonic timestamp in nanoseconds.
    /// The previous state determines whether the elapsed time is added.
    /// Returns `None` without changing the state if time goes backward or the total overflows.
    pub(super) fn update(&mut self, now: u64, active: bool) -> Option<()> {
        if let Some(since) = self.since {
            self.total = self.total.checked_add(now.checked_sub(since)?)?;
        }
        self.since = active.then_some(now);
        Some(())
    }
}
