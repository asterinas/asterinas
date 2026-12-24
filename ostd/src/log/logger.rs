// SPDX-License-Identifier: MPL-2.0

//! Logger backend trait and global state.
//!
//! # Global filtering and Dynamic Debug
//!
//! [`STATIC_MAX_LEVEL`] sets the compile-time ceiling.
//! If it excludes Debug, `debug!` emits no site that can be enabled later.
//! At boot, the kernel clamps the requested level to this ceiling
//! and sets only the print flag on each site if the result admits Debug.
//! Otherwise all site flags start clear.
//!
//! At runtime, [`max_level`] filters ordinary log calls,
//! including explicit `log!(Level::Debug, ...)` calls and the `log` crate bridge.
//! The `log_enabled!` macro also checks the global filters.
//! A retained `debug!` call instead checks its own print flag.
//! For example, a site enabled with `+p` can print at Info,
//! and a site disabled with `-p` stays silent at Debug.
//! Guarding `debug!` with `log_enabled!(Level::Debug)` would suppress
//! the first case.
//!
//! [`set_max_level`] preserves all site flags between non-Off levels.
//! Switching to Off clears every print flag but preserves formatting flags.
//! While Off, attempts to enable matching sites return [`LoggingOff`].
//! Leaving Off keeps sites silent until explicitly enabled again.

use core::{
    fmt,
    sync::atomic::{AtomicU8, Ordering},
};

use spin::Once;

use super::{
    Level, LevelFilter,
    bridge::sync_log_crate_max_level,
    site::{self, DebugFlags, FlagUpdate, LogSite},
};
use crate::sync::Mutex;

static LOGGER: Once<&'static dyn Log> = Once::new();

/// Registers the global logger backend.
///
/// The function may be called only once; subsequent calls take no effect.
pub fn inject_logger(logger: &'static dyn Log) {
    LOGGER.call_once(|| logger);
}

/// Returns the registered logger, if any.
#[inline]
pub(super) fn __logger() -> Option<&'static dyn Log> {
    LOGGER.get().copied()
}

/// Writes a log record to the registered logger,
/// or falls back to early console output
/// if no logger has been registered yet.
///
/// Called by the `log!` macro. Not intended for direct use.
#[doc(hidden)]
pub fn __write_log_record(record: &Record) {
    if let Some(logger) = __logger() {
        logger.log(record);
    } else {
        crate::console::early_print(format_args!(
            "{}: {}{}\n",
            record.level(),
            record.prefix(),
            record.args()
        ));
    }
}

/// The logger backend trait.
///
/// Implement this trait and register it with [`inject_logger()`] to receive log
/// records from the OSTD logging macros.
///
/// # Implementation guidelines
///
/// The logging macros can be called from **any context**: interrupt handlers,
/// early boot, OOM handlers, or panic handlers. An implementation should
/// be designed to work correctly in all of these contexts. In practice:
///
/// - **The ring buffer write must be heapless and lock-free (or IRQ-safe).**
///   The part of `log()` that records the message must not allocate from the
///   heap and must use either a lock-free data structure or an IRQ-disabled
///   spinlock, so that it is safe from any context.
///
/// - **Console flushing is best-effort.** After recording the message,
///   the implementation may attempt to flush pending messages to console
///   devices synchronously. In contended or non-blockable contexts
///   (e.g., scheduler code), the implementation should skip or defer
///   flushing rather than blocking.
///
/// - **The implementation should be short.** Long-running work can stall the
///   calling CPU. Implementations should bound the work per `log()` call.
pub trait Log: Sync + Send {
    /// Logs a record.
    ///
    /// The caller has already checked either the global filters or the
    /// Dynamic Debug site. The backend must not filter the record again.
    fn log(&self, record: &Record);
}

/// A single log record carrying level, message, and source location.
///
/// Records are created by the logging macros
/// and passed to the [`Log`] backend.
/// They are transient —
/// the backend must consume all data during the `log()` call.
pub struct Record<'a> {
    level: Level,
    prefix: &'static str,
    args: fmt::Arguments<'a>,
    module_path: &'static str,
    file: &'static str,
    line: u32,
}

impl<'a> Record<'a> {
    /// Creates a new record. Called by the logging macros.
    #[doc(hidden)]
    #[inline]
    pub fn new(
        level: Level,
        prefix: &'static str,
        args: fmt::Arguments<'a>,
        module_path: &'static str,
        file: &'static str,
        line: u32,
    ) -> Self {
        Self {
            level,
            prefix,
            args,
            module_path,
            file,
            line,
        }
    }

    /// Returns the log level.
    pub fn level(&self) -> Level {
        self.level
    }

