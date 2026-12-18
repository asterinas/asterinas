// SPDX-License-Identifier: MPL-2.0

use ostd::log::{DebugFlags, FlagUpdate};

use crate::prelude::*;

// Keep the same order for parsing and catalog output as Linux dynamic_debug.c.
const FLAGS: &[(char, DebugFlags)] = &[
    ('p', DebugFlags::PRINT),
    ('m', DebugFlags::MODULE),
    ('f', DebugFlags::FUNCTION),
    ('s', DebugFlags::SOURCE),
    ('l', DebugFlags::LINE),
    ('t', DebugFlags::THREAD),
    ('d', DebugFlags::STACK),
];

pub(super) fn parse_action(action: &str) -> Result<FlagUpdate> {
    let mut chars = action.chars();
    let op = chars.next();
    if chars.as_str().is_empty() {
        return Err(errno!(EINVAL, "missing flags"));
    }
    let mut flags = DebugFlags::empty();
    for letter in chars {
        // Linux assigns '_' a zero bitmask, even alongside other flags.
        if letter == '_' {
            continue;
        }
        let (_, flag) = FLAGS
            .iter()
            .find(|(ch, _)| *ch == letter)
            .ok_or_else(|| errno!(EINVAL, "unknown debug flag"))?;
        flags.insert(*flag);
    }
    match op {
        Some('+') => Ok(FlagUpdate::Add(flags)),
        Some('-') => Ok(FlagUpdate::Remove(flags)),
        Some('=') => Ok(FlagUpdate::Replace(flags)),
        _ => Err(errno!(EINVAL, "invalid action")),
    }
}

pub(super) struct DisplayFlags(pub(super) DebugFlags);

impl core::fmt::Display for DisplayFlags {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        if self.0.is_empty() {
            return f.write_str("_");
        }
        for &(letter, flag) in FLAGS {
            if self.0.contains(flag) {
                write!(f, "{letter}")?;
            }
        }
        Ok(())
    }
}
