//! F1 config-backups **pure helpers**: backup discovery, naming and eligibility.
//!
//! Rust port of the decision cores embedded in the impure functions of
//! `hermes_cli/config_backups.py`. The Python originals touch the filesystem, the
//! clock and the config backend; NONE of that is reproduced here. Every external
//! fact is injected ([`BackupFacts`]) and every decision is a pure function.
//!
//! * [`list_config_backups`] — the filter/sort core of
//!   `list_config_backups(config_path, reason)`: keep files whose name starts with
//!   `<config-name>.<reason>.` (or `<config-name>.` when no truthy reason is given),
//!   sort by name descending (newest first).
//! * [`backup_dest_name`] — the `f"{config_path.name}.{reason}.{time.strftime(...)}"` name
//!   built by `backup_config`; the timestamp is injected, never read from a clock.
//! * [`legacy_sweep_eligible`] — the `not old.is_file() or old.is_symlink(): continue`
//!   filter of `_sweep_legacy_siblings` against the literal `_LEGACY_SIBLING_GLOBS`.
//! * [`newest_good`] — the `list_config_backups(config_path, "good")[:1]` discovery
//!   of `load_newest_good_backup` (YAML parsing is deliberately out of scope).
//! * [`backup_verdict`] — the composed skip/dedup/retention/securing decisions of
//!   `backup_config`, expressed as a [`BackupVerdict`] instead of fs side effects.
//!
//! The module is deliberately a **pure decision layer**: no filesystem, environment,
//! clock, network, threads or logs. Fixtures:
//! `migration/fixtures/config_backups.json` (generator
//! `migration/gen_config_backups_fixtures.py`).

use serde::{Deserialize, Serialize};

/// `hermes_cli/config_backups.py::DEFAULT_KEEP`.
pub const DEFAULT_KEEP: usize = 5;
/// `hermes_cli/config_backups.py::BACKUPS_SUBDIR` in canonical `/` spelling.
pub const BACKUPS_SUBDIR: &str = "backups/config";
/// The reason `load_newest_good_backup` queries.
pub const GOOD_REASON: &str = "good";

/// One observed directory entry, injected from a directory listing. `text` is the
/// file's bytes (as UTF-8) — only used for the byte-dedup decision.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupEntry {
    pub name: String,
    pub is_file: bool,
    pub is_symlink: bool,
    pub text: String,
}

/// Every external fact the backup decisions read. Nothing is derived from
/// process-global state: the config file's size/content, the backups-dir listing,
/// the sibling listing, the format stamp and the file-tooling answer are injected.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BackupFacts {
    /// `config_path.name` (e.g. `config.yaml`).
    pub config_name: String,
    /// `backup_config`'s `reason` argument.
    pub reason: String,
    /// Injected `time.strftime('%Y%m%d-%H%M%S')` answer.
    pub stamp: String,
    /// `backup_config`'s `keep` argument.
    pub keep: usize,
    /// Injected `config_backend.supports_file_tooling()` answer.
    pub file_tooling: bool,
    /// Injected `config_path.is_file()` answer.
    pub config_is_file: bool,
    /// Injected `config_path.stat().st_size` answer.
    pub config_size: u64,
    /// Injected `config_path.read_bytes()` content (UTF-8).
    pub config_text: String,
    /// Entries in the backups dir at decision time.
    pub entries: Vec<BackupEntry>,
    /// Injected `dest.exists()` answer at step 7 of `backup_config`.
    pub dest_exists: bool,
    /// Injected `dest.is_symlink()` answer at step 7 of `backup_config`.
    pub dest_is_symlink: bool,
    /// Entries in `config_path.parent`, for legacy-sibling sweep eligibility.
    pub siblings: Vec<BackupEntry>,
}

/// Which early-return branch `backup_config` takes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum BackupAction {
    /// A new copy is written.
    #[default]
    Create,
    /// `supports_file_tooling()` was false.
    SkipNoFileTooling,
    /// Config file missing or zero-byte.
    SkipMissingOrEmpty,
    /// Newest same-reason backup already holds identical bytes.
    SkipDuplicate,
    /// Destination is a planted symlink or already exists.
    SkipDestExists,
}

/// The full pure verdict of `backup_config` over [`BackupFacts`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BackupVerdict {
    /// `list_config_backups(config_path)` — all backups, newest first.
    pub listed: Vec<String>,
    /// `list_config_backups(config_path, reason)` — same-reason backups, newest first.
    pub listed_reason: Vec<String>,
    /// The computed destination filename.
    pub dest_name: String,
    /// The early-return decision.
    pub action: BackupAction,
    /// Existing non-symlink backups whose world bits would be dropped at step 4.
    pub to_secure: Vec<String>,
    /// `[dest, *existing][keep:]` — names unlinked after a successful copy.
    pub stale_to_delete: Vec<String>,
    /// Newest `good` backup (the newest file `load_newest_good_backup` would open).
    pub newest_good: Option<String>,
    /// Legacy sibling names `_sweep_legacy_siblings` would move into the backups dir.
    pub legacy_to_sweep: Vec<String>,
}

/// Python truthiness of a `reason`: `list_config_backups` uses `if reason`, so an
/// empty string selects every backup.
fn reason_filter(reason: Option<&str>) -> Option<&str> {
    reason.filter(|value| !value.is_empty())
}

