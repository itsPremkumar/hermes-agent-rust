//! Pure curated-memory model over *injected* facts (MEMORY.md / USER.md).
//!
//! This is the F4-Context "memory provider pure model" subset of
//! `tools/memory_tool_store.py` (`MemoryStore`) and `agent/memory_provider.py`:
//! `§`-delimited entry parsing, system-prompt injection formatting, flush
//! classification (dedupe + char caps + replacement rules) and atomic
//! add/patch/remove batching. Every fact is a function argument — literal
//! section texts, op lists and a config `Value`.
//!
//! # Purity contract
//!
//! No filesystem reads/writes, no environment reads, no clock, no LLM and no
//! provider lifecycle. Threat scanning, host-feature gating, file locks, write
//! approval, the per-turn failure counter and the frozen snapshot are all
//! deliberately OUT of scope; callers own them. The config caps are read from
//! the injected `Value` (Python defaults: `memory_char_limit=2200`,
//! `user_char_limit=1375`).
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! * Python **never truncates** an oversized store on injection: `_render_block`
//!   renders the full joined content and `load_from_disk` only logs a warning.
//!   [`format_injection`] mirrors that exactly — it reports `100%` in the usage
//!   header but keeps the whole content (including the last entry). There is no
//!   invented head/tail elision here, because there is no Python behaviour to
//!   replay; byte parity is with the faithful render, not a synthetic truncation.
//! * Real file I/O, BOM/`utf-8-sig` decoding, drift/backups, file locking,
//!   threat-pattern scanning, provider plugins and memory extraction (which
//!   needs an LLM) are NOT ported. This module models only the deterministic
//!   decisions those layers make around an already-injected entry list.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `tools/memory_tool_store.py::ENTRY_DELIMITER`. The full delimiter is used so
/// a bare `§` inside an entry survives parsing.
pub const ENTRY_DELIMITER: &str = "\n§\n";
/// Default `memory_char_limit` (`MemoryStore.__init__`, `agent/agent_init.py`).
pub const MEMORY_CHAR_LIMIT: usize = 2200;
/// Default `user_char_limit` (`MemoryStore.__init__`, `agent/agent_init.py`).
pub const USER_CHAR_LIMIT: usize = 1375;

const MEMORY_HEADER: &str = "MEMORY (your personal notes)";
const USER_HEADER: &str = "USER PROFILE (who the user is)";
const BLOCK_SEP_WIDTH: usize = 46;

/// One injected memory fact, tagged with the store it came from.
///
/// `section` is the source store (`"memory"` for MEMORY.md, `"user"` for
/// USER.md); `target` is the built-in memory-tool write target, which for the
/// built-in store is the same value (`_store_target`). `text` is the entry
/// payload with surrounding whitespace stripped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryEntry {
    pub section: String,
    pub text: String,
    pub target: String,
}

impl MemoryEntry {
    /// Stable JSON projection used by the byte-for-byte parity fixtures.
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "section": self.section,
            "text": self.text,
            "target": self.target,
        })
    }
}

fn entry(section: &str, text: impl Into<String>) -> MemoryEntry {
    let section = if section == "user" { "user" } else { "memory" };
    MemoryEntry {
        section: section.to_string(),
        text: text.into(),
        target: section.to_string(),
    }
}

/// Port of `MemoryStore._parse_entries` for injected MEMORY.md text: split on
/// the full `\n§\n` delimiter, strip each piece and drop the empty ones. Each
/// entry is tagged with the MEMORY.md store (`section` / `target` = `"memory"`).
pub fn parse_sections(text: &str) -> Vec<MemoryEntry> {
    parse_sections_in(text, "memory")
}

/// [`parse_sections`] for an explicit store section (`"user"` -> USER.md,
/// anything else -> MEMORY.md). Pure string handling; no file is read.
pub fn parse_sections_in(text: &str, section: &str) -> Vec<MemoryEntry> {
    text.split(ENTRY_DELIMITER)
        .map(str::trim)
        .filter(|piece| !piece.is_empty())
        .map(|piece| entry(section, piece))
        .collect()
}

