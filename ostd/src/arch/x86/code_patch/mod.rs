// SPDX-License-Identifier: MPL-2.0

//! Hardware instruction-patching backend for [`crate::code_patch`] on `x86_64`.

// Set this module's log prefix for `ostd::log`.
macro_rules! __log_prefix {
    () => {
        "code_patch: "
    };
}

mod boot;
mod encoding;
pub(crate) mod macros;
mod runtime;
mod slot;
#[cfg(ktest)]
mod test;

use alloc::vec::Vec;
use core::{
    ptr,
    sync::atomic::{self, Ordering},
};

#[cfg(ktest)]
pub(super) use test::stage_boot_test_patches;

use crate::code_patch::{CodePatch, PatchWriterGuard, StaticBranchHandle};

const CONTROL_SLOT_LEN: usize = 5;

/// Sealed inner storage for [`define_static_branch!`](crate::define_static_branch) keys.
///
/// 2-byte alignment reserves bit 0 of the key address to encode per-site polarity
/// (`is_enabled_likely` vs `is_enabled_unlikely`) inside `.code_patch_branches`.
#[doc(hidden)]
#[repr(align(2))]
pub struct __StaticBranchInner {
    _tag: u8,
}

impl __StaticBranchInner {
    /// Creates the `x86_64` static-branch inner storage.
    ///
    /// # Safety
    ///
    /// Must only be invoked by [`define_static_branch!`](crate::define_static_branch)
    /// to initialize its unique key static.
    #[inline]
    pub const unsafe fn __new(init: bool) -> Self {
        let _ = init;
        Self { _tag: 0 }
    }

    #[inline]
    pub const fn __handle(&'static self) -> StaticBranchHandle {
        StaticBranchHandle::new(self)
    }

    #[inline]
    pub(crate) const fn patch(&'static self, enabled: bool) -> Patch {
        Patch::Branch {
            tag: ptr::from_ref(self).cast::<()>(),
            enabled,
        }
    }
}

/// Sealed inner storage for [`define_static_call!`](crate::define_static_call) keys.
#[doc(hidden)]
pub struct __StaticCallInner<FnPtr> {
    slot_fn: FnPtr,
    slot_addr: *const (),
}

// SAFETY: `slot_addr` points to a permanent `'static` 5-byte trampoline in `.text`
// and is never dereferenced through `__StaticCallInner`.
unsafe impl<FnPtr: Send> Send for __StaticCallInner<FnPtr> {}

// SAFETY: Same as `Send` above.
unsafe impl<FnPtr: Sync> Sync for __StaticCallInner<FnPtr> {}

impl<FnPtr> __StaticCallInner<FnPtr> {
    /// Creates the `x86_64` static-call inner storage.
    ///
    /// # Safety
    ///
    /// `slot_fn` must be the dedicated 5-byte naked `JMP rel32` trampoline emitted by
    /// [`define_static_call!`](crate::define_static_call), and `slot_addr` must equal
    /// `slot_fn as *const ()`.
    #[inline]
    pub const unsafe fn __new(slot_fn: FnPtr, slot_addr: *const ()) -> Self {
        Self { slot_fn, slot_addr }
    }

    #[inline(always)]
    pub fn __slot_fn(&self) -> FnPtr
    where
        FnPtr: Copy,
    {
        self.slot_fn
    }

    /// Builds a [`CodePatch`] retargeting this static call's 5-byte trampoline to `target`.
    ///
    /// # Safety
    ///
    /// `target` must be an `extern "C-unwind"` shim matching `FnPtr`.
    #[inline]
    pub const unsafe fn __update_patch(&'static self, target: *const ()) -> CodePatch {
        CodePatch::from_backend(Patch::Call {
            slot: self.slot_addr,
            target,
        })
    }
}

/// Hardware backend descriptor stored inside [`CodePatch`].
///
/// Resolved lazily into [`SlotPatch`] records when [`apply_patches`] or
/// [`apply_boot_patches`] runs, keeping all `*_patch()` constructors `const fn`
/// and allocation-free.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Patch {
    Branch { tag: *const (), enabled: bool },
    Call { slot: *const (), target: *const () },
    Sequence { tag: *const () },
}

impl PartialEq for Patch {
    fn eq(&self, other: &Self) -> bool {
        match (*self, *other) {
            (
                Self::Branch {
                    tag: t1,
                    enabled: e1,
                },
                Self::Branch {
                    tag: t2,
                    enabled: e2,
                },
            ) => ptr::eq(t1, t2) && e1 == e2,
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
            (Self::Sequence { tag: t1 }, Self::Sequence { tag: t2 }) => ptr::eq(t1, t2),
            _ => false,
        }
    }
}

impl Eq for Patch {}

// SAFETY: All raw pointers identify permanent `'static` patch keys, jump slots,
// or target shims in the kernel image and are only converted to addresses when
// resolving slots; none are dereferenced through `Patch`.
unsafe impl Send for Patch {}

// SAFETY: Same as `Send` above.
unsafe impl Sync for Patch {}

impl Patch {
    #[cfg_attr(not(ktest), expect(dead_code))]
    #[inline]
    pub(crate) const fn sequence(tag: *const ()) -> Self {
        Self::Sequence { tag }
    }

