// SPDX-License-Identifier: MPL-2.0

//! Formatting for enabled Dynamic Debug sites. Capture context before the
//! backend disables interrupts and takes its console lock.

use core::{ffi::c_void, fmt};

use spin::Once;
use unwinding::abi::{self, UnwindContext, UnwindReasonCode};

use super::{DebugFlags, Level, LogSite, Record, logger};
use crate::irq::InterruptLevel;

static THREAD_ID: Once<fn() -> Option<u32>> = Once::new();

/// Registers the kernel's nonblocking POSIX thread ID lookup for the `t` flag.
/// The provider must not allocate or log. Only the first registration takes effect.
pub fn register_thread_id_provider(provider_fn: fn() -> Option<u32>) {
    THREAD_ID.call_once(|| provider_fn);
}

#[doc(hidden)]
#[inline(never)]
pub fn __write_debug(
    site: &LogSite,
    flags: DebugFlags,
    marker: &'static str,
    args: fmt::Arguments<'_>,
) {
    let prefix = Prefix {
        site,
        flags,
        marker,
        thread: flags.contains(DebugFlags::THREAD).then(Thread::current),
    };
    if flags.contains(DebugFlags::STACK) {
        write_with_stack(site, prefix, args);
    } else {
        emit(site, format_args!("{prefix}{args}"));
    }
}

fn emit(site: &LogSite, args: fmt::Arguments<'_>) {
    logger::__write_log_record(&Record::new(
        Level::Debug,
        "",
        args,
        site.module(),
        site.file(),
        site.line(),
    ));
}

enum Thread {
    Interrupt,
    Task(Option<u32>),
}

impl Thread {
    fn current() -> Self {
        if InterruptLevel::current().is_interrupt_context() {
            Self::Interrupt
        } else {
            Self::Task(THREAD_ID.get().and_then(|provider_fn| provider_fn()))
        }
    }
}

struct Prefix<'a> {
    site: &'a LogSite,
    flags: DebugFlags,
    marker: &'static str,
    thread: Option<Thread>,
}

impl fmt::Display for Prefix<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.thread {
            Some(Thread::Interrupt) => f.write_str("<intr> ")?,
            Some(Thread::Task(Some(tid))) => write!(f, "[{tid}] ")?,
            Some(Thread::Task(None)) => f.write_str("<kernel> ")?,
            None => {}
        }
        if self.flags.contains(DebugFlags::MODULE) {
            write!(f, "{}:", self.site.module())?;
        }
        if self.flags.contains(DebugFlags::FUNCTION) {
            let name = self
                .marker
                .rsplit("::")
                .skip(1)
                .find(|part| !part.starts_with("{{"))
                .unwrap_or("?");
            write!(f, "{name}:")?;
        }
        if self.flags.contains(DebugFlags::SOURCE) {
            write!(f, "{}:", self.site.file())?;
        }
        if self.flags.contains(DebugFlags::LINE) {
            write!(f, "{}:", self.site.line())?;
        }
        if self.flags.intersects(
            DebugFlags::MODULE | DebugFlags::FUNCTION | DebugFlags::SOURCE | DebugFlags::LINE,
        ) {
            f.write_str(" ")?;
        }
        Ok(())
    }
}

// Bound both stack use and the time spent formatting under the console lock.
// Never use the panic printer here: it locks and dumps register contents.
#[inline(never)]
fn write_with_stack(site: &LogSite, prefix: Prefix, args: fmt::Arguments<'_>) {
    if !crate::arch::irq::is_local_enabled() || !InterruptLevel::current().is_task_context() {
        return emit(site, format_args!("{prefix}{args} [stack unavailable]"));
    }
    let mut trace = Trace {
        frames: [0; MAX_FRAMES],
        len: 0,
    };
    abi::_Unwind_Backtrace(collect_frame, (&raw mut trace).cast());
    emit(
        site,
        format_args!("{prefix}{args} [stack: {:x?}]", &trace.frames[..trace.len]),
    );
}

const MAX_FRAMES: usize = 12;

struct Trace {
    frames: [usize; MAX_FRAMES],
    len: usize,
}

extern "C" fn collect_frame(ctx: &UnwindContext<'_>, data: *mut c_void) -> UnwindReasonCode {
    // SAFETY: abi::_Unwind_Backtrace synchronously calls us with the exclusive
    // pointer to the live Trace in write_with_stack.
    let trace = unsafe { &mut *data.cast::<Trace>() };
    let Some(frame) = trace.frames.get_mut(trace.len) else {
        return UnwindReasonCode::END_OF_STACK;
    };
    let pc = abi::_Unwind_GetIP(ctx);
    if pc == 0 {
        return UnwindReasonCode::END_OF_STACK;
    }
    *frame = pc;
    trace.len += 1;
    UnwindReasonCode::NO_REASON
}
