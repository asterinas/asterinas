// SPDX-License-Identifier: MPL-2.0

//! Robust futex list support.
//!
//! Reference: <https://docs.kernel.org/locking/robust-futexes.html>.

use core::{
    mem::offset_of,
    sync::atomic::{self, Ordering},
};

use ostd::{const_assert, mm::VmIo};

use super::{
    PosixThread, ThreadLocal,
    futex::{self, FutexVisibility},
};
use crate::{prelude::*, thread::Tid};

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(crate) struct RobustListHead {
    /// Linked list of lock entries.
    ///
    /// If it points to the head of the list, then it is the end of the list.
    /// If it is an invalid user-space pointer or a null pointer, stop iterating
    /// the list.
    list: RobustList,
    /// Byte offset from the lock entry address to the futex word address.
    futex_offset: isize,
    /// Transient pointer to a lock entry during list insertion or removal.
    list_op_pending: Vaddr, // *const RobustList
}

const_assert!(offset_of!(RobustListHead, list) == 0);
const_assert!(size_of::<RobustListHead>() == 3 * size_of::<usize>());

impl RobustListHead {
    /// Computes the futex address for a robust list entry.
    fn futex_addr(&self, entry_ptr: Vaddr) -> Option<Vaddr> {
        entry_ptr.checked_add_signed(self.futex_offset)
    }
}

