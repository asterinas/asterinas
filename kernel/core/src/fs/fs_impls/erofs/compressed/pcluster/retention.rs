// SPDX-License-Identifier: MPL-2.0

//! Retention decisions for block-backed pcluster input pages.
//!
//! Input read failures retain the uninitialized page for a later retry.
//! Processing failures after input initialization select the input page for eviction.
//! Successful rounds follow the filesystem's [`CacheStrategy`]:
//!
//! - [`CacheStrategy::Disabled`] selects the input for eviction after every round.
//! - [`CacheStrategy::Readahead`] selects the input after a round consumes the end of the
//!   pcluster output and otherwise retains it.
//! - [`CacheStrategy::Readaround`] accumulates consumed output ranges across rounds
//!   and selects the input after they cover the complete pcluster output.
//!
//! Batch completion evicts a selected page only while the pcluster object and
//! processing round are still current; a newer round keeps using the page.
//!
//! [`OutputCoverage`] merges the ranges accumulated by [`CacheStrategy::Readaround`].
//! Inline inputs use [`MetadataCache`](super::super::super::meta::MetadataCache) and do
//! not participate in these decisions.

use core::ops::Range;

use io_util::IoError;

use super::super::super::fs::CacheStrategy;
use crate::prelude::Vec;

#[derive(Default)]
pub(super) struct OutputCoverage {
    // Sorted, non-overlapping, and non-adjacent byte ranges in pcluster output.
    ranges: Vec<Range<usize>>,
}

impl OutputCoverage {
    /// Adds consumed output ranges and returns whether they cover the complete output.
    fn record_ranges<'a>(
        &mut self,
        ranges: impl Iterator<Item = &'a Range<usize>>,
        output_len_bytes: usize,
    ) -> bool {
        for range_bytes in ranges {
            if !range_bytes.is_empty() {
                self.ranges.push(range_bytes.clone());
            }
        }
        self.merge_ranges();
        self.is_complete(output_len_bytes)
    }

    /// Returns whether the normalized coverage spans the output from byte zero.
    fn is_complete(&self, output_len_bytes: usize) -> bool {
        self.ranges.first().is_some_and(|range_bytes| {
            range_bytes.start == 0 && range_bytes.end >= output_len_bytes
        })
    }

    /// Sorts accumulated ranges and merges overlapping or adjacent ranges in place.
    fn merge_ranges(&mut self) {
        self.ranges
            .sort_unstable_by_key(|range_bytes| range_bytes.start);

        let mut merged_count = 0;
        for read_index in 0..self.ranges.len() {
            let current = self.ranges[read_index].clone();
            if merged_count == 0 {
                self.ranges[0] = current;
                merged_count = 1;
                continue;
            }

            let previous = &mut self.ranges[merged_count - 1];
            if current.start <= previous.end {
                previous.end = previous.end.max(current.end);
            } else {
                self.ranges[merged_count] = current;
                merged_count += 1;
            }
        }
        self.ranges.truncate(merged_count);
    }
}

/// Returns whether a completed round selects its initialized block input page for eviction.
pub(super) fn should_evict_block_input_after_round<'a>(
    input_initialized: bool,
    result: &Result<(), IoError>,
    cache_strategy: CacheStrategy,
    data_ranges: impl Iterator<Item = &'a Range<usize>>,
    output_len_bytes: usize,
    readaround_coverage: &mut OutputCoverage,
) -> bool {
    if !input_initialized {
        return false;
    }
    if result.is_err() {
        return true;
    }

    match cache_strategy {
        CacheStrategy::Disabled => true,
        CacheStrategy::Readahead => {
            data_ranges
                .map(|range_bytes| range_bytes.end)
                .max()
                .unwrap_or(0)
                >= output_len_bytes
        }
        CacheStrategy::Readaround => {
            readaround_coverage.record_ranges(data_ranges, output_len_bytes)
        }
    }
}
