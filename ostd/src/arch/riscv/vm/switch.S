// SPDX-License-Identifier: MPL-2.0

.equ XLENB, 8
.macro LOAD_SP a1, a2
    ld \a1, \a2*XLENB(sp)
.endm
.macro STORE_SP a1, a2
    sd \a1, \a2*XLENB(sp)
.endm

/*
 * Host stack frame layout (word indices, sp-relative):
 *   0  : ra
 *   1  : original sp
 *   2  : gp
 *   3  : tp
 *   4-15 : s0-s11
 *   16-22: a1-a7
 *   23 : sstatus (Host)
 *   24 : stvec   (Host)
 *   25 : sscratch(Host)
 *   26 : scounteren (Host)
 *   27 : senvcfg    (Host)
 *   28 : hstatus    (Host)
 *   29 : VcpuArchState*
 *   30 : tmp_a0  (Guest exit: spill Guest a0)
 *   31 : tmp_t0  (Guest exit: spill Guest t0)
 *   32-33 : padding (16-byte alignment)
 * a0 and t0-t6 are not saved as Host state:
 *   - a0 is preserved via HOST_VCPU_PTR;
 *   - t0-t6 are caller-saved and only used as scratch in Host code.
 */
.equ HOST_RA,          0
.equ HOST_SP,          1
.equ HOST_GP,          2
.equ HOST_TP,          3
.equ HOST_S0,          4
.equ HOST_S1,          5
.equ HOST_S2,          6
.equ HOST_S3,          7
.equ HOST_S4,          8
.equ HOST_S5,          9
.equ HOST_S6,          10
.equ HOST_S7,          11
.equ HOST_S8,          12
.equ HOST_S9,          13
.equ HOST_S10,         14
.equ HOST_S11,         15
.equ HOST_A1,          16
.equ HOST_A2,          17
.equ HOST_A3,          18
.equ HOST_A4,          19
.equ HOST_A5,          20
.equ HOST_A6,          21
.equ HOST_A7,          22
.equ HOST_SSTATUS,     23
.equ HOST_STVEC,       24
.equ HOST_SSCRATCH,    25
.equ HOST_SCOUNTEREN,  26
.equ HOST_SENVCFG,     27
.equ HOST_HSTATUS,     28
.equ HOST_VCPU_PTR,    29
.equ HOST_TMP_A0,      30
.equ HOST_TMP_T0,      31
.equ HOST_FRAME_SIZE,  34 * XLENB

.macro SAVE_HOST_GPRS
    /* Allocate Host stack frame and save Host GPRs */
    addi sp, sp, -HOST_FRAME_SIZE
    STORE_SP ra, HOST_RA
    addi t0, sp, HOST_FRAME_SIZE
    STORE_SP t0, HOST_SP
    STORE_SP gp, HOST_GP
    STORE_SP tp, HOST_TP
    STORE_SP s0, HOST_S0
    STORE_SP s1, HOST_S1
    STORE_SP s2, HOST_S2
    STORE_SP s3, HOST_S3
    STORE_SP s4, HOST_S4
    STORE_SP s5, HOST_S5
    STORE_SP s6, HOST_S6
    STORE_SP s7, HOST_S7
    STORE_SP s8, HOST_S8
    STORE_SP s9, HOST_S9
    STORE_SP s10, HOST_S10
    STORE_SP s11, HOST_S11
    STORE_SP a1, HOST_A1
    STORE_SP a2, HOST_A2
    STORE_SP a3, HOST_A3
    STORE_SP a4, HOST_A4
    STORE_SP a5, HOST_A5
    STORE_SP a6, HOST_A6
    STORE_SP a7, HOST_A7
    /* a0 still holds VcpuArchState*; save it for the return path */
    STORE_SP a0, HOST_VCPU_PTR
.endm

