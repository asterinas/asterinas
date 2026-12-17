// SPDX-License-Identifier: MPL-2.0

//! Common utilities for PS/2 devices.

use aster_core::time::wait::WaitTimeout;
use ostd::sync::{LocalIrqDisabled, SpinLock, WaitQueue};

use crate::controller::{I8042ControllerError, Timeout};

const PS2_CMD_RESET: u8 = 0xFF;
const PS2_BAT_OK: u8 = 0xAA;

const PS2_ACK: u8 = 0xFA;
const PS2_NAK: u8 = 0xFE;
const PS2_ERR: u8 = 0xFC;
const PS2_RESULTS: &[u8] = &[PS2_ACK, PS2_NAK, PS2_ERR];

/// PS/2 device commands.
pub(super) trait Command {
    const CMD_BYTE: u8;
    const DATA_LEN: usize;
    const RES_LEN: usize;
}

macro_rules! define_commands {
    (
        $(
            $name:ident, $cmd:literal, fn([u8; $dlen:literal]) -> [u8; $rlen:literal];
        )*
    ) => {
        $(
            pub(super) struct $name;
            impl Command for $name {
                const CMD_BYTE: u8 = $cmd;
                const DATA_LEN: usize = $dlen;
                const RES_LEN: usize = $rlen;
            }
        )*
    };
}
pub(super) use define_commands;

/// A PS/2 port whose interrupt handler delivers the replies to device commands.
pub(super) struct Ps2Port {
    replies: SpinLock<Replies, LocalIrqDisabled>,
    wait_queue: WaitQueue,
}

impl Ps2Port {
    pub(super) const fn new() -> Self {
        Self {
            replies: SpinLock::new(Replies::new()),
            wait_queue: WaitQueue::new(),
        }
    }

    /// Starts treating received bytes as replies to device commands.
    pub(super) fn begin_commands(&self) {
        let mut replies = self.replies.lock();
        replies.is_running_commands = true;
        replies.len = 0;
    }

    /// Stops treating received bytes as replies to device commands.
    pub(super) fn end_commands(&self) {
        self.replies.lock().is_running_commands = false;
    }

    /// Takes a byte received by the interrupt handler if a command is waiting for it.
    pub(super) fn handle_reply(&self, data: u8) -> bool {
        let mut replies = self.replies.lock();
        if !replies.is_running_commands {
            return false;
        }
        if !replies.push(data) {
            ostd::warn!("PS/2 command reply 0x{:02X} dropped", data);
        }
        drop(replies);

        self.wait_queue.wake_all();
        true
    }

    pub(super) fn wait_and_recv_data(&self) -> Result<u8, I8042ControllerError> {
        self.wait_until(Timeout::Short, || self.replies.lock().pop())
    }

    /// Waits a long time for the data to be received.
    ///
    /// This is usually used when performing a reset that takes a long time to complete.
    pub(super) fn wait_long_and_recv_data(&self) -> Result<u8, I8042ControllerError> {
        self.wait_until(Timeout::Long, || self.replies.lock().pop())
    }

    /// Waits for the specified data to be received.
    ///
    /// This is typically used when waiting for an acknowledgment of a command. Any garbage data
    /// before the acknowledgment is ignored.
    pub(super) fn wait_for_specific_data(&self, data: &[u8]) -> Result<u8, I8042ControllerError> {
        self.wait_until(Timeout::Short, || {
            let mut replies = self.replies.lock();
            while let Some(val) = replies.pop() {
                if data.contains(&val) {
                    return Some(val);
                }
            }
            None
        })
    }

    fn wait_until(
        &self,
        timeout: Timeout,
        cond: impl FnMut() -> Option<u8>,
    ) -> Result<u8, I8042ControllerError> {
        self.wait_queue
            .wait_until_or_timeout(cond, &timeout.as_duration())
            .map_err(|_| I8042ControllerError::NoInput)
    }
}

/// Bytes received while device commands are running.
struct Replies {
    is_running_commands: bool,
    buf: [u8; Self::CAPACITY],
    len: usize,
}

impl Replies {
    /// Linux's `struct ps2dev` also buffers 8 reply bytes.
    ///
    /// Reference: <https://elixir.bootlin.com/linux/v7.0/source/include/linux/libps2.h>
    const CAPACITY: usize = 8;

