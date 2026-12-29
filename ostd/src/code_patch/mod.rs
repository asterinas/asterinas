// SPDX-License-Identifier: MPL-2.0

//! Runtime instruction patching via [`define_static_branch!`] and [`define_static_call!`].
//!
//! On `x86_64`, both declarations compile down to 5-byte patchable machine instructions
//! (`NOP5` ↔ `JMP rel32` for branches, `JMP rel32` for direct calls) updated atomically
//! across all online CPUs via a single-round IPI rendezvous. On architectures without a
//! hardware patching backend, the exact same public API transparently falls back to safe
//! atomic operations so architecture-independent kernel code needs no `#[cfg(target_arch)]`.
//!
//! Each patch key constructs an opaque, `const`-constructible [`CodePatch`] value (via
//! `set_enabled_patch()` / `set_disabled_patch()` on branches, or `update_patch(target)` on calls).
//! Single patches, arrays, slices, and `Vec<CodePatch>` collections are applied in slice
//! order through [`apply_patches`].

#[cfg(not(target_arch = "x86_64"))]
mod fallback;
mod macros;
#[cfg(ktest)]
mod test;

use alloc::vec::Vec;
use core::{
    fmt, ptr,
    sync::atomic::{AtomicUsize, Ordering},
};

#[doc(hidden)]
pub use backend::{__StaticBranchInner, __StaticCallInner};
#[cfg(not(target_arch = "x86_64"))]
use fallback as backend;

#[cfg(target_arch = "x86_64")]
use crate::arch::code_patch as backend;
pub use crate::{define_static_branch, define_static_call};
use crate::{
    irq::InterruptLevel,
    smp,
    sync::{Mutex, MutexGuard},
    task,
};

/// A lightweight, pointer-sized, type-erased control handle to a [`define_static_branch!`] key.
///
/// Obtained via `KEY.handle()` (a `const fn`), allowing high-density tables such
/// as dynamic-debug descriptor catalogs (which toggle sites in both directions)
/// to store a single pointer-sized handle per site instead of two [`CodePatch`]
/// values or closure stubs.
#[derive(Clone, Copy)]
pub struct StaticBranchHandle {
    key: &'static __StaticBranchInner,
}

const _: () = {
    assert!(size_of::<StaticBranchHandle>() == size_of::<*const ()>());
    assert!(size_of::<Option<StaticBranchHandle>>() == size_of::<*const ()>());
};

impl PartialEq for StaticBranchHandle {
    fn eq(&self, other: &Self) -> bool {
        ptr::eq(self.key, other.key)
    }
}

impl Eq for StaticBranchHandle {}

impl fmt::Debug for StaticBranchHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("StaticBranchHandle")
            .field(&ptr::from_ref(self.key))
            .finish()
    }
}

impl StaticBranchHandle {
    /// Builds a [`CodePatch`] setting every slot bound to this branch to enabled (`true`).
    #[inline]
    pub const fn set_enabled_patch(self) -> CodePatch {
        CodePatch {
            inner: self.key.patch(true),
        }
    }

    /// Builds a [`CodePatch`] setting every slot bound to this branch to disabled (`false`).
    #[inline]
    pub const fn set_disabled_patch(self) -> CodePatch {
        CodePatch {
            inner: self.key.patch(false),
        }
    }

    #[inline]
    pub(crate) const fn new(key: &'static __StaticBranchInner) -> Self {
        Self { key }
    }
}

/// An opaque, `const`-constructible code patch describing target updates to apply.
///
/// Created via `set_enabled_patch()` / `set_disabled_patch()` on a [`define_static_branch!`]
/// key (or its [`StaticBranchHandle`]) or `update_patch(target)` on a [`define_static_call!`]
/// key. All fields and constructors are private to OSTD, so safe kernel code cannot forge
/// arbitrary patches and can store `CodePatch` values directly in `const` or `static` tables
/// without heap allocation or closure stubs. Pass one or more patches to [`apply_patches`]
/// to apply them.
#[must_use = "a CodePatch has no effect until applied via `code_patch::apply_patches`"]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CodePatch {
    inner: backend::Patch,
}

impl AsRef<[CodePatch]> for CodePatch {
    #[inline]
    fn as_ref(&self) -> &[CodePatch] {
        core::slice::from_ref(self)
    }
}

impl CodePatch {
    #[inline]
    pub(crate) const fn from_backend(inner: backend::Patch) -> Self {
        Self { inner }
    }

    #[inline]
    pub(crate) const fn into_backend(self) -> backend::Patch {
        self.inner
    }

