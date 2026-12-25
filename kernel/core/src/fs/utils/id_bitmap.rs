// SPDX-License-Identifier: MPL-2.0

use core::ops::{Deref, Range};

use aster_block::BLOCK_SIZE;
use ostd::mm::VmIo;

use crate::vm::page_cache::LockedCachePage;

/// The allocation state of an ID bitmap between accesses to its cache page.
///
/// Use the same state for every access to a bitmap, including after its page
/// has been reclaimed and loaded again.
#[derive(Debug)]
pub(crate) struct BitmapState {
    // The first clear bit, or `len` when all valid IDs are allocated.
    first_available_id: u16,
    len: u16,
}

impl BitmapState {
    /// Creates the state for a bitmap whose first `len` bits represent valid IDs.
    ///
    /// # Panics
    ///
    /// This method panics if `len` is greater than [`IdBitmap::capacity()`].
    pub(crate) fn from_page(page: &LockedCachePage, len: u16) -> Self {
        assert!(len <= IdBitmap::capacity());
        let mut state = Self {
            first_available_id: 0,
            len,
        };
        state.first_available_id = state.bitmap(page).next_available_id(0);
        state
    }

    /// Returns a read-only view of the bitmap in the locked page.
    pub(crate) fn bitmap<'a>(&'a self, page: &'a LockedCachePage) -> IdBitmap<'a> {
        IdBitmap { state: self, page }
    }

    /// Returns a writable view of the bitmap in the locked page.
    pub(crate) fn bitmap_mut<'a>(
        &'a mut self,
        page: &'a LockedCachePage,
    ) -> IdBitmap<'a, &'a mut Self> {
        IdBitmap { state: self, page }
    }

    /// Returns whether all valid IDs are allocated.
    pub(crate) fn is_full(&self) -> bool {
        self.first_available_id == self.len
    }
}

/// A disk I/O-friendly bitmap for ID management (e.g., block or inode IDs).
///
/// An ID bitmap occupies one locked cache page of `BLOCK_SIZE` bytes.
/// Each bit represents one ID, starting with the least significant bit of
/// the first byte. A zero bit means the ID is free and a set bit means it is
/// allocated. The bitmap can hold at most `BLOCK_SIZE * 8` IDs.
///
/// The caller must serialize allocation changes and obtain write access
/// to the page before modifying any bits.
pub(crate) struct IdBitmap<'a, State = &'a BitmapState> {
    state: State,
    page: &'a LockedCachePage,
}

const WORD_BITS: u16 = u64::BITS as u16;

impl IdBitmap<'_> {
    /// Returns the capacity of the ID bitmap.
    ///
    /// The capacity is the size of the underlying page in bits.
    pub(crate) const fn capacity() -> u16 {
        BLOCK_SIZE as u16 * 8
    }
}

impl<State: Deref<Target = BitmapState>> IdBitmap<'_, State> {
    /// Returns the length of the ID bitmap, i.e., the number of valid IDs.
    pub(crate) fn len(&self) -> u16 {
        self.state.len
    }

    /// Returns the 64-bit word containing the bit at zero-based bitmap index `bit`.
    ///
    /// The bit is at offset `bit % WORD_BITS` from the least significant bit.
    fn word(&self, bit: u16) -> u64 {
        let offset = usize::from(bit / WORD_BITS) * size_of::<u64>();
        // All accesses are whole aligned words within one resident page.
        u64::from_le(self.page.read_val(offset).unwrap())
    }

    /// Returns true if the `id` is allocated.
    ///
    /// # Panics
    ///
    /// If the `id` is out of bounds, this method will panic.
    pub(crate) fn is_allocated(&self, id: u16) -> bool {
        assert!(id < self.len());
        self.word(id) & (1 << (id % WORD_BITS)) != 0
    }

    /// Finds the first `count` consecutive free IDs at or after `start`.
    ///
    /// The search leaves the bitmap unchanged and does not wrap around.
    /// Returns `None` if `count` is zero or no such range exists.
    pub(crate) fn find_free(&self, start: u16, count: u16) -> Option<Range<u16>> {
        if count == 0 {
            return None;
        }

        // All bits in `first..pos` are free, even when the run spans multiple words.
        let mut first = start.max(self.state.first_available_id);
        let mut pos = first;
        while pos < self.len() && count <= self.len() - first {
            let shift = pos % WORD_BITS;
            let word = self.word(pos) >> shift;
            let bits = (WORD_BITS - shift).min(self.len() - pos);
            if word & 1 == 0 {
                pos += (word.trailing_zeros() as u16).min(bits);
                if pos - first >= count {
                    return Some(first..first + count);
                }
            } else {
                pos += (word.trailing_ones() as u16).min(bits);
                first = pos;
            }
        }
        None
    }

    // Use the length as the sentinel when there are no more free IDs.
    fn next_available_id(&self, start: u16) -> u16 {
        self.find_free(start, 1).map_or(self.len(), |ids| ids.start)
    }
}

