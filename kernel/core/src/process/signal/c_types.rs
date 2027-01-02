// SPDX-License-Identifier: MPL-2.0

#![expect(dead_code)]
#![expect(non_camel_case_types)]

use core::mem::offset_of;

use inherit_methods_macro::inherit_methods;
use ostd::{arch::cpu::context::UserContext, const_assert, mm::VmIo};

use super::{constants, sig_num::SigNum};
use crate::{
    arch::cpu::SigContext,
    prelude::*,
    process::{Pid, Uid},
};

pub(crate) type sigset_t = u64;
// FIXME: this type should be put at suitable place
pub(crate) type clock_t = i64;

#[padding_struct]
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod)]
pub(crate) struct sigaction_t {
    pub handler_ptr: Vaddr,
    pub flags: u32,
    pub restorer_ptr: Vaddr,
    pub mask: sigset_t,
}

const SI_MAX_SIZE: usize = 128;
const SI_KERNEL_SIZE: usize = 48;

#[padding_struct]
#[repr(C)]
#[derive(Clone, Copy, Pod)]
pub(crate) struct siginfo_t {
    pub si_signo: i32,
    pub si_errno: i32,
    pub si_code: i32,
    siginfo_fields: siginfo_fields_t,
    extension: [u8; SI_MAX_SIZE - SI_KERNEL_SIZE],
}

const_assert!(size_of::<siginfo_t>() == SI_MAX_SIZE);
const_assert!(offset_of!(siginfo_t, extension) == SI_KERNEL_SIZE);

impl Default for siginfo_t {
    fn default() -> Self {
        Self::new_zeroed()
    }
}

impl siginfo_t {
    pub(crate) fn new(num: SigNum, code: i32) -> Self {
        siginfo_t {
            si_signo: num.as_u8() as i32,
            si_errno: 0,
            si_code: code,
            siginfo_fields: siginfo_fields_t::zero_fields(),
            ..Default::default()
        }
    }

    /// Reads signal information using the syscall's signal number instead of `si_signo`.
    pub(crate) fn read_from_user(
        addr: Vaddr,
        sig_num: i32,
        user_space: &CurrentUserSpace,
    ) -> Result<Self> {
        let mut info = Self::new_zeroed();
        user_space.read_bytes(addr, &mut info.as_mut_bytes()[..SI_KERNEL_SIZE])?;
        info.si_signo = sig_num;

        if info.has_known_layout() {
            return Ok(info);
        }

        // An unknown `si_code` may belong to a future layout using fields in `extension`.
        // Since only the kernel portion is preserved, reject nonzero extension bytes
        // to prevent silent data loss.
        // Reference: <https://elixir.bootlin.com/linux/v6.15/source/kernel/signal.c#L3517>.
        let extension_addr = addr
            .checked_add(SI_KERNEL_SIZE)
            .ok_or_else(|| errno!(EFAULT, "the siginfo address overflows"))?;
        user_space.read_bytes(extension_addr, &mut info.extension)?;
        if info.extension.iter().any(|&byte| byte != 0) {
            return Err(errno!(
                E2BIG,
                "the siginfo contains non-zero extension bytes for an unknown layout"
            ));
        }

        Ok(info)
    }

    pub(crate) fn set_pid_uid(&mut self, pid: Pid, uid: Uid) {
        let pid_uid = {
            let pid_uid = siginfo_piduid_t { pid, uid };
            siginfo_common_first_t::new_piduid(pid_uid)
        };

        self.siginfo_fields.common_mut().first = pid_uid;
    }

    pub(crate) fn set_pid_uid_by(&mut self, ctx: &Context) {
        self.set_pid_uid(ctx.process.pid(), ctx.posix_thread.credentials().ruid());
    }

    pub(crate) fn set_timer(&mut self, timerid: i32, overrun: i32) {
        let timer = {
            let timer = siginfo_timer_t { timerid, overrun };
            siginfo_common_first_t::new_timer(timer)
        };

        self.siginfo_fields.common_mut().first = timer
    }

    pub(crate) fn set_ptr(&mut self, ptr: Vaddr) {
        let sigval = sigval_t::new_sigval_ptr(ptr);

        *self.siginfo_fields.common_mut().second.value_mut() = sigval;
    }

    pub(crate) fn set_status(&mut self, status: i32) {
        *self
            .siginfo_fields
            .common_mut()
            .second
            .sigchild_mut()
            .status_mut() = status;
    }

    pub(crate) fn set_si_addr(&mut self, si_addr: Vaddr) {
        self.siginfo_fields.sigfault_mut().addr = si_addr;
    }

