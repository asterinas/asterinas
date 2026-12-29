// SPDX-License-Identifier: MPL-2.0

//! Atomic fallback backend for [`crate::code_patch`] on architectures without
//! hardware instruction patching yet.

use core::{
    marker::PhantomData,
    ptr,
    sync::atomic::{AtomicBool, AtomicPtr, Ordering},
};

use super::{CodePatch, PatchWriterGuard, StaticBranchHandle};

/// Sealed inner storage for [`define_static_branch!`](crate::define_static_branch) keys.
#[doc(hidden)]
pub struct __StaticBranchInner {
    enabled: AtomicBool,
}

impl __StaticBranchInner {
    /// Creates the fallback static-branch inner storage.
    ///
    /// # Safety
    ///
    /// Must only be invoked by [`define_static_branch!`](crate::define_static_branch)
    /// to initialize its unique key static.
    #[inline]
    pub const unsafe fn __new(init: bool) -> Self {
        Self {
            enabled: AtomicBool::new(init),
        }
    }

    #[inline(always)]
    pub fn __is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    #[inline]
    pub const fn __handle(&'static self) -> StaticBranchHandle {
        StaticBranchHandle::new(self)
    }

    #[inline]
    pub(super) const fn patch(&'static self, enabled: bool) -> Patch {
        Patch::Branch {
            flag: &self.enabled,
            enabled,
        }
    }
}

/// Sealed inner storage for [`define_static_call!`](crate::define_static_call) keys.
#[doc(hidden)]
pub struct __StaticCallInner<FnPtr> {
    target_fn: AtomicPtr<()>,
    _sig: PhantomData<FnPtr>,
}

impl<FnPtr> __StaticCallInner<FnPtr> {
    /// Creates the fallback static-call inner storage.
    ///
    /// # Safety
    ///
    /// `init_shim` must be an `extern "C-unwind"` shim matching `FnPtr`.
    #[inline]
    pub const unsafe fn __new(init_shim: *const ()) -> Self {
        Self {
            target_fn: AtomicPtr::new(init_shim as *mut ()),
            _sig: PhantomData,
        }
    }

    #[inline(always)]
    pub fn __load_raw(&self) -> *mut () {
        self.target_fn.load(Ordering::Acquire)
    }

    /// Builds a [`CodePatch`] retargeting this fallback static call to `target`.
    ///
    /// # Safety
    ///
    /// `target` must be an `extern "C-unwind"` shim matching `FnPtr`.
    #[inline]
    pub const unsafe fn __update_patch(&'static self, target: *const ()) -> CodePatch {
        CodePatch::from_backend(Patch::Call {
            slot: &self.target_fn,
            target: target as *mut (),
        })
    }
}

/// Atomic fallback descriptor stored inside [`CodePatch`].
#[derive(Clone, Copy, Debug)]
pub(crate) enum Patch {
    Branch {
        flag: &'static AtomicBool,
        enabled: bool,
    },
    Call {
        slot: &'static AtomicPtr<()>,
        target: *mut (),
    },
}

impl PartialEq for Patch {
    fn eq(&self, other: &Self) -> bool {
        match (*self, *other) {
            (
                Self::Branch {
                    flag: f1,
                    enabled: e1,
                },
                Self::Branch {
                    flag: f2,
                    enabled: e2,
                },
            ) => ptr::eq(f1, f2) && e1 == e2,
            (
                Self::Call {
                    slot: s1,
                    target: t1,
                },
                Self::Call {
                    slot: s2,
                    target: t2,
                },
            ) => ptr::eq(s1, s2) && ptr::eq(t1, t2),
            _ => false,
        }
    }
}

impl Eq for Patch {}

// SAFETY: `flag` and `slot` are `'static` atomic references, and `target` points
// to a permanent `.text` shim function and is never mutated through `Patch`.
unsafe impl Send for Patch {}

// SAFETY: Same as `Send` above.
unsafe impl Sync for Patch {}

impl Patch {
    fn key_addr(self) -> usize {
        match self {
            Self::Branch { flag, .. } => ptr::from_ref(flag) as usize,
            Self::Call { slot, .. } => ptr::from_ref(slot) as usize,
        }
    }

    fn apply_one(self) {
        match self {
            Self::Branch { flag, enabled } => {
                flag.store(enabled, Ordering::Release);
            }
            Self::Call { slot, target } => {
                slot.store(target, Ordering::Release);
            }
        }
    }
}

pub(super) fn apply_patches(patches: &[CodePatch], _writer: &PatchWriterGuard) {
    match patches {
        [] => {}
        [single] => single.into_backend().apply_one(),
        _ => {
            // Coalesce duplicate targets (last patch wins) and restore original
            // input order across distinct keys before applying.
            let mut winners =
                super::last_by_key(patches, |patch| patch.into_backend().key_addr(), |_, _| {});
            winners.sort_unstable();
            for seq in winners {
                patches[seq].into_backend().apply_one();
            }
        }
    }
}
