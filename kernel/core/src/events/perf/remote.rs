// SPDX-License-Identifier: MPL-2.0

//! Runs queued PMU operations on the CPU that owns the counter.
//!
//! Each CPU's timer callback services a bounded batch from its own request queue.

use core::sync::atomic::{AtomicBool, Ordering};

use ostd::{
    cpu::{CpuId, PinCurrentCpu},
    cpu_local,
    irq::{self, DisabledLocalIrqGuard},
    sync::{LocalIrqDisabled, Waiter},
    task::atomic_mode,
};

use crate::prelude::*;

const MAX_QUEUED_REQUESTS: usize = 32;
const MAX_REQUESTS_PER_TICK: usize = 8;

type Request = Box<dyn FnOnce() + Send>;

cpu_local! {
    static REQUESTS: SpinLock<Option<VecDeque<Request>>, LocalIrqDisabled> =
        SpinLock::new(None);
    static HAS_REQUESTS: AtomicBool = AtomicBool::new(false);
}

/// Preallocates the current CPU's request queue.
///
/// Call before this CPU begins servicing remote PMU operations.
/// If allocation fails, callers receive `ENOMEM` when attempting to queue an operation on this CPU.
pub(super) fn init_on_cpu() {
    let mut requests = VecDeque::new();
    if requests.try_reserve_exact(MAX_QUEUED_REQUESTS).is_err() {
        error!("unable to allocate the remote PMU request queue");
        return;
    }
    let irq_guard = irq::disable_local();
    *REQUESTS.get_on_cpu(irq_guard.current_cpu()).lock() = Some(requests);
}

/// Queues an operation on `cpu` and returns its result.
///
/// The caller waits in a task context that may sleep
/// and must release any lock needed to complete the operation.
/// The target CPU runs the operation in its timer callback with local interrupts disabled.
///
/// Returns `EBUSY` if the target CPU's request queue is full.
/// Returns `ENOMEM` if the target CPU's queue is unavailable.
pub(super) fn call_on_cpu<T: Send + 'static>(
    cpu: CpuId,
    operation: impl FnOnce() -> T + Send + 'static,
) -> Result<T> {
    atomic_mode::might_sleep();
    let (waiter, waker) = Waiter::new_pair();
    let result = Arc::new(SpinLock::<Option<T>, LocalIrqDisabled>::new(None));
    let remote_result = result.clone();
    let request = Box::new(move || {
        let value = operation();
        *remote_result.lock() = Some(value);
        waker.wake_up();
    });

    {
        let mut queue = REQUESTS.get_on_cpu(cpu).lock();
        let requests = queue
            .as_mut()
            .ok_or_else(|| errno!(ENOMEM, "the PMU owner CPU has no request queue"))?;
        if requests.len() == MAX_QUEUED_REQUESTS {
            return Err(errno!(EBUSY, "the PMU owner CPU request queue is full"));
        }
        requests.push_back(request);
        HAS_REQUESTS.get_on_cpu(cpu).store(true, Ordering::Release);
    }

    waiter.wait();
    let value = result.lock().take();
    debug_assert!(
        value.is_some(),
        "the PMU request woke before publishing its result"
    );
    value.ok_or_else(|| errno!(EIO, "missing PMU request result"))
}

/// Runs a bounded batch of requests queued on the current CPU.
///
/// Each operation runs without the queue lock held.
pub(super) fn service_requests(irq_guard: &DisabledLocalIrqGuard) {
    let cpu = irq_guard.current_cpu();
    let pending = HAS_REQUESTS.get_on_cpu(cpu);
    if !pending.load(Ordering::Acquire) {
        return;
    }

    for _ in 0..MAX_REQUESTS_PER_TICK {
        let mut queue = REQUESTS.get_on_cpu(cpu).lock();
        let Some(request) = queue.as_mut().and_then(VecDeque::pop_front) else {
            pending.store(false, Ordering::Release);
            break;
        };
        drop(queue);
        request();
    }
}
