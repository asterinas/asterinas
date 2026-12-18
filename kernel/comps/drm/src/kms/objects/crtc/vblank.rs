// SPDX-License-Identifier: MPL-2.0

//! Per-CRTC vertical blanking (vblank) accounting and notification.
//!
//! [`DrmVblank`] tracks the vblank sequence and timestamp
//! and serves synchronous waits and asynchronous event requests.
//!
//! Modesetting enables or disables reporting through [`DrmCrtc`](super::DrmCrtc)
//! as the display pipeline becomes active or inactive.

use alloc::{collections::VecDeque, sync::Arc, vec::Vec};
use core::{fmt::Debug, mem, num::NonZeroU32, time::Duration};

use aster_core::{prelude::*, process::signal::Pause};
use ostd::sync::{Mutex, WaitQueue};

use super::vblank_timer::DrmVblankTimer;
use crate::event::{DrmEventBase, DrmEventReservation, DrmEventResponse, DrmEventType};

// Preserves legacy 2^23-frame comparison window to distinguish
// reached targets from future targets across counter wraparound.
pub(crate) const MAX_PASSED_DISTANCE: u64 = 1 << 23;

/// A vblank request with reserved response capacity.
#[derive(Debug)]
pub(crate) struct DrmVblankRequest {
    target_sequence: u64,
    user_data: u64,
    crtc_id: u32,
    reservation: DrmEventReservation,
}

impl DrmVblankRequest {
    pub(crate) fn new(
        target_sequence: u64,
        user_data: u64,
        crtc_id: u32,
        reservation: DrmEventReservation,
    ) -> Self {
        Self {
            target_sequence,
            user_data,
            crtc_id,
            reservation,
        }
    }

    fn complete(self, sequence: u64, timestamp: Duration) {
        let response = DrmVblankResponse::new(self.user_data, self.crtc_id, sequence, timestamp);
        self.reservation
            .consume_with_response(DrmEventResponse::Vblank(response));
    }
}

/// `struct drm_event_vblank` in Linux.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/drm/drm.h#L1369-L1376>.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(crate) struct DrmVblankResponse {
    base: DrmEventBase,
    user_data: u64,
    tv_sec: u32,
    tv_usec: u32,
    sequence: u32,
    crtc_id: u32,
}

impl DrmVblankResponse {
    fn new(user_data: u64, crtc_id: u32, sequence: u64, timestamp: Duration) -> Self {
        let base = DrmEventBase::new(DrmEventType::Vblank, size_of::<Self>() as u32);

        Self {
            base,
            user_data,
            tv_sec: timestamp.as_secs() as u32,
            tv_usec: timestamp.subsec_micros(),
            // Preserves the legacy ABI's 32-bit modular sequence counter.
            sequence: sequence as u32,
            crtc_id,
        }
    }
}

/// Per-CRTC vblank state, event delivery, and synchronous waits.
///
/// KMS commits explicitly start and stop vblank generation.
pub(crate) struct DrmVblank {
    inner: Mutex<DrmVblankInner>,
    wait_queue: WaitQueue,
}

impl DrmVblank {
    pub(super) fn new(refresh_hz: Option<NonZeroU32>) -> Arc<Self> {
        Arc::new_cyclic(|vblank| Self {
            inner: Mutex::new(DrmVblankInner {
                timer: refresh_hz.map(|refresh_hz| DrmVblankTimer::new(vblank.clone(), refresh_hz)),
                ..Default::default()
            }),
            wait_queue: WaitQueue::new(),
        })
    }

    pub(crate) fn sequence(&self) -> u64 {
        self.inner.lock().sequence
    }

    pub(super) fn enable(&self) -> Result<()> {
        let mut inner = self.inner.lock();
        let timer = inner
            .timer
            .as_mut()
            .ok_or_else(|| errno!(EOPNOTSUPP, "the CRTC has no vblank timer"))?;
        timer.start();
        inner.is_enabled = true;

        Ok(())
    }

    /// Disables vblank reporting and completes pending requests with the last snapshot.
    pub(super) fn disable(&self) {
        let (sequence, timestamp, ready_requests) = {
            let mut inner = self.inner.lock();
            if let Some(timer) = inner.timer.as_mut() {
                timer.stop();
            }
            inner.is_enabled = false;
            let ready_requests = mem::take(&mut inner.requests);
            (inner.sequence, inner.timestamp, ready_requests)
        };

        self.finish_vblank(sequence, timestamp, ready_requests);
    }

    /// Submits a request while vblank is enabled, completing reached targets immediately.
    ///
    /// Returns the current sequence for immediate completion, or the queued target sequence.
    pub(crate) fn submit_request(&self, request: DrmVblankRequest) -> Result<u64> {
        let (sequence, timestamp) = {
            let mut inner = self.inner.lock();
            if !inner.is_enabled {
                return Err(errno!(EINVAL, "the DRM vblank counter is disabled"));
            }

            if !inner.has_reached_sequence(request.target_sequence) {
                let target_sequence = request.target_sequence;
                inner.requests.push_back(request);
                return Ok(target_sequence);
            }

            (inner.sequence, inner.timestamp)
        };

        // Delivers outside the state lock to keep event queue locking and reader
        // notification out of the critical section.
        // Concurrent responses may be delivered out of sequence order.
        request.complete(sequence, timestamp);

        Ok(sequence)
    }

