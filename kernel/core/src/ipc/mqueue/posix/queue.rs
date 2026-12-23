// SPDX-License-Identifier: MPL-2.0

//! Core data structures of a POSIX message queue.

use ostd::sync::WaitQueue;

use crate::{
    fs::file::InodeMode,
    prelude::*,
    process::{
        Gid, Pid, Process, Uid,
        posix_thread::AsPosixThread,
        signal::{
            c_types::{siginfo_t, sigval_t},
            constants::SI_MESGQ,
            sig_num::SigNum,
            signals::Signal,
        },
    },
    time::wait::ManagedTimeout,
};

/// POSIX message queue attributes (`struct mq_attr`).
///
/// The field layout matches the user-space ABI of `struct mq_attr`, where each
/// field is a `long`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod)]
pub(crate) struct MqAttr {
    /// Message queue flags; only `O_NONBLOCK` is meaningful.
    pub(crate) mq_flags: i64,
    /// Maximum number of messages allowed in the queue.
    pub(crate) mq_maxmsg: i64,
    /// Maximum size of a single message.
    pub(crate) mq_msgsize: i64,
    /// Number of messages currently queued.
    pub(crate) mq_curmsgs: i64,
}

/// A single message stored in a POSIX message queue.
pub(crate) struct MqMsg {
    /// Message priority. Higher values are dequeued first.
    priority: u32,
    /// Message payload.
    payload: Box<[u8]>,
}

/// A message reserved for one blocked receiver.
struct Receiver {
    message: Mutex<Option<MqMsg>>,
    wait_queue: WaitQueue,
}

#[derive(Default)]
struct QueueState {
    // The hard limits bound both counters on all supported 64-bit targets.
    curmsgs: i64,
    qsize: usize,
    messages: BTreeMap<u32, VecDeque<MqMsg>>,
    receivers: VecDeque<Arc<Receiver>>,
    notify: Option<MqNotify>,
}

/// The core state of a POSIX message queue.
///
/// The state lock serializes enqueue, receiver registration and notification.
/// Only the sender and cancellation path nest a receiver's message lock inside
/// the state lock. Signals and wakeups are issued after releasing both locks.
pub(crate) struct MqueueQueue {
    /// The user who created the queue.
    ///
    /// Together with the sticky-bit rule of the `mqueuefs` root directory, the
    /// owner decides who may unlink the queue.
    owner: Uid,
    /// The group of the user who created the queue.
    group: Gid,
    /// Queue permission mode, fixed at creation time.
    mode: InodeMode,
    /// Queue attributes.
    attr: MqAttr,
    state: Mutex<QueueState>,
    /// Senders waiting for space in the queue.
    senders: WaitQueue,
}

impl MqueueQueue {
    /// Creates a new, empty message queue with the given owner, group,
    /// permission, and limits.
    pub(crate) fn new(
        mode: InodeMode,
        owner: Uid,
        group: Gid,
        mq_maxmsg: i64,
        mq_msgsize: i64,
    ) -> Self {
        Self {
            owner,
            group,
            mode,
            attr: MqAttr {
                mq_flags: 0,
                mq_maxmsg,
                mq_msgsize,
                mq_curmsgs: 0,
            },

            state: Mutex::new(QueueState::default()),

            senders: WaitQueue::new(),
        }
    }

    /// Returns the queue permission mode.
    pub(crate) fn mode(&self) -> InodeMode {
        self.mode
    }

    /// Returns the user who created the queue.
    pub(crate) fn owner(&self) -> Uid {
        self.owner
    }

    /// Returns the group of the user who created the queue.
    pub(crate) fn group(&self) -> Gid {
        self.group
    }

    /// The immutable limit can be checked before copying a message.
    pub(crate) fn max_message_size(&self) -> usize {
        self.attr.mq_msgsize as usize
    }

    /// Returns a snapshot of the queue attributes.
    ///
    /// `mq_flags` is always zero here, because `O_NONBLOCK` is a property of
    /// each open file description rather than of the queue itself.
    pub(crate) fn attr(&self) -> MqAttr {
        MqAttr {
            mq_flags: 0,
            mq_maxmsg: self.attr.mq_maxmsg,
            mq_msgsize: self.attr.mq_msgsize,
            mq_curmsgs: self.state.lock().curmsgs,
        }
    }

