// SPDX-License-Identifier: MPL-2.0

use align_ext::AlignExt;

use super::{CUserCred, RecvFlags, SocketAddr};
use crate::{net::socket::unix::ScmRights, prelude::*, util::net::CSocketOptionLevel};

/// Message header used for sendmsg/recvmsg.
#[derive(Debug)]
pub(crate) struct MessageHeader {
    pub(in crate::net) addr: Option<SocketAddr>,
    pub(in crate::net) control_messages: Vec<ControlMessage>,
}

impl MessageHeader {
    /// Creates a new `MessageHeader`.
    pub(crate) const fn new(
        addr: Option<SocketAddr>,
        control_messages: Vec<ControlMessage>,
    ) -> Self {
        Self {
            addr,
            control_messages,
        }
    }

    /// Returns the socket address.
    pub(crate) fn addr(&self) -> Option<&SocketAddr> {
        self.addr.as_ref()
    }

    /// Returns the control messages.
    pub(crate) fn control_messages(&self) -> &Vec<ControlMessage> {
        &self.control_messages
    }
}

/// Control messages in [`MessageHeader`].
#[derive(Debug)]
pub(crate) enum ControlMessage {
    Rights(ScmRights),
    Credentials(CUserCred),
}

impl ControlMessage {
    pub(crate) fn read_all_from(reader: &mut VmReader) -> Result<Vec<Self>> {
        // FIXME: This method may exhaust kernel memory and cause a panic if the program is
        // malicious and attempts to send too many control messages. To prevent this, we limit the
        // number of control messages, but this limit does not have a Linux equivalent.
        const MAX_NR_MSGS: usize = 32;

        let mut msgs = Vec::new();

        while reader.has_remain() && msgs.len() < MAX_NR_MSGS {
            let header = reader.read_val::<CControlHeader>()?;
            if header.len < size_of::<CControlHeader>() || header.payload_len() > reader.remain() {
                return Err(errno!(EINVAL, "the size of the control message is invalid"));
            }

            if let Some(msg) = Self::read_from(&header, reader)? {
                msgs.push(msg);
            }

            let padding_len = header.padding_len().min(reader.remain());
            reader.skip(padding_len);
        }

        if reader.has_remain() {
            warn!("excessive control messages are currently not permitted");
            return Err(errno!(
                E2BIG,
                "excessive control messages are currently not permitted"
            ));
        }

        Ok(msgs)
    }

    fn read_from(header: &CControlHeader, reader: &mut VmReader) -> Result<Option<Self>> {
        if header.level() != Some(CSocketOptionLevel::SOL_SOCKET) {
            warn!("unsupported control message level in {:?}", header);
            reader.skip(header.payload_len());
            return Ok(None);
        }

        let Ok(type_) = CControlType::try_from(header.type_()) else {
            warn!("unsupported control message type in {:?}", header);
            reader.skip(header.payload_len());
            return Ok(None);
        };

        match type_ {
            CControlType::SCM_CREDENTIALS => {
                let cred = read_credentials(header, reader)?;
                Ok(Some(Self::Credentials(cred)))
            }
            CControlType::SCM_RIGHTS => {
                let msg = ScmRights::read_from(header, reader)?;
                Ok(Some(Self::Rights(msg)))
            }
            _ => {
                warn!("unsupported control message type in {:?}", header);
                reader.skip(header.payload_len());
                Ok(None)
            }
        }
    }

    pub(crate) fn write_all_to(msgs: &[Self], writer: &mut VmWriter) -> (usize, RecvFlags) {
        let mut len = 0;
        let mut output_flags = RecvFlags::empty();

        for msg in msgs.iter() {
            let (header, message_flags) = match msg.write_to(writer) {
                Ok(result) => result,
                // This occurs when the buffer is too short or when some page faults cannot be
                // handled. However, at this point, there is no good way to report the errors to
                // user space. According to the Linux implementation, it seems okay to silently
                // ignore errors here.
                Err(_) => {
                    output_flags |= RecvFlags::MSG_CTRUNC;
                    break;
                }
            };
            output_flags |= message_flags;

            len += header.total_len();

            let padding_len = header.padding_len().min(writer.avail());
            writer.skip(padding_len);
            len += padding_len;
        }

        (len, output_flags)
    }

