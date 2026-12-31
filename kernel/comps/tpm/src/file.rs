// SPDX-License-Identifier: MPL-2.0

//! Per-open TPM command execution, response handling and polling.

use alloc::{
    sync::{Arc, Weak},
    vec,
    vec::Vec,
};
use core::{
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    time::Duration,
};

use aster_core::{
    events::IoEvents,
    fs::{
        file::{PerOpenFileOps, StatusFlags},
        vfs::inode::FileOps,
    },
    prelude::*,
    process::signal::{PollHandle, Pollable, Pollee},
    thread::work_queue::{self, WorkPriority},
    time::{MonotonicClock, Timeout, Timer, TimerGuard},
};
use ostd::{
    mm::{FallibleVmRead, FallibleVmWrite, VmReader, VmWriter},
    sync::{Mutex, WaitQueue},
};
use tpm_core::{
    TPM_HEADER_SIZE,
    module::{IoErr, Space},
    types::TPM_BUFSIZE,
};

use crate::{
    device::TpmDevice,
    space_io::{SPACE_BUF, XmitErr},
};

const TPM_SIZE_FIELD_OFFSET: usize = 2;
const RESPONSE_TIMEOUT_SECS: u64 = 120;
const TPM2_RC_SIZE_RESPONSE: [u8; TPM_HEADER_SIZE] = [0x80, 0x01, 0, 0, 0, 0x0a, 0, 0, 0, 0x95];
const TPM2_RC_COMMAND_CODE_RESPONSE: [u8; TPM_HEADER_SIZE] =
    [0x80, 0x01, 0, 0, 0, 0x0a, 0, 0x0b, 0x01, 0x43];

struct WorkDrain {
    in_flight: AtomicUsize,
    wait: WaitQueue,
}

impl WorkDrain {
    fn new() -> Self {
        Self {
            in_flight: AtomicUsize::new(0),
            wait: WaitQueue::new(),
        }
    }

    fn begin(&self) {
        self.in_flight.fetch_add(1, Ordering::AcqRel);
    }

    fn finish(&self) {
        let old = self.in_flight.fetch_sub(1, Ordering::AcqRel);
        debug_assert!(old > 0);
        if old == 1 {
            self.wait.wake_all();
        }
    }

    // The caller must prevent any new begin() operations before draining.
    fn drain(&self) {
        self.wait
            .wait_until(|| (self.in_flight.load(Ordering::Acquire) == 0).then_some(()));
    }
}

struct FileState {
    response: Vec<u8>,
    offset: usize,
    response_read: bool,
    command_enqueued: bool,
    pending_cmd: Option<Vec<u8>>,
    async_error: Option<Errno>,
}

impl FileState {
    fn new() -> Self {
        Self {
            response: Vec::new(),
            offset: 0,
            response_read: true,
            command_enqueued: false,
            pending_cmd: None,
            async_error: None,
        }
    }

    fn busy(&self) -> bool {
        self.command_enqueued
            || (!self.response_read
                && (self.offset < self.response.len() || self.async_error.is_some()))
    }

    fn has_response(&self) -> bool {
        self.async_error.is_some() || self.offset < self.response.len()
    }

    fn events(&self) -> IoEvents {
        if self.has_response() {
            IoEvents::IN
        } else {
            IoEvents::OUT
        }
    }

    fn prepare(&mut self) {
        self.response.clear();
        self.offset = 0;
        self.response_read = false;
        self.async_error = None;
        self.command_enqueued = true;
    }

    fn complete(&mut self, result: core::result::Result<Vec<u8>, Errno>) {
        self.command_enqueued = false;
        self.pending_cmd = None;
        self.response.clear();
        self.offset = 0;
        self.async_error = None;
        match result {
            Ok(response) => {
                self.response = response;
                self.response_read = false;
            }
            Err(errno) => {
                self.async_error = Some(errno);
                self.response_read = false;
            }
        }
    }

    fn read(&mut self, writer: &mut VmWriter) -> Result<usize> {
        if let Some(errno) = self.async_error.take() {
            self.response_read = true;
            return Err(Error::new(errno));
        }
        if self.offset >= self.response.len() {
            return Ok(0);
        }
        let copied = match writer.write_fallible(&mut VmReader::from(&self.response[self.offset..]))
        {
            Ok(copied) => copied,
            Err(error) => {
                // Linux discards the complete response after copy_to_user() fails.
                self.response.clear();
                self.offset = 0;
                self.response_read = true;
                return Err(error.0.into());
            }
        };
        self.offset += copied;
        if copied > 0 {
            self.response_read = true;
        }
        if self.offset == self.response.len() || copied == 0 {
            self.response.clear();
            self.offset = 0;
        }
        Ok(copied)
    }
}