    /// Returns the total number of payload bytes currently queued.
    pub(crate) fn qsize(&self) -> usize {
        self.state.lock().qsize
    }

    /// Registers a one-shot notification for this queue.
    ///
    /// Only one process may register a notification at a time. `signal` is the
    /// signal to deliver for `SIGEV_SIGNAL` and is `None` for `SIGEV_NONE`.
    pub(crate) fn register_notify(
        &self,
        owner: Pid,
        signal: Option<(SigNum, Arc<Process>, sigval_t)>,
    ) -> Result<()> {
        let notify = &mut self.state.lock().notify;
        if notify.is_some() {
            return Err(errno!(EBUSY));
        }
        *notify = Some(MqNotify { owner, signal });
        Ok(())
    }

    /// Cancels the notification registered by `owner`.
    ///
    /// Matching Linux, an attempt to cancel a notification registered by
    /// another process is silently ignored rather than reported as an error.
    pub(crate) fn unregister_notify(&self, owner: Pid) {
        let notify = &mut self.state.lock().notify;
        if notify
            .as_ref()
            .is_some_and(|registered| registered.owner == owner)
        {
            *notify = None;
        }
    }

    /// Sends a message to the queue.
    ///
    /// If the queue is full, this method blocks until space becomes available,
    /// the timeout expires, or the current thread is interrupted by a signal.
    pub(crate) fn send(
        &self,
        payload: Box<[u8]>,
        prio: u32,
        nonblock: bool,
        timeout: Option<ManagedTimeout<'static>>,
    ) -> Result<()> {
        let mut message = Some(MqMsg {
            priority: prio,
            payload,
        });
        let mut try_send = || {
            let mut state = self.state.lock();
            if state.curmsgs >= self.attr.mq_maxmsg {
                return None;
            }
            let msg = message.take()?;
            if let Some(receiver) = state.receivers.pop_front() {
                // Direct delivery leaves both the queue and registration intact.
                *receiver.message.lock() = Some(msg);
                return Some(Delivery::Direct(receiver));
            }

            let len = msg.payload.len();
            state.messages.entry(prio).or_default().push_back(msg);
            state.qsize += len;
            let was_empty = state.curmsgs == 0;
            state.curmsgs += 1;
            let notify = if was_empty { state.notify.take() } else { None };
            Some(Delivery::Queued(notify))
        };

        let delivery = if let Some(delivery) = try_send() {
            delivery
        } else if nonblock {
            return Err(errno!(EAGAIN));
        } else {
            self.senders
                .pause_until_or_timeout(try_send, timeout)
                .map_err(map_timeout)?
        };
        match delivery {
            Delivery::Direct(receiver) => {
                receiver.wait_queue.wake_all();
            }
            Delivery::Queued(Some(notify)) => notify.fire(),
            Delivery::Queued(None) => {}
        }
        Ok(())
    }

    /// Receives the oldest message at the highest priority.
    pub(crate) fn receive(
        &self,
        msg_len: usize,
        nonblock: bool,
        timeout: Option<ManagedTimeout<'static>>,
    ) -> Result<(Box<[u8]>, u32)> {
        // Linux checks the queue limit even when the queue is empty.
        if msg_len < self.max_message_size() {
            return Err(errno!(EMSGSIZE));
        }
        let receiver = {
            let mut state = self.state.lock();
            if let Some(mut entry) = state.messages.last_entry() {
                // Empty buckets are removed under this same lock.
                let msg = entry.get_mut().pop_front().unwrap();
                if entry.get().is_empty() {
                    entry.remove();
                }
                state.curmsgs -= 1;
                state.qsize -= msg.payload.len();
                drop(state);
                self.senders.wake_all();
                return Ok((msg.payload, msg.priority));
            }
            if nonblock {
                return Err(errno!(EAGAIN));
            }
            let receiver = Arc::new(Receiver {
                message: Mutex::new(None),
                wait_queue: WaitQueue::new(),
            });
            state.receivers.push_back(receiver.clone());
            receiver
        };

        let msg = match receiver
            .wait_queue
            .pause_until_or_timeout(|| receiver.message.lock().take(), timeout)
        {
            Ok(msg) => msg,
            Err(err) => {
                // A sender may have committed delivery just as the wait ended.
                let mut state = self.state.lock();
                if let Some(msg) = receiver.message.lock().take() {
                    msg
                } else {
                    state.receivers.retain(|r| !Arc::ptr_eq(r, &receiver));
                    return Err(map_timeout(err));
                }
            }
        };
        Ok((msg.payload, msg.priority))
    }
}

