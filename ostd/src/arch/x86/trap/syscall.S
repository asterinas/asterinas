/* SPDX-License-Identifier: MPL-2.0 OR MIT
 *
 * The original source code is from [trapframe-rs](https://github.com/rcore-os/trapframe-rs),
 * which is released under the following license:
 *
 * SPDX-License-Identifier: MIT
 *
 * Copyright (c) 2020 - 2024 Runji Wang
 *
 * We make the following new changes:
 * * Skip saving/restoring the fsgsbase registers.
 * * Use new logic to determine whether to use sysret or iret.
 *
 * These changes are released under the following license:
 *
 * SPDX-License-Identifier: MPL-2.0
 */


.text
.code64

.equ SYSCALL_TSS_SP0_OFF, 4
.equ SYSCALL_TSS_SP1_OFF, 12
.equ SYSCALL_SAVED_REGS_AND_RET_SIZE, 56
.equ SYSCALL_SAVED_ARGS_SIZE, 24

# Inline `UserContext` area below `TSS.sp0`:
# - `[sp0 - SYSCALL_USER_CTX_ALIGNED_SIZE .. sp0 - USER_CTX_SIZE]`: alignment padding
# - `[sp0 - USER_CTX_SIZE .. sp0 - RAW_USER_CTX_SIZE]`: `UserContext::exception`
# - `[sp0 - RAW_USER_CTX_SIZE .. sp0]`: `RawUserContext` (hardware/syscall trap frame)
.equ SYSCALL_USER_CTX_ALIGNED_SIZE, ({USER_CTX_SIZE} + 15) & -16
.equ SYSCALL_USER_CTX_ALIGN_PAD, SYSCALL_USER_CTX_ALIGNED_SIZE - {USER_CTX_SIZE}

.global syscall_return
.type syscall_return, @function
syscall_return: # (orig_ctx: rdi, state: rsi, dispatch_fn: rdx)
    # On entry `rsp % 16 == 8`; pushing 6 callee-saved regs (48 B) and 3 args (24 B)
    # leaves `TSS.sp0` 16-byte aligned (8 + 48 + 24 = 80 B).
    push rbx
    push rbp
    push r12
    push r13
    push r14
    push r15
    push rdi
    push rdx
    push rsi

    # Copy `orig_ctx` into the inline `UserContext` area on the kernel stack so `rsp`
    # never points into caller-owned memory before leaving ring 0.
    sub rsp, SYSCALL_USER_CTX_ALIGNED_SIZE
    mov rsi, rdi
    lea rdi, [rsp + SYSCALL_USER_CTX_ALIGN_PAD]
    mov ecx, {USER_CTX_SIZE} / 8
    rep movsq

_syscall_user_return:
    # Always refresh `TSS.sp0` because `dispatch` may have been preempted or migrated.
    lea rax, [rsp + SYSCALL_USER_CTX_ALIGNED_SIZE]
    mov gs:SYSCALL_TSS_SP0_OFF, rax
    add rsp, SYSCALL_USER_CTX_ALIGNED_SIZE - {RAW_USER_CTX_SIZE}

    # Reject non-canonical `rip` before `swapgs` so `iretq` cannot fault at CPL 0 with
    # user `GS` base active; synthesize a user-mode `#GP(0)` directly instead.
    mov rax, [rsp + 17 * 8]
    mov rcx, rax
    shl rcx, 64 - {ADDRESS_WIDTH}
    sar rcx, 64 - {ADDRESS_WIDTH}
    cmp rax, rcx
    jne _syscall_non_canonical_rip

    swapgs

    pop rax
    pop rbx
    pop rcx
    pop rdx
    pop rsi
    pop rdi
    pop rbp
    pop r8
    pop r9
    pop r10
    pop r11
    pop r12
    pop r13
    pop r14
    pop r15
    # Now rsp -> [trap_num, error_code, rip, cs, rflags, rsp, ss]

    # Use `sysretq` when returning with a clean context; otherwise fall back to `iretq`.
    # Reference: <https://elixir.bootlin.com/linux/v6.0.9/source/arch/x86/entry/entry_64.S#L122>.
    # `rip` (`[rsp + 16]`) was already verified canonical above, so `rcx == [rsp + 16]`
    # guarantees `rcx` is canonical as well.
    cmp qword ptr [rsp + 16], rcx
    jne _syscall_iret

    cmp qword ptr [rsp + 32], r11
    jne _syscall_iret

    test r11, 0x10100                  # sysret requires RF and TF clear
    jnz _syscall_iret

    mov rsp, [rsp + 40]
    sysretq

_syscall_iret:
    add rsp, 16
    iretq

_syscall_non_canonical_rip:
    mov qword ptr [rsp + 15 * 8], 13   # #GP vector
    mov qword ptr [rsp + 16 * 8], 0    # error code 0
    jmp _syscall_dispatch_trap
.size syscall_return, .-syscall_return

.global syscall_entry
syscall_entry:
    swapgs
    mov gs:SYSCALL_TSS_SP1_OFF, rsp
    mov rsp, gs:SYSCALL_TSS_SP0_OFF

    push {USER_SS}
    push gs:SYSCALL_TSS_SP1_OFF
    push r11
    push {USER_CS}
    push rcx
    push 0
    push {SYSCALL_TRAPNUM}

.global trap_syscall_entry
trap_syscall_entry:
    push r15
    push r14
    push r13
    push r12
    push r11
    push r10
    push r9
    push r8
    push rbp
    push rdi
    push rsi
    push rdx
    push rcx
    push rbx
    push rax

_syscall_dispatch_trap:
    sub rsp, SYSCALL_USER_CTX_ALIGNED_SIZE - {RAW_USER_CTX_SIZE}

    # Describe `syscall_return`'s saved frame so `extern "C-unwind"` panics inside
    # `dispatch` unwind directly back to `run_user_loop`.
    .cfi_startproc
    .cfi_def_cfa rsp, SYSCALL_USER_CTX_ALIGNED_SIZE + SYSCALL_SAVED_ARGS_SIZE + SYSCALL_SAVED_REGS_AND_RET_SIZE
    .cfi_offset rip, -8
    .cfi_offset rbx, -16
    .cfi_offset rbp, -24
    .cfi_offset r12, -32
    .cfi_offset r13, -40
    .cfi_offset r14, -48
    .cfi_offset r15, -56
    lea rdi, [rsp + SYSCALL_USER_CTX_ALIGN_PAD]
    mov rsi, [rsp + SYSCALL_USER_CTX_ALIGNED_SIZE]
    call qword ptr [rsp + SYSCALL_USER_CTX_ALIGNED_SIZE + 8]
    test al, al
    jnz _syscall_user_return
    .cfi_endproc

    # Write the final inline `UserContext` back into `orig_ctx`.
    mov rdi, [rsp + SYSCALL_USER_CTX_ALIGNED_SIZE + 16]
    lea rsi, [rsp + SYSCALL_USER_CTX_ALIGN_PAD]
    mov ecx, {USER_CTX_SIZE} / 8
    rep movsq

    add rsp, SYSCALL_USER_CTX_ALIGNED_SIZE + SYSCALL_SAVED_ARGS_SIZE
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbp
    pop rbx
    ret