    fn resolve_into(self, phase: PatchPhase, out: &mut Vec<SlotPatch>) {
        match self {
            Self::Branch { tag, enabled } => {
                for slot in slot::branch_slots_for_tag(tag as usize) {
                    let patch = if enabled == slot.is_likely() {
                        slot.nop_patch()
                    } else {
                        slot.jump_patch()
                    };
                    out.push(patch);
                }
            }
            Self::Call { slot, target } => {
                out.push(jump_slot_patch(slot as usize, target as usize));
            }
            Self::Sequence { tag } => {
                assert_eq!(
                    phase,
                    PatchPhase::Boot,
                    "boot-only sequence patch cannot be applied at runtime"
                );
                let tag_addr = tag as usize;
                for slot in slot::sequence_slots()
                    .iter()
                    .filter(|s| s.tag() == tag_addr)
                {
                    out.push(slot.replace_patch());
                }
            }
        }
    }
}

/// Applies runtime `patches` across all online CPUs while holding `writer`.
pub(crate) fn apply_patches(patches: &[CodePatch], writer: &PatchWriterGuard) {
    let slot_patches = resolve_all(patches, PatchPhase::Runtime);
    if slot_patches.is_empty() {
        return;
    }
    // SAFETY: Every `SlotPatch` was resolved from a validated `CodePatch` (`BranchSlot`
    // or dedicated 5-byte static-call trampoline) outside trap entry, IPI dispatch, and
    // the runtime patcher, and `writer` guarantees sleepable task context and serialization.
    unsafe { runtime::apply_runtime_slot_patches(&slot_patches, writer) };
}

/// Applies boot-phase `patches` on the BSP before APs start.
///
/// # Safety
///
/// Upheld by [`crate::code_patch::apply_boot_patches`].
pub(crate) unsafe fn apply_boot_patches(patches: &[CodePatch]) {
    let slot_patches = resolve_all(patches, PatchPhase::Boot);
    // SAFETY: Boot timing and unreachability are upheld by the caller, and every
    // `SlotPatch` was resolved from a validated `CodePatch` targeting compile-time-emitted
    // `.text` slots with sound replacement bytes.
    unsafe { boot::apply_boot_slot_patches(&slot_patches) };
}

/// Patching phase controlling slot-length and boot-only sequence validation rules.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PatchPhase {
    /// BSP boot initialization before APs start (allows variable-length sequences).
    Boot,
    /// Multi-CPU runtime patching (restricted to 5-byte control slots).
    Runtime,
}

/// Target instruction bytes for a single slot in kernel `.text`.
#[derive(Clone, Debug, Eq, PartialEq)]
struct SlotPatch {
    addr: usize,
    bytes: Vec<u8>,
}

fn resolve_all(patches: &[CodePatch], phase: PatchPhase) -> Vec<SlotPatch> {
    let mut slot_patches = Vec::with_capacity(patches.len());
    for patch in patches {
        patch.into_backend().resolve_into(phase, &mut slot_patches);
    }
    slot_patches
}

fn jump_slot_patch(slot_addr: usize, target_addr: usize) -> SlotPatch {
    SlotPatch {
        addr: slot_addr,
        bytes: encoding::encode_jump(slot_addr, target_addr).to_vec(),
    }
}

fn prepare_sorted_slot_patches(slot_patches: &[SlotPatch], phase: PatchPhase) -> Vec<&SlotPatch> {
    for patch in slot_patches {
        assert!(!patch.bytes.is_empty(), "empty code-patch slot payload");
        if phase == PatchPhase::Runtime {
            assert_eq!(
                patch.bytes.len(),
                CONTROL_SLOT_LEN,
                "runtime control slot must be 5 bytes"
            );
        }
        patch
            .addr
            .checked_add(patch.bytes.len())
            .expect("code-patch slot end address overflow");
    }

    let winners = crate::code_patch::last_by_key(
        slot_patches,
        |patch| patch.addr,
        |first, next| {
            assert_eq!(
                first.bytes.len(),
                next.bytes.len(),
                "overlapping code-patch slots with mismatched lengths at {:#x}",
                first.addr
            );
        },
    );
    let merged: Vec<&SlotPatch> = winners.into_iter().map(|seq| &slot_patches[seq]).collect();

    for pair in merged.windows(2) {
        let first_end = pair[0].addr + pair[0].bytes.len();
        assert!(
            first_end <= pair[1].addr,
            "overlapping code-patch slots at {:#x}..{:#x} and {:#x}",
            pair[0].addr,
            first_end,
            pair[1].addr
        );
    }
    merged
}

/// Returns whether the live bytes at `patch.addr` already match `patch.bytes`.
///
/// # Safety
///
/// `patch.addr..patch.addr + patch.bytes.len()` must be a valid readable `.text`
/// slot and no concurrent writer may modify those bytes.
unsafe fn is_slot_already_patched(patch: &SlotPatch) -> bool {
    patch
        .bytes
        .iter()
        .enumerate()
        .all(|(offset, &target_byte)| {
            // SAFETY: Upheld by the caller.
            unsafe { ((patch.addr + offset) as *const u8).read_volatile() == target_byte }
        })
}

#[inline(never)]
fn serialize_local_pipeline() {
    // Intel SDM Vol. 3A, "Handling Self- and Cross-Modifying Code": serialize fetch/decode.
    atomic::compiler_fence(Ordering::SeqCst);
    core::arch::x86_64::__cpuid(0);
    atomic::compiler_fence(Ordering::SeqCst);
}
