// SPDX-License-Identifier: MPL-2.0

//! Initialization of the early console.

use crate::{
    boot::{self, EARLY_BOOT_INFO_READY},
    bootstrap::{BootstrapStep, Condition},
    mm::page_table::boot_pt::BOOT_PAGE_TABLE_IN_USE,
};

/// The early console has been probed.
///
/// If the console is present and enabled, [`early_print`] prints to it.
/// Otherwise, [`early_print`] does nothing.
/// It also does nothing in a TDX guest, where the console is probed later.
///
/// [`early_print`]: super::early_print
pub(crate) const EARLY_CONSOLE_PROBED: Condition =
    Condition::global("console::EARLY_CONSOLE_PROBED");

/// A step that initializes the early console.
pub(crate) struct InitEarlyConsole;

// SAFETY: `run_once` looks for the console in the early boot information.
// It may access the hardware of the console via the linear mapping in the boot page table.
// No other steps access the hardware.
unsafe impl BootstrapStep for InitEarlyConsole {
    type Output = ();

    const NAME: &'static str = "console::InitEarlyConsole";
    const REQUIRED_CONDS: &'static [Condition] = &[EARLY_BOOT_INFO_READY, BOOT_PAGE_TABLE_IN_USE];
    const WILL_ADD_CONDS: &'static [Condition] = &[EARLY_CONSOLE_PROBED];

    unsafe fn run_once(self) {
        let early_cmdline = boot::early_cmdline();

        #[cfg(target_arch = "x86_64")]
        crate::arch::if_tdx_enabled!({
            // Accessing I/O ports in a TDX guest needs trap handling, which is not ready yet.
            // The console will be initialized by `arch::serial::InitTdxEarlyConsole`.
        } else {
            // SAFETY: This is called only once
            // because this step and `InitTdxEarlyConsole` do not both call the function.
            unsafe { crate::arch::serial::init(early_cmdline) };
        });
        #[cfg(not(target_arch = "x86_64"))]
        crate::arch::serial::init(early_cmdline);
    }
}
