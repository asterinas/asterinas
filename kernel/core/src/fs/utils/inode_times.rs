// SPDX-License-Identifier: MPL-2.0

use core::{
    sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    time::Duration,
};

/// The access, modification, and change times of an inode.
///
/// The times are stored outside the inode lock, so that the VFS can check and
/// update them on every access without waiting for it. An update is serialized
/// neither against another update nor against a read, so concurrent updates or
/// reads may mix the seconds of one time with the nanoseconds of another.
#[derive(Debug)]
pub(in crate::fs) struct InodeTimes {
    atime: AtomicTime,
    mtime: AtomicTime,
    ctime: AtomicTime,
    /// The granularity to which the times are truncated when stored.
    granularity: Duration,
    /// Whether a time has changed since the last call to [`Self::take_dirty`].
    is_dirty: AtomicBool,
}

impl InodeTimes {
    /// Creates the times of an inode.
    pub(in crate::fs) fn new(atime: Duration, mtime: Duration, ctime: Duration) -> Self {
        Self::with_granularity(atime, mtime, ctime, Duration::from_nanos(1))
    }

    /// Creates the times of an inode that keeps them at `granularity`.
    pub(in crate::fs) fn with_granularity(
        atime: Duration,
        mtime: Duration,
        ctime: Duration,
        granularity: Duration,
    ) -> Self {
        Self {
            atime: AtomicTime::new(truncate_time(atime, granularity)),
            mtime: AtomicTime::new(truncate_time(mtime, granularity)),
            ctime: AtomicTime::new(truncate_time(ctime, granularity)),
            granularity,
            is_dirty: AtomicBool::new(false),
        }
    }

    /// Returns the granularity of the times.
    pub(in crate::fs) fn granularity(&self) -> Duration {
        self.granularity
    }

    /// Returns the access time.
    pub(in crate::fs) fn atime(&self) -> Duration {
        self.atime.load()
    }

    /// Returns the modification time.
    pub(in crate::fs) fn mtime(&self) -> Duration {
        self.mtime.load()
    }

    /// Returns the change time.
    pub(in crate::fs) fn ctime(&self) -> Duration {
        self.ctime.load()
    }

    /// Sets the access time.
    pub(in crate::fs) fn set_atime(&self, time: Duration) {
        self.atime.store(truncate_time(time, self.granularity));
        self.set_dirty();
    }

    /// Sets the modification time.
    pub(in crate::fs) fn set_mtime(&self, time: Duration) {
        self.mtime.store(truncate_time(time, self.granularity));
        self.set_dirty();
    }

    /// Sets the change time.
    pub(in crate::fs) fn set_ctime(&self, time: Duration) {
        self.ctime.store(truncate_time(time, self.granularity));
        self.set_dirty();
    }

    /// Sets both the modification time and the change time.
    ///
    /// The times are left alone if they both already hold `time`, since a
    /// modification within the same clock tick does not change them.
    pub(in crate::fs) fn set_mtime_ctime(&self, time: Duration) {
        let time = truncate_time(time, self.granularity);
        if self.mtime() == time && self.ctime() == time {
            return;
        }

        self.mtime.store(time);
        self.ctime.store(time);
        self.set_dirty();
    }

    /// Clears the dirty state and returns whether it was set.
    ///
    /// A caller that writes the times back reads them after this call, so that
    /// an update racing with the writeback leaves the state dirty.
    pub(in crate::fs) fn take_dirty(&self) -> bool {
        self.is_dirty.swap(false, Ordering::Acquire)
    }

    fn set_dirty(&self) {
        self.is_dirty.store(true, Ordering::Release);
    }
}

/// Rounds `time` down to a multiple of `granularity`, which is at most a second.
pub(in crate::fs) fn truncate_time(time: Duration, granularity: Duration) -> Duration {
    if granularity.as_secs() > 0 {
        return Duration::from_secs(time.as_secs());
    }

    let granularity = granularity.subsec_nanos();
    if granularity <= 1 {
        return time;
    }

    let nanos = time.subsec_nanos();
    Duration::new(time.as_secs(), nanos - nanos % granularity)
}

/// A time that can be read and stored without a lock.
#[derive(Debug)]
struct AtomicTime {
    secs: AtomicU64,
    nanos: AtomicU32,
}

impl AtomicTime {
    fn new(time: Duration) -> Self {
        Self {
            secs: AtomicU64::new(time.as_secs()),
            nanos: AtomicU32::new(time.subsec_nanos()),
        }
    }

    fn load(&self) -> Duration {
        let secs = self.secs.load(Ordering::Relaxed);
        let nanos = self.nanos.load(Ordering::Relaxed);
        Duration::new(secs, nanos)
    }

    fn store(&self, time: Duration) {
        self.secs.store(time.as_secs(), Ordering::Relaxed);
        self.nanos.store(time.subsec_nanos(), Ordering::Relaxed);
    }
}
