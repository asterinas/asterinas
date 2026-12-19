// SPDX-License-Identifier: MPL-2.0

//! Robust futex list support.

use core::mem::offset_of;

use ostd::{const_assert, mm::VmIo};

use super::{
    PosixThread, ThreadLocal,
    futex::{FutexVisibility, futex_wake},
};
use crate::{prelude::*, thread::Tid};

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
struct RobustList {
    next: Vaddr, // *const RobustList
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(crate) struct RobustListHead {
    /// Linked list of lock entries.
    ///
    /// If it points to the head of the list, then it is the end of the list.
    /// If it is an invalid user-space pointer or a null pointer, stop iterating
    /// the list.
    list: RobustList,
    /// Specifies the offset from the address of the lock entry to the address
    /// of the futex.
    futex_offset: isize,
    /// Contains a transient copy of the address of the lock entry during list
    /// insertion and removal.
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

const ROBUST_LIST_LIMIT: usize = 2048;

const FUTEX_ROBUST_MOD_PI: Vaddr = 0x1;
const FUTEX_ROBUST_MOD_MASK: Vaddr = FUTEX_ROBUST_MOD_PI;

const FUTEX_WAITERS: u32 = 0x8000_0000;
const FUTEX_OWNER_DIED: u32 = 0x4000_0000;
const FUTEX_TID_MASK: u32 = 0x3FFF_FFFF;

/// Strips the modifier bit from a robust list entry pointer, returning the
/// entry address and whether the priority-inheritance modifier bit was set.
fn strip_robust_entry_mod(raw_entry_ptr: Vaddr) -> (Vaddr, bool) {
    let is_pi = (raw_entry_ptr & FUTEX_ROBUST_MOD_PI) != 0;
    (raw_entry_ptr & !FUTEX_ROBUST_MOD_MASK, is_pi)
}

/// Walks the thread's robust futex list, marking owned futexes as dead and waking waiters.
///
/// This corresponds to Linux's `exit_robust_list`. Errors are silently ignored.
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
    let (mut entry_ptr, mut cur_pi) = strip_robust_entry_mod(head.list.next);
    let (pending_ptr, pending_pi) = strip_robust_entry_mod(head.list_op_pending);

    for _ in 0..ROBUST_LIST_LIMIT {
        if entry_ptr == head_ptr {
            break;
        }
        if entry_ptr == 0 {
            return;
        }

        // Fetch the next entry before waking the current futex, since waking
        // may allow another thread to acquire and unlink or free this entry.
        let next_entry = user_space.read_val::<RobustList>(entry_ptr);

        // A pending lock may already be on the list, so avoid processing it twice.
        if entry_ptr != pending_ptr {
            let Some(futex_addr) = head.futex_addr(entry_ptr) else {
                return;
            };
            if let Err(err) = wake_robust_futex(&user_space, futex_addr, tid, cur_pi, false) {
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
        (entry_ptr, cur_pi) = strip_robust_entry_mod(next_node.next);
    }

    if pending_ptr != 0
        && let Some(futex_addr) = head.futex_addr(pending_ptr)
        && let Err(err) = wake_robust_futex(&user_space, futex_addr, tid, pending_pi, true)
    {
        debug!(
            "exit: cannot wake the pending robust futex at {:#x}: {:?}",
            futex_addr, err
        );
    }
}

/// Attempts to wake a robust futex owned by the given thread.
///
/// If the futex at `futex_addr` is still owned by `tid`, it is marked with
/// `FUTEX_OWNER_DIED` and one waiter (if any) is woken.
/// If the futex is owned by another thread, the operation is canceled, except
/// for the pending-operation unlock race case on regular (non-PI) futexes.
fn wake_robust_futex(
    user_space: &CurrentUserSpace<'_>,
    futex_addr: Vaddr,
    tid: Tid,
    is_pi: bool,
    is_pending: bool,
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

    let mut old_val: u32 = reader.atomic_load()?;
    loop {
        let owner = old_val & FUTEX_TID_MASK;
        if owner != tid {
            // Special case for a dying thread that cleared the futex word or was
            // woken while `list_op_pending` was set before it could wake waiters.
            if is_pending && !is_pi && (owner == 0 || old_val & FUTEX_WAITERS == 0) {
                let _ = futex_wake(futex_addr, 1, FutexVisibility::Shared);
            }
            break;
        }

        let new_val = (old_val & FUTEX_WAITERS) | FUTEX_OWNER_DIED;
        match writer.atomic_compare_exchange(&reader, old_val, new_val)? {
            (cur_val, false) => old_val = cur_val, // Try again with `cur_val`.
            (_, true) => {
                // Wake up one waiter and break out from the loop.
                if !is_pi && new_val & FUTEX_WAITERS != 0 {
                    debug!("wake the robust futex at {:#x}", futex_addr);
                    futex_wake(futex_addr, 1, FutexVisibility::Shared)?;
                }
                break;
            }
        }
    }

    Ok(())
}
