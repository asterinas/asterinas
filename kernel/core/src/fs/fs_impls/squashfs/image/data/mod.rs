// SPDX-License-Identifier: MPL-2.0

//! Data blocks, fragment blocks, and the [`meta_index`] that finds them quickly.
//!
//! [`block_list`] walks the stored block sizes, [`meta_index`] shortens a long list's walk,
//! and [`data_cache`] decompresses and holds the blocks.
//!
//! # Module map
//!
//! | Submodule | Responsibility |
//! |---|---|
//! | [`block_list`] | Walking a regular file's block list and reading stored blocks |
//! | [`data_cache`] | Bounded cache of decompressed data and fragment blocks |
//! | [`meta_index`] | Eight-slot block-list seek index for large files |

pub(super) mod block_list;
pub(super) mod data_cache;
pub(super) mod meta_index;
