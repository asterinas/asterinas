// SPDX-License-Identifier: MPL-2.0

//! Read-only ELF slot tables (`.code_patch_branches`, `.code_patch_sequences`)
//! and sorted tag lookup for `x86_64` instruction patching.

use alloc::vec::Vec;
use core::{mem::offset_of, ptr};

use spin::Once;

use super::{SlotPatch, encoding};

const BRANCH_TAG_LIKELY_BIT: usize = 1;
const NOP_BYTE: u8 = 0x90;

/// A read-only 12-byte record in `.code_patch_branches` describing a static-branch slot.
///
/// Bit 0 of the resolved `tag_offset` address encodes per-site polarity (`1` for
/// `is_enabled_likely`, `0` for `is_enabled_unlikely`), relying on 2-byte alignment
/// of branch key statics.
///
/// Intentionally neither `Copy` nor `Clone` so self-relative offsets are always
/// evaluated at its linked `.rodata` address.
#[repr(C)]
pub(super) struct BranchSlot {
    slot_offset: i32,
    dest_offset: i32,
    tag_offset: i32,
}

const _: () = {
    assert!(size_of::<BranchSlot>() == 12);
    assert!(align_of::<BranchSlot>() == 4);
    assert!(offset_of!(BranchSlot, slot_offset) == 0);
    assert!(offset_of!(BranchSlot, dest_offset) == 4);
    assert!(offset_of!(BranchSlot, tag_offset) == 8);
};

impl BranchSlot {
    pub(super) fn tag(&self) -> usize {
        self.raw_tag() & !BRANCH_TAG_LIKELY_BIT
    }

    pub(super) fn is_likely(&self) -> bool {
        (self.raw_tag() & BRANCH_TAG_LIKELY_BIT) != 0
    }

    pub(super) fn nop_patch(&self) -> SlotPatch {
        SlotPatch {
            addr: self.addr(),
            bytes: encoding::CONTROL_NOP.to_vec(),
        }
    }

    pub(super) fn jump_patch(&self) -> SlotPatch {
        super::jump_slot_patch(self.addr(), self.dest())
    }

    fn raw_tag(&self) -> usize {
        resolve_relative(&self.tag_offset)
    }

    fn addr(&self) -> usize {
        resolve_relative(&self.slot_offset)
    }

    fn dest(&self) -> usize {
        resolve_relative(&self.dest_offset)
    }
}

/// A read-only 16-byte record in `.code_patch_sequences` describing a boot-time sequence slot.
///
/// Intentionally neither `Copy` nor `Clone` so self-relative offsets are always
/// evaluated at its linked `.rodata` address.
#[repr(C)]
pub(super) struct SequenceSlot {
    slot_offset: i32,
    repl_offset: i32,
    tag_offset: i32,
    slot_len: u8,
    repl_len: u8,
}

const _: () = {
    assert!(size_of::<SequenceSlot>() == 16);
    assert!(align_of::<SequenceSlot>() == 4);
    assert!(offset_of!(SequenceSlot, slot_offset) == 0);
    assert!(offset_of!(SequenceSlot, repl_offset) == 4);
    assert!(offset_of!(SequenceSlot, tag_offset) == 8);
    assert!(offset_of!(SequenceSlot, slot_len) == 12);
    assert!(offset_of!(SequenceSlot, repl_len) == 13);
};

impl SequenceSlot {
    pub(super) fn tag(&self) -> usize {
        resolve_relative(&self.tag_offset)
    }

    #[cfg(ktest)]
    pub(super) fn slot_len(&self) -> u8 {
        self.slot_len
    }

    #[cfg(ktest)]
    pub(super) fn repl_len(&self) -> u8 {
        self.repl_len
    }