/// Walks the thread's robust futex list, marking owned futexes as dead and waking waiters.
///
/// Clears the registered head pointer and walks up to `ROBUST_LIST_LIMIT` live
/// user-space entries plus `list_op_pending`, following Linux robust futex
/// cleanup semantics (<https://docs.kernel.org/locking/robust-futexes.html>).
/// User-memory access errors are silently ignored.
pub(in crate::process) fn wake_robust_list(posix_thread: &PosixThread, thread_local: &ThreadLocal) {
    let head_ptr = posix_thread.take_robust_list();
    if head_ptr == 0 {
        return;
    }

    let user_space = CurrentUserSpace::new(thread_local);

    let Ok(head) = user_space.read_val::<RobustListHead>(head_ptr) else {
        return;
    };

    debug!(
        "exit: wake up the robust list at {:#x}: {:x?}",
        head_ptr, head
    );

    let tid = posix_thread.tid();
    let mut cur_entry = RobustListEntry::from_raw(head.list.next);
    let pending_entry = RobustListEntry::from_raw(head.list_op_pending);

    for _ in 0..ROBUST_LIST_LIMIT {
        let Some(entry) = cur_entry else {
            return;
        };
        if entry.addr == head_ptr {
            break;
        }

        // Fetch the next entry before waking the current futex, since waking
        // may allow another thread to acquire and unlink or free this entry.
        let next_entry = user_space.read_val::<RobustList>(entry.addr);

        // A pending lock may already be on the list, so avoid processing it twice.
        if pending_entry.is_none_or(|pending| pending.addr != entry.addr) {
            let Some(futex_addr) = head.futex_addr(entry.addr) else {
                return;
            };
            if let Err(err) = wake_robust_futex(
                &user_space,
                futex_addr,
                tid,
                entry.kind,
                RobustEntryOrigin::List,
            ) {
                debug!(
                    "exit: cannot wake the robust futex at {:#x}: {:?}",
                    futex_addr, err
                );
                return;
            }
        }

        let Ok(next_node) = next_entry else {
            return;
        };
        cur_entry = RobustListEntry::from_raw(next_node.next);
    }

    if let Some(pending) = pending_entry
        && let Some(futex_addr) = head.futex_addr(pending.addr)
        && let Err(err) = wake_robust_futex(
            &user_space,
            futex_addr,
            tid,
            pending.kind,
            RobustEntryOrigin::Pending,
        )
    {
        debug!(
            "exit: cannot wake the pending robust futex at {:#x}: {:?}",
            futex_addr, err
        );
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
struct RobustList {
    next: Vaddr, // *const RobustList
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RobustFutexKind {
    Regular,
    Pi,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RobustEntryOrigin {
    List,
    Pending,
}

#[derive(Clone, Copy, Debug)]
struct RobustListEntry {
    addr: Vaddr,
    kind: RobustFutexKind,
}

impl RobustListEntry {
    /// Decodes a raw user-space robust list entry pointer.
    ///
    /// Returns `None` if the stripped entry address is null.
    fn from_raw(raw_ptr: Vaddr) -> Option<Self> {
        let addr = raw_ptr & !FUTEX_ROBUST_MOD_MASK;
        if addr == 0 {
            return None;
        }
        let kind = if (raw_ptr & FUTEX_ROBUST_MOD_PI) != 0 {
            RobustFutexKind::Pi
        } else {
            RobustFutexKind::Regular
        };
        Some(Self { addr, kind })
    }
}

const ROBUST_LIST_LIMIT: usize = 2048;

const FUTEX_ROBUST_MOD_PI: Vaddr = 0x1;
const FUTEX_ROBUST_MOD_MASK: Vaddr = FUTEX_ROBUST_MOD_PI;

const FUTEX_WAITERS: u32 = 0x8000_0000;
const FUTEX_OWNER_DIED: u32 = 0x4000_0000;
const FUTEX_TID_MASK: u32 = 0x3FFF_FFFF;

/// Attempts to wake a robust futex owned by the given thread.
///
/// If the futex at `futex_addr` is still owned by `tid`, it is marked with
/// `FUTEX_OWNER_DIED`. Regular (non-PI) entries wake one waiter when
/// `FUTEX_WAITERS` is set, while PI entries only mark `FUTEX_OWNER_DIED`
/// because PI futex wakeup is not yet implemented and does not use regular
/// `futex_wake`.
/// If the futex is not owned by `tid`, the operation is canceled, except for
/// an unowned (`owner == 0`) regular (non-PI) pending entry in the unlock-race
/// case, which wakes one waiter without modifying the futex word.
fn wake_robust_futex(
    user_space: &CurrentUserSpace<'_>,
    futex_addr: Vaddr,
    tid: Tid,
    kind: RobustFutexKind,
    origin: RobustEntryOrigin,
) -> Result<()> {
    if !futex_addr.is_multiple_of(align_of::<u32>()) {
        return Err(errno!(
            EINVAL,
            "the futex word is not aligned on a four-byte boundary"
        ));
    }

    // Instantiate a reader and a writer pointing at the same `futex_addr`, set up
    // for the same length: the length of a `u32`.
    let (reader, writer) = user_space.reader_writer(futex_addr, size_of::<u32>())?;

    // `VmWriter::atomic_compare_exchange` uses relaxed ordering on weakly-ordered
    // architectures (AArch64/RISC-V/LoongArch). Issue a release fence before the
    // CAS loop so the prior `entry_ptr->next` read in `wake_robust_list` completes
    // before publishing `FUTEX_OWNER_DIED` transfers mutex ownership to a
    // contending thread that could overwrite or free the entry.
    atomic::fence(Ordering::Release);

    let mut old_val: u32 = reader.atomic_load()?;
    loop {
        let owner = old_val & FUTEX_TID_MASK;
        if owner != tid {
            // Special case for a dying thread that cleared the futex word to
            // unowned (`owner == 0`) while `list_op_pending` was set before it
            // could wake waiters. Leave futexes owned by another live thread
            // untouched.
            if origin == RobustEntryOrigin::Pending
                && kind == RobustFutexKind::Regular
                && owner == 0
            {
                futex::futex_wake(futex_addr, 1, FutexVisibility::Shared)?;
            }
            break;
        }

        let new_val = (old_val & FUTEX_WAITERS) | FUTEX_OWNER_DIED;
        let (cur_val, is_swapped) = writer.atomic_compare_exchange(&reader, old_val, new_val)?;
        if !is_swapped {
            old_val = cur_val;
            continue;
        }

        // Regular (non-PI) entries wake one waiter when `FUTEX_WAITERS` is set,
        // while PI entries only mark `FUTEX_OWNER_DIED` because PI futex wakeup
        // is not yet implemented and does not use regular `futex_wake`.
        if kind == RobustFutexKind::Regular && new_val & FUTEX_WAITERS != 0 {
            debug!("wake the robust futex at {:#x}", futex_addr);
            futex::futex_wake(futex_addr, 1, FutexVisibility::Shared)?;
        }
        break;
    }

    Ok(())
}
