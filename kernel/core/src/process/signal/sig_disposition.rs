// SPDX-License-Identifier: MPL-2.0

use super::{constants::*, sig_action::SigAction, sig_num::SigNum};
use crate::{
    prelude::*,
    process::signal::{sig_action::SigActionFlags, signals::Signal},
};

#[derive(Clone, Copy)]
pub(crate) struct SigDispositions {
    // SigNum -> SigAction
    map: [SigAction; COUNT_ALL_SIGS],
}

impl Default for SigDispositions {
    fn default() -> Self {
        Self::new()
    }
}

impl SigDispositions {
    pub(crate) fn new() -> Self {
        Self {
            map: [SigAction::default(); COUNT_ALL_SIGS],
        }
    }

    pub(crate) fn get(&self, num: SigNum) -> SigAction {
        let idx = Self::num_to_idx(num);
        self.map[idx]
    }

    /// Returns all signal dispositions in ascending signal-number order.
    ///
    /// The iterator covers standard and real-time signals.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (SigNum, SigAction)> + '_ {
        self.map.iter().enumerate().map(|(idx, sig_action)| {
            let sig_num = MIN_STD_SIG_NUM + idx as u8;

            (SigNum::from_u8(sig_num), *sig_action)
        })
    }

    pub(crate) fn set(&mut self, num: SigNum, sa: SigAction) -> Result<SigAction> {
        check_sigaction(&sa)?;
        let idx = Self::num_to_idx(num);
        Ok(core::mem::replace(&mut self.map[idx], sa))
    }

    /// Resets the handler of `num` to the default action, keeping its flags.
    ///
    /// Linux does this when a handler installed with `SA_RESETHAND` has run:
    /// only `sa_handler` becomes `SIG_DFL`, while `sa_flags` stay readable
    /// through `sigaction()`.
    pub(crate) fn reset_handler(&mut self, num: SigNum) {
        let idx = Self::num_to_idx(num);
        let flags = match self.map[idx] {
            SigAction::User { flags, .. } => flags,
            _ => SigActionFlags::empty(),
        };
        self.map[idx] = SigAction::DflWithFlags(flags);
    }

    /// man 7 signal:
    /// When execve, the handled signals are reset to the default; the dispositions of
    /// ignored signals are left unchanged.
    /// This function should be used when execve.
    pub(crate) fn inherit(&mut self) {
        for sigaction in &mut self.map {
            // Linux resets every disposition except an ignored one to the default
            // action with empty flags when a new program is executed.
            if !matches!(sigaction, SigAction::Ign) {
                *sigaction = SigAction::Dfl;
            }
        }
    }

    fn num_to_idx(num: SigNum) -> usize {
        (num.as_u8() - MIN_STD_SIG_NUM) as usize
    }

    pub(crate) fn will_ignore(&self, signal: &dyn Signal) -> bool {
        let signum = signal.num();
        self.get(signum).will_ignore(signum)
    }
}

fn check_sigaction(sig_action: &SigAction) -> Result<()> {
    // Here we only check if the SA_RESTORER flag is set and restorer_addr is not 0.
    // Note: Linux checks the SA_RESTORER flag when initializing the signal stack,
    // whereas we have moved this check forward to prevent this action from being set.
    // This may result in some differences from the behavior of Linux.

    let SigAction::User {
        flags,
        restorer_addr,
        ..
    } = sig_action
    else {
        return Ok(());
    };

    if flags.contains(SigActionFlags::SA_RESTORER) && *restorer_addr != 0 {
        return Ok(());
    }

    cfg_select! {
        target_arch = "x86_64" => {
            // On x86-64, `SA_RESTORER` is mandatory and cannot be omitted.
            // Ref: <https://elixir.bootlin.com/linux/v6.13/source/arch/x86/kernel/signal_64.c#L172>
            Err(errno!(EINVAL, "x86-64 should always use SA_RESTORER"))
        }
        any(target_arch = "riscv64", target_arch = "aarch64") => {
            // On RISC-V/ARM, if `SA_RESTORER` is not specified, `__vdso_rt_sigreturn` will be used
            // as a fallback.
            Ok(())
        }
        _ => {
            // FIXME: The support for user-provided signal handlers
            // without `SA_RESTORER` is arch-dependent.
            // Other archs may need to handle scenarios where `SA_RESTORER` is omitted.
            warn!("SA_RESTORER fallback mechanism not implemented for this architecture");
            Err(errno!(
                EINVAL,
                "this architecture currently requires SA_RESTORER"
            ))
        }
    }
}
