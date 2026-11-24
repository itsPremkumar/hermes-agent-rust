//! F8 runtime self-protection — pure guard decisions over injected facts.
//!
//! Source of truth: `agent/runtime_self_protection.py`. That module exists to
//! keep a Hermes runtime from deleting its own interpreter. Most of it is
//! deliberately side-effectful (`sys.executable`, `pyvenv.cfg`, `os.getcwd()`,
//! `os.environ`, `shlex`, `os.path.realpath`, `os.path.isdir`); this crate ports
//! only the *decisions* those observations feed, with every observation
//! supplied as an injected [`ProtectionFacts`] value. No filesystem,
//! environment, clock, network, process or LLM state is read here.
//!
//! Honest mapping to the real helpers:
//! * [`version_spec_matches`] is a direct port of `_version_spec_matches`.
//! * [`overlaps`] is a direct port of `_overlaps`; the real `os.sep` is injected.
//! * [`strip_prefixes`] is a direct port of `_strip_prefixes`, including its
//!   shell-prefix and environment-assignment word rules.
//! * [`cap`] is a direct port of `_cap` (`_MAX_CANDIDATE_CWDS == 8`).
//! * [`is_directory_change`] is a direct port of `_is_directory_change`; the
//!   real `os.name` is injected as `is_nt`.
//! * [`is_protected_path`] ports `_overlaps` selection of the first matching
//!   `(path, description)` from `is_protected_path` with `follow=True`. The
//!   normalizer (`_normalize_path`, which reads expandvars/realpath/sandbox
//!   state) and the protected snapshot (`_protected`, which reads `sys` and
//!   `pyvenv.cfg`) are injected as an already-normalized path and entries.
//! * [`uv_uninstall_target`] ports `_uv_uninstall_target`; the uv entries'
//!   version and directory name are injected rather than re-derived by regex.
//! * [`segment_deletes_runtime`] ports `_segment_deletes_runtime`'s command
//!   classification and first-hit scan; `_resolve_target` answers are injected
//!   per (word, cwd) and `_FIND_DELETE_RE`'s answer is injected as `find_delete`.
//!
//! Deliberately NOT ported: `_normalize_path`, `_pyvenv_home`,
//! `_protected_snapshot`, `split_entry` (all OS/path-library dependent),
//! `_parse_directory_change`, `_ShellWalk` and `command_deletes_runtime`
//! (shell state: `os.environ`, `isdir`/`access`, `shlex`, segment joiners).
//! Their observations are injected instead of reimplemented. This module does
//! not infer process identity from argv; it only classifies a command the
//! caller supplies as a candidate self-deletion.
//!
//! Fixtures: `migration/gen_runtime_self_protection_fixtures.py`; replay:
//! `rust/hermes_backend/tests/runtime_self_protection_parity.rs`.

#![forbid(unsafe_code)]

use std::collections::HashSet;

/// `_MAX_CANDIDATE_CWDS` from the Python module.
pub const MAX_CANDIDATE_CWDS: usize = 8;

const COMMAND_PREFIXES: &[&str] = &["sudo", "command", "nohup", "exec", "env", "nice", "time"];
const DELETING_COMMANDS: &[&str] = &["rm", "rmdir", "rd", "del", "erase", "remove-item", "ri"];
const DIRECTORY_CHANGE_COMMANDS: &[&str] = &["cd", "pushd"];
const DIRECTORY_POP_COMMANDS: &[&str] = &["popd"];

const DESC_INTERPRETER: &str = "the Python interpreter this Hermes runtime is running from";
const DESC_VIRTUALENV: &str = "this Hermes runtime's own virtualenv";
const DESC_BASE: &str = "the base interpreter this Hermes venv depends on";
const DESC_UV_PREFIX: &str = "the uv-managed Python install this Hermes venv depends on (";

/// One resolved `(path, description)` pair from `_protected()`, plus the two
/// values `_uv_uninstall_target` would otherwise derive from the uv path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtectedEntry {
    /// Already-normalized protected path (no path library is consulted here).
    pub path: String,
    /// The exact Python description; returned verbatim on a hit.
    pub description: String,
    /// The uv version, injected (empty for non-uv entries).
    pub version: String,
    /// The uv install directory name, injected (empty for non-uv entries).
    pub root_name: String,
}