impl IdBitmap<'_, &mut BitmapState> {
    /// Allocates and returns the first free ID, or `None` if the bitmap is full.
    pub(crate) fn alloc(&mut self) -> Option<u16> {
        if self.state.is_full() {
            return None;
        }
        let id = self.state.first_available_id;
        self.mark_allocated(id..id + 1);
        Some(id)
    }

    /// Marks a range of IDs selected by [`Self::find_free`] as allocated.
    ///
    /// # Panics
    ///
    /// This method panics if `range.end` exceeds the number of valid IDs.
    pub(crate) fn mark_allocated(&mut self, range: Range<u16>) {
        self.set_range(&range, true);

        // A smaller free run may precede the selected range.
        if range.contains(&self.state.first_available_id) {
            self.state.first_available_id = self.next_available_id(range.end);
        }
    }

    /// Releases the allocated `id`.
    ///
    /// # Panics
    ///
    /// If the `id` is out of bounds, this method will panic.
    pub(crate) fn free(&mut self, id: u16) {
        assert!(id < self.len());
        self.free_consecutive(id..id + 1);
    }

    /// Releases the IDs in `range`, leaving already free IDs unchanged.
    ///
    /// # Panics
    ///
    /// This method panics if `range.end` exceeds the number of valid IDs.
    pub(crate) fn free_consecutive(&mut self, range: Range<u16>) {
        self.set_range(&range, false);
        if !range.is_empty() {
            self.state.first_available_id = self.state.first_available_id.min(range.start);
        }
    }

    fn set_range(&mut self, range: &Range<u16>, allocated: bool) {
        assert!(range.end <= self.len());

        let mut pos = range.start;
        while pos < range.end {
            let shift = pos % WORD_BITS;
            let bits = (range.end - pos).min(WORD_BITS - shift);
            let mask = (u64::MAX >> (WORD_BITS - bits)) << shift;
            let old = self.word(pos);
            let new = if allocated { old | mask } else { old & !mask };
            let offset = usize::from(pos / WORD_BITS) * size_of::<u64>();
            self.page.write_val(offset, &new.to_le()).unwrap();
            pos += bits;
        }
    }
}

#[cfg(ktest)]
mod test {
    use aster_block::BLOCK_SIZE;
    use ostd::{mm::VmIo, prelude::ktest};

    use super::{BitmapState, IdBitmap};
    use crate::vm::page_cache::PageCache;

    #[ktest]
    fn bitmap_alloc_out_of_bounds() {
        let pages = PageCache::new_anon(BLOCK_SIZE).unwrap();
        let page = pages.lock_page(0).unwrap();
        let capacity = IdBitmap::capacity();
        let mut state = BitmapState::from_page(&page, capacity);
        let mut bitmap = state.bitmap_mut(&page);

        for id in 0..capacity {
            assert_eq!(bitmap.alloc(), Some(id));
            assert!(bitmap.is_allocated(id));
        }

        assert!(bitmap.alloc().is_none());
        assert!(bitmap.find_free(0, 1).is_none());
    }

    #[ktest]
    fn bitmap_find_free_respects_start_and_length() {
        let pages = PageCache::new_anon(BLOCK_SIZE).unwrap();
        let page = pages.lock_page(0).unwrap();
        let mut state = BitmapState::from_page(&page, 70);
        state.bitmap_mut(&page).mark_allocated(60..63);

        let bitmap = state.bitmap(&page);
        assert!(bitmap.find_free(0, 0).is_none());
        assert_eq!(bitmap.find_free(58, 2), Some(58..60));
        assert_eq!(bitmap.find_free(58, 7), Some(63..70));
        assert!(bitmap.find_free(58, 8).is_none());
        assert!(bitmap.find_free(70, 1).is_none());
    }

    #[ktest]
    fn bitmap_reuses_freed_ids_across_word_boundary() {
        let pages = PageCache::new_anon(BLOCK_SIZE).unwrap();
        let page = pages.lock_page(0).unwrap();
        let mut state = BitmapState::from_page(&page, 128);
        let mut bitmap = state.bitmap_mut(&page);

        bitmap.mark_allocated(0..128);
        bitmap.free_consecutive(62..66);
        assert!(bitmap.is_allocated(61));
        assert!(bitmap.is_allocated(66));

        let range = bitmap.find_free(0, 4).unwrap();
        assert_eq!(range, 62..66);
        assert_eq!(bitmap.find_free(63, 3), Some(63..66));
        bitmap.mark_allocated(range);
        assert!(bitmap.find_free(0, 1).is_none());
    }

    #[ktest]
    fn bitmap_preserves_earlier_free_ids_across_views() {
        let pages = PageCache::new_anon(BLOCK_SIZE).unwrap();
        let page = pages.lock_page(0).unwrap();
        // The first five IDs were already allocated on disk.
        page.write_val(0, &0b0001_1111u8).unwrap();
        let mut state = BitmapState::from_page(&page, 10);
        let mut bitmap = state.bitmap_mut(&page);
        assert_eq!(bitmap.alloc(), Some(5));
        bitmap.free(2);
        drop(page);

        let page = pages.lock_page(0).unwrap();
        let range = state.bitmap(&page).find_free(0, 4).unwrap();
        assert_eq!(range, 6..10);
        let mut bitmap = state.bitmap_mut(&page);
        bitmap.mark_allocated(range);
        assert_eq!(bitmap.alloc(), Some(2));
        assert!(bitmap.alloc().is_none());
    }
}
