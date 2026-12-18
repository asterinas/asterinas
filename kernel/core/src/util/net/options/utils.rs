// SPDX-License-Identifier: MPL-2.0

use core::time::Duration;

use ostd::mm::VmIo;

use crate::{
    context::current_userspace,
    net::socket::{
        ip::{options::IpTtl, stream_options::CongestionControl},
        unix::CUserCred,
        util::{LingerOption, SocketTimeout},
    },
    prelude::*,
    time::timeval_t,
    util::net::SockType,
};

/// Create an object by reading its C counterpart from the user space.
///
/// Note that the format of a value in the user space may be different from that
/// in the kernel space. For example, the type of a boolean value in the kernel
/// is expressed as `bool`, whereas that in the user space is `i32`.
///
/// In addition, since the user space is not trusted by the kernel, values read
/// from the user space must be validated by the kernel.
pub(crate) trait ReadFromUser: Sized {
    /// Read a struct from user space by reading its C counterpart.
    fn read_from_user(addr: Vaddr, max_len: u32) -> Result<Self>;
}

/// Write an object to user space by writing its C counterpart.
///
/// Note that the format of a value in the user space may be different from that
/// in the kernel space. But the format should be consistent with `ReadFromUser`, i.e,
/// if we call `read_from_user` and `write_from_user` for the same type, the read value
/// and write value in user space should be of same type.
pub(crate) trait WriteToUser {
    // Write a struct to user space by writing its C counterpart.
    fn write_to_user(&self, addr: Vaddr, max_len: u32) -> Result<usize>;
}

/// This macro is used to implement `ReadFromUser` and `WriteToUser` for u32 and i32.
macro_rules! impl_read_write_for_32bit_type {
    ($pod_ty: ty) => {
        impl ReadFromUser for $pod_ty {
            fn read_from_user(addr: Vaddr, max_len: u32) -> Result<Self> {
                if (max_len as usize) < size_of::<$pod_ty>() {
                    return Err(errno!(EINVAL, "max_len is too short"));
                }
                Ok($crate::context::current_userspace!().read_val::<$pod_ty>(addr)?)
            }
        }

        impl WriteToUser for $pod_ty {
            fn write_to_user(&self, addr: Vaddr, max_len: u32) -> Result<usize> {
                write_partial_pod(self, addr, max_len)
            }
        }
    };
}

impl_read_write_for_32bit_type!(i32);
impl_read_write_for_32bit_type!(u32);

impl ReadFromUser for bool {
    fn read_from_user(addr: Vaddr, max_len: u32) -> Result<Self> {
        let val = i32::read_from_user(addr, max_len)?;
        Ok(val != 0)
    }
}

impl WriteToUser for bool {
    fn write_to_user(&self, addr: Vaddr, max_len: u32) -> Result<usize> {
        let val = if *self { 1i32 } else { 0i32 };
        val.write_to_user(addr, max_len)
    }
}

impl ReadFromUser for u8 {
    fn read_from_user(addr: Vaddr, max_len: u32) -> Result<Self> {
        let val = i32::read_from_user(addr, max_len)?;

        if val < 0 || val > u8::MAX as i32 {
            return Err(errno!(EINVAL, "invalid u8 value"));
        }

        Ok(val as u8)
    }
}

impl WriteToUser for u8 {
    fn write_to_user(&self, addr: Vaddr, max_len: u32) -> Result<usize> {
        (*self as i32).write_to_user(addr, max_len)
    }
}

impl WriteToUser for IpTtl {
    fn write_to_user(&self, addr: Vaddr, max_len: u32) -> Result<usize> {
        let val = self.get() as i32;
        val.write_to_user(addr, max_len)
    }
}

impl WriteToUser for Option<Error> {
    fn write_to_user(&self, addr: Vaddr, max_len: u32) -> Result<usize> {
        let val = match self {
            None => 0i32,
            Some(error) => error.error() as i32,
        };
        val.write_to_user(addr, max_len)
    }
}

impl ReadFromUser for LingerOption {
    fn read_from_user(addr: Vaddr, max_len: u32) -> Result<Self> {
        if (max_len as usize) < size_of::<CLinger>() {
            return Err(errno!(EINVAL, "max_len is too short"));
        }

        let c_linger = current_userspace!().read_val::<CLinger>(addr)?;

        Ok(LingerOption::from(c_linger))
    }
}

impl WriteToUser for LingerOption {
    fn write_to_user(&self, addr: Vaddr, max_len: u32) -> Result<usize> {
        let linger = CLinger::from(*self);
        write_partial_pod(&linger, addr, max_len)
    }
}

impl ReadFromUser for SocketTimeout {
    fn read_from_user(addr: Vaddr, max_len: u32) -> Result<Self> {
        if (max_len as usize) < size_of::<timeval_t>() {
            return Err(errno!(EINVAL, "max_len is too short"));
        }

        let timeval = current_userspace!().read_val::<timeval_t>(addr)?;
        if timeval.sec < 0 {
            return Ok(Self::new(None));
        }

        let duration: Duration = timeval
            .try_into()
            .map_err(|_| errno!(EDOM, "usec is out of range"))?;
        Ok(Self::new((!duration.is_zero()).then_some(duration)))
    }
}

