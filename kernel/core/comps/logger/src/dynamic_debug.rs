// SPDX-License-Identifier: MPL-2.0

//! Dynamic-debug selection and transactional rule management.

use alloc::{
    collections::BTreeMap,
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

// The directory is immutable after OSTD initialization. Wildcards match full
// index keys, preserving the same path semantics as a descriptor scan.
struct Directory {
    sites: Vec<&'static Descriptor>,
    files: BTreeMap<&'static str, Vec<usize>>,
    modules: BTreeMap<&'static str, Vec<usize>>,
    functions: BTreeMap<&'static str, Vec<usize>>,
    lines: BTreeMap<u32, Vec<usize>>,
}

impl Directory {
    fn new() -> Self {
        let mut directory = Self {
            sites: dynamic_debug::descriptors().collect(),
            files: BTreeMap::new(),
            modules: BTreeMap::new(),
            functions: BTreeMap::new(),
            lines: BTreeMap::new(),
        };
        for (index, site) in directory.sites.iter().enumerate() {
            directory.files.entry(site.file()).or_default().push(index);
            directory
                .modules
                .entry(site.module())
                .or_default()
                .push(index);
            directory
                .functions
                .entry(site.function())
                .or_default()
                .push(index);
            directory.lines.entry(site.line()).or_default().push(index);
        }
        directory
    }

    fn matching(&self, selector: &Selector) -> Vec<usize> {
        let mut candidates: Option<&[usize]> = None;
        for (pattern, index) in [
            (&selector.file, &self.files),
            (&selector.module, &self.modules),
            (&selector.function, &self.functions),
        ] {
            if let Some(pattern) = pattern
                .as_ref()
                .filter(|pattern| !pattern.contains(['*', '?']))
            {
                let entries = index.get(pattern.as_str()).map_or(&[][..], Vec::as_slice);
                if candidates.is_none_or(|old| entries.len() < old.len()) {
                    candidates = Some(entries);
                }
            }
        }
        let lines: Vec<_> = selector
            .line
            .into_iter()
            .flat_map(|(start, end)| self.lines.range(start..=end))
            .flat_map(|(_, entries)| entries.iter().copied())
            .collect();
        if selector.line.is_some() && candidates.is_none_or(|old| lines.len() < old.len()) {
            candidates = Some(&lines);
        }
        if let Some(candidates) = candidates {
            return candidates
                .iter()
                .copied()
                .filter(|&index| selector.matches(self.sites[index]))
                .collect();
        }

        // Without an exact or line restriction, match the least diverse index
        // once per key. All sites in each group share that field's result.
        let mut remaining = selector.clone();
        let indexed = [
            (&mut remaining.file, &self.files),
            (&mut remaining.module, &self.modules),
            (&mut remaining.function, &self.functions),
        ]
        .into_iter()
        .filter(|(pattern, _)| pattern.is_some())
        .min_by_key(|(_, index)| index.len());
        if let Some((pattern, index)) = indexed {
            let pattern = pattern.take().unwrap();
            return index
                .iter()
                .filter(|(key, _)| glob(&pattern, key))
                .flat_map(|(_, entries)| entries.iter().copied())
                .filter(|&index| remaining.matches(self.sites[index]))
                .collect();
        }
        (0..self.sites.len()).collect()
    }
}

static DIRECTORY: spin::Once<Directory> = spin::Once::new();

fn directory() -> &'static Directory {
    DIRECTORY.call_once(Directory::new)
}

