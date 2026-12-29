/* SPDX-License-Identifier: MPL-2.0 */

.text
.code64

/* Boot sequence slot exercises: growing, clearing (`repl_len = 0`), and unselected. */
.global ostd_code_patch_test_boot_seq_asm
.type ostd_code_patch_test_boot_seq_asm, @function
ostd_code_patch_test_boot_seq_asm:
    OSTD_CODE_PATCH_SEQUENCE_SLOT "mov eax, 1", "mov eax, 0x12345678; add eax, 1", {boot_seq_grow_tag}
    OSTD_CODE_PATCH_SEQUENCE_SLOT "lfence", "", {boot_seq_clear_tag}
    OSTD_CODE_PATCH_SEQUENCE_SLOT "add eax, 2", "add eax, 99", {boot_seq_unselected_tag}
    ret
.size ostd_code_patch_test_boot_seq_asm, .-ostd_code_patch_test_boot_seq_asm

/* Place a 5-byte branch slot straddling a 64-byte cache-line boundary (offset 62..67). */
.balign 64
.skip 62, 0x90
.global ostd_code_patch_test_straddling_branch
.type ostd_code_patch_test_straddling_branch, @function
ostd_code_patch_test_straddling_branch:
    OSTD_CODE_PATCH_BRANCH_SLOT .Lostd_code_patch_straddling_taken, {straddle_tag}
    mov eax, 1
    ret
.Lostd_code_patch_straddling_taken:
    mov eax, 42
    ret
.size ostd_code_patch_test_straddling_branch, .-ostd_code_patch_test_straddling_branch

.purgem OSTD_CODE_PATCH_SEQUENCE_SLOT
.purgem OSTD_CODE_PATCH_BRANCH_SLOT
