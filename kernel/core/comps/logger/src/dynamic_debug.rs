// SPDX-License-Identifier: MPL-2.0

//! Dynamic-debug selection and transactional rule management.

use alloc::{collections::BTreeMap, string::String, vec::Vec};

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
    /// Returns a normalized control command that can be replayed.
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

struct Token {
    value: String,
    quoted: bool,
}

fn parse(command: &str) -> Result<Command, ControlError> {
    let tokens = tokenize(command)?;
    if tokens.len() == 1 && tokens[0].value == "clear" && !tokens[0].quoted {
        return Ok(Command::Clear);
    }
    if tokens.len() == 2 && !tokens[0].quoted && tokens[0].value == "delete" && !tokens[1].quoted {
        return Ok(Command::Delete(
            tokens[1]
                .value
                .parse()
                .map_err(|_| ControlError::InvalidInput)?,
        ));
    }
    let (action, selectors) = tokens.split_last().ok_or(ControlError::InvalidInput)?;
    if action.quoted {
        return Err(ControlError::InvalidInput);
    }
    let enabled = match action.value.as_str() {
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
        if pair[0].quoted || !pair[1].quoted {
            return Err(ControlError::InvalidInput);
        }
        let field = match pair[0].value.as_str() {
            "file" => &mut selector.file,
            "module" => &mut selector.module,
            "func" => &mut selector.function,
            "line" => {
                if selector.line.is_some() {
                    return Err(ControlError::InvalidInput);
                }
                let (start, end) = pair[1]
                    .value
                    .split_once('-')
                    .unwrap_or((pair[1].value.as_str(), pair[1].value.as_str()));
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
        *field = Some(pair[1].value.clone());
    }
    let words: Vec<_> = tokens.iter().map(|token| token.value.clone()).collect();
    Ok(Command::Add(selector, enabled, normalize_command(&words)))
}

fn tokenize(command: &str) -> Result<Vec<Token>, ControlError> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quoted = false;
    let mut escaped = false;
    let mut started = false;
    let mut token_quoted = false;
    let mut token_unquoted = false;
    for character in command.chars() {
        if escaped {
            match character {
                'n' => word.push('\n'),
                'r' => word.push('\r'),
                't' => word.push('\t'),
                '"' | '\\' => word.push(character),
                _ => {
                    word.push('\\');
                    word.push(character);
                }
            }
            escaped = false;
            started = true;
        } else if quoted && character == '\\' {
            escaped = true;
        } else if character == '"' {
            if !quoted && (token_unquoted || token_quoted) {
                return Err(ControlError::InvalidInput);
            }
            quoted = !quoted;
            token_quoted = true;
            started = true;
        } else if character.is_whitespace() && !quoted {
            if started {
                words.push(Token {
                    value: core::mem::take(&mut word),
                    quoted: token_quoted,
                });
                started = false;
                token_quoted = false;
                token_unquoted = false;
            }
        } else {
            if !quoted && token_quoted {
                return Err(ControlError::InvalidInput);
            }
            word.push(character);
            if !quoted {
                token_unquoted = true;
            }
            started = true;
        }
    }
    if quoted || escaped {
        return Err(ControlError::InvalidInput);
    }
    if started {
        words.push(Token {
            value: word,
            quoted: token_quoted,
        });
    }
    Ok(words)
}

fn normalize_command(words: &[String]) -> String {
    words
        .iter()
        .enumerate()
        .map(|(index, word)| {
            if index % 2 == 0 || index + 1 == words.len() {
                return word.clone();
            }
            let mut quoted = String::from("\"");
            for character in word.chars() {
                match character {
                    '"' => quoted.push_str("\\\""),
                    '\\' => quoted.push_str("\\\\"),
                    '\n' => quoted.push_str("\\n"),
                    '\r' => quoted.push_str("\\r"),
                    '\t' => quoted.push_str("\\t"),
                    _ => quoted.push(character),
                }
            }
            quoted.push('"');
            quoted
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn split_commands(input: &str) -> Result<Vec<&str>, ControlError> {
    let mut commands = Vec::new();
    let mut quoted = false;
    let mut escaped = false;
    let mut start = 0;
    for (index, character) in input.char_indices() {
        if escaped {
            escaped = false;
        } else if quoted && character == '\\' {
            escaped = true;
        } else if character == '"' {
            quoted = !quoted;
        } else if !quoted && matches!(character, '\n' | ';') {
            commands.push(input[start..index].trim());
            start = index + character.len_utf8();
        }
    }
    if quoted || escaped {
        return Err(ControlError::InvalidInput);
    }
    commands.push(input[start..].trim());
    Ok(commands)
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
/// Every selector value must be enclosed in double quotes.
/// Quotes preserve whitespace and command separators inside a value.
/// Within quotes, `\"`, `\\`, `\n`, `\r` and `\t` are unescaped.
pub fn control(input: &str) -> Result<(), ControlError> {
    dynamic_debug::check_update_context()?;
    if input.len() > MAX_COMMAND_BYTES {
        return Err(ControlError::LimitExceeded);
    }
    if input.contains('\0') {
        return Err(ControlError::InvalidInput);
    }
    let commands: Vec<_> = split_commands(input)?
        .into_iter()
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
    use alloc::string::ToString;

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
            "file \"*\" +p",
            "module \"*\" +p",
            "func \"*\" +p",
            "file \"*dynamic?debug*\" module \"*logger*\" func \"*test*\" +p",
            "file \"*?*\" module \"*?*\" func \"*?*\" +p",
            "module \"no_such_module*\" +p",
            "func \"*::missing?\" +p",
            "file \"*\" line \"1-4294967295\" +p",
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
                0 => normalize_command(&["file".into(), site.file().into(), "+p".into()]),
                1 => normalize_command(&["module".into(), site.module().into(), "-p".into()]),
                2 => normalize_command(&["func".into(), site.function().into(), "+p".into()]),
                3 => normalize_command(&[
                    "line".into(),
                    alloc::format!("{}-{}", site.line(), site.line()),
                    "-p".into(),
                ]),
                4 => alloc::format!("file \"*\" line \"{}\" +p; module \"*\" -p", site.line()),
                5 => {
                    let id = snapshot().rules[0].id();
                    alloc::format!("delete {id}; func \"*\" +p")
                }
                6 => "file \"*\" -p; clear; module \"*\" +p".to_string(),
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
                    "func \"*\" -p".to_string()
                }
                8 => {
                    ostd::log::try_set_max_level(LevelFilter::Debug).unwrap();
                    "line \"4294967295\" +p".to_string()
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
            control(&"line \"4294967295\" -p;".repeat(MAX_RULES / 8)).unwrap();
        }
        assert_eq!(snapshot().rules.len(), MAX_RULES);
        let next_id = STATE.lock().next_id;
        assert_eq!(control("+p"), Err(ControlError::LimitExceeded));
        assert_eq!(control("+p; clear"), Err(ControlError::LimitExceeded));
        assert_eq!(STATE.lock().next_id, next_id);
        assert_eq!(snapshot().rules.len(), MAX_RULES);
        control("clear; module \"*\" -p").unwrap();
        let batch: Vec<_> = snapshot().sites.iter().map(|site| site.enabled).collect();
        control("clear").unwrap();
        control("module \"*\" -p").unwrap();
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
            "file \"a\" file \"b\" +p",
            "line \"0\" +p",
            "line \"9-2\" +p",
            "line \"3\" line \"4\" +p",
            "func +p",
            "delete nope",
        ] {
            assert!(matches!(parse(input), Err(ControlError::InvalidInput)));
        }
        assert!(matches!(
            parse("file \"*\" line \"2-9\" +p"),
            Ok(Command::Add(_, true, _))
        ));
        assert!(matches!(parse("-p"), Ok(Command::Add(_, false, _))));
    }

    #[ktest]
    fn parser_round_trips_quoted_function_names() {
        let function = "<ostd::mm::heap::AllocDispatch as core::alloc::global::GlobalAlloc>::alloc";
        let command = alloc::format!("func \"{function}\" +p");
        let Command::Add(selector, enabled, text) = parse(&command).unwrap() else {
            unreachable!()
        };
        assert!(enabled);
        assert_eq!(selector.function.as_deref(), Some(function));
        assert_eq!(text, command);
        assert!(matches!(
            parse("func \"unterminated +p"),
            Err(ControlError::InvalidInput)
        ));
    }

    #[ktest]
    fn command_separators_inside_quotes_are_preserved() {
        let commands = split_commands("func \"path;with\\\"quote\" +p; clear").unwrap();
        assert_eq!(commands, ["func \"path;with\\\"quote\" +p", "clear"]);
        assert_eq!(
            split_commands("func \"unterminated; clear"),
            Err(ControlError::InvalidInput)
        );
    }

    #[ktest]
    fn quoted_values_preserve_escapes_and_rule_replay() {
        for function in [
            "<Type as Trait>::method",
            "path;with\nnewline\tand\rcarriage_return",
            "path\\with\"quotes",
            "函数 名称::method",
            "",
        ] {
            let tokens = ["func".to_string(), function.to_string(), "+p".to_string()];
            let command = normalize_command(&tokens);
            assert!(!command.contains(['\n', '\r', '\t']));
            assert_eq!(split_commands(&command).unwrap().len(), 1);
            let Command::Add(selector, enabled, text) = parse(&command).unwrap() else {
                unreachable!()
            };
            assert!(enabled);
            assert_eq!(selector.function.as_deref(), Some(function));
            assert_eq!(text, command);
        }
        let Command::Add(selector, enabled, _) =
            parse(r#"file "dir with spaces\\file.rs" func "<T as U>::f" line "2-9" -p"#).unwrap()
        else {
            unreachable!()
        };
        assert!(!enabled);
        assert_eq!(selector.file.as_deref(), Some("dir with spaces\\file.rs"));
        assert_eq!(selector.function.as_deref(), Some("<T as U>::f"));
        assert_eq!(selector.line, Some((2, 9)));
        assert_eq!(
            tokenize(r#"func "path\unknown" +p"#).unwrap()[1].value,
            "path\\unknown"
        );
        assert!(tokenize("func \"trailing\\").is_err());
        assert_eq!(
            split_commands("func \"a;b\nc\" +p;\nclear").unwrap(),
            ["func \"a;b\nc\" +p", "", "clear"]
        );
    }

    #[ktest]
    fn every_selector_value_requires_quotes() {
        for command in [
            "file path/to/file.rs +p",
            "module aster_core::net* -p",
            "func plain::function +p",
            "line 8-12 +p",
        ] {
            assert!(
                matches!(parse(command), Err(ControlError::InvalidInput)),
                "{command}"
            );
        }
        for command in [
            "file \"path/to/file.rs\" +p",
            "module \"aster_core::net*\" -p",
            "func \"plain::function\" +p",
            "line \"8-12\" +p",
        ] {
            assert!(
                matches!(parse(command), Ok(Command::Add(_, _, _))),
                "{command}"
            );
        }
        for command in [
            "\"func\" \"name\" +p",
            "func \"name\" \"+p\"",
            "func pre\"name\" +p",
            "func \"name\"post +p",
            "func \"a\"\"b\" +p",
            "func \"\"\"\" +p",
            "\"clear\"",
            "delete \"1\"",
        ] {
            assert!(
                matches!(parse(command), Err(ControlError::InvalidInput)),
                "{command}"
            );
        }
        assert!(matches!(parse("clear"), Ok(Command::Clear)));
        assert!(matches!(parse("delete 1"), Ok(Command::Delete(1))));
        assert!(matches!(parse("+p"), Ok(Command::Add(_, true, _))));
        assert!(matches!(parse("-p"), Ok(Command::Add(_, false, _))));
    }

    trait FunctionSelectionProbe {
        fn log();
    }

    struct TraitProbe;

    impl FunctionSelectionProbe for TraitProbe {
        #[inline(never)]
        fn log() {
            ostd::debug!("trait function selection probe");
        }
    }

    #[ktest]
    fn quoted_trait_selector_updates_only_matching_sites() {
        if !dynamic_debug::is_ready() {
            return;
        }
        init();
        control("clear").unwrap();
        TraitProbe::log();
        let site = directory()
            .sites
            .iter()
            .find(|site| {
                site.function().contains(" as ")
                    && site.function().ends_with("FunctionSelectionProbe>::log")
            })
            .expect("the trait method must be registered with its full Rust name");
        let command = normalize_command(&[
            "func".to_string(),
            site.function().to_string(),
            "-p".to_string(),
        ]);
        control(&command).unwrap();
        assert!(!site.enabled());
        control(&command.replace("-p", "+p")).unwrap();
        let before = snapshot();
        assert!(site.enabled());
        for actual in &before.sites {
            assert_eq!(
                actual.enabled,
                actual.descriptor.function() == site.function()
                    || ostd::log::max_level().is_enabled(Level::Debug)
            );
        }
        let next_id = STATE.lock().next_id;
        for invalid in [
            "clear; func plain::function +p",
            "clear; file \"*\" line 8-12 +p",
            "clear; func \"unterminated +p",
            "clear; func \"trailing\\",
            "clear; func \"valid name\" +p; invalid",
        ] {
            assert_eq!(control(invalid), Err(ControlError::InvalidInput));
            assert_eq!(STATE.lock().next_id, next_id);
            let after = snapshot();
            assert_eq!(after.rules.len(), before.rules.len());
            for (old, new) in before.rules.iter().zip(&after.rules) {
                assert_eq!(old.id, new.id);
                assert_eq!(old.command(), new.command());
            }
            for (old, new) in before.sites.iter().zip(&after.sites) {
                assert_eq!(old.enabled, new.enabled);
            }
        }
        control("clear").unwrap();
    }
}