/// Python `{n:,}` for a non-negative integer (thousands separator, no locale).
fn format_commas(n: usize) -> String {
    let digits = n.to_string();
    let len = digits.len();
    let mut out = String::with_capacity(len + len / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (len - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Port of `MemoryStore._render_block` + `_usage_pct`: the `═`*46 header, the
/// `MEMORY (your personal notes)` / `USER PROFILE (who the user is)` title with
/// a capped usage percentage (`min(100, int(current / budget * 100))`), and the
/// full joined content. Returns `""` for an empty entry list, matching Python.
///
/// `char_budget` is the per-store char limit used by the usage indicator. The
/// header section is taken from the first entry (a real block is rendered per
/// target, so all entries share it).
pub fn format_injection(entries: &[MemoryEntry], char_budget: usize) -> String {
    if entries.is_empty() {
        return String::new();
    }
    let texts: Vec<&str> = entries.iter().map(|e| e.text.as_str()).collect();
    let content = texts.join(ENTRY_DELIMITER);
    let current = content.chars().count();
    let pct = if char_budget == 0 {
        0usize
    } else {
        let raw = ((current as f64 / char_budget as f64) * 100.0) as i64;
        raw.clamp(0, 100) as usize
    };
    let sep = "═".repeat(BLOCK_SEP_WIDTH);
    let title = if entries[0].section == "user" {
        USER_HEADER
    } else {
        MEMORY_HEADER
    };
    format!(
        "{sep}\n{title} [{pct}% — {}/{} chars]\n{sep}\n{content}",
        format_commas(current),
        format_commas(char_budget)
    )
}

fn config_limit(config: &Value, key: &str, default: usize) -> usize {
    config
        .get(key)
        .and_then(Value::as_u64)
        .or_else(|| {
            config
                .get(key)
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<u64>().ok())
        })
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(default)
}

fn limit_for(section: &str, config: &Value) -> usize {
    if section == "user" {
        config_limit(config, "user_char_limit", USER_CHAR_LIMIT)
    } else {
        config_limit(config, "memory_char_limit", MEMORY_CHAR_LIMIT)
    }
}

/// Order-preserving first-wins dedupe on `(section, text)` — the Rust form of
/// `load_from_disk`'s `list(dict.fromkeys(entries))` for the two stores.
fn dedupe(entries: &[MemoryEntry]) -> Vec<MemoryEntry> {
    let mut seen: Vec<(&str, &str)> = Vec::new();
    let mut out = Vec::new();
    for e in entries {
        let key = (e.section.as_str(), e.text.as_str());
        if !seen.contains(&key) {
            seen.push(key);
            out.push(e.clone());
        }
    }
    out
}

/// `tools/memory_tool_store.py::_MATCH_FOLD`: model-retyped quotes/backticks
/// fold to `'`, dashes/minus fold to `-`.
fn fold_char(c: char) -> char {
    match c {
        '"' | '`' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' | '\u{201C}' | '\u{201D}'
        | '\u{201E}' | '\u{201F}' => '\'',
        '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2013}' | '\u{2014}' | '\u{2015}'
        | '\u{2212}' => '-',
        _ => c,
    }
}

/// Port of `_normalize_for_match` (lines 80-85).
fn normalize_for_match(text: &str) -> String {
    let replaced = text.replace("\\n", " ");
    let folded: String = replaced.chars().map(fold_char).collect();
    folded.split_whitespace().collect::<Vec<&str>>().join(" ")
}

/// Port of `_substring_matches` (lines 88-95): byte-exact substring first, else
/// typography/whitespace-folded substring (punctuation-only needles never match).
fn substring_matches(entries: &[String], old_text: &str) -> Vec<usize> {
    let exact: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter_map(|(i, e)| e.contains(old_text).then_some(i))
        .collect();
    if !exact.is_empty() {
        return exact;
    }
    let needle = normalize_for_match(old_text);
    if !needle.chars().any(char::is_alphanumeric) {
        return Vec::new();
    }
    entries
        .iter()
        .enumerate()
        .filter_map(|(i, e)| {
            normalize_for_match(e)
                .contains(needle.as_str())
                .then_some(i)
        })
        .collect()
}

enum Locate {
    None,
    One(usize),
    Ambiguous,
}

/// Port of `_find_unique_match` (lines 98-109): a whole-entry exact match wins
/// over substring matches; distinct matches are ambiguous.
fn locate(entries: &[String], old_text: &str) -> Locate {
    let exact: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter_map(|(i, e)| (e.as_str() == old_text).then_some(i))
        .collect();
    let matches = if exact.is_empty() {
        substring_matches(entries, old_text)
    } else {
        exact
    };
    let distinct: BTreeSet<&str> = matches.iter().map(|&i| entries[i].as_str()).collect();
    if distinct.len() > 1 {
        Locate::Ambiguous
    } else if let Some(&i) = matches.first() {
        Locate::One(i)
    } else {
        Locate::None
    }
}

/// The verdict for one candidate fact about to be flushed into memory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlushDecision {
    /// A genuinely new fact that fits the store cap.
    Add,
    /// The exact entry is already present (Python `add` is idempotent).
    Duplicate,
    /// A unique existing entry matches; replace that whole entry (index into
    /// the `existing` slice passed to [`classify_flush`]).
    Replace { index: usize },
    /// Adding this fact would exceed the store cap; consolidate first.
    OverBudget { needed: usize, limit: usize },
    /// Several distinct existing entries match; the caller must disambiguate.
    Ambiguous,
    /// Empty / whitespace-only candidate.
    Invalid,
}

/// Pure flush classifier: dedupe the live view, then decide (per candidate, in
/// order) whether to add, skip as a duplicate, replace a matched entry, report
/// an ambiguous match, or refuse as over-budget. The `index` of a
/// [`FlushDecision::Replace`] points into the *original* `existing` slice.
pub fn classify_flush(
    candidates: &[MemoryEntry],
    existing: &[MemoryEntry],
    config: &Value,
) -> Vec<FlushDecision> {
    let live = dedupe(existing);
    candidates
        .iter()
        .map(|cand| {
            let text = cand.text.trim();
            let section = cand.section.as_str();
            if text.is_empty() {
                return FlushDecision::Invalid;
            }
            let same: Vec<&MemoryEntry> = live.iter().filter(|e| e.section == section).collect();
            if same.iter().any(|e| e.text == text) {
                return FlushDecision::Duplicate;
            }
            let texts: Vec<String> = same.iter().map(|e| e.text.clone()).collect();
            match locate(&texts, text) {
                Locate::Ambiguous => FlushDecision::Ambiguous,
                Locate::One(i) => match texts.get(i).and_then(|matched| {
                    existing
                        .iter()
                        .position(|e| e.section == section && e.text == *matched)
                }) {
                    Some(index) => FlushDecision::Replace { index },
                    None => FlushDecision::Ambiguous,
                },
                Locate::None => {
                    let limit = limit_for(section, config);
                    let mut joined = texts;
                    joined.push(text.to_string());
                    let needed = joined.join(ENTRY_DELIMITER).chars().count();
                    if needed > limit {
                        FlushDecision::OverBudget { needed, limit }
                    } else {
                        FlushDecision::Add
                    }
                }
            }
        })
        .collect()
}

/// One operation of a memory batch. Mirrors the `operations[]` action shapes of
/// the memory tool (`add` / `replace` / `patch` / `remove`). All operations in a
/// call target the same store (`MemoryStore.apply_batch(target, ...)`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum MemoryOp {
    /// Append a new entry (idempotent: an exact duplicate is skipped).
    Add { text: String },
    /// Locate the entry matching `old_text` and overwrite the WHOLE entry.
    Replace { old_text: String, text: String },
    /// Locate the entry matching `old_text`, replace one `old_span` with
    /// `new_span`, keeping the rest verbatim.
    Patch {
        old_text: String,
        old_span: String,
        new_span: String,
    },
    /// Delete the whole entry matching `old_text`.
    Remove { old_text: String },
}

