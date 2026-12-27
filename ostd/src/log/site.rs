// SPDX-License-Identifier: MPL-2.0

//! A static catalog of Debug log sites.
//!
//! Each retained `debug!` call registers a [`LogSite`] in `.log_sites`.
//! The kernel enumerates [`sites`] for its control file, including calls
//! that have never executed. Only the logger updates their flags.
//! A bit publishes no other data, so readers and writers use relaxed ordering.

use core::sync::atomic::{AtomicU8, Ordering};

bitflags::bitflags! {
    /// Dynamic Debug output options.
    /// Only [`Self::PRINT`] controls argument evaluation.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct DebugFlags: u8 {
        /// Emit this record.
        const PRINT    = 1 << 0;
        /// Include the Rust module path.
        const MODULE   = 1 << 1;
        /// Include the enclosing function name.
        const FUNCTION = 1 << 2;
        /// Include the source file.
        const SOURCE   = 1 << 3;
        /// Include the source line.
        const LINE     = 1 << 4;
        /// Include the current thread ID.
        const THREAD   = 1 << 5;
        /// Append a bounded stack trace.
        const STACK    = 1 << 6;
    }
}

/// An operation on the current site flags.
#[derive(Clone, Copy, Debug)]
pub enum FlagUpdate {
    /// Preserve existing flags and add the given bits.
    Add(DebugFlags),
    /// Remove only the given bits.
    Remove(DebugFlags),
    /// Replace the entire flag set.
    Replace(DebugFlags),
}

impl FlagUpdate {
    /// Computes the flags that would result from this operation.
    pub fn apply(self, current: DebugFlags) -> DebugFlags {
        match self {
            Self::Add(flags) => current | flags,
            Self::Remove(flags) => current - flags,
            Self::Replace(flags) => flags,
        }
    }
}

/// A compiled `debug!` call site with independent Dynamic Debug flags.
#[repr(C)]
pub struct LogSite {
    module: &'static str,
    file: &'static str,
    line: u32,
    state: AtomicU8,
}

impl LogSite {
    #[doc(hidden)]
    pub const fn new(module: &'static str, file: &'static str, line: u32) -> Self {
        Self {
            module,
            file,
            line,
            state: AtomicU8::new(0),
        }
    }

    /// Returns the Rust module path.
    pub fn module(&self) -> &'static str {
        self.module
    }

    /// Returns the source file path.
    pub fn file(&self) -> &'static str {
        if !self.file.starts_with('/') {
            return self.file;
        }
        // OSDK builds a generated crate outside the source tree. Keep the
        // project-relative path but never expose an external build directory.
        if let Some(root) = option_env!("OSDK_SOURCE_ROOT")
            && let Some(relative) = self
                .file
                .strip_prefix(root)
                .and_then(|path| path.strip_prefix('/'))
        {
            return relative;
        }
        self.file.rsplit('/').next().unwrap_or(self.file)
    }

    /// Returns the source line.
    pub fn line(&self) -> u32 {
        self.line
    }

    pub(super) fn set_flags(&self, flags: DebugFlags) {
        self.state.store(flags.bits(), Ordering::Relaxed);
    }

    /// Snapshots the print and formatting bits together.
    #[inline]
    pub fn flags(&self) -> DebugFlags {
        DebugFlags::from_bits_retain(self.state.load(Ordering::Relaxed))
    }
}

/// Returns all statically registered `debug!` call sites, including sites never executed.
pub fn sites() -> impl ExactSizeIterator<Item = &'static LogSite> {
    unsafe extern "C" {
        static __log_sites_start: u8;
        static __log_sites_end: u8;
    }

    // The linker symbols mark addresses, not pointers into one Rust array.
    let start = (&raw const __log_sites_start).cast::<LogSite>();
    let end = (&raw const __log_sites_end).addr();
    let bytes = end
        .checked_sub(start.addr())
        .expect("invalid log site range");
    assert!(start.is_aligned() && bytes.is_multiple_of(size_of::<LogSite>()));

    // Each macro invocation defines a separate allocation.
    // Walk the addresses without constructing a slice across statics.
    (0..bytes / size_of::<LogSite>()).map(move |index| {
        let addr = start.addr() + index * size_of::<LogSite>();
        // SAFETY: The linker retains only aligned LogSite arrays in this
        // section, with no inter-element padding. Each nonempty array
        // contains one live static whose only mutable field is atomic.
        unsafe { &*core::ptr::with_exposed_provenance::<LogSite>(addr) }
    })
}