    pub(crate) fn si_addr(&self) -> Vaddr {
        self.siginfo_fields.sigfault().addr
    }

    pub(crate) fn pid_uid(&self) -> (Pid, Uid) {
        let piduid = *self.siginfo_fields.common().first.piduid();
        (piduid.pid, piduid.uid)
    }

    pub(crate) fn sigval(&self) -> sigval_t {
        *self.siginfo_fields.common().second.value()
    }

    fn has_known_layout(&self) -> bool {
        match self.si_code {
            constants::SI_USER | constants::SI_KERNEL => true,
            code if code < 0 => code >= constants::SI_DETHREAD || code == constants::SI_ASYNCNL,
            code => code <= self.positive_code_layout().0,
        }
    }

    // Reference: <https://elixir.bootlin.com/linux/v6.15/source/kernel/signal.c#L3436>.
    pub(crate) fn layout(&self) -> SigInfoLayout {
        match self.si_code {
            constants::SI_USER | constants::SI_KERNEL => SigInfoLayout::Kill,
            constants::SI_TIMER => SigInfoLayout::Timer,
            constants::SI_SIGIO => SigInfoLayout::Poll,
            code if code < 0 => SigInfoLayout::Rt,
            code => {
                let (max_code, layout) = self.positive_code_layout();
                if code <= max_code {
                    layout
                } else if code <= constants::NSIGPOLL {
                    SigInfoLayout::Poll
                } else {
                    SigInfoLayout::Kill
                }
            }
        }
    }

    fn positive_code_layout(&self) -> (i32, SigInfoLayout) {
        // Signals without specific codes may carry `POLL_*` via `F_SETSIG`.
        u8::try_from(self.si_signo)
            .ok()
            .and_then(|num| SigNum::try_from(num).ok())
            .and_then(|num| num.specific_siginfo_layout())
            .unwrap_or((constants::NSIGPOLL, SigInfoLayout::Poll))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SigInfoLayout {
    Kill,
    Rt,
    Timer,
    Poll,
    Fault,
    Chld,
    Sys,
}

#[pod_union]
#[repr(C)]
#[derive(Clone, Copy)]
union siginfo_fields_t {
    bytes: [u8; SI_KERNEL_SIZE - size_of::<i32>() * 4],
    common: siginfo_common_t,
    sigfault: siginfo_sigfault_t,
}

impl Default for siginfo_fields_t {
    fn default() -> Self {
        Self::new_zeroed()
    }
}

impl siginfo_fields_t {
    fn zero_fields() -> Self {
        Self::new_zeroed()
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod)]
struct siginfo_common_t {
    first: siginfo_common_first_t,
    second: siginfo_common_second_t,
}

#[pod_union]
#[repr(C)]
#[derive(Clone, Copy)]
union siginfo_common_first_t {
    piduid: siginfo_piduid_t,
    timer: siginfo_timer_t,
}

#[repr(C)]
#[derive(Clone, Copy, Pod)]
struct siginfo_piduid_t {
    pid: Pid,
    uid: Uid,
}

#[repr(C)]
#[derive(Clone, Copy, Pod)]
struct siginfo_timer_t {
    timerid: i32,
    overrun: i32,
}

#[pod_union]
#[repr(C)]
#[derive(Clone, Copy)]
union siginfo_common_second_t {
    value: sigval_t,
    sigchild: siginfo_sigchild_t,
}

#[pod_union]
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) union sigval_t {
    sigval_int: i32,
    sigval_ptr: Vaddr, //*mut c_void
}

impl sigval_t {
    pub(crate) fn read_int(&self) -> i32 {
        *self.sigval_int()
    }

    pub(crate) fn read_ptr(&self) -> Vaddr {
        *self.sigval_ptr()
    }
}

#[pod_union]
#[repr(C)]
#[derive(Clone, Copy)]
union siginfo_sigchild_t {
    status: i32,
    utime: clock_t,
    stime: clock_t,
}

#[padding_struct]
#[repr(C)]
#[derive(Clone, Copy, Pod)]
struct siginfo_sigfault_t {
    addr: Vaddr, //*const c_void
    addr_lsb: i16,
    first: siginfo_sigfault_first_t,
}

#[pod_union]
#[repr(C)]
#[derive(Clone, Copy)]
union siginfo_sigfault_first_t {
    addr_bnd: siginfo_addr_bnd_t,
    pkey: u32,
}

#[pod_union]
#[repr(C)]
#[derive(Clone, Copy)]
union siginfo_addr_bnd_t {
    lower: Vaddr, // *const c_void
    upper: Vaddr, // *const c_void,
}

/// Reference: <https://elixir.bootlin.com/linux/v6.15.7/source/include/uapi/asm-generic/ucontext.h#L5>
#[cfg(target_arch = "x86_64")]
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod)]
pub(crate) struct ucontext_t {
    pub uc_flags: u64,
    pub uc_link: Vaddr, // *mut ucontext_t
    pub uc_stack: stack_t,
    pub uc_mcontext: mcontext_t,
    pub uc_sigmask: sigset_t,
}