impl MemoryOp {
    fn is_remove(&self) -> bool {
        matches!(self, MemoryOp::Remove { .. })
    }
}

/// A refused atomic batch. The caller keeps its original entries unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeError {
    /// An add/replace carried empty content.
    EmptyContent,
    /// Malformed arguments, a repeated/no-op patch span, or an unknown action.
    Invalid(String),
    /// No entry matched the requested `old_text`.
    NoMatch(String),
    /// Multiple distinct entries matched the requested `old_text`.
    Ambiguous(String),
    /// A multi-op batch would leave a previously non-empty store empty.
    WouldEmpty,
    /// The final state exceeds the store cap (checked only on the batch result).
    OverBudget { used: usize, limit: usize },
}

/// The committed result of an atomic batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeOutcome {
    pub entries: Vec<MemoryEntry>,
    /// Characters in the final joined content for the affected store.
    pub used: usize,
    /// The cap the batch was checked against (from the injected config).
    pub limit: usize,
}

/// Overlapping occurrences of `span` in `text` (`_span_occurrences`): `'00'`
/// occurs twice in `'1000'`.
fn span_occurrences(text: &str, span: &str) -> usize {
    if span.is_empty() {
        return 0;
    }
    let needle = span.as_bytes();
    text.as_bytes()
        .windows(needle.len())
        .filter(|window| *window == needle)
        .count()
}