enum Delivery {
    Direct(Arc<Receiver>),
    Queued(Option<MqNotify>),
}

fn map_timeout(err: Error) -> Error {
    if err.error() == Errno::ETIME {
        errno!(ETIMEDOUT)
    } else {
        err
    }
}

/// A one-shot `mq_notify` registration.
struct MqNotify {
    /// The process that registered the notification.
    owner: Pid,
    /// The signal to deliver for `SIGEV_SIGNAL`; `None` for `SIGEV_NONE`.
    signal: Option<(SigNum, Arc<Process>, sigval_t)>,
}

impl MqNotify {
    /// Fires the notification, consuming it.
    fn fire(self) {
        if let Some((signo, process, value)) = self.signal {
            // The notification is delivered by the thread that made the queue
            // non-empty. If the current task is not a POSIX thread, there is no
            // pid/uid to report, so the notification is dropped rather than
            // panicking.
            let Some(current) = crate::thread::Thread::current() else {
                return;
            };
            let Some(posix_thread) = current.as_posix_thread() else {
                return;
            };

            let pid = posix_thread.process().pid();
            let uid = posix_thread.credentials().euid();
            let signal = MqNotifySignal::new(signo, value, pid, uid);
            process.enqueue_signal(Box::new(signal));
        }
    }
}

/// The signal delivered for a `SIGEV_SIGNAL` notification.
struct MqNotifySignal {
    num: SigNum,
    value: sigval_t,
    pid: Pid,
    uid: Uid,
}

impl Debug for MqNotifySignal {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("MqNotifySignal")
            .field("num", &self.num)
            .field("pid", &self.pid)
            .field("uid", &self.uid)
            .finish()
    }
}

impl MqNotifySignal {
    fn new(num: SigNum, value: sigval_t, pid: Pid, uid: Uid) -> Self {
        Self {
            num,
            value,
            pid,
            uid,
        }
    }
}

impl Signal for MqNotifySignal {
    fn num(&self) -> SigNum {
        self.num
    }

    fn to_info(&self) -> siginfo_t {
        let mut info = siginfo_t::new(self.num, SI_MESGQ);
        info.set_ptr(self.value.read_ptr());
        info.set_pid_uid(self.pid, self.uid);
        info
    }
}

#[cfg(ktest)]
mod test {
    use ostd::prelude::*;

    use super::*;
    use crate::thread::{Thread, kernel_thread::ThreadOptions};

    /// Creates a queue owned by root with `0o644` permissions.
    fn new_queue(mq_maxmsg: i64, mq_msgsize: i64) -> MqueueQueue {
        MqueueQueue::new(
            InodeMode::from_bits_truncate(0o644),
            Uid::new_root(),
            Gid::new_root(),
            mq_maxmsg,
            mq_msgsize,
        )
    }

    /// Converts a byte slice into an owned payload.
    fn payload(bytes: &[u8]) -> Box<[u8]> {
        Box::from(bytes)
    }

    #[ktest]
    fn send_receive_fifo() {
        let queue = new_queue(4, 8);
        queue.send(payload(&[1u8, 2, 3]), 0, false, None).unwrap();
        queue.send(payload(&[4u8, 5]), 0, false, None).unwrap();

        let (msg, prio) = queue.receive(8, false, None).unwrap();
        assert_eq!(prio, 0);
        assert_eq!(&*msg, [1u8, 2, 3].as_slice());

        let (msg, prio) = queue.receive(8, false, None).unwrap();
        assert_eq!(prio, 0);
        assert_eq!(&*msg, [4u8, 5].as_slice());
    }

    #[ktest]
    fn receive_by_priority() {
        let queue = new_queue(4, 8);
        queue.send(payload(&[1u8]), 1, false, None).unwrap();
        queue.send(payload(&[2u8]), 5, false, None).unwrap();
        queue.send(payload(&[3u8]), 3, false, None).unwrap();

        assert_eq!(queue.receive(8, false, None).unwrap().1, 5);
        assert_eq!(queue.receive(8, false, None).unwrap().1, 3);
        assert_eq!(queue.receive(8, false, None).unwrap().1, 1);
    }