/// Reference: <https://elixir.bootlin.com/linux/v6.15.7/source/arch/riscv/include/uapi/asm/ucontext.h>
/// Reference: <https://elixir.bootlin.com/linux/v6.15.7/source/arch/loongarch/include/uapi/asm/ucontext.h>
/// Reference: <https://elixir.bootlin.com/linux/v6.15.7/source/arch/arm64/include/uapi/asm/ucontext.h>
#[cfg(any(
    target_arch = "riscv64",
    target_arch = "loongarch64",
    target_arch = "aarch64"
))]
#[padding_struct]
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub(crate) struct ucontext_t {
    pub uc_flags: u64,
    pub uc_link: Vaddr, // *mut ucontext_t
    pub uc_stack: stack_t,
    pub uc_sigmask: sigset_t,
    pub __unused: [u8; 120],
    pub uc_mcontext: mcontext_t,
}

// FIXME: Currently Rust generates array impls for every size up to 32 manually
// and there is ongoing work on refactoring with const generics. We can just
// derive the `Default` implementation once that is done.
//
// See <https://github.com/rust-lang/rust/issues/61415>.
#[cfg(any(
    target_arch = "riscv64",
    target_arch = "loongarch64",
    target_arch = "aarch64"
))]
impl Default for ucontext_t {
    fn default() -> Self {
        Self {
            uc_flags: 0,
            __pad1: [0; _],
            uc_link: Default::default(),
            __pad2: [0; _],
            uc_stack: Default::default(),
            __pad3: [0; _],
            uc_sigmask: Default::default(),
            __pad4: [0; _],
            __unused: [0; 120],
            __pad5: [0; _],
            uc_mcontext: Default::default(),
            __pad6: [0; _],
        }
    }
}

pub(crate) type stack_t = sigaltstack_t;

#[padding_struct]
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod)]
pub(crate) struct sigaltstack_t {
    pub ss_sp: Vaddr, // *mut c_void
    pub ss_flags: i32,
    pub ss_size: usize,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod)]
pub(crate) struct mcontext_t {
    inner: SigContext,
}

#[inherit_methods(from = "self.inner")]
impl mcontext_t {
    pub(crate) fn copy_user_regs_to(&self, context: &mut UserContext);
    pub(crate) fn copy_user_regs_from(&mut self, context: &UserContext);
    #[cfg(target_arch = "x86_64")]
    pub(crate) fn fpu_context_addr(&self) -> Vaddr;
    #[cfg(target_arch = "x86_64")]
    pub(crate) fn set_fpu_context_addr(&mut self, addr: Vaddr);
}

#[repr(C)]
#[derive(Clone, Copy, Pod)]
pub(crate) struct _sigev_thread {
    pub function: Vaddr,
    pub attribute: Vaddr,
}

const SIGEV_MAX_SIZE: usize = 64;
/// The total size of the fields `sigev_value`, `sigev_signo` and `sigev_notify`.
const SIGEV_PREAMBLE_SIZE: usize = size_of::<i32>() * 2 + size_of::<sigval_t>();
const SIGEV_PAD_SIZE: usize = (SIGEV_MAX_SIZE - SIGEV_PREAMBLE_SIZE) / size_of::<i32>();

#[pod_union]
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) union _sigev_un {
    pub _pad: [i32; SIGEV_PAD_SIZE],
    pub _tid: i32,
    pub _sigev_thread: _sigev_thread,
}

impl _sigev_un {
    pub(crate) fn read_tid(&self) -> i32 {
        *self._tid()
    }

    pub(crate) fn read_function(&self) -> Vaddr {
        self._sigev_thread().function
    }

    pub(crate) fn read_attribute(&self) -> Vaddr {
        self._sigev_thread().attribute
    }
}

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, TryFromInt)]
pub(crate) enum SigNotify {
    SIGEV_SIGNAL = 0,
    SIGEV_NONE = 1,
    SIGEV_THREAD = 2,
    SIGEV_THREAD_ID = 4,
}

#[repr(C)]
#[derive(Clone, Copy, Pod)]
pub(crate) struct sigevent_t {
    pub sigev_value: sigval_t,
    pub sigev_signo: i32,
    pub sigev_notify: i32,
    pub sigev_un: _sigev_un,
}