    fn write_to(&self, writer: &mut VmWriter) -> Result<(CControlHeader, RecvFlags)> {
        match self {
            Self::Rights(msg) => msg.write_to(writer),
            Self::Credentials(cred) => write_credentials(cred, writer),
        }
    }
}

/// Reads an `SCM_CREDENTIALS` control message.
fn read_credentials(header: &CControlHeader, reader: &mut VmReader) -> Result<CUserCred> {
    if header.payload_len() != size_of::<CUserCred>() {
        return Err(errno!(EINVAL, "the SCM_CREDENTIALS message is invalid"));
    }
    Ok(reader.read_val()?)
}

/// Writes an `SCM_CREDENTIALS` control message.
fn write_credentials(
    cred: &CUserCred,
    writer: &mut VmWriter,
) -> Result<(CControlHeader, RecvFlags)> {
    let credential_len = size_of::<CUserCred>();
    let payload_len = credential_len.min(CControlHeader::payload_len_from_total(writer.avail())?);
    let output_flags = if payload_len != credential_len {
        RecvFlags::MSG_CTRUNC
    } else {
        RecvFlags::empty()
    };

    let header = CControlHeader::new(
        CSocketOptionLevel::SOL_SOCKET,
        CControlType::SCM_CREDENTIALS as i32,
        payload_len,
    );
    writer.write_val(&header)?;
    writer.write_fallible(&mut VmReader::from(&cred.as_bytes()[..payload_len]))?;

    Ok((header, output_flags))
}

/// Control message types at the socket level.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.13/source/include/linux/socket.h#L178>.
#[expect(non_camel_case_types)]
#[repr(i32)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, TryFromInt)]
pub(in crate::net::socket) enum CControlType {
    SCM_RIGHTS = 1,
    SCM_CREDENTIALS = 2,
    SCM_SECURITY = 3,
    SCM_PIDFD = 4,
}

/// `cmsghdr` in Linux.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.13/source/include/linux/socket.h#L105>.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(crate) struct CControlHeader {
    /// Data byte count, including hdr
    len: usize,
    /// Originating protocol
    level: i32,
    /// Protocol-specific type
    type_: i32,
}

/// Alignment of control messages.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.13/source/include/linux/socket.h#L119>.
const CMSG_ALIGN: usize = size_of::<usize>();

impl CControlHeader {
    /// Creates a control message header with the level, type, and payload length.
    pub(crate) fn new(level: CSocketOptionLevel, type_: i32, payload_len: usize) -> Self {
        Self {
            len: payload_len + size_of::<Self>(),
            level: level as i32,
            type_,
        }
    }

    /// Computes the payload length from the total length.
    pub(crate) fn payload_len_from_total(total_len: usize) -> Result<usize> {
        total_len
            .checked_sub(size_of::<Self>())
            .ok_or_else(|| errno!(EINVAL, "the control message buffer is too small"))
    }

    /// Returns the level of the control message.
    pub(crate) fn level(&self) -> Option<CSocketOptionLevel> {
        CSocketOptionLevel::try_from(self.level).ok()
    }

    /// Returns the type of the control message.
    pub(crate) fn type_(&self) -> i32 {
        self.type_
    }

    /// Returns the payload length of the control message.
    pub(crate) fn payload_len(&self) -> usize {
        self.len - size_of::<Self>()
    }

    /// Returns the length of the control message (payload + header, excluding paddings).
    pub(crate) fn total_len(&self) -> usize {
        self.len
    }

    /// Returns the length of the padding bytes for the control message.
    pub(self) fn padding_len(&self) -> usize {
        self.total_len_with_padding() - self.total_len()
    }

    /// Returns the length of the control message (payload + header, including paddings).
    fn total_len_with_padding(&self) -> usize {
        self.len.align_up(CMSG_ALIGN)
    }
}