    /// Waits for the target, CRTC shutdown, a signal, or timeout.
    ///
    /// The caller must not hold the CRTC state lock.
    pub(crate) fn wait_target_sequence(&self, target_sequence: u64) -> Result<DrmVblankWaitResult> {
        {
            let inner = self.inner.lock();
            if !inner.is_enabled {
                return Err(errno!(EINVAL, "the DRM vblank counter is disabled"));
            }
            if inner.has_reached_sequence(target_sequence) {
                return Ok(DrmVblankWaitResult {
                    sequence: inner.sequence,
                    timestamp: inner.timestamp,
                    has_timed_out: false,
                });
            }
        }

        // Times out after 3 seconds.
        // Reference: <https://elixir.bootlin.com/linux/v6.17/source/drivers/gpu/drm/drm_vblank.c#L1841-L1844>.
        const WAIT_TIMEOUT: Duration = Duration::from_secs(3);
        let result = self.wait_queue.pause_until_or_timeout(
            || {
                let inner = self.inner.lock();
                (inner.has_reached_sequence(target_sequence) || !inner.is_enabled).then_some(
                    DrmVblankWaitResult {
                        sequence: inner.sequence,
                        timestamp: inner.timestamp,
                        has_timed_out: false,
                    },
                )
            },
            Some(&WAIT_TIMEOUT),
        );

        match result {
            Err(error) if error.error() == Errno::ETIME => {
                // Preserves a coherent snapshot for the ioctl's timeout reply.
                let inner = self.inner.lock();
                Ok(DrmVblankWaitResult {
                    sequence: inner.sequence,
                    timestamp: inner.timestamp,
                    has_timed_out: true,
                })
            }
            Err(error) if error.error() == Errno::ERESTARTSYS => {
                Err(errno!(EINTR, "the DRM vblank wait was interrupted"))
            }
            result => result,
        }
    }

    pub(super) fn handle_timer(&self) {
        let (sequence, timestamp, ready_requests) = {
            let mut inner = self.inner.lock();
            // Queued work can outlive a restart, so only advance the current timeline.
            let Some((timestamp, sequence_delta)) =
                inner.timer.as_mut().and_then(|timer| timer.tick())
            else {
                return;
            };
            inner.advance(timestamp, sequence_delta)
        };

        self.finish_vblank(sequence, timestamp, ready_requests);
    }

    /// Wakes waiters and delivers ready requests after the state locks are released.
    fn finish_vblank(
        &self,
        sequence: u64,
        timestamp: Duration,
        requests: impl IntoIterator<Item = DrmVblankRequest>,
    ) {
        self.wait_queue.wake_all();

        for request in requests {
            request.complete(sequence, timestamp);
        }
    }
}

impl Debug for DrmVblank {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("DrmVblank")
            .field("inner", &self.inner)
            .finish_non_exhaustive()
    }
}

/// A synchronous vblank wait result with its sequence and timestamp.
#[derive(Debug)]
pub(crate) struct DrmVblankWaitResult {
    pub sequence: u64,
    pub timestamp: Duration,
    /// Whether the wait timed out.
    pub has_timed_out: bool,
}

#[derive(Debug, Default)]
struct DrmVblankInner {
    is_enabled: bool,
    /// The software vblank timer configured by the driver.
    timer: Option<DrmVblankTimer>,
    /// The wrapping vblank sequence.
    sequence: u64,
    /// The monotonic timestamp of `sequence`, or zero while invalid.
    timestamp: Duration,
    /// Pending asynchronous requests.
    requests: VecDeque<DrmVblankRequest>,
}

impl DrmVblankInner {
    fn has_reached_sequence(&self, target_sequence: u64) -> bool {
        self.sequence.wrapping_sub(target_sequence) <= MAX_PASSED_DISTANCE
    }

    fn advance(
        &mut self,
        timestamp: Duration,
        sequence_delta: u64,
    ) -> (u64, Duration, Vec<DrmVblankRequest>) {
        self.sequence = self.sequence.wrapping_add(sequence_delta);
        self.timestamp = timestamp;

        let pending_count = self.requests.len();
        let mut ready_requests = Vec::new();
        for _ in 0..pending_count {
            let request = self.requests.pop_front().unwrap();

            // Drops requests whose event receivers no longer exist.
            if !request.reservation.has_receiver() {
                continue;
            }

            if self.has_reached_sequence(request.target_sequence) {
                ready_requests.push(request);
            } else {
                self.requests.push_back(request);
            }
        }

        (self.sequence, self.timestamp, ready_requests)
    }
}
