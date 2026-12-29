/* SPDX-License-Identifier: MPL-2.0 */

/* Per-mechanism `.code_patch_*` assembly macros for OSTD `.S` files.
 * Include in `global_asm!` and `.purgem` both macros afterwards.
 */
.macro OSTD_CODE_PATCH_SEQUENCE_SLOT old:req, new, tag:req
.Lostd_cp_seq_old_\@:
    \old
.Lostd_cp_seq_old_end_\@:
    .pushsection .code_patch_replacements,"ax",@progbits
    .code64

.Lostd_cp_seq_new_\@:
    \new
.Lostd_cp_seq_new_end_\@:
    .popsection

    .set .Lostd_cp_seq_old_len_\@, .Lostd_cp_seq_old_end_\@ - .Lostd_cp_seq_old_\@
    .set .Lostd_cp_seq_new_len_\@, .Lostd_cp_seq_new_end_\@ - .Lostd_cp_seq_new_\@
    .set .Lostd_cp_seq_growth_\@, .Lostd_cp_seq_new_len_\@ - .Lostd_cp_seq_old_len_\@
    .skip -(.Lostd_cp_seq_growth_\@ > 0) * .Lostd_cp_seq_growth_\@, 0x90
.Lostd_cp_seq_slot_end_\@:
    .set .Lostd_cp_seq_slot_len_\@, .Lostd_cp_seq_slot_end_\@ - .Lostd_cp_seq_old_\@

    .pushsection .code_patch_sequences,"a",@progbits
    .balign 4
    .long .Lostd_cp_seq_old_\@ - .
    .long .Lostd_cp_seq_new_\@ - .
    .long \tag - .
    .byte .Lostd_cp_seq_slot_len_\@, .Lostd_cp_seq_new_len_\@
    .zero 2
    .org . + ((.Lostd_cp_seq_slot_len_\@ == 0) | (.Lostd_cp_seq_slot_len_\@ > 255))
    .popsection
.endm

.macro OSTD_CODE_PATCH_BRANCH_SLOT destination:req, tag:req, likely=0
.Lostd_cp_branch_\@:
    .byte 0x0f, 0x1f, 0x44, 0x00, 0x00
    .pushsection .code_patch_branches,"a",@progbits
    .balign 4
    .long .Lostd_cp_branch_\@ - .
    .long \destination - .
    .long \tag + \likely - .
    .popsection
.endm