.macro SAVE_HOST_AND_RESTORE_GUEST_CSRS __return_addr
    /* Save Host CSRs to Host stack frame */
    csrr t0, sstatus
    STORE_SP t0, HOST_SSTATUS
    csrr t0, stvec
    STORE_SP t0, HOST_STVEC
    csrr t0, sscratch
    STORE_SP t0, HOST_SSCRATCH
    csrr t0, scounteren
    STORE_SP t0, HOST_SCOUNTEREN
    csrr t0, senvcfg
    STORE_SP t0, HOST_SENVCFG
    csrr t0, hstatus
    STORE_SP t0, HOST_HSTATUS

    /* Load Guest CSRs */
    ld t0, (VCPU_GUEST_SSTATUS)(a0)
    la t1, \__return_addr
    ld t2, (VCPU_GUEST_SEPC)(a0)

    /* Restore Guest SSTATUS */
    csrw sstatus, t0

    /* Change STVEC to return path */
    csrw stvec, t1

    /* Restore Guest SEPC */
    csrw sepc, t2

    /* Restore Guest scounteren / senvcfg / hstatus */
    ld t0, (VCPU_GUEST_SCOUNTEREN)(a0)
    csrw scounteren, t0
    ld t0, (VCPU_GUEST_SENVCFG)(a0)
    csrw senvcfg, t0
    ld t0, (VCPU_GUEST_HSTATUS)(a0)
    csrw hstatus, t0

    /* sscratch = Host stack frame pointer (anchor for the return path) */
    csrw sscratch, sp
.endm

.macro RESTORE_GUEST_GPRS
    /* Restore Guest GPRs (except A0) */
    ld ra, (VCPU_GUEST_RA)(a0)
    ld sp, (VCPU_GUEST_SP)(a0)
    ld gp, (VCPU_GUEST_GP)(a0)
    ld tp, (VCPU_GUEST_TP)(a0)
    ld t0, (VCPU_GUEST_T0)(a0)
    ld t1, (VCPU_GUEST_T1)(a0)
    ld t2, (VCPU_GUEST_T2)(a0)
    ld s0, (VCPU_GUEST_S0)(a0)
    ld s1, (VCPU_GUEST_S1)(a0)
    ld a1, (VCPU_GUEST_A1)(a0)
    ld a2, (VCPU_GUEST_A2)(a0)
    ld a3, (VCPU_GUEST_A3)(a0)
    ld a4, (VCPU_GUEST_A4)(a0)
    ld a5, (VCPU_GUEST_A5)(a0)
    ld a6, (VCPU_GUEST_A6)(a0)
    ld a7, (VCPU_GUEST_A7)(a0)
    ld s2, (VCPU_GUEST_S2)(a0)
    ld s3, (VCPU_GUEST_S3)(a0)
    ld s4, (VCPU_GUEST_S4)(a0)
    ld s5, (VCPU_GUEST_S5)(a0)
    ld s6, (VCPU_GUEST_S6)(a0)
    ld s7, (VCPU_GUEST_S7)(a0)
    ld s8, (VCPU_GUEST_S8)(a0)
    ld s9, (VCPU_GUEST_S9)(a0)
    ld s10, (VCPU_GUEST_S10)(a0)
    ld s11, (VCPU_GUEST_S11)(a0)
    ld t3, (VCPU_GUEST_T3)(a0)
    ld t4, (VCPU_GUEST_T4)(a0)
    ld t5, (VCPU_GUEST_T5)(a0)
    ld t6, (VCPU_GUEST_T6)(a0)

    /* Restore Guest A0 */
    ld a0, (VCPU_GUEST_A0)(a0)
.endm

