// SPDX-License-Identifier: MPL-2.0

use core::{ops::Deref, sync::atomic::Ordering};

use super::Vmo;
use crate::prelude::*;

/// An owner of a VMO's page contents.
///
/// Caches, mappings, and other users retain a handle while using the VMO.
/// Dropping the last handle clears its pages and ends reclaim tracking, even
/// when a scanner still holds a temporary strong reference to the VMO object.
///
/// Dereferencing exposes the underlying [`Arc<Vmo>`] for VMO operations.
/// [`Self::clone_handle`] retains its contents; cloning the `Arc` only retains
/// the VMO object.
#[derive(Debug)]
pub struct VmoHandle(Arc<Vmo>);

impl VmoHandle {
    pub(super) fn new(vmo: Arc<Vmo>) -> Self {
        Self(vmo)
    }

    /// Clones a new handle that owns the same VMO's page contents.
    pub(crate) fn clone_handle(&self) -> Self {
        let vmo = self.0.clone();
        // Clone the Arc first: its overflow protection also bounds the number
        // of handles, since every handle owns one strong reference.
        vmo.num_handles.fetch_add(1, Ordering::Relaxed);
        Self(vmo)
    }

    /// Returns a weak reference for identity or temporary reclaim access.
    ///
    /// Upgrading this reference does not create a handle and must not be used
    /// to establish new ownership of the VMO or its contents.
    pub(crate) fn clone_weak(&self) -> Weak<Vmo> {
        Arc::downgrade(&self.0)
    }
}

impl PartialEq for VmoHandle {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for VmoHandle {}

impl Deref for VmoHandle {
    type Target = Arc<Vmo>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Drop for VmoHandle {
    fn drop(&mut self) {
        if self.0.num_handles.fetch_sub(1, Ordering::Release) == 1 {
            core::sync::atomic::fence(Ordering::Acquire);
            self.0.pages.lock().clear();
        }
    }
}
