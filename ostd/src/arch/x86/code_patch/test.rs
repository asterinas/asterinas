// SPDX-License-Identifier: MPL-2.0

use core::{
    arch::global_asm,
    ptr,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

use super::{
    SlotPatch,
    macros::{define_boot_sequence, sequence_asm_template},
    runtime,
    slot::{self, BranchSlot, SequenceSlot},
};
use crate::{
    code_patch::{self, CodePatch},
    cpu::CpuSet,
    define_static_branch, define_static_call,
    prelude::*,
    smp,
    sync::{Mutex, WaitQueue},
    task,
};

static TEST_SERIALIZE: Mutex<()> = Mutex::new(());
static BOOT_OPS_BUILT: AtomicBool = AtomicBool::new(false);
static REMOTE_PARK_COUNT: AtomicUsize = AtomicUsize::new(0);
static TEST_REENTRANT_APPLY: AtomicBool = AtomicBool::new(false);
static YIELD_BEFORE_PARK: AtomicBool = AtomicBool::new(false);

define_boot_sequence! {
    static BOOT_SEQ_GROW;
    static BOOT_SEQ_CLEAR;
    static BOOT_SEQ_UNSELECTED;
    static BOOT_RUST_SHRINK;
    static BOOT_RUST_FENCE = ("nop", "lfence");
}

static STRADDLE_BRANCH_TAG: AtomicUsize = AtomicUsize::new(0);

define_static_branch! {
    static BOOT_BRANCH = false;
    static RUST_BRANCH = false;
}

fn boot_target_v1(x: u64) -> u64 {
    x.wrapping_add(1)
}

fn boot_target_v2(x: u64) -> u64 {
    x.wrapping_add(42)
}

define_static_call! {
    static BOOT_DISPATCH: fn(u64) -> u64 = boot_target_v1;
    static RUNTIME_DISPATCH: fn(u64) -> u64 = boot_target_v1;
}

global_asm!(
    include_str!("macros.S"),
    include_str!("test.S"),
    boot_seq_grow_tag = sym BOOT_SEQ_GROW,
    boot_seq_clear_tag = sym BOOT_SEQ_CLEAR,
    boot_seq_unselected_tag = sym BOOT_SEQ_UNSELECTED,
    straddle_tag = sym STRADDLE_BRANCH_TAG,
);

unsafe extern "C" {
    fn ostd_code_patch_test_boot_seq_asm() -> u32;
    fn ostd_code_patch_test_straddling_branch() -> u64;
}

#[inline(never)]
fn rust_boot_seq_compute(mut val: u64) -> u64 {
    // SAFETY: Shrinking sequence (`slot_len > repl_len`) updates only `inout(reg) val`.
    unsafe {
        core::arch::asm!(
            sequence_asm_template!("add {v}, 0x100", "add {v}, 7"),
            v = inout(reg) val,
            seq_tag = sym BOOT_RUST_SHRINK,
        );
    }
    // SAFETY: Unselected sequence slot preserves stack and updates only `inout(reg) val`.
    unsafe {
        core::arch::asm!(
            sequence_asm_template!("nop", "add {v}, 50"),
            v = inout(reg) val,
            seq_tag = sym BOOT_SEQ_UNSELECTED,
        );
    }
    // SAFETY: Both the initial NOP and the replacement LFENCE preserve
    // registers and the stack and fall through to the next instruction.
    unsafe {
        BOOT_RUST_FENCE.emit();
    }
    val
}

#[inline(never)]
fn boot_patched_branch(val: u64) -> u64 {
    if BOOT_BRANCH.is_enabled_likely() {
        val.wrapping_mul(2)
    } else {
        val.wrapping_add(1)
    }
}

fn find_branch_slots<T>(tag: &'static T) -> Vec<&'static BranchSlot> {
    slot::branch_slots_for_tag(ptr::from_ref(tag) as usize).collect()
}

fn find_sequence_slots<T>(tag: &'static T) -> Vec<&'static SequenceSlot> {
    let tag_addr = ptr::from_ref(tag) as usize;
    slot::sequence_slots()
        .iter()
        .filter(|s| s.tag() == tag_addr)
        .collect()
}

/// Applies runtime `ops` through the low-level x86-64 rendezvous engine for tests.
///
/// # Safety
///
/// Same as [`runtime::apply_runtime_slot_patches`], except invalid-slot panic tests may
/// pass synthetic slots that panic in `prepare_sorted_slot_patches` before any memory access.
unsafe fn apply_runtime_slots(ops: &[SlotPatch]) -> usize {
    let writer = code_patch::lock_patch_writer_for_test();
    // SAFETY: Upheld by the caller.
    unsafe { runtime::apply_runtime_slot_patches(ops, &writer) }
}

pub(in crate::arch) fn stage_boot_test_patches(patches: &mut Vec<CodePatch>) {
    // Verify initial unpatched state on the BSP before `apply_boot_patches` runs.
    // SAFETY: `ostd_code_patch_test_boot_seq_asm` is a leaf function obeying System V ABI.
    assert_eq!(unsafe { ostd_code_patch_test_boot_seq_asm() }, 3);
    assert_eq!(rust_boot_seq_compute(10), 266);
    assert_eq!(boot_patched_branch(10), 11);
    assert_eq!(BOOT_DISPATCH.call(10), 11);

    // Ensure `BOOT_RUST_SHRINK` actually exercises the shrinking (`0 < repl_len < slot_len`)
    // trailing-`0x90` padding path rather than an equal-length `imm8` encoding.
    let shrink_slots = find_sequence_slots(&BOOT_RUST_SHRINK);
    assert_eq!(shrink_slots.len(), 1);
    assert!(
        shrink_slots[0].repl_len() > 0 && shrink_slots[0].slot_len() > shrink_slots[0].repl_len()
    );

    let seq_grow = BOOT_SEQ_GROW.replace_patch();
    let seq_clear = BOOT_SEQ_CLEAR.replace_patch();
    assert_eq!(seq_grow, BOOT_SEQ_GROW.replace_patch());
    assert_ne!(seq_grow, seq_clear);

    patches.extend([
        seq_grow,
        seq_clear,
        BOOT_RUST_SHRINK.replace_patch(),
        BOOT_BRANCH.set_enabled_patch(),
        BOOT_DISPATCH.update_patch(boot_target_v2),
        BOOT_RUST_FENCE.replace_patch(),
    ]);

    BOOT_OPS_BUILT.store(true, Ordering::Release);
}

struct DropCounter<'a>(&'a AtomicUsize);

impl Drop for DropCounter<'_> {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[inline(always)]
fn inlined_rust_branch(val: u64, drops: &AtomicUsize) -> u64 {
    let _guard = DropCounter(drops);
    if RUST_BRANCH.is_enabled_unlikely() {
        return val.rotate_left(7);
    }
    val.wrapping_add(1)
}

fn build_enable_ops() -> Vec<SlotPatch> {
    let mut ops = Vec::new();
    for slot in find_branch_slots(&STRADDLE_BRANCH_TAG) {
        ops.push(slot.jump_patch());
    }
    for slot in find_branch_slots(&RUST_BRANCH) {
        ops.push(slot.jump_patch());
    }
    ops
}

fn build_disable_ops() -> Vec<SlotPatch> {
    let mut ops = Vec::new();
    for slot in find_branch_slots(&STRADDLE_BRANCH_TAG) {
        ops.push(slot.nop_patch());
    }
    for slot in find_branch_slots(&RUST_BRANCH) {
        ops.push(slot.nop_patch());
    }
    ops
}

fn verify_all_sites_exact(enabled: bool, seed: u64) {
    let drops = AtomicUsize::new(0);
    let expected_branch_fn = |v: u64| {
        if enabled {
            v.rotate_left(7)
        } else {
            v.wrapping_add(1)
        }
    };
    assert_eq!(inlined_rust_branch(seed, &drops), expected_branch_fn(seed));
    let alt_seed = seed ^ 0xabcd_1234;
    assert_eq!(
        inlined_rust_branch(alt_seed, &drops),
        expected_branch_fn(alt_seed)
    );
    assert_eq!(drops.load(Ordering::Relaxed), 2);

    // SAFETY: Assembly test leaf preserves System V ABI in both states.
    unsafe {
        assert_eq!(
            ostd_code_patch_test_straddling_branch(),
            if enabled { 42 } else { 1 }
        );
    }
}

fn are_all_sites_valid(seed: u64) -> bool {
    let drops = AtomicUsize::new(0);
    let r1 = inlined_rust_branch(seed, &drops);
    if r1 != seed.rotate_left(7) && r1 != seed.wrapping_add(1) {
        return false;
    }
    if drops.load(Ordering::Relaxed) != 1 {
        return false;
    }
    let d = RUNTIME_DISPATCH.call(seed);
    if d != seed.wrapping_add(1) && d != seed.wrapping_add(42) {
        return false;
    }
    // SAFETY: Assembly test leaf preserves System V ABI in both states.
    unsafe {
        let straddle = ostd_code_patch_test_straddling_branch();
        if straddle != 1 && straddle != 42 {
            return false;
        }
    }
    true
}

#[inline(always)]
pub(super) fn record_remote_park() {
    REMOTE_PARK_COUNT.fetch_add(1, Ordering::Relaxed);
}

pub(super) fn on_before_park_cpus() {
    if TEST_REENTRANT_APPLY.swap(false, Ordering::AcqRel) {
        let ops = build_disable_ops();
        // SAFETY: `build_disable_ops()` returns valid 5-byte test slots; this call
        // intentionally panics on reentrancy before performing any memory access.
        unsafe { apply_runtime_slots(&ops) };
    }
    if YIELD_BEFORE_PARK.load(Ordering::Relaxed) {
        task::Task::yield_now();
    }
}

struct ReentrantApplyGuard;

impl ReentrantApplyGuard {
    fn new() -> Self {
        TEST_REENTRANT_APPLY.store(true, Ordering::Release);
        Self
    }
}

impl Drop for ReentrantApplyGuard {
    fn drop(&mut self) {
        TEST_REENTRANT_APPLY.store(false, Ordering::Release);
    }
}

struct ParkYieldGuard;

impl ParkYieldGuard {
    fn new() -> Self {
        YIELD_BEFORE_PARK.store(true, Ordering::Relaxed);
        Self
    }
}

impl Drop for ParkYieldGuard {
    fn drop(&mut self) {
        YIELD_BEFORE_PARK.store(false, Ordering::Relaxed);
    }
}

fn noop_ipi_callback() {}

fn verify_boot_patched_on_cpu() {
    // SAFETY: `ostd_code_patch_test_boot_seq_asm` is a leaf function obeying System V ABI.
    assert_eq!(unsafe { ostd_code_patch_test_boot_seq_asm() }, 0x1234_567b);
    assert_eq!(rust_boot_seq_compute(10), 17);
    assert_eq!(boot_patched_branch(10), 20);
    assert_eq!(BOOT_DISPATCH.call(10), 52);
}

#[ktest]
fn unified_boot_patches_apply_sequences_and_controls_before_smp() {
    let _guard = TEST_SERIALIZE.lock();
    assert!(BOOT_OPS_BUILT.load(Ordering::Acquire));

    let cpus = CpuSet::new_full();
    smp::inter_processor_call(&cpus, verify_boot_patched_on_cpu).wait();
}

#[ktest]
fn runtime_ipi_stop_protocol_handles_straddling_slots_and_concurrent_ipis() {
    let _guard = TEST_SERIALIZE.lock();
    let nr_cpus = crate::cpu::num_cpus();

    let nr_rust_branch_slots = find_branch_slots(&RUST_BRANCH).len();
    assert!(nr_rust_branch_slots >= 2);
    let expected_changed = nr_rust_branch_slots + 1;

    verify_all_sites_exact(false, 99);
    let parks_before = REMOTE_PARK_COUNT.load(Ordering::Relaxed);

    const ROUNDS: usize = 8;
    for round in 0..ROUNDS {
        let enable = build_enable_ops();
        // SAFETY: `build_enable_ops()` yields valid 5-byte test branch slots.
        assert_eq!(unsafe { apply_runtime_slots(&enable) }, expected_changed);
        verify_all_sites_exact(true, round as u64);

        let disable = build_disable_ops();
        // SAFETY: `build_disable_ops()` yields valid 5-byte test branch slots.
        assert_eq!(unsafe { apply_runtime_slots(&disable) }, expected_changed);
        verify_all_sites_exact(false, (round as u64).wrapping_add(77));
    }

    assert_eq!(
        REMOTE_PARK_COUNT.load(Ordering::Relaxed) - parks_before,
        2 * ROUNDS * nr_cpus.saturating_sub(1)
    );

    // Concurrent SMP execution + competing cross-CPU IPIs while live patching.
    let stop = Arc::new(AtomicBool::new(false));
    let started = Arc::new((WaitQueue::new(), AtomicUsize::new(0)));
    let finished = Arc::new((WaitQueue::new(), AtomicUsize::new(0)));
    let errors = Arc::new(AtomicUsize::new(0));
    const EXEC_WORKERS: usize = 3;
    const TOTAL_WORKERS: usize = EXEC_WORKERS + 1;
    let mut join_guard = code_patch::WorkerJoinGuard::new(stop.clone(), finished.clone());

    for worker_id in 0..EXEC_WORKERS {
        let stop = stop.clone();
        let started = started.clone();
        let finished = finished.clone();
        let errors = errors.clone();
        task::TaskOptions::new(move || {
            let mut seed = (worker_id as u64 + 1).wrapping_mul(0x9e37_79b9);
            started.1.fetch_add(1, Ordering::Release);
            started.0.wake_all();
            while !stop.load(Ordering::Acquire) {
                if !are_all_sites_valid(seed) {
                    errors.fetch_add(1, Ordering::Relaxed);
                }
                seed = seed.wrapping_add(1);
                task::Task::yield_now();
            }
            finished.1.fetch_add(1, Ordering::Release);
            finished.0.wake_all();
        })
        .data(())
        .spawn()
        .unwrap();
        join_guard.add_worker();
    }

    // Competing IPI sender verifies no `CALL_QUEUES` deadlock with `park_cpu_for_patch`.
    {
        let stop = stop.clone();
        let started = started.clone();
        let finished = finished.clone();
        task::TaskOptions::new(move || {
            let all = CpuSet::new_full();
            started.1.fetch_add(1, Ordering::Release);
            started.0.wake_all();
            while !stop.load(Ordering::Acquire) {
                smp::inter_processor_call(&all, noop_ipi_callback).wait();
                task::Task::yield_now();
            }
            finished.1.fetch_add(1, Ordering::Release);
            finished.0.wake_all();
        })
        .data(())
        .spawn()
        .unwrap();
        join_guard.add_worker();
    }

    started
        .0
        .wait_until(|| (started.1.load(Ordering::Acquire) == TOTAL_WORKERS).then_some(()));

    let enable = build_enable_ops();
    let disable = build_disable_ops();
    let dispatch_v2 = RUNTIME_DISPATCH.update_patch(boot_target_v2);
    let dispatch_v1 = RUNTIME_DISPATCH.update_patch(boot_target_v1);
    for _ in 0..16 {
        // SAFETY: `enable` and `disable` target valid 5-byte test branch slots.
        unsafe { apply_runtime_slots(&enable) };
        code_patch::apply_patches(dispatch_v2);
        // SAFETY: Same as above.
        unsafe { apply_runtime_slots(&disable) };
        code_patch::apply_patches(dispatch_v1);
    }

    drop(join_guard);
    assert_eq!(errors.load(Ordering::Relaxed), 0);
    assert!(runtime::is_quiescent_for_test());
}

#[ktest]
fn last_write_wins_and_noop_skip_work_at_runtime() {
    let _guard = TEST_SERIALIZE.lock();

    let branch_slot_ref = find_branch_slots(&STRADDLE_BRANCH_TAG)[0];
    let jmp = branch_slot_ref.jump_patch();
    let nop = branch_slot_ref.nop_patch();

    // SAFETY: `nop` and `jmp` target the valid 5-byte `STRADDLE_BRANCH_TAG` test slot.
    assert_eq!(
        unsafe { apply_runtime_slots(&[nop.clone(), jmp.clone()]) },
        1
    );
    // SAFETY: Same as above.
    assert_eq!(
        unsafe { apply_runtime_slots(&[jmp.clone(), nop.clone()]) },
        1
    );

    let parks_before = REMOTE_PARK_COUNT.load(Ordering::Relaxed);
    // SAFETY: Same as above.
    assert_eq!(unsafe { apply_runtime_slots(&[jmp, nop]) }, 0);
    assert_eq!(REMOTE_PARK_COUNT.load(Ordering::Relaxed), parks_before);
    assert!(runtime::is_quiescent_for_test());
}

#[ktest]
#[should_panic(expected = "boot-only sequence patch")]
fn runtime_apply_patches_rejects_boot_sequence() {
    const SEQ_GROW_PATCH: CodePatch = BOOT_SEQ_GROW.replace_patch();
    code_patch::apply_patches(SEQ_GROW_PATCH);
}

#[ktest]
#[should_panic(expected = "runtime control slot must be 5 bytes")]
fn runtime_apply_rejects_non_control_slot() {
    let seq_slot = find_sequence_slots(&BOOT_SEQ_GROW)[0].replace_patch();
    // SAFETY: Rejected by 5-byte length validation before any memory access.
    unsafe { apply_runtime_slots(&[seq_slot]) };
}

#[ktest]
#[should_panic(expected = "overlapping code-patch slots")]
fn runtime_apply_rejects_partial_overlap() {
    let branch_slot_ref = find_branch_slots(&STRADDLE_BRANCH_TAG)[0];
    let jmp = branch_slot_ref.jump_patch();
    let nop = branch_slot_ref.nop_patch();
    let partial_overlap = SlotPatch {
        addr: jmp.addr + 2,
        bytes: nop.bytes,
    };
    // SAFETY: Rejected by overlap validation before any memory access.
    unsafe { apply_runtime_slots(&[jmp, partial_overlap]) };
}

#[ktest]
#[should_panic(expected = "might break atomic mode")]
fn runtime_apply_rejects_disabled_irqs() {
    let jmp = find_branch_slots(&STRADDLE_BRANCH_TAG)[0].jump_patch();
    let _irq_guard = crate::irq::disable_local();
    // SAFETY: Valid 5-byte test slot; rejected by context check before any memory access.
    unsafe { apply_runtime_slots(&[jmp]) };
}

#[ktest]
#[should_panic(expected = "might break atomic mode")]
fn runtime_apply_rejects_disabled_preemption() {
    let jmp = find_branch_slots(&STRADDLE_BRANCH_TAG)[0].jump_patch();
    let _preempt_guard = task::disable_preempt();
    // SAFETY: Valid 5-byte test slot; rejected by context check before any memory access.
    unsafe { apply_runtime_slots(&[jmp]) };
}

#[ktest]
#[should_panic(expected = "reentrant")]
fn runtime_apply_rejects_reentrant_call() {
    let _guard = TEST_SERIALIZE.lock();
    let disable_ops = build_disable_ops();
    // SAFETY: `build_disable_ops()` yields valid 5-byte test branch slots.
    unsafe { apply_runtime_slots(&disable_ops) };

    let _reentrant_guard = ReentrantApplyGuard::new();
    let enable_ops = build_enable_ops();
    // SAFETY: `build_enable_ops()` yields valid 5-byte test branch slots.
    unsafe { apply_runtime_slots(&enable_ops) };
}

#[ktest]
fn competing_idempotent_writers_patch_once_and_skip_noops() {
    let _guard = TEST_SERIALIZE.lock();
    let _yield_guard = ParkYieldGuard::new();

    let start = Arc::new((WaitQueue::new(), AtomicUsize::new(0)));
    let done = Arc::new((WaitQueue::new(), AtomicUsize::new(0)));
    let results = Arc::new(Mutex::new(Vec::new()));
    let parks_before = REMOTE_PARK_COUNT.load(Ordering::Relaxed);

    const WRITERS: usize = 4;
    for _ in 0..WRITERS {
        let start = start.clone();
        let done = done.clone();
        let results = results.clone();
        task::TaskOptions::new(move || {
            let ops = build_enable_ops();
            start
                .0
                .wait_until(|| (start.1.load(Ordering::Acquire) != 0).then_some(()));
            // SAFETY: `build_enable_ops()` yields valid 5-byte test branch slots.
            let changed = unsafe { apply_runtime_slots(&ops) };
            results.lock().push(changed);
            done.1.fetch_add(1, Ordering::Release);
            done.0.wake_all();
        })
        .data(())
        .spawn()
        .unwrap();
    }

    start.1.store(1, Ordering::Release);
    start.0.wake_all();
    done.0
        .wait_until(|| (done.1.load(Ordering::Acquire) == WRITERS).then_some(()));

    {
        let res = results.lock();
        assert_eq!(res.iter().filter(|&&n| n > 0).count(), 1);
        assert_eq!(res.iter().filter(|&&n| n == 0).count(), WRITERS - 1);
    }
    assert_eq!(
        REMOTE_PARK_COUNT.load(Ordering::Relaxed) - parks_before,
        crate::cpu::num_cpus().saturating_sub(1)
    );

    let disable_ops = build_disable_ops();
    // SAFETY: `build_disable_ops()` yields valid 5-byte test branch slots.
    assert!(unsafe { apply_runtime_slots(&disable_ops) } > 0);
    // SAFETY: Same as above.
    assert_eq!(unsafe { apply_runtime_slots(&disable_ops) }, 0);
}
