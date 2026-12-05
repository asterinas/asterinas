// SPDX-License-Identifier: MPL-2.0

use core::{fmt, mem};

use aster_bigtcp::socket::ReceiveBehavior;
use aster_rights::ReadOp;
use ostd::task::Task;

use super::{UnixStreamSocket, cred::SocketCred};
use crate::{
    fs::file::{
        FileLike,
        file_table::{FdFlags, FileTableInsert, get_file_fast},
    },
    net::socket::util::{CControlHeader, CControlType, CUserCred, ControlMessage, RecvFlags},
    prelude::*,
    process::{UserNamespace, credentials::capabilities::CapSet, posix_thread::AsPosixThread},
    security::lsm::hooks as lsm_hooks,
    util::net::CSocketOptionLevel,
};

/// The `SCM_RIGHTS` control message.
pub(crate) struct ScmRights {
    files: Vec<Arc<dyn FileLike>>,
}

impl Debug for ScmRights {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScmRights")
            .field("len", &self.files.len())
            .finish_non_exhaustive()
    }
}

/// The maximum number of the file descriptors in the control messages.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.15/source/include/net/scm.h#L18>.
const MAX_NR_FILES: usize = 253;

impl ScmRights {
    pub(in crate::net::socket) fn read_from(
        header: &CControlHeader,
        reader: &mut VmReader,
    ) -> Result<Self> {
        let payload_len = header.payload_len();
        if !payload_len.is_multiple_of(size_of::<i32>()) {
            return Err(errno!(EINVAL, "the SCM_RIGHTS message is invalid"));
        }
        let nfiles = payload_len / size_of::<i32>();

        // "Attempting to send an array larger than this limit causes sendmsg(2) to fail with the
        // error EINVAL." -- Reference: <https://man7.org/linux/man-pages/man7/unix.7.html>.
        if nfiles > MAX_NR_FILES {
            return Err(errno!(EINVAL, "the SCM_RIGHTS message is too large"));
        }
        // TODO: "[the ETOOMANYREFS error] occurs if the number of "in-flight" file descriptors
        // exceeds the RLIMIT_NOFILE resource limit and the caller does not have the
        // CAP_SYS_RESOURCE capability."

        let mut files = Vec::with_capacity(nfiles);

        let current = Task::current().unwrap();
        let mut file_table = current.as_thread_local().unwrap().borrow_file_table_mut();
        for _ in 0..nfiles {
            let fd = reader.read_val::<i32>()?;
            let file = get_file_fast!(&mut file_table, fd.try_into()?).into_owned();
            files.push(file);
        }

        Ok(Self { files })
    }

    pub(in crate::net::socket) fn write_to(
        &self,
        writer: &mut VmWriter,
    ) -> Result<(CControlHeader, RecvFlags)> {
        let nfiles = self
            .files
            .len()
            .min(CControlHeader::payload_len_from_total(writer.avail())? / size_of::<i32>());
        if nfiles == 0 {
            return Err(errno!(EINVAL, "the control message buffer is too small"));
        }
        let output_flags = if nfiles < self.files.len() {
            RecvFlags::MSG_CTRUNC
        } else {
            RecvFlags::empty()
        };

        let header = CControlHeader::new(
            CSocketOptionLevel::SOL_SOCKET,
            CControlType::SCM_RIGHTS as i32,
            nfiles * size_of::<i32>(),
        );
        writer.write_val::<CControlHeader>(&header)?;

        let current = Task::current().unwrap();
        let file_table = current.as_thread_local().unwrap().borrow_file_table();
        // TODO: Report the FDs already inserted and set `MSG_CTRUNC` if the FD limit is reached.
        for file in self.files[..nfiles].iter() {
            // TODO: Deal with the `O_CLOEXEC` flag.
            let fd = file_table.lock_and_insert(file.clone(), FdFlags::empty())?;
            // Perhaps we should remove the inserted files from the file table if we cannot write
            // the file descriptor back to user space? However, even Linux cannot handle every
            // corner case (https://elixir.bootlin.com/linux/v6.15.2/source/net/core/scm.c#L357).
            writer.write_val::<i32>(&(fd.into()))?;
        }

        Ok((header, output_flags))
    }
}

