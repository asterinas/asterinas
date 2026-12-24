// SPDX-License-Identifier: MPL-2.0

use ostd::log::{self, FlagUpdate, LogSite};

use super::flags::parse_action;
use crate::prelude::*;

/// One control command selects sites and updates their flags.
#[derive(Debug)]
pub(super) struct Command<'a> {
    module: Option<&'a str>,
    file: Option<&'a str>,
    /// An exact source line in 1..=u32::MAX, or None for all lines.
    line: Option<u32>,
    update: FlagUpdate,
}

impl<'a> Command<'a> {
    /// Parses one UTF-8 segment of a control write, excluding its separator.
    fn parse(bytes: &'a [u8]) -> Result<Self> {
        let command_text =
            core::str::from_utf8(bytes).map_err(|_| errno!(EINVAL, "invalid UTF-8"))?;
        let mut parts = command_text
            .split_ascii_whitespace()
            .take_while(|word| !word.starts_with('#'));
        let (mut module, mut file, mut line) = (None, None, None);

        loop {
            let key = parts
                .next()
                .ok_or_else(|| errno!(EINVAL, "missing action"))?;
            let Some(value) = parts.next() else {
                return Ok(Self {
                    module,
                    file,
                    line,
                    update: parse_action(key)?,
                });
            };
            match key {
                "module" if module.is_none() => module = Some(value),
                "file" if file.is_none() => file = Some(value),
                "line" if line.is_none() => {
                    let number = value
                        .parse::<u32>()
                        .map_err(|_| errno!(EINVAL, "invalid line"))?;
                    if number == 0 || value.starts_with('+') {
                        return Err(errno!(EINVAL, "invalid line"));
                    }
                    line = Some(number);
                }
                _ => return Err(errno!(EINVAL, "unknown or repeated selector")),
            }
        }
    }

    fn matches(&self, site: &LogSite) -> bool {
        self.line.is_none_or(|line| site.line() == line)
            && self.module.is_none_or(|value| {
                value.strip_suffix('*').map_or_else(
                    || site.module() == value,
                    |prefix| site.module().starts_with(prefix),
                )
            })
            && self.file.is_none_or(|value| {
                let path = site.file();
                value.strip_suffix('*').map_or_else(
                    || path == value || path.rsplit('/').next() == Some(value),
                    |prefix| path.starts_with(prefix),
                )
            })
    }

    pub(super) fn apply(&self) -> Result<()> {
        if self.module.is_none() && self.file.is_none() && self.line.is_none() {
            // Avoid building a temporary list of every site for global commands.
            log::update_all_flags(self.update)
        } else {
            let selected: Vec<_> = log::sites().filter(|site| self.matches(site)).collect();
            log::update_flags(&selected, self.update)
        }
        .map_err(|_| errno!(EPERM, "logging is off"))
    }
}

pub(super) fn execute_commands(
    bytes: &[u8],
    mut apply_fn: impl FnMut(Command<'_>) -> Result<()>,
) -> Result<()> {
    let mut result = Ok(());
    for command in bytes.split(|&byte| matches!(byte, b';' | b'\n')) {
        let command = command.trim_ascii_start();
        // Skip empty segments and segments that start with a comment.
        if command.is_empty() || command.starts_with(b"#") {
            continue;
        }

        // Apply commands in order. An error does not undo earlier commands
        // or prevent later ones from running.
        if let Err(err) = Command::parse(command).and_then(&mut apply_fn) {
            result = Err(err);
        }
    }
    result
}

#[cfg(ktest)]
mod tests {
    use ostd::{log::DebugFlags, prelude::ktest};

    use super::*;

    #[ktest]
    fn parse_actions_without_selectors() {
        for (action, expected) in [("+p", true), ("-p", false), ("=p", true), ("=_", false)] {
            let command = Command::parse(action.as_bytes()).unwrap();
            assert_eq!(
                command
                    .update
                    .apply(DebugFlags::empty())
                    .contains(DebugFlags::PRINT),
                expected
            );
            assert!(command.module.is_none() && command.file.is_none() && command.line.is_none());
        }
    }

    #[ktest]
    fn select_matching_sites() {
        let site = LogSite::new("core::net", "src/net/accept.rs", 19);
        for (cmd, expected) in [
            ("+p", true),
            ("line 19 module core::* file accept.rs +p", true),
            ("file src/net/* line 19 =_", true),
            ("file src/net/accept.rs line 20 -p", false),
            ("module core::network line 19 +p", false),
            ("file other.rs module core::net +p", false),
        ] {
            assert_eq!(
                Command::parse(cmd.as_bytes()).unwrap().matches(&site),
                expected
            );
        }
    }

    #[ktest]
    fn reject_invalid_commands() {
        for input in [
            b"module a +p extra".as_slice(),
            b"module a",
            b"line 4294967296 +p",
            b"line 0 +p",
            b"line +1 +p",
            b"line 1 line 2 +p",
            b"module a module b -p",
            b"file a file b +p",
            b"unknown a +p",
            b"file a +px",
            b"file a +",
            b"file a -m +p",
            b"file a *p",
            b"file \xff +p",
        ] {
            assert_eq!(Command::parse(input).unwrap_err().error(), Errno::EINVAL);
        }
    }

    #[ktest]
    fn execute_batch_keeps_successful_updates() {
        let mut updates = Vec::new();
        let result = execute_commands(
            b"module net +p;invalid x +p\nline 42 =_;file accept.rs -p # done",
            |command| {
                if command.line == Some(42) {
                    return Err(errno!(EPERM, "test update error"));
                }
                updates.push(
                    command
                        .update
                        .apply(DebugFlags::empty())
                        .contains(DebugFlags::PRINT),
                );
                Ok(())
            },
        );
        assert_eq!(result.unwrap_err().error(), Errno::EPERM);
        assert_eq!(updates, [true, false]);
    }

    #[ktest]
    fn skip_empty_and_comment_only_batches() {
        for empty in [b"".as_slice(), b" ;\n # comment\n"] {
            assert!(execute_commands(empty, |_| panic!("unexpected command")).is_ok());
        }
    }

    #[ktest]
    fn empty_flag_mask() {
        let print = DebugFlags::PRINT;
        for action in ["+_", "-_", "=_p"] {
            assert_eq!(parse_action(action).unwrap().apply(print), print);
        }
        assert_eq!(
            parse_action("=_").unwrap().apply(print),
            DebugFlags::empty()
        );
        assert_eq!(
            parse_action("=_p").unwrap().apply(DebugFlags::empty()),
            print
        );
    }

    #[ktest]
    fn hash_inside_selector_value() {
        let cmd = Command::parse(b"file a#b.rs line 4294967295 +p # comment").unwrap();
        assert!(cmd.matches(&LogSite::new("core", "src/a#b.rs", u32::MAX)));
    }
}
