// SPDX-License-Identifier: MPL-2.0

use alloc::{
    boxed::Box,
    sync::{Arc, Weak},
};
use core::{fmt, num::NonZeroU32, time::Duration};

use aster_core::{
    thread::work_queue::{self, WorkItem, WorkPriority},
    time::{
        clocks::MonotonicClock,
        timer::{Timeout, Timer, TimerGuard},
    },
};

use super::vblank::DrmVblank;

pub(super) struct DrmVblankTimer {
    timer: Arc<Timer>,
    refresh_hz: NonZeroU32,
    timeline: Option<VblankTimeline>,
}

impl DrmVblankTimer {
    pub(super) fn new(vblank: Weak<DrmVblank>, refresh_hz: NonZeroU32) -> Self {
        let work = WorkItem::new(Box::new(move || {
            if let Some(vblank) = vblank.upgrade() {
                vblank.handle_timer();
            }
        }));
        // Vblank accounting and delivery take sleeping locks.
        let timer = MonotonicClock::timer_manager().create_timer(move |guard: TimerGuard| {
            drop(guard);
            work_queue::submit_work_item(work.clone(), WorkPriority::High);
        });

        Self {
            timer,
            refresh_hz,
            timeline: None,
        }
    }

    pub(super) fn start(&mut self) {
        let timeline = VblankTimeline::new(aster_time::read_monotonic_time(), self.refresh_hz);
        self.timer
            .lock()
            .set_timeout(Timeout::When(timeline.next_deadline()));
        self.timeline = Some(timeline);
    }

    pub(super) fn stop(&mut self) {
        self.timer.lock().cancel();
        self.timeline = None;
    }

    pub(super) fn tick(&mut self) -> Option<(Duration, u64)> {
        let timeline = self.timeline.as_mut()?;
        let tick = timeline.advance_until_now(aster_time::read_monotonic_time())?;
        self.timer
            .lock()
            .set_timeout(Timeout::When(timeline.next_deadline()));
        Some(tick)
    }
}

impl fmt::Debug for DrmVblankTimer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DrmVblankTimer")
            .field("refresh_hz", &self.refresh_hz)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
struct VblankTimeline {
    epoch: Duration,
    next_frame: u128,
    refresh_hz: NonZeroU32,
}

impl VblankTimeline {
    fn new(epoch: Duration, refresh_hz: NonZeroU32) -> Self {
        Self {
            epoch,
            next_frame: 1,
            refresh_hz,
        }
    }

    fn next_deadline(&self) -> Duration {
        self.deadline_for_frame(self.next_frame)
    }

    fn deadline_for_frame(&self, frame: u128) -> Duration {
        let refresh_hz = u128::from(self.refresh_hz.get());
        let elapsed = Duration::new(
            (frame / refresh_hz) as u64,
            ((frame % refresh_hz) * 1_000_000_000 / refresh_hz) as u32,
        );
        self.epoch.saturating_add(elapsed)
    }

    /// Returns elapsed frames with the timestamp of their last frame boundary.
    fn advance_until_now(&mut self, now: Duration) -> Option<(Duration, u64)> {
        if self.next_deadline() > now {
            return None;
        }

        // Derives deadlines from the epoch to avoid accumulating rounding and wakeup delays.
        let elapsed = now.saturating_sub(self.epoch);
        let refresh_hz = u128::from(self.refresh_hz.get());
        // Includes frame boundaries rounded down to the preceding nanosecond.
        let last_frame = ((elapsed.as_nanos() + 1) * refresh_hz - 1) / 1_000_000_000;
        let sequence_delta = last_frame - self.next_frame + 1;
        let timestamp = self.deadline_for_frame(last_frame);
        self.next_frame = last_frame + 1;

        Some((timestamp, sequence_delta as u64))
    }
}