/// Auxiliary data associated with UNIX messages.
///
/// In UNIX sockets, one can send payload bytes with multiple control messages. If these control
/// messages need to be sent to a remote endpoint, they are packaged in this type and transmitted.
///
/// We use this type instead of transmitting control messages directly to the remote endpoint
/// because control messages of the same type (e.g., files) can be merged and missing control
/// messages of certain types (e.g., credentials) can be supplied automatically according to socket
/// option settings.
#[derive(Default)]
pub(super) struct AuxiliaryData {
    files: Vec<Arc<dyn FileLike>>,
    cred: Option<SocketCred>,
}

impl AuxiliaryData {
    /// Builds the auxiliary data from the control messages.
    pub(super) fn from_control(ctrl_msgs: Vec<ControlMessage>) -> Result<Self> {
        let mut files = Vec::new();
        let mut cred = None;

        for ctrl_msg in ctrl_msgs.into_iter() {
            match ctrl_msg {
                ControlMessage::Rights(ScmRights {
                    files: mut msg_files,
                }) => {
                    if msg_files.len() > MAX_NR_FILES - files.len() {
                        return Err(errno!(EINVAL, "the SCM_RIGHTS message is too large"));
                    }
                    files.append(&mut msg_files);
                }
                ControlMessage::Credentials(msg_cred) => {
                    let cur_cred = SocketCred::<ReadOp>::new_current();
                    if cur_cred.to_real_c_cred() != msg_cred {
                        // FIXME: Allow this if we're root or have the CAP_SYS_ADMIN capability.
                        return Err(errno!(EPERM, "setting others' credentials is not allowed"));
                    }
                    cred = Some(cur_cred);
                }
            }
        }

        // FIXME: Sending UNIX sockets over UNIX sockets can easily lead to circular references and
        // memory leaks. Linux uses a complex garbage collection algorithm to address these issues.
        // See also <https://elixir.bootlin.com/linux/v6.15/source/net/unix/garbage.c#L592>.
        if files
            .iter()
            .any(|file| (&**file as &dyn Any).is::<UnixStreamSocket>())
        {
            warn!("UNIX sockets in SCM_RIGHTS messages can leak kernel resource");

            let current = current_thread!();
            let posix_thread = current.as_posix_thread().unwrap();
            lsm_hooks::on_capable(lsm_hooks::CapableContext::new(
                UserNamespace::get_init_singleton().as_ref(),
                posix_thread,
                CapSet::SYS_ADMIN,
            ))?;
        }

        Ok(Self { files, cred })
    }

    /// Fills the current credentials if there are no credentials.
    pub(super) fn fill_cred(&mut self) {
        if self.cred.is_none() {
            self.cred = Some(SocketCred::<ReadOp>::new_current());
        }
    }

    /// Generates the control messages from the auxiliary data.
    pub(super) fn generate_control(
        &mut self,
        behavior: ReceiveBehavior,
        is_pass_cred: bool,
    ) -> Vec<ControlMessage> {
        let mut ctrl_msgs = Vec::new();

        let Self { files, cred } = self;

        if is_pass_cred {
            let cred = cred
                .as_ref()
                .map(SocketCred::to_real_c_cred)
                .unwrap_or_else(CUserCred::new_overflow);
            ctrl_msgs.push(ControlMessage::Credentials(cred));
        }

        if !files.is_empty() {
            let files = match behavior {
                ReceiveBehavior::Recv => mem::take(files),
                ReceiveBehavior::Peek => files.clone(),
            };
            ctrl_msgs.push(ControlMessage::Rights(ScmRights { files }));
        }

        ctrl_msgs
    }

    /// Returns whether the auxiliary data contains nothing.
    pub(super) fn is_empty(&self) -> bool {
        self.files.is_empty() && self.cred.is_none()
    }

    /// Returns whether the auxiliary data can be treated as a subset of the other one.
    ///
    /// In stream sockets, we can receive more bytes at once if the current auxiliary data is a
    /// subset of the subsequent auxiliary data.
    pub(super) fn is_subset_of(&self, other: &Self, is_pass_cred: bool) -> bool {
        if !self.files.is_empty() {
            return false;
        }

        if is_pass_cred
            && self.cred.as_ref().map(SocketCred::to_real_c_cred)
                != other.cred.as_ref().map(SocketCred::to_real_c_cred)
        {
            return false;
        }

        true
    }
}
