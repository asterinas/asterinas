// SPDX-License-Identifier: MPL-2.0

//! Dynamic-debug selection and transactional rule management.

use alloc::{
    string::{String, ToString},
    vec::Vec,
};

use ostd::{
    log::{
        Level, LevelFilter,
        dynamic_debug::{self, Descriptor, Update, UpdateError},
    },
    sync::SpinLock,
};

/// Maximum size of a single control request in bytes.
pub const MAX_COMMAND_BYTES: usize = 4096;
const MAX_RULES: usize = 1024;

/// Errors reported by the dynamic-debug control interface.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum ControlError {
    /// Invalid command, selector or range.
    InvalidInput,
    /// A request or rule limit was exceeded.
    LimitExceeded,
    /// The requested rule does not exist.
    RuleNotFound,
    /// The OSTD update failed without committing the requested rule change.
    Update(UpdateError),
}

impl From<UpdateError> for ControlError {
    fn from(error: UpdateError) -> Self {
        Self::Update(error)
    }
}

#[derive(Clone)]
struct Selector {
    file: Option<String>,
    module: Option<String>,
    function: Option<String>,
    line: Option<(u32, u32)>,
}

impl Selector {
    fn matches(&self, site: &Descriptor) -> bool {
        self.file
            .as_ref()
            .is_none_or(|pattern| glob(pattern, site.file()))
            && self
                .module
                .as_ref()
                .is_none_or(|pattern| glob(pattern, site.module()))
            && self
                .function
                .as_ref()
                .is_none_or(|pattern| glob(pattern, site.function()))
            && self
                .line
                .is_none_or(|(start, end)| (start..=end).contains(&site.line()))
    }
}

/// A committed rule, identified by a monotonically allocated ID.
#[derive(Clone)]
pub struct Rule {
    id: u64,
    selector: Selector,
    enabled: bool,
    text: String,
}

/// A snapshot of one logical call site's state.
pub struct SiteState {
    /// Stable source metadata for display and selection.
    pub descriptor: &'static Descriptor,
    /// Effective enabled state at snapshot time.
    pub enabled: bool,
}

/// Consistent copies of the committed rules and site states.
pub struct Snapshot {
    /// Rules in precedence order, with later entries taking priority.
    pub rules: Vec<Rule>,
    /// Sites sorted by their source metadata.
    pub sites: Vec<SiteState>,
}

impl Rule {
    /// Returns the ID accepted by the delete command.
    pub fn id(&self) -> u64 {
        self.id
    }
    /// Returns the original normalized control command.
    pub fn command(&self) -> &str {
        &self.text
    }
}

struct State {
    rules: Vec<Rule>,
    next_id: u64,
}
static STATE: SpinLock<State> = SpinLock::new(State {
    rules: Vec::new(),
    next_id: 1,
});

enum Command {
    Add(Selector, bool, String),
    Delete(u64),
    Clear,
}

fn parse(command: &str) -> Result<Command, ControlError> {
    let words: Vec<_> = command.split_whitespace().collect();
    match words.as_slice() {
        ["clear"] => return Ok(Command::Clear),
        ["delete", id] => {
            return Ok(Command::Delete(
                id.parse().map_err(|_| ControlError::InvalidInput)?,
            ));
        }
        _ => {}
    }
    let (action, selectors) = words.split_last().ok_or(ControlError::InvalidInput)?;
    let enabled = match *action {
        "+p" => true,
        "-p" => false,
        _ => return Err(ControlError::InvalidInput),
    };
    if selectors.len() % 2 != 0 {
        return Err(ControlError::InvalidInput);
    }
    let mut selector = Selector {
        file: None,
        module: None,
        function: None,
        line: None,
    };
    for pair in selectors.as_chunks::<2>().0 {
        let field = match pair[0] {
            "file" => &mut selector.file,
            "module" => &mut selector.module,
            "func" => &mut selector.function,
            "line" => {
                if selector.line.is_some() {
                    return Err(ControlError::InvalidInput);
                }
                let (start, end) = pair[1].split_once('-').unwrap_or((pair[1], pair[1]));
                let start: u32 = start.parse().map_err(|_| ControlError::InvalidInput)?;
                let end: u32 = end.parse().map_err(|_| ControlError::InvalidInput)?;
                if start == 0 || start > end {
                    return Err(ControlError::InvalidInput);
                }
                selector.line = Some((start, end));
                continue;
            }
            _ => return Err(ControlError::InvalidInput),
        };
        if field.is_some() {
            return Err(ControlError::InvalidInput);
        }
        *field = Some(pair[1].to_string());
    }
    Ok(Command::Add(selector, enabled, words.join(" ")))
}