/// Pure, all-or-nothing add/patch/remove batch, mirroring
/// `MemoryStore.apply_batch` / `_batch` / `_apply_batch_op`:
///
/// * the limit is checked only on the **final** state, so one call can free
///   space and add facts in the same batch;
/// * any malformed / unmatched / ambiguous op aborts the whole batch — the
///   caller's `existing` slice is never mutated;
/// * an add of an exact duplicate is a no-op (not a failure);
/// * a multi-op batch may not empty a previously non-empty store (a single
///   `remove` is the deliberate delete, as in Python).
///
/// The store section comes from the first existing entry (default `"memory"`).
pub fn merge_entries(
    existing: &[MemoryEntry],
    ops: &[MemoryOp],
    config: &Value,
) -> Result<MergeOutcome, MergeError> {
    let section = existing
        .first()
        .map(|e| e.section.clone())
        .unwrap_or_else(|| "memory".to_string());
    let limit = limit_for(&section, config);
    let original: Vec<String> = existing
        .iter()
        .filter(|e| e.section == section)
        .map(|e| e.text.clone())
        .collect();
    let mut working = original.clone();

    if ops.is_empty() {
        return Err(MergeError::Invalid("empty operations".into()));
    }

    for op in ops {
        match op {
            MemoryOp::Add { text } => {
                let text = text.trim();
                if text.is_empty() {
                    return Err(MergeError::EmptyContent);
                }
                let owned = text.to_string();
                if !working.contains(&owned) {
                    working.push(owned);
                }
            }
            MemoryOp::Replace { old_text, text } => {
                let old = old_text.trim();
                let new = text.trim();
                if old.is_empty() {
                    return Err(MergeError::Invalid("old_text required".into()));
                }
                if new.is_empty() {
                    return Err(MergeError::EmptyContent);
                }
                match locate(&working, old) {
                    Locate::Ambiguous => return Err(MergeError::Ambiguous(old.into())),
                    Locate::None => return Err(MergeError::NoMatch(old.into())),
                    Locate::One(i) => working[i] = new.to_string(),
                }
            }
            MemoryOp::Remove { old_text } => {
                let old = old_text.trim();
                if old.is_empty() {
                    return Err(MergeError::Invalid("old_text required".into()));
                }
                match locate(&working, old) {
                    Locate::Ambiguous => return Err(MergeError::Ambiguous(old.into())),
                    Locate::None => return Err(MergeError::NoMatch(old.into())),
                    Locate::One(i) => {
                        working.remove(i);
                    }
                }
            }
            MemoryOp::Patch {
                old_text,
                old_span,
                new_span,
            } => match locate(&working, old_text.as_str()) {
                Locate::Ambiguous => return Err(MergeError::Ambiguous(old_text.clone())),
                Locate::None => return Err(MergeError::NoMatch(old_text.clone())),
                Locate::One(i) => {
                    if span_occurrences(&working[i], old_span) > 1 {
                        return Err(MergeError::Invalid("repeated span".into()));
                    }
                    let patched = working[i].replacen(old_span.as_str(), new_span, 1);
                    if patched == working[i] {
                        return Err(MergeError::Invalid("no-op patch".into()));
                    }
                    working[i] = patched;
                }
            },
        }
    }

    if !original.is_empty() && working.is_empty() && !(ops.len() == 1 && ops[0].is_remove()) {
        return Err(MergeError::WouldEmpty);
    }
    let used = working.join(ENTRY_DELIMITER).chars().count();
    let grows = !(ops.iter().all(MemoryOp::is_remove) || (ops.len() == 1 && working == original));
    if grows && used > limit {
        return Err(MergeError::OverBudget { used, limit });
    }

    let mut result = Vec::with_capacity(existing.len() + working.len());
    let mut it = working.into_iter();
    for e in existing {
        if e.section == section {
            if let Some(text) = it.next() {
                result.push(MemoryEntry {
                    section: section.clone(),
                    text,
                    target: e.target.clone(),
                });
            }
        } else {
            result.push(e.clone());
        }
    }
    for text in it {
        result.push(entry(&section, text));
    }
    Ok(MergeOutcome {
        entries: result,
        used,
        limit,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_section_delimiter_survives_and_defaults_to_memory() {
        let entries = parse_sections("alpha\n§\nbeta § gamma\n§\n  delta  ");
        let texts: Vec<&str> = entries.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(texts, ["alpha", "beta § gamma", "delta"]);
        assert!(
            entries
                .iter()
                .all(|e| e.section == "memory" && e.target == "memory")
        );
    }

    #[test]
    fn empty_store_renders_nothing_and_oversize_keeps_the_tail() {
        assert_eq!(format_injection(&[], 2200), "");
        let entries = parse_sections("a\n§\nb");
        let rendered = format_injection(&entries, 3);
        assert!(rendered.ends_with("a\n§\nb"), "last entry survives");
        assert!(rendered.contains("100% — 5/3 chars"));
    }
}
