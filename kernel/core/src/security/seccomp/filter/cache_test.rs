// SPDX-License-Identifier: MPL-2.0

use ostd::prelude::*;

use super::*;
use crate::security::seccomp::abi::RET_KILL_PROCESS;

fn stmt(code: u16, k: u32) -> SockFilter {
    SockFilter {
        code,
        jt: 0,
        jf: 0,
        k,
    }
}

fn jump(code: u16, k: u32, jt: u8, jf: u8) -> SockFilter {
    SockFilter { code, jt, jf, k }
}

fn load(offset: u32) -> SockFilter {
    stmt(0x20, offset) // LD W ABS
}

fn ret(action: u32) -> SockFilter {
    stmt(0x06, action) // RET K
}

fn append(state: &SeccompState, code: Vec<SockFilter>) -> SeccompState {
    state
        .append(PreparedFilter::new(code).unwrap(), FilterLogging::Requested)
        .unwrap()
}

fn cached(state: &SeccompState, nr: i32) -> bool {
    state
        .head()
        .unwrap()
        .allow_cache
        .allows(&SeccompData::new(nr, 0, [0; 6]))
}

#[ktest]
fn allow_cache_intersects_only_reachable_paths() {
    // Use x86-64 syscall numbers as inputs to these synthetic filters.
    const WRITE: i32 = 1;
    const UNLINK: i32 = 87;
    const GETPPID: i32 = 110;
    let check_fd = vec![
        load(0),
        jump(0x15, WRITE as u32, 0, 3),
        load(16),
        jump(0x15, 1, 1, 0),
        ret(RET_ERRNO | 13),
        ret(RET_ALLOW),
    ];
    let deny_unlink = vec![
        load(0),
        jump(0x15, UNLINK as u32, 0, 1),
        ret(RET_ERRNO | 1),
        ret(RET_ALLOW),
    ];
    let first = append(&SeccompState::default(), check_fd);
    let second = append(&SeccompState::default(), deny_unlink.clone());
    let chain = append(&first, deny_unlink);
    for (nr, a, b) in [
        (GETPPID, true, true),
        (WRITE, false, true),
        (UNLINK, true, false),
    ] {
        assert_eq!(cached(&first, nr), a);
        assert_eq!(cached(&second, nr), b);
        assert_eq!(cached(&chain, nr), a && b);
    }

    // Check the actual decisions and audit actions against full interpretation.
    let head = chain.head().unwrap();
    for nr in 0..512 {
        for fd in [1, 2] {
            let data = SeccompData::new(nr, 0x1234, [fd; 6]);
            for result in [chain.evaluate(&data), head.evaluate_chain(&data)] {
                let expected = match (nr, fd) {
                    (WRITE, 2) => Some(13),
                    (UNLINK, _) => Some(1),
                    _ => None,
                };
                match result.decision() {
                    SeccompDecision::Errno(errno) => assert_eq!(Some(*errno), expected),
                    SeccompDecision::Allow => assert!(expected.is_none()),
                    _ => panic!("unexpected seccomp decision"),
                }
                assert_eq!(result.logged_action, expected.map(|_| RET_ERRNO));
            }
            assert_eq!(head.allow_cache.allows(&data), nr != WRITE && nr != UNLINK);
        }
    }
}

#[ktest]
fn allow_cache_tracks_native_arch_and_unsigned_branches() {
    let state = append(
        &SeccompState::default(),
        vec![
            load(4),
            jump(0x15, SeccompData::NATIVE_ARCH, 1, 0), // JEQ
            ret(RET_KILL_PROCESS),
            load(0),
            stmt(0x54, 127),      // AND K
            jump(0x35, 32, 0, 3), // JGE
            jump(0x25, 95, 2, 0), // JGT
            jump(0x45, 1, 0, 1),  // JSET
            stmt(0x05, 1),        // JA
            ret(RET_LOG),
            ret(RET_ALLOW),
        ],
    );
    let head = state.head().unwrap();
    for nr in 0..512 {
        let data = SeccompData::new(nr, u64::MAX, [u64::MAX; 6]);
        let hit = (32..=95).contains(&(nr & 127)) && nr & 1 != 0;
        assert_eq!(head.allow_cache.allows(&data), hit);
        for result in [state.evaluate(&data), head.evaluate_chain(&data)] {
            assert!(matches!(result.decision(), SeccompDecision::Allow));
            assert_eq!(result.logged_action, (!hit).then_some(RET_LOG));
        }
    }
    let foreign = SeccompData::new_zeroed();
    assert!(!head.allow_cache.allows(&foreign));
    assert!(matches!(
        state.evaluate(&foreign).decision(),
        SeccompDecision::KillProcess
    ));
}

