// SPDX-License-Identifier: MPL-2.0

//! Reading compressed EROFS extents into the inode page cache.
//!
//! The inode splits each requested page at extent boundaries.
//! The filesystem groups the data fragments by physical cluster (pcluster)
//! so they can share one input read.
//! A page becomes up to date once every fragment succeeds,
//! including any zero-fill tail beyond EOF.

pub(super) use pcluster::{
    PclusterManager, PclusterOutputGroup, PclusterOutputGroups, PreparedPclusterBatch,
};

pub(super) mod mapping;
pub(super) mod output;
mod pcluster;
