// SPDX-License-Identifier: MPL-2.0

use aster_logger::dynamic_debug::{self, ControlError};
use aster_util::printer::VmPrinter;
use ostd::{log::dynamic_debug::UpdateError, mm::FallibleVmRead};

use crate::{
    events::IoEvents,
    fs::{
        file::{AccessMode, PerOpenFileOps, StatusFlags, mkmod},
        procfs::template::{ProcFile, ProcFileOpsByHandle},
        vfs::inode::{FileOps, Inode},
    },
    prelude::*,
    process::signal::{PollHandle, Pollable},
};

/// The privileged dynamic-debug control and per-open state snapshot.
pub(super) struct DynamicDebugFileOps;

impl DynamicDebugFileOps {
    pub(super) fn new_inode(parent: Weak<dyn Inode>) -> Arc<dyn Inode> {
        ProcFile::new(Self, parent, mkmod!(u+rw))
    }
}

impl ProcFileOpsByHandle for DynamicDebugFileOps {
    fn open(
        &self,
        access_mode: AccessMode,
        _status_flags: StatusFlags,
    ) -> Result<Box<dyn PerOpenFileOps>> {
        let snapshot = if access_mode.is_readable() {
            let snapshot = dynamic_debug::snapshot();
            let mut text = String::new();
            use core::fmt::Write;
            for rule in snapshot.rules {
                writeln!(text, "rule {} {}", rule.id(), rule.command()).unwrap();
            }
            for site in snapshot.sites {
                let descriptor = site.descriptor;
                writeln!(
                    text,
                    "{}:{} [{}] {} {}",
                    descriptor.file(),
                    descriptor.line(),
                    descriptor.module(),
                    descriptor.function(),
                    if site.enabled { "+p" } else { "-p" }
                )
                .unwrap();
            }
            Some(text)
        } else {
            None
        };
        Ok(Box::new(DynamicDebugHandle(snapshot)))
    }
}

struct DynamicDebugHandle(Option<String>);

impl Pollable for DynamicDebugHandle {
    fn poll(&self, mask: IoEvents, _poller: Option<&mut PollHandle>) -> IoEvents {
        (IoEvents::IN | IoEvents::OUT) & mask
    }
}

impl FileOps for DynamicDebugHandle {
    fn read_at(
        &self,
        offset: usize,
        writer: &mut VmWriter,
        _status_flags: StatusFlags,
    ) -> Result<usize> {
        let Some(snapshot) = &self.0 else {
            return Ok(0);
        };
        let mut printer = VmPrinter::new_skip(writer, offset);
        printer.write_bytes(snapshot.as_bytes())?;
        Ok(printer.bytes_written())
    }

    fn write_at(
        &self,
        offset: usize,
        reader: &mut VmReader,
        _status_flags: StatusFlags,
    ) -> Result<usize> {
        if offset != 0 {
            return Err(errno!(EINVAL, "control writes must begin at offset zero"));
        }
        let length = reader.remain();
        if length > dynamic_debug::MAX_COMMAND_BYTES {
            return Err(errno!(E2BIG, "control request is too large"));
        }
        let mut bytes = vec![0u8; length];
        let mut writer = VmWriter::from(bytes.as_mut_slice());
        reader
            .read_fallible(&mut writer)
            .map_err(|(error, _)| error)?;
        let input = core::str::from_utf8(&bytes)
            .map_err(|_| errno!(EINVAL, "control request must be UTF-8"))?;
        dynamic_debug::control(input).map_err(|error| match error {
            ControlError::InvalidInput => errno!(EINVAL, "invalid dynamic debug command"),
            ControlError::LimitExceeded => errno!(E2BIG, "dynamic debug limit exceeded"),
            ControlError::RuleNotFound => errno!(ENOENT, "dynamic debug rule does not exist"),
            ControlError::Update(UpdateError::Unavailable) => {
                errno!(EOPNOTSUPP, "dynamic debug is unavailable")
            }
            ControlError::Update(UpdateError::InvalidContext) => {
                errno!(EBUSY, "dynamic debug requires task context")
            }
            ControlError::Update(_) => errno!(EIO, "dynamic debug update failed"),
        })?;
        Ok(length)
    }
}

impl PerOpenFileOps for DynamicDebugHandle {
    fn check_seekable(&self) -> Result<()> {
        Ok(())
    }
    fn is_offset_aware(&self) -> bool {
        true
    }
}
