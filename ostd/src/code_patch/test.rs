// SPDX-License-Identifier: MPL-2.0

//! High-level consumer tests for [`crate::code_patch`].
//!
//! Exercises `define_static_branch!`, `define_static_call!`,
//! `CodePatch`, `code_patch::apply_patches`, and higher-level kernel patterns built on top:
//! - Reference-counted static keys;
//! - Zero-overhead probes and multi-subscriber tracepoints (branch + call composition);
//! - Dynamic debug logging across inlining, generics, and dead-code elimination;
//! - 4-CPU SMP concurrency.

use alloc::{format, string::String, vec};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::{
    code_patch::{self, CodePatch, StaticBranchHandle},
    define_static_branch, define_static_call,
    prelude::*,
    sync::{Mutex, WaitQueue},
    task,
};

pub(crate) struct WorkerJoinGuard {
    stop: Arc<AtomicBool>,
    finished: Arc<(WaitQueue, AtomicUsize)>,
    nr_workers: usize,
}

impl WorkerJoinGuard {
    pub(crate) fn new(stop: Arc<AtomicBool>, finished: Arc<(WaitQueue, AtomicUsize)>) -> Self {
        Self {
            stop,
            finished,
            nr_workers: 0,
        }
    }

    pub(crate) fn add_worker(&mut self) {
        self.nr_workers += 1;
    }
}

impl Drop for WorkerJoinGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.finished.0.wait_until(|| {
            (self.finished.1.load(Ordering::Acquire) == self.nr_workers).then_some(())
        });
    }
}