/// Every observation the guard decisions need. Values are injected by the
/// caller; nothing here reads the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtectionFacts {
    /// Injected `os.sep`.
    pub sep: String,
    /// Injected `os.altsep` (empty when `None`).
    pub altsep: String,
    /// Injected `os.name == "nt"`.
    pub is_nt: bool,
    /// Injected `_protected()` snapshot, in Python's original order.
    pub protected: Vec<ProtectedEntry>,
}

/// Stable classification of a matched protected description.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtectionKind {
    Unprotected,
    Interpreter,
    Virtualenv,
    BaseInterpreter,
    UvManagedInstall,
    Other,
}

impl ProtectionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unprotected => "unprotected",
            Self::Interpreter => "interpreter",
            Self::Virtualenv => "virtualenv",
            Self::BaseInterpreter => "base_interpreter",
            Self::UvManagedInstall => "uv_managed_install",
            Self::Other => "other",
        }
    }
}

/// The guard decision. `description` is byte-exact Python text and is empty
/// exactly when nothing is protected (the real helpers return `None`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtectionVerdict {
    pub description: String,
}

impl ProtectionVerdict {
    pub fn unprotected() -> Self {
        Self {
            description: String::new(),
        }
    }

    pub fn protected(description: impl Into<String>) -> Self {
        Self {
            description: description.into(),
        }
    }

    pub fn is_protected(&self) -> bool {
        !self.description.is_empty()
    }

    pub fn kind(&self) -> ProtectionKind {
        classify(&self.description)
    }

    pub fn as_str(&self) -> &'static str {
        self.kind().as_str()
    }
}

fn classify(description: &str) -> ProtectionKind {
    match description {
        "" => ProtectionKind::Unprotected,
        DESC_INTERPRETER => ProtectionKind::Interpreter,
        DESC_VIRTUALENV => ProtectionKind::Virtualenv,
        DESC_BASE => ProtectionKind::BaseInterpreter,
        desc if desc.starts_with(DESC_UV_PREFIX) => ProtectionKind::UvManagedInstall,
        _ => ProtectionKind::Other,
    }
}

/// `^[A-Za-z_][A-Za-z0-9_]*=` from `_strip_prefixes`, without a regex crate.
fn is_env_assignment(word: &str) -> bool {
    let bytes = word.as_bytes();
    let Some(&first) = bytes.first() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    for &byte in &bytes[1..] {
        if byte == b'=' {
            return true;
        }
        if !(byte.is_ascii_alphanumeric() || byte == b'_') {
            return false;
        }
    }
    false
}

/// Preserve first occurrence, like `dict.fromkeys`.
fn dedup(values: &[String]) -> Vec<String> {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut out = Vec::new();
    for value in values {
        if seen.insert(value.as_str()) {
            out.push(value.clone());
        }
    }
    out
}

/// Direct port of `_version_spec_matches`.
pub fn version_spec_matches(spec: &str, version: &str, uv_root_name: &str) -> bool {
    let spec = spec.trim().to_lowercase();
    if spec.is_empty() {
        return false;
    }
    if spec == "--all" || spec == "-a" || spec == "all" {
        return true;
    }
    if spec.starts_with('-') {
        return false;
    }
    if uv_root_name.to_lowercase().starts_with(&spec) {
        return true;
    }
    spec == version
        || (version.starts_with(&spec) && version.as_bytes().get(spec.len()) == Some(&b'.'))
}

/// Direct port of `_overlaps`; the real `os.sep` is injected as `sep`.
pub fn overlaps(a: &str, b: &str, sep: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b {
        return true;
    }
    let mut b_sep = String::with_capacity(b.len() + sep.len());
    b_sep.push_str(b);
    b_sep.push_str(sep);
    if a.starts_with(&b_sep) {
        return true;
    }
    let mut a_sep = String::with_capacity(a.len() + sep.len());
    a_sep.push_str(a);
    a_sep.push_str(sep);
    b.starts_with(&a_sep)
}

/// Direct port of `_strip_prefixes`.
pub fn strip_prefixes(words: &[String]) -> Vec<String> {
    let mut out = words.to_vec();
    while let Some(first) = out.first().cloned() {
        if COMMAND_PREFIXES.contains(&first.as_str()) || is_env_assignment(&first) {
            out.remove(0);
        } else {
            break;
        }
    }
    out
}