fn validate_command(command: &[u8]) -> Result<()> {
    let size = command
        .get(TPM_SIZE_FIELD_OFFSET..)
        .and_then(|bytes| bytes.first_chunk::<4>())
        .ok_or_else(|| errno!(EINVAL, "invalid TPM command length"))?;
    let declared = u32::from_be_bytes(*size) as usize;
    if command.len() < declared {
        return Err(errno!(EINVAL, "command size mismatch with header"));
    }
    Ok(())
}

enum Backend {
    Raw {
        chip: Arc<TpmDevice>,
        opened: Arc<AtomicBool>,
    },
    ResourceManaged {
        chip: Arc<TpmDevice>,
        space: Space,
        ctx_buf: Vec<u8>,
        ses_buf: Vec<u8>,
    },
}

impl Backend {
    fn chip(&self) -> &TpmDevice {
        match self {
            Self::Raw { chip, .. } | Self::ResourceManaged { chip, .. } => chip,
        }
    }

    fn execute(&mut self, mut command: Vec<u8>) -> core::result::Result<Vec<u8>, Errno> {
        if command.len() < TPM_HEADER_SIZE {
            // Match Linux on a fresh RM file. Never use bytes from an earlier
            // write to complete a truncated command code.
            return Ok(match self {
                Self::Raw { .. } => TPM2_RC_SIZE_RESPONSE.to_vec(),
                Self::ResourceManaged { .. } => TPM2_RC_COMMAND_CODE_RESPONSE.to_vec(),
            });
        }

        // Keep room for the fixed header if the chip under-reports its capacity.
        let response_len =
            core::cmp::max(self.chip().limits().max_response as usize, TPM_HEADER_SIZE);
        let mut response = vec![0u8; response_len];
        let len = match self {
            Self::Raw { chip, .. } => chip.exec(&command, &mut response).map_err(|_| Errno::EIO)?,
            Self::ResourceManaged {
                chip,
                space,
                ctx_buf,
                ses_buf,
            } => {
                let command_len = command.len();
                match chip.transmit_space(
                    space,
                    ctx_buf,
                    ses_buf,
                    &mut command,
                    command_len,
                    &mut response,
                ) {
                    Ok(len) => len,
                    Err(XmitErr::Unsupported) => {
                        response[..TPM_HEADER_SIZE].copy_from_slice(&TPM2_RC_COMMAND_CODE_RESPONSE);
                        TPM_HEADER_SIZE
                    }
                    Err(XmitErr::Malformed | XmitErr::BadHandle) => {
                        return Err(Errno::EINVAL);
                    }
                    Err(XmitErr::NoSlots | XmitErr::Io(IoErr::NoSpace)) => {
                        return Err(Errno::ENOMEM);
                    }
                    Err(XmitErr::Io(_)) => return Err(Errno::EIO),
                }
            }
        };
        response.truncate(len);
        Ok(response)
    }

    fn close(&mut self) {
        match self {
            Self::Raw { opened, .. } => opened.store(false, Ordering::Release),
            Self::ResourceManaged { chip, space, .. } => chip.close_space(space),
        }
    }
}

struct TpmFileShared {
    // File operations and asynchronous command completion lock the backend
    // before `state`. Timeout work takes `state` only, so it can finish
    // while a file operation drains it.
    backend: Mutex<Backend>,
    state: Mutex<FileState>,
    pollee: Pollee,
    timer: Arc<Timer>,
    async_work: WorkDrain,
    timeout_work: WorkDrain,
}

impl TpmFileShared {
    fn new(backend: Backend) -> Arc<Self> {
        Arc::new_cyclic(|weak: &Weak<Self>| {
            let weak = weak.clone();
            let timer = MonotonicClock::timer_manager().create_timer(move |_guard: TimerGuard| {
                if let Some(shared) = weak.upgrade() {
                    shared.timeout_work.begin();
                    let work_shared = shared.clone();
                    work_queue::submit_work_func(
                        move || {
                            work_shared.expire_response();
                            work_shared.timeout_work.finish();
                        },
                        WorkPriority::Normal,
                    );
                }
            });
            Self {
                backend: Mutex::new(backend),
                state: Mutex::new(FileState::new()),
                pollee: Pollee::new(),
                timer,
                async_work: WorkDrain::new(),
                timeout_work: WorkDrain::new(),
            }
        })
    }

    fn drain_response_timeout(&self) {
        self.timer.lock().cancel();
        self.timeout_work.drain();
    }

    fn arm_timeout(&self) {
        if self.state.lock().has_response() {
            self.timer
                .lock()
                .set_timeout(Timeout::After(Duration::from_secs(RESPONSE_TIMEOUT_SECS)));
        }
    }