    const fn new() -> Self {
        Self {
            is_running_commands: false,
            buf: [0; Self::CAPACITY],
            len: 0,
        }
    }

    fn push(&mut self, data: u8) -> bool {
        if self.len == Self::CAPACITY {
            return false;
        }
        self.buf[self.len] = data;
        self.len += 1;
        true
    }

    fn pop(&mut self) -> Option<u8> {
        if self.len == 0 {
            return None;
        }
        let data = self.buf[0];
        self.buf.copy_within(1..self.len, 0);
        self.len -= 1;
        Some(data)
    }
}

/// Context to perform PS/2 commands.
pub(super) trait CommandCtx {
    fn port(&self) -> &Ps2Port;

    fn write_to_port(&mut self, data: u8) -> Result<(), I8042ControllerError>;

    fn reset(&mut self) -> Result<Option<u8>, I8042ControllerError> {
        // Reset the device by sending `PS2_CMD_RESET` (reset command, supported by all PS/2
        // devices).
        self.write_to_port(PS2_CMD_RESET)?;

        let port = self.port();

        // The response should be `PS2_ACK` and `PS2_BAT_OK`, followed by the device PS/2 ID.
        if port.wait_for_specific_data(PS2_RESULTS)? != PS2_ACK {
            return Err(I8042ControllerError::DeviceResetFailed);
        }
        // The reset command may take some time to finish. So we use `wait_long_and_recv_data`.
        if port.wait_long_and_recv_data()? != PS2_BAT_OK {
            return Err(I8042ControllerError::DeviceResetFailed);
        }
        // Some keyboards won't reply its device ID. So we don't report any error here.
        Ok(port.wait_and_recv_data().ok())
    }

    fn command<C: Command>(
        &mut self,
        args: &[u8],
        out: &mut [u8],
    ) -> Result<(), I8042ControllerError> {
        assert_eq!(args.len(), C::DATA_LEN);
        assert_eq!(out.len(), C::RES_LEN);

        // Send the command.
        self.write_to_port(C::CMD_BYTE)?;
        if self.port().wait_for_specific_data(PS2_RESULTS)? != PS2_ACK {
            return Err(I8042ControllerError::DeviceResetFailed);
        }

        // Send the arguments.
        for &arg in args {
            self.write_to_port(arg)?;
            if self.port().wait_for_specific_data(PS2_RESULTS)? != PS2_ACK {
                return Err(I8042ControllerError::DeviceResetFailed);
            }
        }

        // Receive the response.
        for slot in out.iter_mut() {
            *slot = self.port().wait_and_recv_data()?;
        }

        Ok(())
    }
}

#[cfg(ktest)]
mod tests {
    use ostd::prelude::*;

    use super::*;

    fn pop(port: &Ps2Port) -> Option<u8> {
        port.replies.lock().pop()
    }

    #[ktest]
    fn bytes_outside_commands_are_not_replies() {
        let port = Ps2Port::new();
        assert!(!port.handle_reply(PS2_ACK));

        port.begin_commands();
        port.end_commands();
        assert!(!port.handle_reply(PS2_ACK));
        assert_eq!(pop(&port), None);
    }

    #[ktest]
    fn replies_are_received_in_order() {
        let port = Ps2Port::new();
        port.begin_commands();
        for data in [PS2_ACK, 0xAB, 0x83] {
            assert!(port.handle_reply(data));
        }

        assert_eq!(pop(&port), Some(PS2_ACK));
        assert_eq!(pop(&port), Some(0xAB));
        assert_eq!(pop(&port), Some(0x83));
        assert_eq!(pop(&port), None);
    }

    #[ktest]
    fn stale_replies_are_discarded() {
        let port = Ps2Port::new();
        port.begin_commands();
        assert!(port.handle_reply(PS2_BAT_OK));

        port.begin_commands();
        assert_eq!(pop(&port), None);
    }

    #[ktest]
    fn replies_beyond_capacity_are_dropped() {
        let port = Ps2Port::new();
        port.begin_commands();
        for data in 0..=Replies::CAPACITY as u8 {
            assert!(port.handle_reply(data));
        }

        for data in 0..Replies::CAPACITY as u8 {
            assert_eq!(pop(&port), Some(data));
        }
        assert_eq!(pop(&port), None);
    }
}
