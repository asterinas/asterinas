// SPDX-License-Identifier: MPL-2.0

//! Bounded single-flight CLOCK cache shared inside `image`.
//!
//! Concurrent misses for one key share a single fill: one caller runs the fill closure
//! outside the cache lock while others wait on that fill's queue, and every waiter wakes
//! after the fill publishes or is abandoned.
//! A failed fill is not cached or shared, so waiters retry; a published entry may still be
//! reclaimed before a waiter resumes, so a key is filled at most once per fill generation.
//!
//! Callers hold an `Arc<V>` directly, so entries pin while `Arc::strong_count > 1` and
//! unpin without taking the cache lock; reclamation sweeps up to two CLOCK revolutions and
//! drops evicted values after releasing the lock.

use ostd::sync::WaitQueue;

use crate::prelude::*;

/// A bounded, single-flight CLOCK cache keyed by `K`.
pub(super) struct SingleFlightClockCache<K, V> {
    limit: usize,
    inner: Mutex<CacheInner<K, V>>,
}

impl<K: Copy + Ord, V> SingleFlightClockCache<K, V> {
    /// Creates an empty cache that trims unpinned entries back to `limit`.
    pub(super) fn new(limit: usize) -> Self {
        Self {
            limit,
            inner: Mutex::new(CacheInner {
                entries: BTreeMap::new(),
                clock: VecDeque::new(),
                inflight: BTreeMap::new(),
            }),
        }
    }

    /// Returns the cached value for `key`, sharing one `fill_fn` across concurrent misses.
    pub(super) fn get_or_fill<F>(&self, key: K, fill_fn: F) -> Result<Arc<V>>
    where
        F: FnOnce() -> Result<V>,
    {
        loop {
            match self.next_step(key) {
                FetchStep::Hit(value, released) => {
                    // Free the reclaimed values after the lock is gone.
                    drop(released);
                    return Ok(value);
                }
                FetchStep::Wait(queue) => self.wait_for_change(key, &queue),
                FetchStep::Fill(queue) => return self.fill(key, queue, fill_fn),
            }
        }
    }

    /// Returns the cache action for `key`, inserting a fill queue on a miss.
    fn next_step(&self, key: K) -> FetchStep<V> {
        let mut inner = self.inner.lock();
        if let Some(value) = inner.hit(key) {
            let released = inner.trim(self.limit);
            return FetchStep::Hit(value, released);
        }
        if let Some(queue) = inner.inflight.get(&key) {
            return FetchStep::Wait(Arc::clone(queue));
        }
        let queue = Arc::new(WaitQueue::new());
        inner.inflight.insert(key, Arc::clone(&queue));
        FetchStep::Fill(queue)
    }

    /// Waits until `queue` is no longer the fill in flight for `key`.
    fn wait_for_change(&self, key: K, queue: &Arc<WaitQueue>) {
        queue.wait_until(|| self.is_fill_replaced(key, queue).then_some(()));
    }

    /// Returns whether `queue` is no longer the fill in flight for `key`.
    fn is_fill_replaced(&self, key: K, queue: &Arc<WaitQueue>) -> bool {
        let inner = self.inner.lock();
        !inner
            .inflight
            .get(&key)
            .is_some_and(|current| Arc::ptr_eq(current, queue))
    }

    /// Fills `key` as its owner and publishes the resulting value.
    fn fill<F>(&self, key: K, queue: Arc<WaitQueue>, fill_fn: F) -> Result<Arc<V>>
    where
        F: FnOnce() -> Result<V>,
    {
        let mut guard = FillGuard {
            cache: self,
            key,
            queue,
            published: false,
        };
        let value = Arc::new(fill_fn()?);
        let (removed, released) = {
            let mut inner = self.inner.lock();
            let removed = inner.take_inflight(key, &guard.queue);
            debug_assert!(
                removed.is_some(),
                "the fill owner still owns its inflight queue"
            );
            inner.entries.insert(
                key,
                CacheEntry {
                    value: Arc::clone(&value),
                    referenced: true,
                },
            );
            inner.clock.push_back(key);
            guard.published = true;
            (removed, inner.trim(self.limit))
        };
        drop(removed);
        // Free the reclaimed values after the lock is gone.
        drop(released);

        Ok(value)
    }
}

/// The next action a fetch takes after checking the cache for one key.
enum FetchStep<V> {
    /// A published value, together with the values a trim reclaimed for it.
    Hit(Arc<V>, Vec<Arc<V>>),
    /// A fill already in flight for the key.
    Wait(Arc<WaitQueue>),
    /// A newly inserted fill queue the caller owns.
    Fill(Arc<WaitQueue>),
}