    /// Builds a boot-sequence [`CodePatch`] for `tag` on `x86_64`.
    #[cfg(target_arch = "x86_64")]
    #[cfg_attr(not(ktest), expect(dead_code))]
    #[inline]
    pub(crate) const fn sequence(tag: *const ()) -> Self {
        Self {
            inner: backend::Patch::sequence(tag),
        }
    }
}

/// Applies one or more [`CodePatch`] updates across all online CPUs.
///
/// Accepts a single [`CodePatch`], `&CodePatch`, fixed array `[CodePatch; N]`,
/// slice `&[CodePatch]`, or `Vec<CodePatch>`. If multiple patches in the same call
/// target the same site, the last patch in slice order wins.
///
/// On `x86_64`, slots whose instruction bytes already match the requested
/// bytes are skipped. The atomic fallback may store an unchanged value.
///
/// # Panics
///
/// Panics if invoked in atomic mode (local IRQs or preemption disabled), inside an
/// interrupt handler, without a current task, reentrantly,
/// or before bootstrap and SMP initialization have completed.
#[inline]
pub fn apply_patches(patches: impl AsRef<[CodePatch]>) {
    let writer = lock_patch_writer();
    let patches = patches.as_ref();
    if patches.is_empty() {
        return;
    }
    backend::apply_patches(patches, &writer);
}

/// Applies one or more [`CodePatch`] updates on the BSP before APs start.
///
/// # Safety
///
/// Must run once on the BSP after the writable kernel mapping and heap are active
/// and before APs start, with all modified slots unreachable from concurrent
/// interrupt, fault, NMI, or MCE paths during this call.
#[cfg(target_arch = "x86_64")]
#[inline]
pub(crate) unsafe fn apply_boot_patches(patches: impl AsRef<[CodePatch]>) {
    // SAFETY: Upheld by the caller.
    unsafe { backend::apply_boot_patches(patches.as_ref()) };
}

/// Asserts at compile time that `F` is a zero-sized function item or non-capturing closure.
#[doc(hidden)]
pub const fn __assert_zst_fn<F>() {
    assert!(
        size_of::<F>() == 0,
        "static_call target must be a zero-sized function item or non-capturing closure"
    );
}

/// Groups `items` by `key_fn` in ascending key order, validates every duplicate
/// against the first entry in its group, and returns the winning (last in input
/// order) index for each distinct key.
pub(crate) fn last_by_key<T>(
    items: &[T],
    key_fn: impl Fn(&T) -> usize,
    validate_fn: impl Fn(&T, &T),
) -> Vec<usize> {
    let mut indexed: Vec<(usize, usize)> = items
        .iter()
        .enumerate()
        .map(|(seq, item)| (key_fn(item), seq))
        .collect();
    indexed.sort_unstable();

    let mut winners = Vec::with_capacity(indexed.len());
    for group in indexed.chunk_by(|a, b| a.0 == b.0) {
        let first = &items[group[0].1];
        for &(_, seq) in &group[1..] {
            validate_fn(first, &items[seq]);
        }
        winners.push(group[group.len() - 1].1);
    }
    winners
}

static PATCH_WRITER: Mutex<()> = Mutex::new(());
static WRITER_TASK: AtomicUsize = AtomicUsize::new(0);

/// Serialized writer token proving caller context was validated and `PATCH_WRITER` is held.
pub(crate) struct PatchWriterGuard {
    _lock: MutexGuard<'static, ()>,
}

impl Drop for PatchWriterGuard {
    fn drop(&mut self) {
        WRITER_TASK.store(0, Ordering::Release);
    }
}

/// Validates caller context and acquires exclusive runtime patching ownership.
fn lock_patch_writer() -> PatchWriterGuard {
    assert!(
        !crate::IN_BOOTSTRAP_CONTEXT.load(Ordering::Relaxed) && smp::IPI_SENDER.get().is_some(),
        "code_patch::apply_patches called before bootstrap and SMP initialization completed"
    );
    task::atomic_mode::might_sleep();
    assert!(
        InterruptLevel::current().is_task_context(),
        "code_patch::apply_patches called from interrupt context"
    );
    let current_task =
        task::Task::current().expect("code_patch::apply_patches called without a current task");
    let task_addr = ptr::from_ref(&*current_task) as usize;
    assert!(
        WRITER_TASK.load(Ordering::Acquire) != task_addr,
        "reentrant code_patch::apply_patches call from active writer task"
    );
    let lock = PATCH_WRITER.lock();
    WRITER_TASK.store(task_addr, Ordering::Release);
    PatchWriterGuard { _lock: lock }
}

#[cfg(all(ktest, target_arch = "x86_64"))]
pub(crate) use test::WorkerJoinGuard;

#[cfg(all(ktest, target_arch = "x86_64"))]
pub(crate) fn lock_patch_writer_for_test() -> PatchWriterGuard {
    lock_patch_writer()
}