#[ktest]
fn allow_cache_rejects_dynamic_inputs_and_non_plain_returns() {
    for offset in (8..64).step_by(4) {
        let state = append(&SeccompState::default(), vec![load(offset), ret(RET_ALLOW)]);
        assert!(!cached(&state, 0));
    }
    for action in [
        RET_LOG,
        RET_KILL_THREAD,
        RET_KILL_PROCESS,
        RET_TRAP,
        RET_ERRNO,
        RET_TRACE,
        RET_USER_NOTIF,
        RET_ALLOW | 1,
        0x1234_0000,
    ] {
        let state = append(&SeccompState::default(), vec![ret(action)]);
        assert!(!cached(&state, 0));
    }
    // Even if these valid programs permit the call, the proof is conservative.
    for code in [
        vec![stmt(0x00, 0), ret(RET_ALLOW)],
        vec![stmt(0x00, RET_ALLOW), stmt(0x16, 0)],
    ] {
        let state = append(&SeccompState::default(), code);
        assert!(!cached(&state, 0));
        assert!(matches!(
            state.evaluate(&SeccompData::new(0, 0, [0; 6])).decision(),
            SeccompDecision::Allow
        ));
    }
}

#[ktest]
fn allow_cache_misses_the_argument_benchmark() {
    // The 64-instruction control in benchmark/seccomp/filter.h reads args[0]
    // even on syscalls that do not consume that argument.
    const DENIED_ARG: u32 = 0x1234_5678;
    let mut code = vec![stmt(0x00, 0); 64];
    code[0] = load(16);
    code[1] = jump(0x15, DENIED_ARG, 0, 1);
    code[2] = ret(RET_ERRNO | 13);
    code[63] = ret(RET_ALLOW);
    let state = append(&SeccompState::default(), code);
    for nr in 0..512 {
        assert!(!cached(&state, nr));
        let allowed = SeccompData::new(nr, 0, [0; 6]);
        let denied = SeccompData::new(nr, 0, [u64::from(DENIED_ARG); 6]);
        assert!(matches!(
            state.evaluate(&allowed).decision(),
            SeccompDecision::Allow
        ));
        assert!(matches!(
            state.evaluate(&denied).decision(),
            SeccompDecision::Errno(13)
        ));
    }
}

#[ktest]
fn allow_cache_follows_the_policy_snapshot() {
    let allow = append(&SeccompState::default(), vec![ret(RET_ALLOW)]);
    for nr in [0, 63, 64, 511] {
        assert!(cached(&allow, nr));
    }
    for nr in [i32::MIN, -1, 512, 0x4000_0000, i32::MAX] {
        assert!(!cached(&allow, nr));
    }
    assert!(
        !allow
            .head()
            .unwrap()
            .allow_cache
            .allows(&SeccompData::new_zeroed())
    );

    let target = ThreadSeccompState::new(allow.clone());
    let snapshot = target.snapshot();
    let child = ThreadSeccompState::new(snapshot.clone());
    let deny = append(&allow, vec![ret(RET_ERRNO | 16)]);
    let updated = append(&deny, vec![ret(RET_ALLOW)]);
    assert!(snapshot.can_sync_from(&updated));
    target.replace(updated);
    assert!(cached(&snapshot, 0));
    assert!(cached(&child.snapshot(), 0));
    assert!(!cached(&target.snapshot(), 0));
    let data = SeccompData::new(0, 0, [0; 6]);
    assert!(matches!(
        target.snapshot().evaluate(&data).decision(),
        SeccompDecision::Errno(16)
    ));
}