    pub(super) fn replace_patch(&self) -> SlotPatch {
        let addr = self.addr();
        let repl_addr = self.repl();
        let slot_len = usize::from(self.slot_len);
        let repl_len = usize::from(self.repl_len);
        debug_assert!(slot_len > 0 && repl_len <= slot_len);

        let mut bytes = Vec::with_capacity(slot_len);
        // SAFETY: `SequenceSlot` records are emitted exclusively by the boot-sequence
        // macros, which place `[repl_addr, repl_addr + repl_len)` inside permanently
        // mapped read-only `.code_patch_replacements` with `1 <= slot_len <= 255` and
        // `repl_len <= slot_len`.
        let repl_slice = unsafe { core::slice::from_raw_parts(repl_addr as *const u8, repl_len) };
        bytes.extend_from_slice(repl_slice);
        bytes.resize(slot_len, NOP_BYTE);
        SlotPatch { addr, bytes }
    }

    fn addr(&self) -> usize {
        resolve_relative(&self.slot_offset)
    }

    fn repl(&self) -> usize {
        resolve_relative(&self.repl_offset)
    }
}

static BRANCH_INDEX: Once<Vec<(usize, &'static BranchSlot)>> = Once::new();

/// Returns all `.code_patch_branches` slots bound to `tag_addr`.
pub(super) fn branch_slots_for_tag(tag_addr: usize) -> impl Iterator<Item = &'static BranchSlot> {
    let by_tag = BRANCH_INDEX.call_once(|| {
        let slots = branch_slots();
        let mut entries = Vec::with_capacity(slots.len());
        for slot in slots {
            entries.push((slot.tag(), slot));
        }
        entries.sort_unstable_by_key(|&(tag, _)| tag);
        entries
    });
    let start = by_tag.partition_point(|&(tag, _)| tag < tag_addr);
    let end = by_tag.partition_point(|&(tag, _)| tag <= tag_addr);
    by_tag[start..end].iter().map(|&(_, slot)| slot)
}

pub(super) fn sequence_slots() -> &'static [SequenceSlot] {
    // SAFETY: `__code_patch_sequences_start..__code_patch_sequences_end` is a permanently
    // mapped, 4-byte-aligned read-only array of `SequenceSlot` integer records.
    unsafe {
        section_slice(
            __code_patch_sequences_start,
            __code_patch_sequences_end,
            ".code_patch_sequences",
        )
    }
}

fn branch_slots() -> &'static [BranchSlot] {
    // SAFETY: `__code_patch_branches_start..__code_patch_branches_end` is a permanently
    // mapped, 4-byte-aligned read-only array of `BranchSlot` integer records.
    unsafe {
        section_slice(
            __code_patch_branches_start,
            __code_patch_branches_end,
            ".code_patch_branches",
        )
    }
}

/// Interprets a linker-delimited read-only metadata section as a typed static slice.
///
/// # Safety
///
/// `start..end` must delimit a permanently mapped, `align_of::<T>()`-aligned
/// read-only section containing initialized `T` records.
unsafe fn section_slice<T>(
    start: unsafe extern "C" fn(),
    end: unsafe extern "C" fn(),
    name: &str,
) -> &'static [T] {
    let start = start as *const () as usize;
    let end = end as *const () as usize;
    let byte_len = end
        .checked_sub(start)
        .unwrap_or_else(|| panic!("invalid {name} section bounds"));
    assert!(
        byte_len.is_multiple_of(size_of::<T>()),
        "misaligned {name} section length"
    );
    // SAFETY: Upheld by the caller.
    unsafe { core::slice::from_raw_parts(start as *const T, byte_len / size_of::<T>()) }
}

fn resolve_relative(offset: &i32) -> usize {
    (ptr::from_ref(offset) as usize)
        .checked_add_signed(*offset as isize)
        .expect("code-patch relative offset overflow")
}

unsafe extern "C" {
    fn __code_patch_branches_start();
    fn __code_patch_branches_end();
    fn __code_patch_sequences_start();
    fn __code_patch_sequences_end();
}