fn effective(rules: &[Rule], site: &Descriptor, level: LevelFilter) -> bool {
    rules
        .iter()
        .rev()
        .find(|rule| rule.selector.matches(site))
        .map_or_else(|| level.is_enabled(Level::Debug), |rule| rule.enabled)
}

fn apply_rules(rules: &[Rule], level: LevelFilter) -> Result<(), UpdateError> {
    let updates: Vec<_> = dynamic_debug::descriptors()
        .map(|site| Update::new(site, effective(rules, site, level)))
        .collect();
    dynamic_debug::apply(&updates)
}

/// Executes newline- or semicolon-separated commands in one transaction.
///
/// Selectors are combined with AND. Wildcards `*` and `?` match the full Rust
/// path. Later matching rules override earlier rules. Bare `+p`/`-p` match all.
pub fn control(input: &str) -> Result<(), ControlError> {
    dynamic_debug::check_update_context()?;
    if input.len() > MAX_COMMAND_BYTES {
        return Err(ControlError::LimitExceeded);
    }
    if input.contains('\0') {
        return Err(ControlError::InvalidInput);
    }
    let commands: Vec<_> = input
        .split(['\n', ';'])
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(parse)
        .collect::<Result<_, _>>()?;
    if commands.is_empty() {
        return Err(ControlError::InvalidInput);
    }
    let mut state = STATE.lock();
    let mut candidate = state.rules.clone();
    let mut next_id = state.next_id;
    for command in commands {
        match command {
            Command::Clear => candidate.clear(),
            Command::Delete(id) => {
                let index = candidate
                    .iter()
                    .position(|rule| rule.id == id)
                    .ok_or(ControlError::RuleNotFound)?;
                candidate.remove(index);
            }
            Command::Add(selector, enabled, text) => {
                if candidate.len() == MAX_RULES {
                    return Err(ControlError::LimitExceeded);
                }
                candidate.push(Rule {
                    id: next_id,
                    selector,
                    enabled,
                    text,
                });
                next_id = next_id.checked_add(1).ok_or(ControlError::LimitExceeded)?;
            }
        }
    }
    apply_rules(&candidate, ostd::log::max_level())?;
    state.rules = candidate;
    state.next_id = next_id;
    Ok(())
}

/// Returns one consistent committed snapshot, independent of future writes.
pub fn snapshot() -> Snapshot {
    let state = STATE.lock();
    let mut sites: Vec<_> = dynamic_debug::descriptors()
        .map(|site| SiteState {
            descriptor: site,
            enabled: site.enabled(),
        })
        .collect();
    sites.sort_by_key(|site| {
        (
            site.descriptor.file(),
            site.descriptor.line(),
            site.descriptor.module(),
            site.descriptor.function(),
        )
    });
    Snapshot {
        rules: state.rules.clone(),
        sites,
    }
}

fn set_level(level: LevelFilter) -> Result<(), UpdateError> {
    dynamic_debug::check_update_context()?;
    let state = STATE.lock();
    apply_rules(&state.rules, level)?;
    ostd::log::commit_max_level(level);
    Ok(())
}

pub(super) fn init() {
    dynamic_debug::register_level_updater(set_level);
}

fn glob(pattern: &str, value: &str) -> bool {
    let pattern = pattern.as_bytes();
    let value = value.as_bytes();
    let (mut p, mut v) = (0, 0);
    let mut star = None;
    let mut retry = 0;
    while v < value.len() {
        if p < pattern.len() && (pattern[p] == b'?' || pattern[p] == value[v]) {
            p += 1;
            v += 1;
        } else if p < pattern.len() && pattern[p] == b'*' {
            star = Some(p);
            p += 1;
            retry = v;
        } else if let Some(position) = star {
            retry += 1;
            v = retry;
            p = position + 1;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == b'*' {
        p += 1;
    }
    p == pattern.len()
}

#[cfg(ktest)]
mod test {
    use ostd::prelude::*;

    use super::*;

    #[ktest]
    fn wildcard_backtracking_and_full_match() {
        assert!(glob("*::net*::?pen", "aster_core::network::open"));
        assert!(glob("*a*b", "aaaaab"));
        assert!(!glob("net", "network"));
        assert!(!glob("?", ""));
        assert!(glob("*", ""));
    }

    #[ktest]
    fn parser_rejects_ambiguous_selectors() {
        for input in [
            "",
            "file a file b +p",
            "line 0 +p",
            "line 9-2 +p",
            "line 3 line 4 +p",
            "func +p",
            "delete nope",
        ] {
            assert!(matches!(parse(input), Err(ControlError::InvalidInput)));
        }
        assert!(matches!(
            parse("file * line 2-9 +p"),
            Ok(Command::Add(_, true, _))
        ));
        assert!(matches!(parse("-p"), Ok(Command::Add(_, false, _))));
    }
}