struct State {
    rules: Vec<Rule>,
    next_id: u64,
}
// Lock order: logger STATE -> OSTD CONTROL. Neither lock is taken by logging
// or IRQ callbacks, so competing writers can keep IRQs enabled while spinning.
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
    let updates: Vec<_> = directory()
        .sites
        .iter()
        .filter_map(|site| {
            let enabled = effective(rules, site, level);
            (enabled != site.enabled()).then(|| Update::new(site, enabled))
        })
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
    if !dynamic_debug::is_ready() {
        return Err(ControlError::Update(UpdateError::Unavailable));
    }
    let directory = directory();
    let mut state = STATE.lock();
    if let [Command::Add(selector, enabled, text)] = commands.as_slice() {
        if state.rules.len() == MAX_RULES {
            return Err(ControlError::LimitExceeded);
        }
        let next_id = state
            .next_id
            .checked_add(1)
            .ok_or(ControlError::LimitExceeded)?;
        let rule = Rule {
            id: state.next_id,
            selector: selector.clone(),
            enabled: *enabled,
            text: text.clone(),
        };
        let updates: Vec<_> = directory
            .matching(selector)
            .into_iter()
            .filter_map(|index| {
                let site = directory.sites[index];
                (site.enabled() != *enabled).then(|| Update::new(site, *enabled))
            })
            .collect();
        // Allocate before changing code. Publication below cannot allocate or
        // fail after the backend has committed the requested effective states.
        state.rules.reserve(1);
        dynamic_debug::apply(&updates)?;
        state.rules.push(rule);
        state.next_id = next_id;
        return Ok(());
    }
    let mut candidate = state.rules.clone();
    let mut pending = BTreeMap::new();
    let level = ostd::log::max_level();
    let mut next_id = state.next_id;
    for command in commands {
        match command {
            Command::Clear => {
                candidate.clear();
                pending.extend(
                    (0..directory.sites.len()).map(|index| (index, level.is_enabled(Level::Debug))),
                );
            }
            Command::Delete(id) => {
                let index = candidate
                    .iter()
                    .position(|rule| rule.id == id)
                    .ok_or(ControlError::RuleNotFound)?;
                let removed = candidate.remove(index);
                for site in directory.matching(&removed.selector) {
                    pending.insert(site, effective(&candidate, directory.sites[site], level));
                }
            }
            Command::Add(selector, enabled, text) => {
                if candidate.len() == MAX_RULES {
                    return Err(ControlError::LimitExceeded);
                }
                // The appended rule wins for its entire match set. Stage only
                // those sites, without replaying any earlier rules.
                for site in directory.matching(&selector) {
                    pending.insert(site, enabled);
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
    let updates: Vec<_> = pending
        .into_iter()
        .filter_map(|(index, enabled)| {
            let site = directory.sites[index];
            (site.enabled() != enabled).then(|| Update::new(site, enabled))
        })
        .collect();
    dynamic_debug::apply(&updates)?;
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
    fn indexed_updates_match_full_rule_replay() {
        if !dynamic_debug::is_ready() {
            return;
        }
        init();
        control("clear").unwrap();
        let original_level = ostd::log::max_level();
        let directory = directory();
        assert!(!directory.sites.is_empty());
        for command in [
            "file * +p",
            "module * +p",
            "func * +p",
            "file *dynamic?debug* module *logger* func *test* +p",
            "file *?* module *?* func *?* +p",
            "module no_such_module* +p",
            "func *::missing? +p",
            "file * line 1-4294967295 +p",
        ] {
            let Command::Add(selector, _, _) = parse(command).unwrap() else {
                unreachable!()
            };
            let mut indexed = directory.matching(&selector);
            indexed.sort_unstable();
            let scanned: Vec<_> = directory
                .sites
                .iter()
                .enumerate()
                .filter(|(_, site)| selector.matches(site))
                .map(|(index, _)| index)
                .collect();
            assert_eq!(indexed, scanned, "{command}");
        }
        for step in 0..128 {
            let site = directory.sites[step % directory.sites.len()];
            let command = match step % 10 {
                0 => alloc::format!("file {} +p", site.file()),
                1 => alloc::format!("module {} -p", site.module()),
                2 => alloc::format!("func {} +p", site.function()),
                3 => alloc::format!("line {}-{} -p", site.line(), site.line()),
                4 => alloc::format!("file * line {} +p; module * -p", site.line()),
                5 => {
                    let id = snapshot().rules[0].id();
                    alloc::format!("delete {id}; func * +p")
                }
                6 => "file * -p; clear; module * +p".to_string(),
                7 => {
                    let before = snapshot();
                    let next_id = STATE.lock().next_id;
                    assert!(control("+p; delete 0").is_err());
                    assert!(control("clear; -p; invalid").is_err());
                    assert_eq!(STATE.lock().next_id, next_id);
                    let after = snapshot();
                    assert_eq!(before.rules.len(), after.rules.len());
                    for (before, after) in before.rules.iter().zip(&after.rules) {
                        assert_eq!(before.id, after.id);
                        assert_eq!(before.text, after.text);
                    }
                    for (before, after) in before.sites.iter().zip(&after.sites) {
                        assert_eq!(before.enabled, after.enabled);
                    }
                    "func * -p".to_string()
                }
                8 => {
                    ostd::log::try_set_max_level(LevelFilter::Debug).unwrap();
                    "line 4294967295 +p".to_string()
                }
                _ => {
                    ostd::log::try_set_max_level(LevelFilter::Info).unwrap();
                    "clear".to_string()
                }
            };
            control(&command).unwrap();
            let snapshot = snapshot();
            for site in snapshot.sites {
                assert_eq!(
                    site.enabled,
                    effective(&snapshot.rules, site.descriptor, ostd::log::max_level()),
                    "step {}",
                    step
                );
            }
            // Compare exact, wildcard and combined index lookup with a full scan.
            if let Ok(Command::Add(selector, _, _)) = parse(&command) {
                let mut indexed = directory.matching(&selector);
                indexed.sort_unstable();
                let scanned: Vec<_> = directory
                    .sites
                    .iter()
                    .enumerate()
                    .filter(|(_, site)| selector.matches(site))
                    .map(|(index, _)| index)
                    .collect();
                assert_eq!(indexed, scanned);
            }
        }
        control("clear").unwrap();
        // Exercise both append and multi-command paths at the rule limit.
        let next_id = STATE.lock().next_id;
        STATE.lock().next_id = u64::MAX;
        assert_eq!(control("+p"), Err(ControlError::LimitExceeded));
        assert_eq!(control("+p; -p"), Err(ControlError::LimitExceeded));
        assert!(snapshot().rules.is_empty());
        assert_eq!(STATE.lock().next_id, u64::MAX);
        STATE.lock().next_id = next_id;
        for _ in 0..8 {
            control(&"line 4294967295 -p;".repeat(MAX_RULES / 8)).unwrap();
        }
        assert_eq!(snapshot().rules.len(), MAX_RULES);
        let next_id = STATE.lock().next_id;
        assert_eq!(control("+p"), Err(ControlError::LimitExceeded));
        assert_eq!(control("+p; clear"), Err(ControlError::LimitExceeded));
        assert_eq!(STATE.lock().next_id, next_id);
        assert_eq!(snapshot().rules.len(), MAX_RULES);
        control("clear; module * -p").unwrap();
        let batch: Vec<_> = snapshot().sites.iter().map(|site| site.enabled).collect();
        control("clear").unwrap();
        control("module * -p").unwrap();
        let single: Vec<_> = snapshot().sites.iter().map(|site| site.enabled).collect();
        assert_eq!(single, batch);
        control("clear").unwrap();
        ostd::log::try_set_max_level(original_level).unwrap();
    }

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