    fn expire_response(&self) {
        let mut state = self.state.lock();
        if state.has_response() {
            state.response.clear();
            state.offset = 0;
            state.async_error = None;
            state.response_read = true;
        }
        drop(state);
        self.pollee.notify(IoEvents::OUT);
    }

    /// With `report`, the command's error is returned for the synchronous
    /// writer to answer with; otherwise it is left for the next `read`.
    fn finish_command(
        &self,
        result: core::result::Result<Vec<u8>, Errno>,
        report: bool,
    ) -> Option<Errno> {
        let error = {
            let mut state = self.state.lock();
            state.complete(result);
            if report {
                state.async_error.take()
            } else {
                None
            }
        };
        self.arm_timeout();
        self.pollee
            .notify(IoEvents::IN | IoEvents::OUT | IoEvents::ERR);
        error
    }

    fn process_pending(&self) {
        let mut backend = self.backend.lock();
        let command = self.state.lock().pending_cmd.take();
        let Some(command) = command else { return };
        // Release `state` so `poll`, which takes only `state`, stays responsive.
        let result = backend.execute(command);
        self.finish_command(result, false);
    }
}

pub(super) struct TpmFile {
    shared: Arc<TpmFileShared>,
}

impl TpmFile {
    pub(super) fn new_raw(chip: Arc<TpmDevice>, opened: Arc<AtomicBool>) -> Self {
        Self::new(Backend::Raw { chip, opened })
    }

    pub(super) fn new_rm(chip: Arc<TpmDevice>) -> Self {
        Self::new(Backend::ResourceManaged {
            chip,
            space: Space::new(),
            ctx_buf: vec![0u8; SPACE_BUF],
            ses_buf: vec![0u8; SPACE_BUF],
        })
    }

    fn new(backend: Backend) -> Self {
        Self {
            shared: TpmFileShared::new(backend),
        }
    }
}

impl Drop for TpmFile {
    fn drop(&mut self) {
        self.shared.async_work.drain();
        self.shared.drain_response_timeout();
        self.shared.backend.lock().close();
    }
}

impl Pollable for TpmFile {
    fn poll(&self, mask: IoEvents, poller: Option<&mut PollHandle>) -> IoEvents {
        self.shared
            .pollee
            .poll_with(mask, poller, || self.shared.state.lock().events())
    }
}

impl FileOps for TpmFile {
    fn read_at(&self, _offset: usize, writer: &mut VmWriter, _flags: StatusFlags) -> Result<usize> {
        let _backend = self.shared.backend.lock();
        let (result, drained) = {
            let mut state = self.shared.state.lock();
            let result = state.read(writer);
            let drained = !state.has_response();
            (result, drained)
        };
        if drained {
            self.shared.drain_response_timeout();
        }
        self.shared.pollee.invalidate();
        result
    }

    fn write_at(&self, _offset: usize, reader: &mut VmReader, flags: StatusFlags) -> Result<usize> {
        let command_len = reader.remain();
        if command_len > TPM_BUFSIZE {
            return Err(errno!(E2BIG, "TPM command too large"));
        }

        let mut backend = self.shared.backend.lock();
        let command = {
            let state = self.shared.state.lock();
            if state.busy() {
                return Err(errno!(EBUSY, "TPM file is busy"));
            }
            let mut command = vec![0u8; command_len];
            reader.read_fallible(&mut VmWriter::from(&mut command[..]))?;
            validate_command(&command)?;
            command
        };

        // A partial read permits a new write. Retire any timeout belonging to
        // that old response before starting the accepted command lifecycle.
        self.shared.drain_response_timeout();

        let mut state = self.shared.state.lock();
        state.prepare();
        if flags.contains(StatusFlags::O_NONBLOCK) {
            state.pending_cmd = Some(command);
            drop(state);
            self.shared.async_work.begin();
            let shared = self.shared.clone();
            work_queue::submit_work_func(
                move || {
                    shared.process_pending();
                    shared.async_work.finish();
                },
                WorkPriority::Normal,
            );
            self.shared.pollee.notify(IoEvents::OUT);
            return Ok(command_len);
        }
        drop(state);
        let result = backend.execute(command);
        if let Some(errno) = self.shared.finish_command(result, true) {
            return Err(Error::new(errno));
        }
        Ok(command_len)
    }
}

impl PerOpenFileOps for TpmFile {
    fn check_seekable(&self) -> Result<()> {
        Err(errno!(ESPIPE, "the TPM device is not seekable"))
    }

    fn is_offset_aware(&self) -> bool {
        false
    }
}