impl WriteToUser for SocketTimeout {
    fn write_to_user(&self, addr: Vaddr, max_len: u32) -> Result<usize> {
        let timeval = timeval_t::from(self.duration().unwrap_or_default());
        write_partial_pod(&timeval, addr, max_len)
    }
}

const TCP_CONGESTION_NAME_MAX: u32 = 16;

impl ReadFromUser for CongestionControl {
    fn read_from_user(addr: Vaddr, max_len: u32) -> Result<Self> {
        let mut bytes = [0; TCP_CONGESTION_NAME_MAX as usize];

        let dst = {
            let read_len = (TCP_CONGESTION_NAME_MAX - 1).min(max_len) as usize;
            &mut bytes[..read_len]
        };

        current_userspace!().read_bytes(addr, dst.as_mut())?;

        let name =
            core::str::from_utf8(dst).map_err(|_| errno!(ENOENT, "non-UTF8 congestion name"))?;
        CongestionControl::new(name)
    }
}

impl WriteToUser for CongestionControl {
    fn write_to_user(&self, addr: Vaddr, max_len: u32) -> Result<usize> {
        let mut bytes = [0u8; TCP_CONGESTION_NAME_MAX as usize];

        let name_bytes = self.name().as_bytes();
        let name_len = name_bytes.len();
        bytes[..name_len].copy_from_slice(name_bytes);

        let write_len = TCP_CONGESTION_NAME_MAX.min(max_len) as usize;

        current_userspace!().write_bytes(addr, &bytes[..write_len])?;

        Ok(write_len)
    }
}

impl WriteToUser for SockType {
    fn write_to_user(&self, addr: Vaddr, max_len: u32) -> Result<usize> {
        (*self as i32).write_to_user(addr, max_len)
    }
}

impl WriteToUser for CUserCred {
    fn write_to_user(&self, addr: Vaddr, max_len: u32) -> Result<usize> {
        write_partial_pod(self, addr, max_len)
    }
}

fn write_partial_pod<T: Pod>(value: &T, addr: Vaddr, max_len: u32) -> Result<usize> {
    let write_len = size_of::<T>().min(max_len as usize);
    if write_len == 0 {
        return Ok(0);
    }
    current_userspace!().write_bytes(addr, &value.as_bytes()[..write_len])?;
    Ok(write_len)
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
struct CLinger {
    l_onoff: i32,  // linger active
    l_linger: i32, // how many seconds to linger for
}

impl From<LingerOption> for CLinger {
    fn from(value: LingerOption) -> Self {
        let l_onoff = if value.is_on() { 1 } else { 0 };

        let l_linger = value.timeout().as_secs() as i32;

        Self { l_onoff, l_linger }
    }
}

/// The maximum linger timeout.
///
/// Linux converts `l_linger` to `unsigned long` and clamps it to `MAX_SCHEDULE_TIMEOUT`, so a
/// negative linger time means "linger practically forever" instead of being rejected.
const MAX_LINGER_TIMEOUT: Duration = Duration::from_secs(i32::MAX as u64);

impl From<CLinger> for LingerOption {
    fn from(value: CLinger) -> Self {
        let is_on = value.l_onoff != 0;

        // A negative `l_linger` must not be reinterpreted as a huge number of seconds, which
        // would overflow when the timeout is added to the current time.
        let timeout = if value.l_linger < 0 {
            MAX_LINGER_TIMEOUT
        } else {
            Duration::from_secs(value.l_linger as u64)
        };

        LingerOption::new(is_on, timeout)
    }
}

#[cfg(ktest)]
mod test {
    use ostd::prelude::ktest;

    use super::*;

    #[ktest]
    fn negative_linger_time_is_clamped() {
        let linger = LingerOption::from(CLinger {
            l_onoff: 1,
            l_linger: -1,
        });

        assert!(linger.is_on());
        assert_eq!(linger.timeout(), MAX_LINGER_TIMEOUT);
    }

    #[ktest]
    fn linger_timeout_does_not_overflow_when_added_to_now() {
        let linger = LingerOption::from(CLinger {
            l_onoff: 1,
            l_linger: -1,
        });

        // This is what `ManagedTimeout::freeze` does with the timeout.
        let _ = Duration::from_secs(1) + linger.timeout();
    }

    #[ktest]
    fn positive_linger_time_is_preserved() {
        let linger = LingerOption::from(CLinger {
            l_onoff: 1,
            l_linger: 42,
        });

        assert!(linger.is_on());
        assert_eq!(linger.timeout(), Duration::from_secs(42));
    }

    #[ktest]
    fn disabled_linger_ignores_the_linger_time() {
        let linger = LingerOption::from(CLinger {
            l_onoff: 0,
            l_linger: -1,
        });

        assert!(!linger.is_on());
    }
}
