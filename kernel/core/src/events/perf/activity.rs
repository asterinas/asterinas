// SPDX-License-Identifier: MPL-2.0

//! Indicates whether the timer needs to check thread performance events.
//!
//! Live records and closed records awaiting counter cleanup both keep the check enabled.

use core::sync::atomic::{AtomicUsize, Ordering};

static EVENT_RECORDS: AtomicUsize = AtomicUsize::new(0);

/// Keeps timer sampling enabled until the owning event record is removed.
#[derive(Debug)]
pub(super) struct EventActivity;

impl EventActivity {
    /// Registers one event record for the timer check.
    pub(super) fn new() -> Self {
        EVENT_RECORDS.fetch_add(1, Ordering::Release);
        Self
    }
}

impl Drop for EventActivity {
    fn drop(&mut self) {
        EVENT_RECORDS.fetch_sub(1, Ordering::Release);
    }
}

/// Returns whether any thread still has an event record.
pub(super) fn has_events() -> bool {
    EVENT_RECORDS.load(Ordering::Acquire) != 0
}
