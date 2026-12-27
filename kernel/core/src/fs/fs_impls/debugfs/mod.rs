// SPDX-License-Identifier: MPL-2.0

//! Minimal runtime control for statically registered Debug log sites.
//!
//! Reading the control file lists the source location and flags of each Debug
//! site. Each write submits a batch of `[selector value]... action` commands, with
//! newlines or semicolons as separators. The selector identifies the sites and
//! the action adds, removes, or replaces their flags. Bare `+p` and `-p`
//! enable and disable every registered Debug site, respectively.
//!
//! Commands run in input order. If one fails, the remaining commands still run,
//! and the write returns the last error. Successful updates are kept.

use aster_util::printer::VmPrinter;
use ostd::log;

use self::{command::execute_commands, flags::DisplayFlags};
use crate::{
    prelude::*,
    process::{UserNamespace, credentials::capabilities::CapSet, posix_thread::AsPosixThread},
    security::lsm::hooks as lsm_hooks,
};

mod command;
mod flags;

const MAX_WRITE_BYTES: usize = 4095;

fn read_command_bytes(reader: &mut VmReader) -> Result<Vec<u8>> {
    let len = match reader.remain() {
        0 => return Ok(Vec::new()),
        len @ 1..=MAX_WRITE_BYTES => len,
        _ => return Err(errno!(E2BIG, "dynamic debug write exceeds 4095 bytes")),
    };

    // Copy the whole write before applying commands so a user-memory fault
    // cannot leave earlier commands applied. Size the buffer to the input
    // instead of reserving a full page on the kernel stack.
    let mut bytes = vec![0; len];
    let mut dst = VmWriter::from(bytes.as_mut_slice()).to_fallible();
    reader.read_fallible(&mut dst)?;
    Ok(bytes)
}

pub(super) fn read_control(offset: usize, writer: &mut VmWriter) -> Result<usize> {
    let capacity = writer.avail();
    let mut out = VmPrinter::new_skip(writer, offset);
    for (id, site) in log::sites().enumerate() {
        if out.bytes_written() == capacity {
            break;
        }
        let flags = DisplayFlags(site.flags());
        writeln!(
            out,
            "{id} {}:{} {} ={flags}",
            site.file(),
            site.line(),
            site.module()
        )?;
    }
    Ok(out.bytes_written())
}

pub(super) fn write_control(reader: &mut VmReader) -> Result<usize> {
    lsm_hooks::on_capable(lsm_hooks::CapableContext::new(
        UserNamespace::get_init_singleton().as_ref(),
        current_thread!()
            .as_posix_thread()
            .ok_or_else(|| errno!(EPERM, "a POSIX thread is required"))?,
        CapSet::SYS_ADMIN,
    ))?;
    let bytes = read_command_bytes(reader)?;
    execute_commands(&bytes, |command| command.apply())?;
    Ok(bytes.len())
}

#[cfg(ktest)]
mod tests {
    use ostd::prelude::ktest;

    use super::*;

    #[ktest]
    fn write_size_limit() {
        let input = vec![b' '; MAX_WRITE_BYTES + 1];
        for len in [0, 256, MAX_WRITE_BYTES] {
            let mut reader = VmReader::from(&input[..len]).to_fallible();
            assert_eq!(read_command_bytes(&mut reader).unwrap(), &input[..len]);
            assert_eq!(reader.remain(), 0);
        }
        let mut reader = VmReader::from(input.as_slice()).to_fallible();
        assert_eq!(
            read_command_bytes(&mut reader).unwrap_err().error(),
            Errno::E2BIG
        );
        assert_eq!(reader.remain(), input.len());
    }
}
