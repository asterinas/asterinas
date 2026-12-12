/* SPDX-License-Identifier: MPL-2.0 */

# The assembly half of `run_user_mode`.
#
# Read the module-level documentation of `syscall.rs` first.
# It explains the design; the comments here only explain the instructions.
#
# The file reads from top to bottom in execution order:
#
#     enter_user_mode       kernel -> user   (jumped to by `run_user_mode`)
#         ... the CPU runs user code ...
#     syscall_entry         user -> kernel   (by the `syscall` instruction)
#     user_trap_entry       user -> kernel   (by an interrupt or exception, via `trap.S`)
#     leave_user_mode       back to `run_user_mode`
#
# None of them is a function.
# Each is entered by a jump, by the CPU, or by falling through from the one above,
# and none of them calls or returns,
# so that the kernel does not disturb the return address predictions of user code.
# Each starts with a comment that states the CPU state on entry.
#
# Two memory areas are involved:
#
#  1. The user's `TrapFrame` (in its `UserContext`), which holds the user-mode registers.
#     `TSS.sp0` points to its end while the CPU is in user mode,
#     so the user-mode registers are pushed into it on the way into the kernel
#     and popped from it on the way out.
#
#         +------------+ <- TSS.sp0
#         | ss         | \
#         | rsp        |  |
#         | rflags     |  | Pushed by the CPU (interrupt or exception)
#         | cs         |  | or by `syscall_entry` (`syscall`).
#         | rip        | /
#         | error_code | Pushed by the CPU, `trap.S`, or `syscall_entry`.
#         | trap_num   | Pushed by `trap.S` or `syscall_entry`.
#         | r15        | \
#         | ...        |  | Pushed by `user_trap_entry`.
#         | rax        | /
#         +------------+ <- the user's `TrapFrame`
#
#  2. The kernel stack of the current task, which holds the suspended kernel code.
#     `TSS.sp2` points to its top while the CPU is in user mode.
#
#         | ...            | The stack frame of the caller of `run_user_mode`.
#         | rbp            | \
#         | rbx            |  | Pushed by `enter_user_mode`.
#         | resume address | /
#         +----------------+ <- TSS.sp2
#
# The CPU reads `TSS.sp0` when an interrupt or exception occurs in user mode.
# It never reads `TSS.sp1` and `TSS.sp2` because no code runs in ring 1 or ring 2.
# So `TSS.sp1` and `TSS.sp2` are used as per-CPU scratch slots.
# All three are accessed via the kernel `gs` base
# because the TSS is located at the very beginning of the CPU-local area.

.text
.code64

# Enters user mode.
#
# On entry:
#  - Jumped to by `run_user_mode`.
#  - The kernel `gs` base. Local IRQs are disabled.
#  - `rsp`: The kernel stack of the current task.
#  - `rdi`: The pointer to the user's `TrapFrame`. Its `rip` is a canonical address.
#  - `rax`: The resume address, which `leave_user_mode` jumps to after the next trap.
.global enter_user_mode
enter_user_mode:
    # Suspend the kernel code.
    #
    # Only `rbx` and `rbp` are saved here.
    # The compiler saves the other registers that it needs
    # because `run_user_mode` declares them as clobbered.
    push rbp
    push rbx
    push rax
    mov gs:[{TSS_SP2}], rsp

    # Make the next trap from user mode push the user-mode registers
    # into the user's `TrapFrame`.
    lea rax, [rdi + {TRAP_FRAME_SIZE}]
    mov gs:[{TSS_SP0}], rax

    # Load the user-mode general-purpose registers, in the order of `GeneralRegs`.
    #
    # From `swapgs` to `sysretq`/`iretq`, the CPU has the user `gs` base in kernel mode.
    # This is fine because local IRQs are disabled.
    swapgs
    mov rsp, rdi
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
    # Now `rsp` points to `trap_num`.

    # Use the fast `sysretq` if it can restore the user-mode registers exactly.
    # Otherwise, use the slow `iretq`.
    #
    # `sysretq` loads `rip` from `rcx` and `rflags` from `r11`,
    # so it clobbers `rcx` and `r11` unless they already hold these values.
    # It cannot restore RF, and it raises the single-step trap at a different time
    # than `iretq` if it restores TF.
    # It also raises #GP in kernel mode if `rcx` is not canonical,
    # which cannot happen here because `rcx` equals `rip`.
    #
    # Reference: <https://elixir.bootlin.com/linux/v6.0.9/source/arch/x86/entry/entry_64.S#L122>.
    cmp rcx, [rsp + {TRAP_NUM_TO_RIP}]
    jne enter_user_mode_via_iret
    cmp r11, [rsp + {TRAP_NUM_TO_RFLAGS}]
    jne enter_user_mode_via_iret
    test r11, {RFLAGS_RF_TF}
    jnz enter_user_mode_via_iret

    mov rsp, [rsp + {TRAP_NUM_TO_RSP}]
    sysretq

enter_user_mode_via_iret:
    # `iretq` expects `rsp` to point to `rip`.
    add rsp, {TRAP_NUM_TO_RIP}
    iretq

# Enters the kernel from user mode via the `syscall` instruction.
#
# On entry:
#  - Jumped to by the CPU (the address is in `IA32_LSTAR`).
#  - The user `gs` base. Local IRQs are disabled (`IA32_FMASK` clears IF).
#  - `rsp`: The user stack.
#  - `rcx`: The user `rip`. `r11`: The user `rflags`.
#  - The other general-purpose registers hold their user-mode values.
.global syscall_entry
syscall_entry:
    swapgs
    mov gs:[{TSS_SP1}], rsp     # Park the user `rsp`.
    mov rsp, gs:[{TSS_SP0}]     # Now `rsp` points to the end of the user's `TrapFrame`.

    # Push what the CPU and `trap.S` would push for an interrupt or exception.
    push {USER_SS}              # ss
    push gs:[{TSS_SP1}]         # rsp
    push r11                    # rflags
    push {USER_CS}              # cs
    push rcx                    # rip
    push 0                      # error_code
    push {SYSCALL_TRAP_NUM}     # trap_num

# Enters the kernel from user mode via an interrupt or exception.
#
# On entry:
#  - Jumped to by `trap.S`, or fallen through from `syscall_entry`.
#  - The kernel `gs` base. Local IRQs are disabled.
#  - `rsp`: `trap_num` in the user's `TrapFrame`. It and the fields above it are saved.
#  - All general-purpose registers hold their user-mode values.
.global user_trap_entry
user_trap_entry:
    # Save the general-purpose registers, in the reverse order of `GeneralRegs`.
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

# Resumes the kernel code suspended by `enter_user_mode`.
#
# On entry:
#  - Fallen through from `user_trap_entry`.
#  - The kernel `gs` base. Local IRQs are disabled.
#  - `rsp`: The user's `TrapFrame`, which holds all the user-mode registers.
leave_user_mode:
    mov rsp, gs:[{TSS_SP2}]
    pop rax
    pop rbx
    pop rbp
    # Jump instead of `ret`, which would pop a return address pushed by user code.
    jmp rax
