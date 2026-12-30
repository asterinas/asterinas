// SPDX-License-Identifier: MPL-2.0

use crate::define_boolean_value;

define_boolean_value!(
    /// Whether the background polling thread needs to be woken.
    #[must_use]
    pub NeedPollerWakeup
);

/// A scheduler for the background polling thread of a network interface.
pub trait ScheduleNextPoll: Send + Sync {
    /// Sets the next poll time and returns whether the polling thread needs to be woken.
    ///
    /// `ms` is the time in milliseconds since boot. Use `Some(0)` to poll immediately
    /// and `None` to cancel the next poll.
    ///
    /// Call this method under the interface lock. If it returns `true`, call
    /// [`Self::wake_poller`] after releasing the lock.
    fn schedule_next_poll(&self, ms: Option<u64>) -> NeedPollerWakeup;

    /// Wakes the polling thread to check its new deadline.
    fn wake_poller(&self);
}