.macro SAVE_GUEST_GPRS_AND_CSRS
    /* Entry: sp = Guest sp, sscratch = Host frame, a0 = Guest a0 */
    /* sp = Host frame, sscratch = Guest sp */
    csrrw sp, sscratch, sp

    /* Spill Guest a0 and Guest t0 to Host frame scratch */
    STORE_SP a0, HOST_TMP_A0
    STORE_SP t0, HOST_TMP_T0

    /* Recover VcpuArchState* from the Host stack frame */
    LOAD_SP a0, HOST_VCPU_PTR

    /* Save Guest sp (still in sscratch) */
    csrr t0, sscratch
    sd t0, (VCPU_GUEST_SP)(a0)

    /* Save Guest a0 */
    LOAD_SP t0, HOST_TMP_A0
    sd t0, (VCPU_GUEST_A0)(a0)

    /* Save Guest t0 */
    LOAD_SP t0, HOST_TMP_T0
    sd t0, (VCPU_GUEST_T0)(a0)

    /* Save remaining Guest GPRs */
    sd ra, (VCPU_GUEST_RA)(a0)
    sd gp, (VCPU_GUEST_GP)(a0)
    sd tp, (VCPU_GUEST_TP)(a0)
    sd t1, (VCPU_GUEST_T1)(a0)
    sd t2, (VCPU_GUEST_T2)(a0)
    sd s0, (VCPU_GUEST_S0)(a0)
    sd s1, (VCPU_GUEST_S1)(a0)
    sd a1, (VCPU_GUEST_A1)(a0)
    sd a2, (VCPU_GUEST_A2)(a0)
    sd a3, (VCPU_GUEST_A3)(a0)
    sd a4, (VCPU_GUEST_A4)(a0)
    sd a5, (VCPU_GUEST_A5)(a0)
    sd a6, (VCPU_GUEST_A6)(a0)
    sd a7, (VCPU_GUEST_A7)(a0)
    sd s2, (VCPU_GUEST_S2)(a0)
    sd s3, (VCPU_GUEST_S3)(a0)
    sd s4, (VCPU_GUEST_S4)(a0)
    sd s5, (VCPU_GUEST_S5)(a0)
    sd s6, (VCPU_GUEST_S6)(a0)
    sd s7, (VCPU_GUEST_S7)(a0)
    sd s8, (VCPU_GUEST_S8)(a0)
    sd s9, (VCPU_GUEST_S9)(a0)
    sd s10, (VCPU_GUEST_S10)(a0)
    sd s11, (VCPU_GUEST_S11)(a0)
    sd t3, (VCPU_GUEST_T3)(a0)
    sd t4, (VCPU_GUEST_T4)(a0)
    sd t5, (VCPU_GUEST_T5)(a0)
    sd t6, (VCPU_GUEST_T6)(a0)

    /* Save Guest CSRs */
    csrr t0, sstatus
    sd t0, (VCPU_GUEST_SSTATUS)(a0)
    csrr t0, sepc
    sd t0, (VCPU_GUEST_SEPC)(a0)
    csrr t0, scounteren
    sd t0, (VCPU_GUEST_SCOUNTEREN)(a0)
    csrr t0, senvcfg
    sd t0, (VCPU_GUEST_SENVCFG)(a0)
    csrr t0, hstatus
    sd t0, (VCPU_GUEST_HSTATUS)(a0)
.endm

.macro RESTORE_HOST_CSRS_AND_GPRS
    /* Restore Host CSRs from the Host stack frame */
    LOAD_SP t0, HOST_SSTATUS
    csrw sstatus, t0
    LOAD_SP t0, HOST_STVEC
    csrw stvec, t0
    LOAD_SP t0, HOST_SSCRATCH
    csrw sscratch, t0
    LOAD_SP t0, HOST_SCOUNTEREN
    csrw scounteren, t0
    LOAD_SP t0, HOST_SENVCFG
    csrw senvcfg, t0
    LOAD_SP t0, HOST_HSTATUS
    csrw hstatus, t0

    LOAD_SP ra, HOST_RA
    LOAD_SP gp, HOST_GP
    LOAD_SP tp, HOST_TP
    LOAD_SP s0, HOST_S0
    LOAD_SP s1, HOST_S1
    LOAD_SP s2, HOST_S2
    LOAD_SP s3, HOST_S3
    LOAD_SP s4, HOST_S4
    LOAD_SP s5, HOST_S5
    LOAD_SP s6, HOST_S6
    LOAD_SP s7, HOST_S7
    LOAD_SP s8, HOST_S8
    LOAD_SP s9, HOST_S9
    LOAD_SP s10, HOST_S10
    LOAD_SP s11, HOST_S11
    LOAD_SP a1, HOST_A1
    LOAD_SP a2, HOST_A2
    LOAD_SP a3, HOST_A3
    LOAD_SP a4, HOST_A4
    LOAD_SP a5, HOST_A5
    LOAD_SP a6, HOST_A6
    LOAD_SP a7, HOST_A7
    /* Restore original Host sp last */
    LOAD_SP sp, HOST_SP
.endm

.text
.altmacro
.option norelax

/*
 * Parameters:
 * A0 <= Pointer to struct VcpuArchState
 */
.global __riscv_switch_to_guest
.type __riscv_switch_to_guest, @function
.balign 4
__riscv_switch_to_guest:

    SAVE_HOST_GPRS

    SAVE_HOST_AND_RESTORE_GUEST_CSRS .Lreturn_from_guest

    RESTORE_GUEST_GPRS

    /* Resume Guest using SRET */
    sret

    /* Now we back to Host */
.balign 4

.Lreturn_from_guest:

    SAVE_GUEST_GPRS_AND_CSRS

    RESTORE_HOST_CSRS_AND_GPRS

    /* Return to rust code; a0 still holds VcpuArchState* */
    ret
.size __riscv_switch_to_guest, .-__riscv_switch_to_guest