/// `<config-name>.<reason>.` or `<config-name>.` prefix from line 39.
fn list_prefix(config_name: &str, reason: Option<&str>) -> String {
    match reason_filter(reason) {
        Some(value) => format!("{config_name}.{value}."),
        None => format!("{config_name}."),
    }
}

/// The filter/sort core of `list_config_backups`: names only, newest first.
pub fn list_config_backups(
    config_name: &str,
    reason: Option<&str>,
    entries: &[BackupEntry],
) -> Vec<String> {
    let prefix = list_prefix(config_name, reason);
    let mut names: Vec<String> = entries
        .iter()
        .filter(|entry| entry.is_file && entry.name.starts_with(&prefix))
        .map(|entry| entry.name.clone())
        .collect();
    // Python's sorted(..., key=name, reverse=True): stable descending by name.
    names.sort_by(|a, b| b.cmp(a));
    names
}

/// The destination filename built at line 72 of `backup_config`.
pub fn backup_dest_name(config_name: &str, reason: &str, stamp: &str) -> String {
    format!("{config_name}.{reason}.{stamp}")
}

/// `config.yaml.bak.[0-9]*` — literal prefix then one ASCII digit (`*` may be empty).
fn matches_bak_digits(name: &str) -> bool {
    name.strip_prefix("config.yaml.bak.")
        .is_some_and(|rest| rest.chars().next().is_some_and(|c| c.is_ascii_digit()))
}

/// `config.yaml.corrupt.*.bak` — literal prefix and suffix, non-overlapping.
fn matches_corrupt(name: &str) -> bool {
    const PREFIX: &str = "config.yaml.corrupt.";
    const SUFFIX: &str = ".bak";
    name.starts_with(PREFIX) && name.ends_with(SUFFIX) && name.len() >= PREFIX.len() + SUFFIX.len()
}

/// `config.yaml.bak-pre-migrate-*` — literal prefix; `*` may be empty.
fn matches_pre_migrate(name: &str) -> bool {
    name.starts_with("config.yaml.bak-pre-migrate-")
}

/// Whether a sibling name matches any of the literal `_LEGACY_SIBLING_GLOBS`.
fn is_legacy_sibling_name(name: &str) -> bool {
    matches_bak_digits(name) || matches_corrupt(name) || matches_pre_migrate(name)
}

/// The per-entry eligibility check of `_sweep_legacy_siblings`: a real file that is
/// not a symlink and matches a legacy glob is moved; hand-named copies are left alone.
pub fn legacy_sweep_eligible(name: &str, is_file: bool, is_symlink: bool) -> bool {
    is_file && !is_symlink && is_legacy_sibling_name(name)
}

/// The discovery core of `load_newest_good_backup`: the newest `good` backup name.
pub fn newest_good(entries: &[BackupEntry], config_name: &str) -> Option<String> {
    list_config_backups(config_name, Some(GOOD_REASON), entries)
        .into_iter()
        .next()
}

/// Compose every pure backup decision over one injected fact bundle.
pub fn backup_verdict(facts: &BackupFacts) -> BackupVerdict {
    let listed = list_config_backups(&facts.config_name, None, &facts.entries);
    let listed_reason =
        list_config_backups(&facts.config_name, Some(&facts.reason), &facts.entries);
    let dest_name = backup_dest_name(&facts.config_name, &facts.reason, &facts.stamp);

    let past_guard = facts.file_tooling && facts.config_is_file && facts.config_size > 0;
    let action = if !facts.file_tooling {
        BackupAction::SkipNoFileTooling
    } else if !facts.config_is_file || facts.config_size == 0 {
        BackupAction::SkipMissingOrEmpty
    } else {
        let duplicate = listed_reason.first().is_some_and(|newest| {
            facts
                .entries
                .iter()
                .any(|entry| entry.name == *newest && entry.text == facts.config_text)
        });
        if duplicate {
            BackupAction::SkipDuplicate
        } else if facts.dest_is_symlink || facts.dest_exists {
            BackupAction::SkipDestExists
        } else {
            BackupAction::Create
        }
    };

    // Step 4 secures existing non-symlink backups (all reasons), in newest-first order.
    let to_secure: Vec<String> = if past_guard {
        listed
            .iter()
            .filter(|name| {
                facts
                    .entries
                    .iter()
                    .any(|entry| &entry.name == *name && !entry.is_symlink)
            })
            .cloned()
            .collect()
    } else {
        Vec::new()
    };

    // `[dest, *existing][keep:]` — retention runs only after a successful copy.
    let stale_to_delete: Vec<String> = if action == BackupAction::Create {
        let mut ordered = Vec::with_capacity(1 + listed_reason.len());
        ordered.push(dest_name.clone());
        ordered.extend(listed_reason.iter().cloned());
        ordered.into_iter().skip(facts.keep).collect()
    } else {
        Vec::new()
    };

    let legacy_to_sweep: Vec<String> = facts
        .siblings
        .iter()
        .filter(|entry| legacy_sweep_eligible(&entry.name, entry.is_file, entry.is_symlink))
        .map(|entry| entry.name.clone())
        .collect();

    BackupVerdict {
        listed,
        listed_reason,
        dest_name,
        action,
        to_secure,
        stale_to_delete,
        newest_good: newest_good(&facts.entries, &facts.config_name),
        legacy_to_sweep,
    }
}