/// Runs `nr_workers` concurrent tasks invoking `step_fn(worker_id)` while `patch_fn`
/// mutates code patches, stopping and joining every worker even if `patch_fn` panics.
fn with_workers(nr_workers: usize, step_fn: fn(usize) -> bool, patch_fn: impl FnOnce()) {
    let stop = Arc::new(AtomicBool::new(false));
    let started = Arc::new((WaitQueue::new(), AtomicUsize::new(0)));
    let finished = Arc::new((WaitQueue::new(), AtomicUsize::new(0)));
    let errors = Arc::new(AtomicUsize::new(0));
    let mut join_guard = WorkerJoinGuard::new(stop.clone(), finished.clone());

    for worker_id in 0..nr_workers {
        let stop = stop.clone();
        let started = started.clone();
        let finished = finished.clone();
        let errors = errors.clone();
        task::TaskOptions::new(move || {
            let check_fn = || {
                if !step_fn(worker_id) {
                    errors.fetch_add(1, Ordering::Relaxed);
                }
            };
            check_fn();
            started.1.fetch_add(1, Ordering::Release);
            started.0.wake_all();
            while !stop.load(Ordering::Acquire) {
                task::Task::yield_now();
                check_fn();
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
        .wait_until(|| (started.1.load(Ordering::Acquire) == nr_workers).then_some(()));
    patch_fn();
    drop(join_guard);
    assert_eq!(errors.load(Ordering::Relaxed), 0);
}

// =========================================================================
// 1. Static branches & reference-counted StaticKey policy built on top
// =========================================================================

define_static_branch! {
    static DIRECT_FEATURE = false;
    static DIRECT_FASTPATH = true;
    static FALSE_LIKELY = false;
    static TRUE_UNLIKELY = true;
    static MIXED_HINT_BRANCH = false;
    static KEY_FALSE_BRANCH = false;
    static KEY_TRUE_BRANCH = true;
    static UNUSED_BRANCH = false;
}

/// Example kernel-side reference-counted toggle layered purely over `const` [`CodePatch`].
struct RefCountedKey {
    activate: CodePatch,
    restore: CodePatch,
    default_enabled: bool,
    toggled_refs: Mutex<usize>,
}

impl RefCountedKey {
    const fn initially_disabled(key: StaticBranchHandle) -> Self {
        Self {
            activate: key.set_enabled_patch(),
            restore: key.set_disabled_patch(),
            default_enabled: false,
            toggled_refs: Mutex::new(0),
        }
    }

    const fn initially_enabled(key: StaticBranchHandle) -> Self {
        Self {
            activate: key.set_disabled_patch(),
            restore: key.set_enabled_patch(),
            default_enabled: true,
            toggled_refs: Mutex::new(0),
        }
    }

    fn is_enabled(&self) -> bool {
        self.default_enabled ^ (*self.toggled_refs.lock() > 0)
    }

    fn acquire(&self) -> bool {
        let mut refs = self.toggled_refs.lock();
        if *refs == 0 {
            code_patch::apply_patches(self.activate);
            *refs = 1;
            true
        } else {
            *refs += 1;
            false
        }
    }

    fn release(&self) -> bool {
        let mut refs = self.toggled_refs.lock();
        assert!(*refs > 0);
        if *refs == 1 {
            code_patch::apply_patches(self.restore);
            *refs = 0;
            true
        } else {
            *refs -= 1;
            false
        }
    }
}

static NET_HW_TIMESTAMP: RefCountedKey =
    RefCountedKey::initially_disabled(KEY_FALSE_BRANCH.handle());
static FAST_CHECKSUM_OFFLOAD: RefCountedKey =
    RefCountedKey::initially_enabled(KEY_TRUE_BRANCH.handle());

struct DropGuard<'a>(&'a AtomicUsize);

impl Drop for DropGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[inline(always)]
fn rx_packet_step(seq: u64, drops: &AtomicUsize) -> u64 {
    let _guard = DropGuard(drops);
    if KEY_FALSE_BRANCH.is_enabled_unlikely() {
        return seq ^ 0x5a5a_5a5a;
    }
    seq.wrapping_add(1)
}

#[inline(never)]
fn tx_packet_step(seq: u64, drops: &AtomicUsize) -> u64 {
    let _guard = DropGuard(drops);
    let base = if KEY_FALSE_BRANCH.is_enabled_unlikely() {
        seq.wrapping_mul(3)
    } else {
        seq.wrapping_add(2)
    };
    if KEY_TRUE_BRANCH.is_enabled_likely() {
        base.wrapping_add(100)
    } else {
        base
    }
}

#[inline(never)]
fn direct_branch_step(val: u64) -> u64 {
    let a = if DIRECT_FEATURE.is_enabled_unlikely() {
        val.wrapping_mul(10)
    } else {
        val
    };
    if DIRECT_FASTPATH.is_enabled_likely() {
        a.wrapping_add(1)
    } else {
        a.wrapping_add(50)
    }
}

#[inline(never)]
fn crossed_hint_step() -> (bool, bool, bool, bool) {
    let a = FALSE_LIKELY.is_enabled_likely();
    let b = TRUE_UNLIKELY.is_enabled_unlikely();
    let c = MIXED_HINT_BRANCH.is_enabled_likely();
    let d = MIXED_HINT_BRANCH.is_enabled_unlikely();
    (a, b, c, d)
}

#[ktest]
fn static_branches_batching_refcounted_keys_and_smp() {
    // Verify all 4 `(init, likely/unlikely)` combinations + mixed hints on one key
    // immediately at compile time before any patch is applied.
    assert_eq!(crossed_hint_step(), (false, true, false, false));
    // No-op patches matching initial state keep all states intact.
    code_patch::apply_patches([
        FALSE_LIKELY.set_disabled_patch(),
        TRUE_UNLIKELY.set_enabled_patch(),
        MIXED_HINT_BRANCH.set_disabled_patch(),
    ]);
    assert_eq!(crossed_hint_step(), (false, true, false, false));

    // Flipping `false+likely`, `true+unlikely`, and both mixed-hint slots on `MIXED_HINT_BRANCH`.
    code_patch::apply_patches([
        FALSE_LIKELY.set_enabled_patch(),
        TRUE_UNLIKELY.set_disabled_patch(),
        MIXED_HINT_BRANCH.set_enabled_patch(),
    ]);
    assert_eq!(crossed_hint_step(), (true, false, true, true));
    code_patch::apply_patches([
        FALSE_LIKELY.set_disabled_patch(),
        TRUE_UNLIKELY.set_enabled_patch(),
        MIXED_HINT_BRANCH.set_disabled_patch(),
    ]);
    assert_eq!(crossed_hint_step(), (false, true, false, false));

    assert_eq!(direct_branch_step(3), 4);
    code_patch::apply_patches(DIRECT_FEATURE.set_enabled_patch());
    code_patch::apply_patches(DIRECT_FEATURE.set_enabled_patch());
    assert_eq!(direct_branch_step(3), 31);

    code_patch::apply_patches([
        DIRECT_FEATURE.set_disabled_patch(),
        DIRECT_FASTPATH.set_disabled_patch(),
    ]);
    assert_eq!(direct_branch_step(3), 53);

    // Multiple patches targeting the same key resolve in slice order (last write wins).
    code_patch::apply_patches([
        DIRECT_FEATURE.set_disabled_patch(),
        DIRECT_FEATURE.set_enabled_patch(),
    ]);
    assert_eq!(direct_branch_step(3), 80);
    code_patch::apply_patches([
        DIRECT_FEATURE.set_enabled_patch(),
        DIRECT_FEATURE.set_disabled_patch(),
    ]);
    assert_eq!(direct_branch_step(3), 53);

    code_patch::apply_patches(DIRECT_FASTPATH.set_enabled_patch());
    assert_eq!(direct_branch_step(3), 4);

    // Zero-site branch transitions cleanly.
    code_patch::apply_patches(UNUSED_BRANCH.set_enabled_patch());
    code_patch::apply_patches(UNUSED_BRANCH.set_disabled_patch());

    let drops = AtomicUsize::new(0);
    assert!(!NET_HW_TIMESTAMP.is_enabled());
    assert!(FAST_CHECKSUM_OFFLOAD.is_enabled());
    assert_eq!(rx_packet_step(10, &drops), 11);
    assert_eq!(tx_packet_step(10, &drops), 112);
    assert_eq!(drops.load(Ordering::Relaxed), 2);

    assert!(NET_HW_TIMESTAMP.acquire());
    assert!(!NET_HW_TIMESTAMP.acquire());
    assert_eq!(rx_packet_step(10, &drops), 10 ^ 0x5a5a_5a5a);
    assert_eq!(tx_packet_step(10, &drops), 130);
    assert_eq!(drops.load(Ordering::Relaxed), 4);

    assert!(FAST_CHECKSUM_OFFLOAD.acquire());
    assert_eq!(tx_packet_step(10, &drops), 30);
    assert!(FAST_CHECKSUM_OFFLOAD.release());
    assert_eq!(tx_packet_step(10, &drops), 130);

    assert!(!NET_HW_TIMESTAMP.release());
    assert!(NET_HW_TIMESTAMP.release());
    assert_eq!(rx_packet_step(10, &drops), 11);

    // Concurrent 4-worker execution while toggling both keys.
    with_workers(
        4,
        |_worker_id| {
            let local_drops = AtomicUsize::new(0);
            let rx = rx_packet_step(7, &local_drops);
            let tx = tx_packet_step(7, &local_drops);
            matches!(rx, 8 | 0x5a5a_5a5d)
                && matches!(tx, 9 | 21 | 109 | 121)
                && local_drops.load(Ordering::Relaxed) == 2
        },
        || {
            for _ in 0..16 {
                NET_HW_TIMESTAMP.acquire();
                FAST_CHECKSUM_OFFLOAD.acquire();
                NET_HW_TIMESTAMP.release();
                FAST_CHECKSUM_OFFLOAD.release();
            }
        },
    );
}

// =========================================================================
// 2. Static calls + branch-gated probes and multi-subscriber tracepoints
// =========================================================================

#[derive(Debug, Eq, PartialEq)]
struct DigestErr(u32);

fn digest_v1(buf: &[u8], salt: Option<u64>) -> Result<u64, DigestErr> {
    if buf.is_empty() {
        return Err(DigestErr(1));
    }
    let acc: u64 = buf.iter().map(|&b| u64::from(b)).sum();
    Ok(acc.wrapping_add(salt.unwrap_or(0)) ^ 0x1111)
}

fn digest_v2(buf: &[u8], salt: Option<u64>) -> Result<u64, DigestErr> {
    if buf.is_empty() {
        return Err(DigestErr(2));
    }
    let acc: u64 = buf.iter().map(|&b| u64::from(b)).sum();
    Ok(acc.wrapping_add(salt.unwrap_or(0)) ^ 0x2222)
}

#[expect(clippy::too_many_arguments)]
fn fold8_v1(a1: u64, a2: u64, a3: u64, a4: u64, a5: u64, a6: u64, s7: u64, s8: u64) -> u64 {
    a1 + a2 * 2 + a3 * 3 + a4 * 4 + a5 * 5 + a6 * 6 + s7 * 7 + s8 * 8
}

#[expect(clippy::too_many_arguments)]
fn fold8_v2(a1: u64, a2: u64, a3: u64, a4: u64, a5: u64, a6: u64, s7: u64, s8: u64) -> u64 {
    fold8_v1(a1, a2, a3, a4, a5, a6, s7, s8) + 1000
}

static TRACE_SUBSCRIBERS: Mutex<Vec<fn(u64)>> = Mutex::new(Vec::new());
static TRACE_SUM_A: AtomicUsize = AtomicUsize::new(0);
static TRACE_SUM_B: AtomicUsize = AtomicUsize::new(0);
static PROBE_HITS: AtomicUsize = AtomicUsize::new(0);

fn noop_probe(_val: u64) {}

fn trace_subscriber_a(val: u64) {
    TRACE_SUM_A.fetch_add(val as usize, Ordering::Relaxed);
}

fn trace_subscriber_b(val: u64) {
    TRACE_SUM_B.fetch_add((val * 10) as usize, Ordering::Relaxed);
}

fn dispatch_trace_subscribers(val: u64) {
    let subs = TRACE_SUBSCRIBERS.lock();
    for subscriber_fn in subs.iter() {
        subscriber_fn(val);
    }
}

define_static_branch! {
    static MIXED_DEBUG = false;
    static RX_PROBE_ENABLED = false;
    static RX_TRACEPOINT_ENABLED = false;
}

define_static_call! {
    static COUNT_BITS: fn(u32) -> u32 = u32::count_ones;
    static RX_DIGEST: fn(&[u8], Option<u64>) -> Result<u64, DigestErr> = digest_v1;
    static TX_DIGEST: fn(&[u8], Option<u64>) -> Result<u64, DigestErr> = digest_v1;
    static FOLD8: fn(u64, u64, u64, u64, u64, u64, u64, u64) -> u64 = fold8_v1;
    static RX_PROBE_CB: fn(u64) = noop_probe;
}

#[inline(never)]
fn emit_rx_probe(val: u64) {
    if RX_PROBE_ENABLED.is_enabled_unlikely() {
        PROBE_HITS.fetch_add(1, Ordering::Relaxed);
        RX_PROBE_CB.call(val);
    }
}

#[inline(never)]
fn emit_rx_tracepoint(val: u64) {
    if RX_TRACEPOINT_ENABLED.is_enabled_unlikely() {
        dispatch_trace_subscribers(val);
    }
}

fn register_trace_subscriber(subscriber_fn: fn(u64)) {
    let mut subs = TRACE_SUBSCRIBERS.lock();
    let was_empty = subs.is_empty();
    subs.push(subscriber_fn);
    drop(subs);
    if was_empty {
        code_patch::apply_patches(RX_TRACEPOINT_ENABLED.set_enabled_patch());
    }
}

fn clear_trace_subscribers() {
    TRACE_SUBSCRIBERS.lock().clear();
    code_patch::apply_patches(RX_TRACEPOINT_ENABLED.set_disabled_patch());
}

#[ktest]
fn static_call_uses_last_target_in_batch() {
    const COUNT_ZEROS_PATCH: CodePatch = COUNT_BITS.update_patch(u32::count_zeros);
    assert_eq!(COUNT_BITS.call(0), 0);
    code_patch::apply_patches(COUNT_BITS.update_patch(u32::count_ones));
    code_patch::apply_patches(COUNT_ZEROS_PATCH);
    assert_eq!(COUNT_BITS.call(0), 32);
    code_patch::apply_patches([
        COUNT_BITS.update_patch(u32::count_ones),
        COUNT_BITS.update_patch(|x: u32| x.count_ones() * 2),
    ]);
    assert_eq!(COUNT_BITS.call(7), 6);
    code_patch::apply_patches([COUNT_ZEROS_PATCH, COUNT_BITS.update_patch(u32::count_ones)]);
    assert_eq!(COUNT_BITS.call(7), 3);
}

#[ktest]
fn probe_and_tracepoint_share_callbacks() {
    TRACE_SUM_A.store(0, Ordering::Relaxed);
    TRACE_SUM_B.store(0, Ordering::Relaxed);
    PROBE_HITS.store(0, Ordering::Relaxed);

    emit_rx_probe(5);
    assert_eq!(PROBE_HITS.load(Ordering::Relaxed), 0);
    assert_eq!(TRACE_SUM_A.load(Ordering::Relaxed), 0);

    let enable_probe = [
        RX_PROBE_CB.update_patch(trace_subscriber_a),
        RX_PROBE_ENABLED.set_enabled_patch(),
    ];
    code_patch::apply_patches(enable_probe);

    emit_rx_probe(5);
    assert_eq!(PROBE_HITS.load(Ordering::Relaxed), 1);
    assert_eq!(TRACE_SUM_A.load(Ordering::Relaxed), 5);

    code_patch::apply_patches(RX_PROBE_CB.update_patch(trace_subscriber_b));
    emit_rx_probe(3);
    assert_eq!(PROBE_HITS.load(Ordering::Relaxed), 2);
    assert_eq!(TRACE_SUM_B.load(Ordering::Relaxed), 30);

    code_patch::apply_patches([
        RX_PROBE_ENABLED.set_disabled_patch(),
        RX_PROBE_CB.update_patch(noop_probe),
    ]);

    emit_rx_probe(9);
    assert_eq!(PROBE_HITS.load(Ordering::Relaxed), 2);

    // The same callbacks now receive events from the subscriber list.
    emit_rx_tracepoint(4);
    assert_eq!(TRACE_SUM_A.load(Ordering::Relaxed), 5);
    register_trace_subscriber(trace_subscriber_a);
    register_trace_subscriber(trace_subscriber_b);
    emit_rx_tracepoint(4);
    assert_eq!(TRACE_SUM_A.load(Ordering::Relaxed), 9);
    assert_eq!(TRACE_SUM_B.load(Ordering::Relaxed), 70);
    clear_trace_subscribers();
    emit_rx_tracepoint(4);
    assert_eq!(TRACE_SUM_A.load(Ordering::Relaxed), 9);
    assert_eq!(TRACE_SUM_B.load(Ordering::Relaxed), 70);
}

#[ktest]
fn retargeting_rx_leaves_tx_unchanged() {
    // Both keys initially call `digest_v1`.
    let payload = [10u8, 20, 30];
    assert_eq!(RX_DIGEST.call(&payload, Some(0)), Ok(60 ^ 0x1111));
    assert_eq!(TX_DIGEST.call(&payload, Some(0)), Ok(60 ^ 0x1111));

    code_patch::apply_patches(RX_DIGEST.update_patch(digest_v2));
    assert_eq!(RX_DIGEST.call(&payload, Some(0)), Ok(60 ^ 0x2222));
    assert_eq!(TX_DIGEST.call(&payload, Some(0)), Ok(60 ^ 0x1111));
    code_patch::apply_patches(RX_DIGEST.update_patch(digest_v1));
}

#[ktest]
fn static_call_propagates_digest_errors() {
    define_static_call! {
        static DIGEST: fn(&[u8], Option<u64>) -> Result<u64, DigestErr> = digest_v1;
    }

    assert_eq!(DIGEST.call(&[], None), Err(DigestErr(1)));
    code_patch::apply_patches(DIGEST.update_patch(digest_v2));
    assert_eq!(DIGEST.call(&[], None), Err(DigestErr(2)));
    code_patch::apply_patches(DIGEST.update_patch(digest_v1));
}

#[ktest]
fn batch_updates_branch_and_call_together() {
    define_static_call! {
        static BITS: fn(u32) -> u32 = u32::count_ones;
    }

    assert!(!MIXED_DEBUG.is_enabled_unlikely());
    assert_eq!(BITS.call(0), 0);
    code_patch::apply_patches([
        MIXED_DEBUG.set_enabled_patch(),
        BITS.update_patch(u32::count_zeros),
    ]);
    assert!(MIXED_DEBUG.is_enabled_unlikely());
    assert_eq!(BITS.call(0), 32);
    code_patch::apply_patches([
        MIXED_DEBUG.set_disabled_patch(),
        BITS.update_patch(u32::count_ones),
    ]);
}

#[ktest]
fn static_call_forwards_eight_arguments() {
    // On `x86_64`, the last two arguments are passed on the stack.
    assert_eq!(FOLD8.call(1, 2, 3, 4, 5, 6, 7, 8), 204);
    code_patch::apply_patches(FOLD8.update_patch(fold8_v2));
    assert_eq!(FOLD8.call(1, 2, 3, 4, 5, 6, 7, 8), 1204);
    code_patch::apply_patches(FOLD8.update_patch(fold8_v1));
}

#[ktest]
fn concurrent_calls_return_valid_results_during_retargeting() {
    // Private keys keep this test independent of the slot and ABI tests.
    define_static_call! {
        static DIGEST: fn(&[u8], Option<u64>) -> Result<u64, DigestErr> = digest_v1;
        static FOLD: fn(u64, u64, u64, u64, u64, u64, u64, u64) -> u64 = fold8_v1;
    }

    let digest_v1_patch = DIGEST.update_patch(digest_v1);
    let digest_v2_patch = DIGEST.update_patch(digest_v2);
    let fold_v1_patch = FOLD.update_patch(fold8_v1);
    let fold_v2_patch = FOLD.update_patch(fold8_v2);

    let assert_targets_fn = |mask: u64, folded: u64| {
        assert_eq!(DIGEST.call(&[13, 29], Some(100)), Ok(142 ^ mask));
        assert_eq!(FOLD.call(1, 2, 3, 4, 5, 6, 7, 8), folded);
    };

    assert_targets_fn(0x1111, 204);
    code_patch::apply_patches([digest_v2_patch, fold_v2_patch]);
    assert_targets_fn(0x2222, 1204);

    with_workers(
        4,
        |worker_id| {
            let seed = (worker_id as u64 + 1) * 100;
            let sum = seed + 13 + 29;
            let digest = DIGEST.call(&[13, 29], Some(seed));
            let folded = FOLD.call(seed, 2, 3, 4, 5, 6, 7, 8);

            // Each key changes separately. A worker can see either version
            // of each target, including a mix of v1 and v2.
            (digest == Ok(sum ^ 0x1111) || digest == Ok(sum ^ 0x2222))
                && (folded == seed + 203 || folded == seed + 1203)
        },
        || {
            for _ in 0..16 {
                // Keep the two updates separate to expose mixed states.
                code_patch::apply_patches(digest_v1_patch);
                code_patch::apply_patches(fold_v1_patch);
                assert_targets_fn(0x1111, 204);

                code_patch::apply_patches(digest_v2_patch);
                code_patch::apply_patches(fold_v2_patch);
                assert_targets_fn(0x2222, 1204);
            }
        },
    );

    code_patch::apply_patches([digest_v1_patch, fold_v1_patch]);
    assert_targets_fn(0x1111, 204);
}

// =========================================================================
// 3. Dynamic debug logging catalog via `StaticBranchHandle`
// =========================================================================

struct LogSite {
    branch: StaticBranchHandle,
    module: &'static str,
}

define_static_branch! {
    static LOG_READ_ENTER = false;
    static LOG_READ_SHORT = false;
    static LOG_INLINED_HDR = false;
    static LOG_DEAD_DUMP = false;
    static LOG_GENERIC_DECODE = false;
}

const LOG_CATALOG: &[LogSite] = &[
    LogSite {
        branch: LOG_READ_ENTER.handle(),
        module: "kernel::fs::vfs::read",
    },
    LogSite {
        branch: LOG_READ_SHORT.handle(),
        module: "kernel::fs::vfs::read",
    },
    LogSite {
        branch: LOG_INLINED_HDR.handle(),
        module: "kernel::net::ipv4::rx",
    },
    LogSite {
        branch: LOG_DEAD_DUMP.handle(),
        module: "kernel::net::ipv4::rx",
    },
];

static LOG_LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn record_log(msg: String) {
    LOG_LINES.lock().push(msg);
}

fn take_logs() -> Vec<String> {
    core::mem::take(&mut *LOG_LINES.lock())
}

#[inline(never)]
fn vfs_read_logged(requested: usize, evals: &AtomicUsize) -> usize {
    if LOG_READ_ENTER.is_enabled_unlikely() {
        evals.fetch_add(1, Ordering::Relaxed);
        record_log(format!("read enter={requested}"));
    }
    if requested > 64 && LOG_READ_SHORT.is_enabled_unlikely() {
        record_log(format!("short={}", requested - 64));
    }
    requested.min(64)
}

#[inline(always)]
fn validate_hdr_logged(ver: u8) -> bool {
    if LOG_INLINED_HDR.is_enabled_unlikely() {
        record_log(format!("hdr={ver}"));
    }
    ver == 4
}

#[inline(never)]
fn ipv4_rcv_logged(ver_a: u8, ver_b: u8) -> bool {
    validate_hdr_logged(ver_a) && validate_hdr_logged(ver_b)
}

#[expect(dead_code)]
fn unused_dump_logged() {
    if LOG_DEAD_DUMP.is_enabled_unlikely() {
        record_log(String::from("dead"));
    }
}

#[inline(never)]
fn decode_frame_logged<T: Into<u64>>(raw: T) -> u64 {
    let val = raw.into();
    if LOG_GENERIC_DECODE.is_enabled_unlikely() {
        record_log(format!("generic={val}"));
    }
    val + 1
}

#[ktest]
fn dynamic_debug_catalog_uses_handles_across_inlining_and_generics() {
    const READ_ENTER_ENABLED: CodePatch = LOG_READ_ENTER.handle().set_enabled_patch();
    assert_eq!(LOG_READ_ENTER.handle(), LOG_READ_ENTER.handle());
    assert_ne!(LOG_READ_ENTER.handle(), LOG_READ_SHORT.handle());
    assert_eq!(READ_ENTER_ENABLED, LOG_READ_ENTER.set_enabled_patch());
    assert_ne!(
        LOG_READ_ENTER.handle().set_enabled_patch(),
        LOG_READ_ENTER.handle().set_disabled_patch()
    );

    let disable_all: Vec<CodePatch> = LOG_CATALOG
        .iter()
        .map(|site| site.branch.set_disabled_patch())
        .collect();
    code_patch::apply_patches(&disable_all);
    let _ = take_logs();

    let evals = AtomicUsize::new(0);
    assert_eq!(vfs_read_logged(100, &evals), 64);
    assert!(!ipv4_rcv_logged(4, 6));
    assert_eq!(evals.load(Ordering::Relaxed), 0);
    assert!(take_logs().is_empty());

    // Batch-enable all sites in `kernel::fs::vfs::read` (plus duplicate coalescing).
    let mut read_patches = Vec::new();
    for site in LOG_CATALOG
        .iter()
        .filter(|s| s.module == "kernel::fs::vfs::read")
    {
        let patch = site.branch.set_enabled_patch();
        read_patches.push(patch);
        read_patches.push(patch);
    }
    code_patch::apply_patches(read_patches);

    assert_eq!(vfs_read_logged(100, &evals), 64);
    assert_eq!(evals.load(Ordering::Relaxed), 1);
    assert_eq!(take_logs(), vec!["read enter=100", "short=36"]);

    // Inlined site (`1 branch -> 2 slots`) + dead-code site (`0 slots`).
    let net_patches: Vec<CodePatch> = LOG_CATALOG
        .iter()
        .filter(|s| s.module.starts_with("kernel::net::ipv4"))
        .map(|site| site.branch.set_enabled_patch())
        .collect();
    code_patch::apply_patches(net_patches);
    assert!(!ipv4_rcv_logged(4, 5));
    assert_eq!(take_logs(), vec!["hdr=4", "hdr=5"]);

    // Generic monomorphization (`u16` and `u32` -> 2 slots on `x86_64`).
    assert_eq!(decode_frame_logged(10u16), 11);
    assert_eq!(decode_frame_logged(20u32), 21);
    assert!(take_logs().is_empty());

    code_patch::apply_patches(LOG_GENERIC_DECODE.set_enabled_patch());
    assert_eq!(decode_frame_logged(10u16), 11);
    assert_eq!(decode_frame_logged(20u32), 21);
    assert_eq!(take_logs(), vec!["generic=10", "generic=20"]);

    code_patch::apply_patches(LOG_GENERIC_DECODE.set_disabled_patch());
    code_patch::apply_patches(&disable_all);
}

// =========================================================================
// 4. Conditional declarations (`#[cfg]`) and Linux `test_static_keys` port
// =========================================================================

define_static_branch! {
    /// Disabled declaration must compile cleanly without leaving dangling `sym` references.
    #[cfg(any())]
    static CFG_DISABLED_BRANCH = false;
    /// Enabled declaration preserves `#[cfg]` and `#[expect]` attributes.
    #[cfg(all())]
    #[expect(dead_code)]
    static CFG_ENABLED_BRANCH = true;
}

define_static_call! {
    /// Disabled static call must compile cleanly without leaving dangling `sym` references.
    #[cfg(any())]
    static CFG_DISABLED_CALL: fn(u32) -> u32 = u32::count_ones;
    /// Enabled static call preserves `#[cfg]` and `#[expect]` attributes.
    #[cfg(all())]
    #[expect(dead_code)]
    static CFG_ENABLED_CALL: fn(u32) -> u32 = u32::count_ones;
}

// Port of Linux `lib/test_static_key_base.c` and `lib/test_static_keys.c`:
// exercises local keys, cross-module `pub` keys, and pre-inverted keys across
// all `(initial_state, likely/unlikely)` combinations over multiple inversions.
mod linux_static_key_base {
    use crate::{code_patch, define_static_branch};

    define_static_branch! {
        pub(super) static BASE_TRUE_KEY = true;
        pub(super) static BASE_INV_TRUE_KEY = true;
        pub(super) static BASE_FALSE_KEY = false;
        pub(super) static BASE_INV_FALSE_KEY = false;
    }

    pub(super) fn init_pre_inverted() {
        code_patch::apply_patches([
            BASE_INV_TRUE_KEY.set_disabled_patch(),
            BASE_INV_FALSE_KEY.set_enabled_patch(),
        ]);
    }

    pub(super) fn restore_defaults() {
        code_patch::apply_patches([
            BASE_TRUE_KEY.set_enabled_patch(),
            BASE_INV_TRUE_KEY.set_enabled_patch(),
            BASE_FALSE_KEY.set_disabled_patch(),
            BASE_INV_FALSE_KEY.set_disabled_patch(),
        ]);
    }
}

define_static_branch! {
    static LOCAL_TRUE_KEY = true;
    static LOCAL_FALSE_KEY = false;
}

struct StaticKeyMatrixEntry {
    init_state: bool,
    handle: StaticBranchHandle,
    probe_fn: fn() -> bool,
}

#[ktest]
#[should_panic(expected = "might break atomic mode")]
fn apply_empty_patches_still_checks_atomic_context() {
    let _irq_guard = crate::irq::disable_local();
    code_patch::apply_patches([]);
}

#[ktest]
fn linux_static_keys_matrix_with_pre_inverted_cross_module_keys() {
    linux_static_key_base::init_pre_inverted();

    let entries = [
        // Local keys (matching `true_key` / `false_key` in Linux `lib/test_static_keys.c`).
        StaticKeyMatrixEntry {
            init_state: true,
            handle: LOCAL_TRUE_KEY.handle(),
            probe_fn: || LOCAL_TRUE_KEY.is_enabled_likely(),
        },
        StaticKeyMatrixEntry {
            init_state: true,
            handle: LOCAL_TRUE_KEY.handle(),
            probe_fn: || LOCAL_TRUE_KEY.is_enabled_unlikely(),
        },
        StaticKeyMatrixEntry {
            init_state: false,
            handle: LOCAL_FALSE_KEY.handle(),
            probe_fn: || LOCAL_FALSE_KEY.is_enabled_likely(),
        },
        StaticKeyMatrixEntry {
            init_state: false,
            handle: LOCAL_FALSE_KEY.handle(),
            probe_fn: || LOCAL_FALSE_KEY.is_enabled_unlikely(),
        },
        // Cross-module `pub` keys (matching `base_*_key` and `base_inv_*_key`).
        StaticKeyMatrixEntry {
            init_state: true,
            handle: linux_static_key_base::BASE_TRUE_KEY.handle(),
            probe_fn: || linux_static_key_base::BASE_TRUE_KEY.is_enabled_likely(),
        },
        StaticKeyMatrixEntry {
            init_state: true,
            handle: linux_static_key_base::BASE_TRUE_KEY.handle(),
            probe_fn: || linux_static_key_base::BASE_TRUE_KEY.is_enabled_unlikely(),
        },
        StaticKeyMatrixEntry {
            init_state: false,
            handle: linux_static_key_base::BASE_INV_TRUE_KEY.handle(),
            probe_fn: || linux_static_key_base::BASE_INV_TRUE_KEY.is_enabled_likely(),
        },
        StaticKeyMatrixEntry {
            init_state: false,
            handle: linux_static_key_base::BASE_INV_TRUE_KEY.handle(),
            probe_fn: || linux_static_key_base::BASE_INV_TRUE_KEY.is_enabled_unlikely(),
        },
        StaticKeyMatrixEntry {
            init_state: false,
            handle: linux_static_key_base::BASE_FALSE_KEY.handle(),
            probe_fn: || linux_static_key_base::BASE_FALSE_KEY.is_enabled_likely(),
        },
        StaticKeyMatrixEntry {
            init_state: false,
            handle: linux_static_key_base::BASE_FALSE_KEY.handle(),
            probe_fn: || linux_static_key_base::BASE_FALSE_KEY.is_enabled_unlikely(),
        },
        StaticKeyMatrixEntry {
            init_state: true,
            handle: linux_static_key_base::BASE_INV_FALSE_KEY.handle(),
            probe_fn: || linux_static_key_base::BASE_INV_FALSE_KEY.is_enabled_likely(),
        },
        StaticKeyMatrixEntry {
            init_state: true,
            handle: linux_static_key_base::BASE_INV_FALSE_KEY.handle(),
            probe_fn: || linux_static_key_base::BASE_INV_FALSE_KEY.is_enabled_unlikely(),
        },
    ];

    let verify_all_fn = |inverted: bool| {
        for entry in &entries {
            let expected = if inverted {
                !entry.init_state
            } else {
                entry.init_state
            };
            assert_eq!((entry.probe_fn)(), expected);
        }
    };

    let set_all_inverted_fn = |inverted: bool| {
        let mut patches = Vec::new();
        let mut prev: Option<StaticBranchHandle> = None;
        for entry in &entries {
            if prev != Some(entry.handle) {
                let target = if inverted {
                    !entry.init_state
                } else {
                    entry.init_state
                };
                patches.push(if target {
                    entry.handle.set_enabled_patch()
                } else {
                    entry.handle.set_disabled_patch()
                });
                prev = Some(entry.handle);
            }
        }
        code_patch::apply_patches(patches);
    };

    verify_all_fn(false);
    set_all_inverted_fn(true);
    verify_all_fn(true);
    set_all_inverted_fn(false);
    verify_all_fn(false);

    linux_static_key_base::restore_defaults();
}
