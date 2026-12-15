// SPDX-License-Identifier: MPL-2.0

//! Common utilities for PS/2 devices.

use alloc::{boxed::Box, sync::Arc};

use ostd::sync::{LocalIrqDisabled, SpinLock};
use spin::Once;

use crate::{
    controller::{self, I8042ControllerError, Timeout},
    serio::{SerioPort, SerioReceiver},
};

const PS2_BAT_OK: u8 = 0xAA;

const PS2_ACK: u8 = 0xFA;
const PS2_NAK: u8 = 0xFE;
const PS2_ERR: u8 = 0xFC;

/// PS/2 device commands.
pub(super) trait Command {
    const CMD_BYTE: u8;
    const DATA_LEN: usize;
    const RES_LEN: usize;

    type Args: AsRef<[u8]>;
    type Response: AsMut<[u8]>;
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

                type Args = [u8; $dlen];
                type Response = [u8; $rlen];
            }
        )*
    };
}
pub(super) use define_commands;

define_commands! {
    Reset, 0xFF, fn([u8; 0]) -> [u8; 2];
}

/// Sends commands through a port while its driver probes the device.
pub(super) struct CommandCtx<'a> {
    port: &'a SerioPort,
    receiver: Arc<Ps2Receiver>,
}

impl<'a> CommandCtx<'a> {
    pub(super) fn new(port: &'a SerioPort) -> Self {
        let receiver = Arc::new(Ps2Receiver {
            reply: SpinLock::new(Reply::default()),
            input: Once::new(),
        });
        port.set_receiver(Some(receiver.clone()));
        Self { port, receiver }
    }

    pub(super) fn set_input_handler(self, handler: impl Fn(u8) + Send + Sync + 'static) {
        // A driver may tolerate a timed-out command with a partial reply.
        *self.receiver.reply.lock() = Reply::default();
        self.receiver.input.call_once(|| Box::new(handler));
    }

    pub(super) fn reset(&mut self) -> Result<Option<u8>, I8042ControllerError> {
        // The device replies with an ACK, a self-test result and an optional ID.
        self.send_command::<Reset>(&[])?;

        if self.read(0, Timeout::Long)? != PS2_BAT_OK {
            return Err(I8042ControllerError::DeviceResetFailed);
        }
        Ok(self.read(1, Timeout::Short).ok())
    }

    pub(super) fn command<C: Command>(
        &mut self,
        args: &C::Args,
        out: &mut C::Response,
    ) -> Result<(), I8042ControllerError> {
        self.send_command::<C>(args)?;

        for (index, slot) in out.as_mut().iter_mut().enumerate() {
            *slot = self.read(index, Timeout::Short)?;
        }
        Ok(())
    }

    fn send_command<C: Command>(&self, args: &C::Args) -> Result<(), I8042ControllerError> {
        // An IRQ may deliver the entire reply before the sender observes the final ACK.
        *self.receiver.reply.lock() = Reply::new::<C>();

        self.send(C::CMD_BYTE)?;
        for &arg in args.as_ref() {
            self.send(arg)?;
        }
        Ok(())
    }

    fn send(&self, byte: u8) -> Result<(), I8042ControllerError> {
        self.receiver.reply.lock().ack_result = None;
        self.port.write(byte)?;

        controller::spin_wait_until(Timeout::Short, || self.receiver.reply.lock().ack_result)
            .ok_or(I8042ControllerError::NoInput)?
    }

    fn read(&self, index: usize, timeout: Timeout) -> Result<u8, I8042ControllerError> {
        controller::spin_wait_until(timeout, || {
            let reply = self.receiver.reply.lock();
            (index < reply.len).then(|| reply.bytes[index])
        })
        .ok_or(I8042ControllerError::NoInput)
    }
}

impl Drop for CommandCtx<'_> {
    fn drop(&mut self) {
        if self.receiver.input.get().is_none() {
            // Probe failed. A later probe will install a fresh receiver.
            self.port.set_receiver(None);
        }
    }
}

/// One receiver handles both command replies and normal input for the lifetime of the binding.
struct Ps2Receiver {
    reply: SpinLock<Reply, LocalIrqDisabled>,
    input: Once<Box<dyn Fn(u8) + Send + Sync>>,
}

impl SerioReceiver for Ps2Receiver {
    fn receive(&self, data: u8) {
        if self.reply.lock().accept(data) {
            return;
        }

        if let Some(handler) = self.input.get() {
            handler(data);
        }
    }
}

// Reset and Get ID can return up to two bytes after the ACK.
const MAX_REPLY_LEN: usize = 2;

#[derive(Default)]
struct Reply {
    remaining_acks: usize,
    ack_result: Option<Result<(), I8042ControllerError>>,
    bytes: [u8; MAX_REPLY_LEN],
    len: usize,
    expected: usize,
}

impl Reply {
    fn new<C: Command>() -> Self {
        const { assert!(C::RES_LEN <= MAX_REPLY_LEN) }

        Self {
            remaining_acks: 1 + C::DATA_LEN,
            expected: C::RES_LEN,
            ..Self::default()
        }
    }

    fn accept(&mut self, byte: u8) -> bool {
        // Reply data can arrive immediately after the final ACK.
        if self.remaining_acks > 0 {
            if self.ack_result.is_some() {
                return false;
            }
            self.ack_result = Some(match byte {
                PS2_ACK => {
                    self.remaining_acks -= 1;
                    Ok(())
                }
                PS2_NAK | PS2_ERR => Err(I8042ControllerError::DeviceResetFailed),
                _ => return false,
            });
            return true;
        }

        if self.len == self.expected {
            return false;
        }
        self.bytes[self.len] = byte;
        self.len += 1;
        true
    }
}
