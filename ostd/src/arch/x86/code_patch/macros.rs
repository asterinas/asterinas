// SPDX-License-Identifier: MPL-2.0

//! `x86_64` inline-assembly expansions for [`crate::code_patch`] and OSTD boot sequences.

/// Emits an assembly template for an automatically padded OSTD-internal boot sequence slot.
///
/// Supply `seq_tag = sym MY_SEQ` inside `core::arch::asm!` using a controller declared via
/// [`define_boot_sequence!`]. The replacement sequence must be position-independent (no
/// external relative branches, calls, or RIP-relative operands). Labels `2` through `6`
/// are reserved, and slot length must lie in `1..=255`.
#[cfg_attr(not(ktest), expect(unused_macros))]
macro_rules! sequence_asm_template {
    ($old:literal, $new:literal) => {
        concat!(
            "2:\n",
            $old,
            "\n3:\n",
            ".pushsection .code_patch_replacements,\"ax\",@progbits\n",
            ".code64\n",
            "4:\n",
            $new,
            "\n5:\n",
            ".popsection\n",
            // GNU-style comparisons yield -1 for true; pad only when `new` is longer.
            ".skip -(((5b-4b)-(3b-2b)) > 0) * ((5b-4b)-(3b-2b)), 0x90\n",
            "6:\n",
            ".pushsection .code_patch_sequences,\"a\",@progbits\n",
            ".balign 4\n",
            ".long 2b - .\n",
            ".long 4b - .\n",
            ".long {seq_tag} - .\n",
            ".byte 6b - 2b\n",
            ".byte 5b - 4b\n",
            ".zero 2\n",
            // Moving `.org` backwards (-1 for true) fails assembly on empty or >255-byte slots.
            ".org . + (((6b-2b) == 0) | ((6b-2b) > 255))\n",
            ".popsection\n",
        )
    };
}

#[cfg_attr(not(ktest), expect(unused_imports))]
pub(crate) use sequence_asm_template;

