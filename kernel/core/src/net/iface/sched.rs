// SPDX-License-Identifier: MPL-2.0

use core::sync::atomic::{AtomicU64, Ordering};

use aster_bigtcp::iface::{NeedPollerWakeup, ScheduleNextPoll};
use ostd::sync::WaitQueue;

pub(in crate::net) struct PollScheduler {
    /// The time when we should do the next poll.
    /// We store the total number of milliseconds since the system booted.
    next_poll_at_ms: AtomicU64,
    /// The wait queue that the background polling thread will sleep on.
    polling_wait_queue: WaitQueue,
}

impl PollScheduler {
    const UNSCHEDULED: u64 = u64::MAX;

    pub(super) fn new() -> Self {
        Self {
            next_poll_at_ms: AtomicU64::new(Self::UNSCHEDULED),
            polling_wait_queue: WaitQueue::new(),
        }
    }

    pub(super) fn next_poll_at_ms(&self) -> Option<u64> {
        let millis = self.next_poll_at_ms.load(Ordering::Relaxed);
        (millis != Self::UNSCHEDULED).then_some(millis)
    }

    pub(super) fn polling_wait_queue(&self) -> &WaitQueue {
        &self.polling_wait_queue
    }
}

impl ScheduleNextPoll for PollScheduler {
    fn schedule_next_poll(&self, poll_at: Option<u64>) -> NeedPollerWakeup {
        let Some(new_instant) = poll_at else {
            self.next_poll_at_ms
                .store(Self::UNSCHEDULED, Ordering::Relaxed);
            return NeedPollerWakeup::FALSE;
        };

        let old_instant = self.next_poll_at_ms.load(Ordering::Relaxed);
        self.next_poll_at_ms.store(new_instant, Ordering::Relaxed);

        if new_instant < old_instant {
            NeedPollerWakeup::TRUE
        } else {
            NeedPollerWakeup::FALSE
        }
    }

    fn wake_poller(&self) {
        self.polling_wait_queue.wake_all();
    }
}