/// Direct port of `_cap`.
pub fn cap(cwds: &[String]) -> Vec<String> {
    let deduped = dedup(cwds);
    if deduped.len() <= MAX_CANDIDATE_CWDS {
        return deduped;
    }
    let tail_start = deduped.len() - MAX_CANDIDATE_CWDS / 2;
    let mut extended = vec![String::new()];
    extended.extend_from_slice(&deduped[tail_start..]);
    dedup(&extended)
}

/// Direct port of `_is_directory_change`; the real `os.name` is injected.
pub fn is_directory_change(raw: &[String], is_nt: bool) -> bool {
    let Some(first) = raw.first() else {
        return false;
    };
    let name = if is_nt {
        first.to_lowercase()
    } else {
        first.clone()
    };
    DIRECTORY_CHANGE_COMMANDS.contains(&name.as_str())
        || DIRECTORY_POP_COMMANDS.contains(&name.as_str())
}

/// The `is_protected_path` decision for an already-normalized path
/// (`follow=True`). `_normalize_path` and `_protected` are injected facts.
pub fn is_protected_path(facts: &ProtectionFacts, resolved: &str) -> ProtectionVerdict {
    if resolved.is_empty() {
        return ProtectionVerdict::unprotected();
    }
    for entry in &facts.protected {
        if overlaps(resolved, &entry.path, &facts.sep) {
            return ProtectionVerdict::protected(entry.description.clone());
        }
    }
    ProtectionVerdict::unprotected()
}

/// Direct port of `_uv_uninstall_target`'s decision. The uv entries' version
/// and directory name are injected on [`ProtectedEntry`] instead of being
/// re-derived with `_UV_INSTALL_DIR_RE` / `os.path.basename`.
pub fn uv_uninstall_target(facts: &ProtectionFacts, words: &[String]) -> ProtectionVerdict {
    let uv_entries: Vec<&ProtectedEntry> = facts
        .protected
        .iter()
        .filter(|entry| entry.description.starts_with(DESC_UV_PREFIX))
        .collect();
    if uv_entries.is_empty() {
        return ProtectionVerdict::unprotected();
    }
    let lowered: Vec<String> = words.iter().map(|word| word.to_lowercase()).collect();
    let Some(python_at) = lowered.iter().position(|word| word.as_str() == "python") else {
        return ProtectionVerdict::unprotected();
    };
    let Some(uninstall_at) = lowered
        .iter()
        .enumerate()
        .find(|(index, word)| *index > python_at && word.as_str() == "uninstall")
        .map(|(index, _)| index)
    else {
        return ProtectionVerdict::unprotected();
    };
    let specs = &words[uninstall_at + 1..];
    for entry in uv_entries {
        if specs
            .iter()
            .any(|spec| version_spec_matches(spec, &entry.version, &entry.root_name))
        {
            return ProtectionVerdict::protected(entry.description.clone());
        }
    }
    ProtectionVerdict::unprotected()
}

/// Port of `_segment_deletes_runtime`'s classification and first-hit scan.
///
/// `resolved_targets[i][j]` is the injected `_resolve_target(word, cwd)` answer
/// for the `i`-th non-flag word and the `j`-th candidate cwd, in the same order
/// the Python loops visit them. `find_delete` is the injected answer of
/// `_FIND_DELETE_RE.search(segment)`.
pub fn segment_deletes_runtime(
    facts: &ProtectionFacts,
    words: &[String],
    name: &str,
    find_delete: bool,
    resolved_targets: &[Vec<String>],
) -> ProtectionVerdict {
    if name == "uv" {
        return uv_uninstall_target(facts, words);
    }
    if !DELETING_COMMANDS.contains(&name) && !(name == "find" && find_delete) {
        return ProtectionVerdict::unprotected();
    }
    let mut target_index = 0usize;
    for word in words.iter().skip(1) {
        if word.starts_with('-') {
            continue;
        }
        if let Some(targets) = resolved_targets.get(target_index) {
            for target in targets {
                let hit = is_protected_path(facts, target);
                if hit.is_protected() {
                    return hit;
                }
            }
        }
        target_index += 1;
    }
    ProtectionVerdict::unprotected()
}