    /// Returns the per-module log prefix (may be empty).
    pub fn prefix(&self) -> &'static str {
        self.prefix
    }

    /// Returns the formatted message arguments.
    pub fn args(&self) -> &fmt::Arguments<'a> {
        &self.args
    }

    /// Returns the full module path where the log call originated.
    pub fn module_path(&self) -> &'static str {
        self.module_path
    }

    /// Returns the source file path.
    pub fn file(&self) -> &'static str {
        self.file
    }

    /// Returns the source line number.
    pub fn line(&self) -> u32 {
        self.line
    }
}

// -- Maximum log level --

/// Compile-time maximum log level.
// TODO: Add cargo features (e.g., `log_max_level_info`) to
// set `STATIC_MAX_LEVEL` at compile time
// so that log calls above the chosen level are eliminated entirely.
// The same feature should activate the corresponding `log` crate feature
// (e.g., `log/max_level_info`)
// so that both OSTD macros and third-party `log::info!()` calls are filtered uniformly.
pub const STATIC_MAX_LEVEL: LevelFilter = LevelFilter::Debug;

/// Run-time maximum log level.
static DYNAMIC_MAX_LEVEL: AtomicU8 = {
    // By default, the run-runtime max log level is off,
    // which can be overridden
    AtomicU8::new(LevelFilter::Off as u8)
};

// Serializes global level changes and control-file updates. Log readers do not take it.
static LOG_CONFIG_LOCK: Mutex<()> = Mutex::new(());

/// Sets the runtime maximum log level, clamped to [`STATIC_MAX_LEVEL`].
///
/// Retains Debug site selections except when switching logging off.
/// Call from task context with local interrupts enabled.
pub fn set_max_level(filter: LevelFilter) {
    let _guard = LOG_CONFIG_LOCK.lock();
    let filter = filter.min(STATIC_MAX_LEVEL);
    if filter == LevelFilter::Off {
        update_sites(Selection::All, FlagUpdate::Remove(DebugFlags::PRINT));
    }
    store_max_level(filter);
}

pub(super) fn store_max_level(filter: LevelFilter) {
    DYNAMIC_MAX_LEVEL.store(filter as u8, Ordering::Relaxed);
    sync_log_crate_max_level(filter);
}

/// Enabling a Debug site while logging is off is forbidden.
#[derive(Debug)]
pub struct LoggingOff;

/// Sets every registered Debug site without changing the global log level.
/// Call in task context with interrupts enabled.
pub fn update_all_flags(update: FlagUpdate) -> Result<(), LoggingOff> {
    apply_update(Selection::All, update)
}

/// Updates the flags of the selected sites.
/// Readers may observe a partially updated set.
/// Call in task context
/// with interrupts enabled.
pub fn update_flags(selected: &[&'static LogSite], update: FlagUpdate) -> Result<(), LoggingOff> {
    apply_update(Selection::Selected(selected), update)
}

enum Selection<'a> {
    All,
    Selected(&'a [&'static LogSite]),
}

fn apply_update(selection: Selection, update: FlagUpdate) -> Result<(), LoggingOff> {
    let _guard = LOG_CONFIG_LOCK.lock();
    let is_empty = match selection {
        Selection::All => site::sites().len() == 0,
        Selection::Selected(sites) => sites.is_empty(),
    };
    // A well-formed query with zero matches succeeds even when logging is off.
    if is_empty {
        return Ok(());
    }
    if max_level() == LevelFilter::Off
        && update
            .apply(DebugFlags::empty())
            .contains(DebugFlags::PRINT)
    {
        return Err(LoggingOff);
    }

    update_sites(selection, update);
    Ok(())
}

// Called under LOG_CONFIG_LOCK, including when set_max_level turns logging off.
fn update_sites(selection: Selection, update: FlagUpdate) {
    // Formatting-only changes never touch instructions or send IPIs.
    #[cfg(target_arch = "x86_64")]
    if let Some(enabled) = match update {
        FlagUpdate::Replace(flags) => Some(flags.contains(DebugFlags::PRINT)),
        FlagUpdate::Add(flags) => flags.contains(DebugFlags::PRINT).then_some(true),
        FlagUpdate::Remove(flags) => flags.contains(DebugFlags::PRINT).then_some(false),
    } {
        super::static_key::update(|key| match selection {
            Selection::All => Some(enabled),
            Selection::Selected(sites) => sites
                .iter()
                .any(|site| {
                    core::ptr::from_ref(*site).addr() == key
                        && site.flags().contains(DebugFlags::PRINT) != enabled
                })
                .then_some(enabled),
        });
    }

    match selection {
        Selection::All => {
            for site in site::sites() {
                site.set_flags(update.apply(site.flags()));
            }
        }
        Selection::Selected(sites) => {
            for site in sites {
                site.set_flags(update.apply(site.flags()));
            }
        }
    }
}

/// Returns the current runtime maximum log level.
#[inline]
pub fn max_level() -> LevelFilter {
    LevelFilter::from_u8(DYNAMIC_MAX_LEVEL.load(Ordering::Relaxed))
}
