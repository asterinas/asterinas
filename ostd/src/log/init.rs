// SPDX-License-Identifier: MPL-2.0

//! Initialization of the logging subsystem.

use super::set_max_level;
use crate::{
    boot::{self, EARLY_BOOT_INFO_READY},
    bootstrap::{BootstrapStep, Condition},
    log::bridge::LogCrateBridge,
};

/// The logging subsystem is ready.
///
/// It is always safe to log messages.
/// However, all messages are discarded until this condition holds.
pub(crate) const LOG_READY: Condition = Condition::global("log::LOG_READY");

/// A step that initializes the OSTD logging subsystem.
///
/// This step sets the runtime max level from [`EarlyCmdline::log_level`] and
/// registers the `log` crate bridge.
///
/// [`EarlyCmdline::log_level`]: boot::EarlyCmdline::log_level
pub(crate) struct InitLog;

// SAFETY: `run_once` reads the early boot information.
// It contains no unsafe operations and has no safety requirements.
unsafe impl BootstrapStep for InitLog {
    type Output = ();

    const NAME: &'static str = "log::InitLog";
    const REQUIRED_CONDS: &'static [Condition] = &[EARLY_BOOT_INFO_READY];
    const WILL_ADD_CONDS: &'static [Condition] = &[LOG_READY];

    unsafe fn run_once(self) {
        set_max_level(boot::early_cmdline().log_level);
        static BRIDGE: LogCrateBridge = LogCrateBridge;
        let _ = ::log::set_logger(&BRIDGE);
    }
}