/// Removes a failed fill's queue and wakes its waiters when the fill exits.
struct FillGuard<'a, K: Copy + Ord, V> {
    cache: &'a SingleFlightClockCache<K, V>,
    key: K,
    queue: Arc<WaitQueue>,
    published: bool,
}

impl<K: Copy + Ord, V> Drop for FillGuard<'_, K, V> {
    fn drop(&mut self) {
        if !self.published {
            let removed = {
                let mut inner = self.cache.inner.lock();
                inner.take_inflight(self.key, &self.queue)
            };
            // Drop the removed queue outside the cache lock.
            drop(removed);
        }
        // Wake after the lock is gone so waiters can recheck and retry or hit.
        self.queue.wake_all();
    }
}

/// One published value and its CLOCK reference mark.
///
/// A true mark grants the entry one sweep of grace: a sweep that reaches it while
/// it is unpinned clears the mark, and only a later visit may drop the entry.
/// A reader holds its own `Arc`, so the sweep drops the entry from the map without
/// freeing values the reader still uses.
struct CacheEntry<V> {
    /// The cached value.
    value: Arc<V>,
    /// The second chance granted by a hit or a publish.
    referenced: bool,
}

/// The published entries, the fills in flight, and the order a sweep visits published entries.
///
/// Every published entry appears in `clock` exactly once, and every key in `clock` maps to
/// a published entry: a publisher inserts and pushes under one lock, and a trim pops a key
/// before removing its entry.
///
/// The `inflight` table holds one fill queue per key and never enters `clock`;
/// a key has either a published entry or a fill in flight, never both;
/// a trim ignores `inflight`.
struct CacheInner<K, V> {
    /// The published entries, by key.
    entries: BTreeMap<K, CacheEntry<V>>,
    /// The keys in the order a sweep reaches them, oldest first.
    clock: VecDeque<K>,
    /// The fill queues in flight, by key.
    inflight: BTreeMap<K, Arc<WaitQueue>>,
}

impl<K: Copy + Ord, V> CacheInner<K, V> {
    /// Returns the value at `key` after marking its entry as referenced.
    fn hit(&mut self, key: K) -> Option<Arc<V>> {
        let entry = self.entries.get_mut(&key)?;
        entry.referenced = true;
        Some(Arc::clone(&entry.value))
    }

    /// Removes `key` from `inflight` only if it still maps to `queue`.
    fn take_inflight(&mut self, key: K, queue: &Arc<WaitQueue>) -> Option<Arc<WaitQueue>> {
        let is_own = self
            .inflight
            .get(&key)
            .is_some_and(|current| Arc::ptr_eq(current, queue));
        if is_own {
            self.inflight.remove(&key)
        } else {
            None
        }
    }

    /// Reclaims entries above `limit`, never waiting for a reader.
    ///
    /// Sweeps up to two revolutions: a marked unpinned entry loses its mark,
    /// and a second visit evicts it unless pinned.
    /// Pinned entries have a second strong reference.
    /// Reclaimed values return through the vector so the caller drops them after the lock.
    fn trim(&mut self, limit: usize) -> Vec<Arc<V>> {
        const REVOLUTIONS: usize = 2;
        let mut released = Vec::new();
        if self.entries.len() <= limit {
            return released;
        }
        // Reserve once: no push below can grow the vector.
        released.reserve(self.entries.len() - limit);

        let mut progressed = false;
        for _ in 0..REVOLUTIONS {
            if self.entries.len() <= limit {
                return released;
            }
            // Walk each key once per revolution so pinned entries cannot keep it going.
            let walk = self.clock.len();
            for _ in 0..walk {
                let Some(candidate) = self.clock.pop_front() else {
                    break;
                };
                let evict = match self.entries.get_mut(&candidate) {
                    // The entry is removed only after its key is popped; this arm is defensive.
                    None => continue,
                    // A second strong reference means a caller or publisher still holds it.
                    Some(entry) if Arc::strong_count(&entry.value) > 1 => false,
                    Some(entry) if entry.referenced => {
                        entry.referenced = false;
                        progressed = true;
                        false
                    }
                    Some(_) => true,
                };
                if !evict {
                    self.clock.push_back(candidate);
                    continue;
                }
                let entry = self
                    .entries
                    .remove(&candidate)
                    .expect("the key was just found in the map");
                released.push(entry.value);
                progressed = true;
                if self.entries.len() <= limit {
                    return released;
                }
            }
            // No eviction or cleared mark means the next revolution meets only pinned entries.
            if !progressed {
                break;
            }
        }
        released
    }
}
