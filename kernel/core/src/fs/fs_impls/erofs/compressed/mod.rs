// SPDX-License-Identifier: MPL-2.0

//! Reading compressed EROFS extents into the inode page cache.
//!
//! The inode splits each requested page at extent boundaries.
//! The inode registers each extent in a shared physical cluster (pcluster)
//! so its fragments can share input reads and decoding.
//! It zeroes holes and EOF tails before finishing page preparation.
//! Pages without data complete immediately.

pub(super) use pcluster::{DispatchMode, PclusterBatch, PclusterManager};

pub(super) mod mapping;
pub(super) mod output;
mod pcluster;