    #[ktest]
    fn send_nonblock_full() {
        let queue = new_queue(1, 8);
        queue.send(payload(&[1u8]), 0, false, None).unwrap();

        assert_eq!(
            queue
                .send(payload(&[2u8]), 0, true, None)
                .unwrap_err()
                .error(),
            Errno::EAGAIN
        );
    }

    #[ktest]
    fn receive_nonblock_empty() {
        let queue = new_queue(4, 8);
        assert_eq!(
            queue.receive(8, true, None).unwrap_err().error(),
            Errno::EAGAIN
        );
    }

    #[ktest]
    fn receive_emsgsize_keeps_message() {
        let queue = new_queue(4, 8);
        assert_eq!(
            queue.receive(7, true, None).unwrap_err().error(),
            Errno::EMSGSIZE
        );
        queue
            .send(payload(&[1u8, 2, 3, 4]), 0, false, None)
            .unwrap();

        // A too-small buffer must not consume the message.
        assert_eq!(
            queue.receive(7, true, None).unwrap_err().error(),
            Errno::EMSGSIZE
        );

        let (msg, _) = queue.receive(8, false, None).unwrap();
        assert_eq!(&*msg, [1u8, 2, 3, 4].as_slice());
    }

    #[ktest]
    fn attr_and_qsize() {
        let queue = new_queue(4, 8);
        let attr = queue.attr();
        assert_eq!(attr.mq_maxmsg, 4);
        assert_eq!(attr.mq_msgsize, 8);
        assert_eq!(attr.mq_curmsgs, 0);
        assert_eq!(queue.qsize(), 0);

        queue.send(payload(&[1u8, 2, 3]), 0, false, None).unwrap();
        assert_eq!(queue.attr().mq_curmsgs, 1);
        assert_eq!(queue.qsize(), 3);

        queue.receive(8, false, None).unwrap();
        assert_eq!(queue.attr().mq_curmsgs, 0);
        assert_eq!(queue.qsize(), 0);
    }

    #[ktest]
    fn blocking_send() {
        let queue = Arc::new(new_queue(1, 8));
        queue.send(payload(&[1u8]), 0, false, None).unwrap();

        let queue_clone = queue.clone();
        let receiver = ThreadOptions::new(move || {
            Thread::yield_now();
            queue_clone.receive(8, false, None).unwrap();
        })
        .spawn();

        // Blocks until the receiver drains the queue.
        queue.send(payload(&[2u8]), 0, false, None).unwrap();

        receiver.join();
        assert_eq!(queue.attr().mq_curmsgs, 1);
    }

    #[ktest]
    fn blocking_receive() {
        let queue = Arc::new(new_queue(4, 8));
        queue.register_notify(1, None).unwrap();

        let queue_clone = queue.clone();
        let sender = ThreadOptions::new(move || {
            // Synchronize with registration, but bound the wait if it regresses.
            for _ in 0..100_000 {
                if !queue_clone.state.lock().receivers.is_empty() {
                    break;
                }
                Thread::yield_now();
            }
            queue_clone
                .send(payload(&[1u8, 2]), 0, false, None)
                .unwrap();
        })
        .spawn();

        let timeout = ManagedTimeout::new(core::time::Duration::from_secs(5));
        let (msg, prio) = queue.receive(8, false, Some(timeout)).unwrap();
        assert_eq!(prio, 0);
        assert_eq!(&*msg, [1u8, 2].as_slice());

        sender.join();
        assert_eq!(
            queue.register_notify(2, None).unwrap_err().error(),
            Errno::EBUSY
        );
        queue.send(payload(&[3]), 0, false, None).unwrap();
        queue.register_notify(2, None).unwrap();
    }

    #[ktest]
    fn notify_register_unregister() {
        let queue = new_queue(4, 8);

        queue.register_notify(1, None).unwrap();
        assert_eq!(
            queue.register_notify(2, None).unwrap_err().error(),
            Errno::EBUSY
        );

        // Cancelling another owner's notification is a no-op.
        queue.unregister_notify(3);
        assert_eq!(
            queue.register_notify(2, None).unwrap_err().error(),
            Errno::EBUSY
        );

        // Cancelling the correct owner frees the slot.
        queue.unregister_notify(1);
        queue.register_notify(2, None).unwrap();
    }
}
