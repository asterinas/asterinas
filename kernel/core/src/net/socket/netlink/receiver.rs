// SPDX-License-Identifier: MPL-2.0

use crate::{events::IoEvents, prelude::*, process::signal::Pollee};

pub(crate) struct MessageReceiver<Message> {
    message_queue: Arc<Mutex<MessageQueue<Message>>>,
    pollee: Pollee,
}

pub(super) struct MessageQueue<Message> {
    messages: VecDeque<Message>,
    total_length: usize,
    error: Option<Error>,
}

impl<Message> MessageQueue<Message> {
    /// Creates a pair of a [`MessageQueue`] and a [`MessageReceiver`].
    pub(super) fn new_pair(pollee: Pollee) -> (Arc<Mutex<Self>>, MessageReceiver<Message>) {
        let queue = Arc::new(Mutex::new(Self {
            messages: VecDeque::new(),
            total_length: 0,
            error: None,
        }));
        let receiver = MessageReceiver {
            message_queue: queue.clone(),
            pollee,
        };
        (queue, receiver)
    }

    /// Returns whether the message queue is empty.
    pub(super) fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }

    /// Returns whether the message queue contains errors.
    ///
    /// Currently, the message queue contains errors only if the queue is full
    /// but the kernel or a multicast sender still wants to enqueue new messages.
    pub(super) fn has_errors(&self) -> bool {
        self.error.is_some()
    }
}

/// Messages that fit into the [`MessageQueue`].
pub(crate) trait QueueableMessage {
    /// Counts and returns the length of the message.
    fn total_len(&self) -> usize;
}

impl<Message: QueueableMessage> MessageQueue<Message> {
    /// Dequeues a message if executing the closure returns `Ok((true, _))`.
    ///
    /// The closure will be executed with a reference to the message that is ready to be dequeued
    /// and the length of the message.
    ///
    /// If the queue contains errors (see [`Self::has_errors`]), the error will be cleared and
    /// returned. In this case, the closure will not be executed.
    pub(super) fn dequeue_if<F, R>(&mut self, f: F) -> Result<R>
    where
        F: FnOnce(&Message, usize) -> Result<(bool, R)>,
    {
        if let Some(error) = self.error.take() {
            return Err(error);
        }

        let Some(message) = self.messages.front() else {
            return Err(errno!(EAGAIN, "the receive buffer is empty"));
        };

        let length = message.total_len();
        let (should_pop, result) = f(message, length)?;
        if should_pop {
            self.messages.pop_front().unwrap();
            self.total_length -= length;
        }

        Ok(result)
    }

    /// Tries to enqueue a new message. Returns `false` if the buffer is full.
    #[must_use]
    pub(self) fn enqueue(&mut self, message: Message) -> bool {
        let length = message.total_len();

        if NETLINK_DEFAULT_BUF_SIZE - self.total_length < length {
            return false;
        }

        self.messages.push_back(message);
        self.total_length += length;

        true
    }
}

impl<Message: QueueableMessage> MessageReceiver<Message> {
    pub(super) fn enqueue_message_with_async_error(&self, message: Message) -> Result<()> {
        let result = {
            let mut queue = self.message_queue.lock();
            if queue.enqueue(message) {
                Ok(())
            } else {
                let error = errno!(ENOBUFS, "the receive buffer is full");
                queue.error = Some(error);
                Err(error)
            }
        };

        self.pollee.notify(if result.is_ok() {
            IoEvents::IN
        } else {
            IoEvents::ERR
        });
        result
    }

    /// Tries to enqueue a message, returning `EAGAIN` if the queue is full.
    pub(super) fn enqueue_message(&self, message: Message) -> Result<()> {
        if !self.message_queue.lock().enqueue(message) {
            return Err(errno!(
                EAGAIN,
                "the receive buffer of the destination socket is full"
            ));
        }

        self.pollee.notify(IoEvents::IN);
        Ok(())
    }
}

pub(in crate::net::socket) const NETLINK_DEFAULT_BUF_SIZE: usize = 65536;