/// Defines OSTD-internal boot-only sequence patch keys on `x86_64`.
///
/// Each declared `static` is a patch key—the smallest unit OSTD controls.
/// Two declaration forms are supported:
/// - `static NAME = ("old", "new");` exports `unsafe fn emit(&self)` for
///   instruction pairs in Rust that neither explicitly nor implicitly touch
///   general-purpose/SIMD registers (e.g., barriers like `("nop", "lfence")`),
///   plus `replace_patch()`.
/// - `static NAME;` exports only `replace_patch()` for sites placed in `.S`
///   files (`OSTD_CODE_PATCH_SEQUENCE_SLOT`) or register-operand Rust `asm!`
///   blocks (`sequence_asm_template!`) where the caller declares all register
///   operands and clobbers shared by both the old and new instructions.
///
/// Each `emit()` or `.S` macro invocation emits one `1..=255`-byte slot bound
/// to that key.
/// `replace_patch()` is a `const fn` returning a `Copy` [`CodePatch`] replacing
/// every slot bound to the key with its replacement sequence (automatically
/// `0x90`-padded to match the slot length).
/// Pass it to [`code_patch::apply_boot_patches`] once on the BSP before APs
/// start.
///
/// # Examples
///
/// ```no_run
/// use crate::{arch::code_patch::macros::define_boot_sequence, code_patch};
///
/// define_boot_sequence! {
///     static PATCH_BARRIER = ("nop", "lfence");
/// }
///
/// fn speculation_barrier() {
///     // SAFETY: `nop` and `lfence` touch no registers and fall through.
///     unsafe { PATCH_BARRIER.emit(); }
/// }
///
/// # fn bsp_init() {
/// // SAFETY: Runs once on BSP before APs start.
/// unsafe {
///     code_patch::apply_boot_patches(PATCH_BARRIER.replace_patch());
/// }
/// # }
/// ```
///
/// [`CodePatch`]: crate::code_patch::CodePatch
/// [`code_patch::apply_boot_patches`]: crate::code_patch::apply_boot_patches
#[cfg_attr(not(ktest), expect(unused_macros))]
macro_rules! define_boot_sequence {
    () => {};
    (
        $(#[$($attr:tt)*])*
        $vis:vis static $name:ident = ($old:literal, $new:literal) ;
        $($rest:tt)*
    ) => {
        $crate::__code_patch_split_cfg_attrs!(
            [$(#[$($attr)*])*] [] []
            $crate::arch::code_patch::macros::define_boot_sequence,
            @define_emit [$vis] [$name] [$old] [$new]
        );
        $crate::arch::code_patch::macros::define_boot_sequence!($($rest)*);
    };
    (
        $(#[$($attr:tt)*])*
        $vis:vis static $name:ident ;
        $($rest:tt)*
    ) => {
        $crate::__code_patch_split_cfg_attrs!(
            [$(#[$($attr)*])*] [] []
            $crate::arch::code_patch::macros::define_boot_sequence,
            @define_tag [$vis] [$name]
        );
        $crate::arch::code_patch::macros::define_boot_sequence!($($rest)*);
    };
    (
        @define_emit
        [$(#[$($cfg:tt)*])*] [$(#[$($other:tt)*])*]
        [$vis:vis] [$name:ident] [$old:literal] [$new:literal]
    ) => {
        $crate::arch::code_patch::macros::define_boot_sequence!(
            @define_tag [$(#[$($cfg)*])*] [$(#[$($other)*])*] [$vis] [$name]
        );

        $(#[$($cfg)*])*
        impl $name {
            /// Emits the boot sequence slot at the call site.
            ///
            /// # Safety
            ///
            /// Both the initial and replacement instruction sequences must:
            /// - neither read nor clobber any general-purpose, SIMD, or segment register
            ///   (explicitly or implicitly, e.g., `cpuid` or `rdtsc`);
            /// - preserve the stack pointer and fall through normally to the next
            ///   instruction (no external jumps, calls, or returns);
            /// - not define numeric local labels `2` through `6` (reserved by
            ///   [`sequence_asm_template!`]) and fit in a padded slot length of `1..=255` bytes;
            /// - for the replacement sequence, be position-independent (no RIP-relative
            ///   operands or relative branches/calls outside the sequence), since its raw
            ///   bytes are copied from `.code_patch_replacements` into `.text`;
            /// - execute soundly at this site in either the initial or replaced form.
            #[allow(clippy::allow_attributes, dead_code)]
            #[inline(always)]
            $vis unsafe fn emit(&self) {
                // SAFETY: Upheld by the caller.
                unsafe {
                    ::core::arch::asm!(
                        $crate::arch::code_patch::macros::sequence_asm_template!($old, $new),
                        seq_tag = sym $name,
                    );
                }
            }
        }
    };
    (
        @define_tag
        [$(#[$($cfg:tt)*])*] [$(#[$($other:tt)*])*]
        [$vis:vis] [$name:ident]
    ) => {
        $(#[$($cfg)*])*
        #[allow(
            clippy::allow_attributes,
            clippy::upper_case_acronyms,
            non_camel_case_types,
            missing_docs
        )]
        $vis struct $name {
            _tag: u8,
        }

        $(#[$($cfg)*])*
        impl $name {
            const fn __new() -> Self {
                Self { _tag: 0 }
            }

            /// Builds a [`CodePatch`]($crate::code_patch::CodePatch)
            /// replacing all boot sequence slots bound to this key.
            #[allow(clippy::allow_attributes, dead_code)]
            #[inline]
            $vis const fn replace_patch(&'static self) -> $crate::code_patch::CodePatch {
                $crate::code_patch::CodePatch::sequence(
                    ::core::ptr::from_ref(self).cast::<()>(),
                )
            }
        }

        $(#[$($cfg)*])*
        $(#[$($other)*])*
        $vis static $name: $name = $name::__new();
    };
}

#[cfg_attr(not(ktest), expect(unused_imports))]
pub(crate) use define_boot_sequence;

#[doc(hidden)]
#[macro_export]
macro_rules! __arch_branch_slot {
    // Initial state matches the `NOP5` fast path:
    // - `false` + `unlikely`: `NOP5` = false, `JMP` = true (`tag` bit 0 = 0)
    ($tag:path, false, false) => {
        $crate::__arch_branch_slot!(@emit $tag, nop, unlikely)
    };
    // - `true` + `likely`: `NOP5` = true, `JMP` = false (`tag` bit 0 = 1)
    ($tag:path, true, true) => {
        $crate::__arch_branch_slot!(@emit $tag, nop, likely)
    };
    // Initial state is the cold path (`JMP rel32 {dest}` emitted at compile time):
    // - `false` + `likely`: `NOP5` = true, `JMP` = false (`tag` bit 0 = 1)
    ($tag:path, false, true) => {
        $crate::__arch_branch_slot!(@emit $tag, jump, likely)
    };
    // - `true` + `unlikely`: `NOP5` = false, `JMP` = true (`tag` bit 0 = 0)
    ($tag:path, true, false) => {
        $crate::__arch_branch_slot!(@emit $tag, jump, unlikely)
    };

    (@instruction nop) => { ".byte 0x0f, 0x1f, 0x44, 0x00, 0x00" };
    (@instruction jump) => { ".byte 0xe9\n.long {dest} - . - 4" };
    (@tag unlikely) => { ".long {tag} - ." };
    (@tag likely) => { ".long {tag} + 1 - ." };
    (@fast unlikely) => { false };
    (@fast likely) => { true };
    (@slow unlikely) => { true };
    (@slow likely) => { false };

    (@emit $tag:path, $op:ident, $hint:ident) => {{
        'ostd_branch_slot: {
            // SAFETY: The closed `@instruction` and `@tag` matchers emit only fixed
            // 5-byte control-slot and 12-byte `BranchSlot` templates. The `label`
            // operand exposes both control-flow edges (including RAII `Drop`
            // destructors) to the Rust compiler.
            unsafe {
                ::core::arch::asm!(
                    "2:",
                    $crate::__arch_branch_slot!(@instruction $op),
                    ".pushsection .code_patch_branches,\"a\",@progbits",
                    ".balign 4",
                    ".long 2b - .",
                    ".long {dest} - .",
                    $crate::__arch_branch_slot!(@tag $hint),
                    ".popsection",
                    tag = sym $tag,
                    dest = label {
                        break 'ostd_branch_slot $crate::__arch_branch_slot!(@slow $hint)
                    },
                    options(nostack, preserves_flags),
                );
            }
            $crate::__arch_branch_slot!(@fast $hint)
        }
    }};
}

#[doc(hidden)]
#[macro_export]
macro_rules! __arch_call_slot {
    ($dest:path) => {
        ::core::arch::naked_asm!(
            ".byte 0xe9",
            ".long {dest} - . - 4",
            dest = sym $dest,
        )
    };
}
