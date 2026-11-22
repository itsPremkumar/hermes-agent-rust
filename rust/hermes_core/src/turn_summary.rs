//! Pure per-turn summary decisions (F4).
//!
//! The CPU-bound, no-I/O slice of `agent/turn_summary.py`: eligibility (is there anything
//! worth saying?), content selection (which verb groups / nouns / line deltas), truncation
//! (`+N more`) and the exact rendered copy, plus the spinner's token-flow readout. Every
//! input is an injected fact: no clock, environment, filesystem, network, LLM, agent or
//! process state. Nothing here observes a real turn.
//!
//! # What is ported (with source citations)
//!
//! * [`SUMMARY_PREFIX`], [`MIN_TOOLLESS_SECONDS`], [`MAX_SEGMENTS`], [`VERB_PRIORITY`],
//!   [`EDIT_VERB`] and [`tool_group`] are the real constants / `_VERB_GROUPS` lookup table of
//!   `agent/turn_summary.py` (`:25-56`). Unlisted tools fall into the "called N tools" bucket.
//! * [`extract_line_deltas`] — literal port of `_extract_line_deltas` (`:76-102`): only `patch`
//!   results may carry a diff, `+++`/`---` headers are excluded, an all-header diff is
//!   "unknown" (`None`), not `+0 -0`. No shell-out, no file re-read.
//! * [`record_tool`] — the collection decision of `TurnSummaryCollector.record_tool`
//!   (`:115-137`): empty / internal (`_`-prefixed) / failed calls are skipped, known tools are
//!   tallied by verb+noun, unknown tools increment `other_tools`, and edit tools accumulate
//!   line deltas. The owning collector's mutable tally is an injected fact here.
//! * [`pluralize`] — `_pluralize` (`:156-163`), the singular-from-plural suffix ladder.
//! * [`format_elapsed`] — `format_elapsed` (`:147-153`), including Python's banker's rounding
//!   in `round(seconds)` for the minute branch.
//! * [`build_segments`] — the segment-building slice of `format_turn_summary` (`:172-184`):
//!   priority verbs first, then first-seen order, line deltas only on the edited segment.
//! * [`format_turn_summary`] / [`SummaryVerdict`] — the eligibility gate (`:186-187`), the
//!   truncation collapse (`:189-191`) and the final copy (`:193`). Python returns `""` for a
//!   tool-less turn faster than two seconds; that is the real `Suppressed` outcome.
//! * [`format_token_flow`] — `format_token_flow` (`:196-209`), including `int()` coercion and
//!   the raw / `k` / `M` thresholds.
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! * `json.loads(text, strict=False)` tolerates raw control characters inside an embedded
//!   diff; `serde_json` does not. Fixtures stay in the strict subset where both agree.
//! * Python `int()` accepts arbitrary-size integers and raises on non-finite floats; here the
//!   token count is `i64` and non-finite floats are excluded from fixtures.
//! * Python's `f"{x:.1f}"` and Rust's `format!("{x:.1}")` both round half-to-even on the exact
//!   f64 value; the minute branch's `round()` is reproduced explicitly by [`py_round`].
//! * The CLI gating (`display.turn_summary`, quiet mode, CLI-only) stays in the caller; the
//!   real docstring calls that out (`:167-168`).

use std::cmp::Ordering;

use serde_json::Value;

/// `SUMMARY_PREFIX` (`turn_summary.py:25`) — terminal chrome, deliberately not an emoji.
pub const SUMMARY_PREFIX: &str = "⋯";
/// `_MIN_TOOLLESS_SECONDS` (`:27`) — a tool-less turn faster than this is a plain chat reply.
pub const MIN_TOOLLESS_SECONDS: f64 = 2.0;
/// `_MAX_SEGMENTS` (`:29`) — max "verb + count" segments before collapsing to `+N more`.
pub const MAX_SEGMENTS: i64 = 4;
/// `_EDIT_VERB` (`:52`) — the verb group that carries file-edit line deltas.
pub const EDIT_VERB: &str = "edited";
/// `_VERB_PRIORITY` (`:54`) — render order: edits, then reads, then commands.
pub const VERB_PRIORITY: [&str; 3] = ["edited", "read", "ran"];

const DIFF_RESULT_TOOLS: [&str; 1] = ["patch"];
const SEGMENT_SEPARATOR: &str = " · ";
const TOKEN_ARROW: &str = "↓";

/// `_VERB_GROUPS` (`:33-50`): (tool name, verb, singular noun, plural noun).
const VERB_GROUPS: &[(&str, &str, &str, &str)] = &[
    ("write_file", "edited", "file", "files"),
    ("patch", "edited", "file", "files"),
    ("read_file", "read", "file", "files"),
    ("web_extract", "read", "page", "pages"),
    ("terminal", "ran", "command", "commands"),
    ("execute_code", "ran", "script", "scripts"),
    ("search_files", "searched", "path", "paths"),
    ("web_search", "searched the web", "time", "times"),
    ("session_search", "searched sessions", "time", "times"),
    ("browser_navigate", "browsed", "page", "pages"),
    ("skill_view", "read", "skill", "skills"),
    ("skill_manage", "updated", "skill", "skills"),
    ("skills_list", "listed skills", "time", "times"),
    ("todo_list", "updated", "task list", "task lists"),
    ("delegate_task", "delegated", "task", "tasks"),
    ("memory", "updated", "memory", "memories"),
];

/// Lookup of a real tool name in `_VERB_GROUPS` (`:122`); `None` means the generic bucket.
pub fn tool_group(tool_name: &str) -> Option<(&'static str, &'static str, &'static str)> {
    VERB_GROUPS
        .iter()
        .copied()
        .find(|(tool, ..)| *tool == tool_name)
        .map(|(_, verb, singular, plural)| (verb, singular, plural))
}

/// Literal port of `_extract_line_deltas` (`turn_summary.py:76-102`).
///
/// `(added, removed)` from a tool result that already reports a diff, else `None`. Only
/// `patch` results are considered; `+++`/`---` headers are excluded from the counts and a
/// diff with no `+`/`-` content lines is "unknown", not `+0 -0`.
pub fn extract_line_deltas(tool_name: &str, result: &Value) -> Option<(i64, i64)> {
    if !DIFF_RESULT_TOOLS.contains(&tool_name) {
        return None;
    }
    let parsed: Option<Value> = match result {
        Value::String(text) => {
            let trimmed = text.trim();
            if !trimmed.starts_with('{') {
                return None;
            }
            serde_json::from_str(trimmed).ok()
        }
        other => Some(other.clone()),
    };
    let payload = parsed?;
    let diff = payload.get("diff")?.as_str()?;
    if diff.trim().is_empty() {
        return None;
    }
    let mut added = 0i64;
    let mut removed = 0i64;
    for line in diff.lines() {
        if line.starts_with("+++") || line.starts_with("---") {
            continue;
        }
        if line.starts_with('+') {
            added += 1;
        } else if line.starts_with('-') {
            removed += 1;
        }
    }
    (added > 0 || removed > 0).then_some((added, removed))
}

/// What a single turn did, as observed from the tool-progress feed (`TurnTally`, `:59-74`).
///
/// `verbs` is `(verb, [(plural_noun, count)])` in insertion order — the Python dict's stable
/// rendering order. The other fields are the real `TurnTally` counters.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnTally {
    pub verbs: Vec<(String, Vec<(String, i64)>)>,
    pub other_tools: i64,
    pub lines_added: i64,
    pub lines_removed: i64,
    pub has_line_deltas: bool,
}

impl Default for TurnTally {
    fn default() -> Self {
        Self::new()
    }
}

impl TurnTally {
    pub fn new() -> Self {
        Self {
            verbs: Vec::new(),
            other_tools: 0,
            lines_added: 0,
            lines_removed: 0,
            has_line_deltas: false,
        }
    }

    /// `TurnTally.total_tools` (`:71-73`).
    pub fn total_tools(&self) -> i64 {
        let mut total = self.other_tools;
        for (_, nouns) in &self.verbs {
            for (_, count) in nouns {
                total += *count;
            }
        }
        total
    }
}

/// The collection decision of `TurnSummaryCollector.record_tool` (`:115-137`).
///
/// Empty / internal (`_`-prefixed) / failed calls are skipped: "edited 2 files" when one
/// write was denied is exactly the over-claim the real code avoids. Known tools are tallied
/// by verb+noun; unknown tools increment `other_tools`; edit tools accumulate line deltas.
pub fn record_tool(tally: &mut TurnTally, tool_name: Option<&str>, result: &Value, is_error: bool) {
    let name = match tool_name {
        Some(name) if !name.is_empty() && !name.starts_with('_') && !is_error => name,
        _ => return,
    };
    let Some((verb, _singular, plural)) = tool_group(name) else {
        tally.other_tools += 1;
        return;
    };

    let verb_index = match tally.verbs.iter().position(|(known, _)| known == verb) {
        Some(index) => index,
        None => {
            tally.verbs.push((verb.to_string(), Vec::new()));
            tally.verbs.len() - 1
        }
    };
    let nouns = &mut tally.verbs[verb_index].1;
    let noun_index = match nouns.iter().position(|(known, _)| known == plural) {
        Some(index) => index,
        None => {
            nouns.push((plural.to_string(), 0));
            nouns.len() - 1
        }
    };
    nouns[noun_index].1 += 1;

    let deltas = (verb == EDIT_VERB)
        .then(|| extract_line_deltas(name, result))
        .flatten();
    if let Some((added, removed)) = deltas {
        tally.lines_added += added;
        tally.lines_removed += removed;
        tally.has_line_deltas = true;
    }
}

/// Literal port of `_pluralize` (`:156-163`): `"1 file"` / `"3 files"` from a plural noun.
pub fn pluralize(count: i64, plural_noun: &str) -> String {
    if count != 1 {
        return format!("{count} {plural_noun}");
    }
    for (suffix, singular_tail) in [("ies", "y"), ("ses", "s"), ("s", "")] {
        if let Some(base) = plural_noun.strip_suffix(suffix) {
            return format!("1 {base}{singular_tail}");
        }
    }
    format!("1 {plural_noun}")
}

/// Python's `round(x)` (banker's / half-to-even) for the non-negative, finite `seconds` fed
/// to the minute branch of `format_elapsed`. Rust's `f64::round` is half-away-from-zero, so
/// this explicit form is required for parity (e.g. `119.5` -> `120`, `118.5` -> `118`).
fn py_round(x: f64) -> i64 {
    let floor = x.floor();
    let fraction = x - floor;
    match fraction.partial_cmp(&0.5) {
        Some(Ordering::Less) => floor as i64,
        Some(Ordering::Greater) => (floor + 1.0) as i64,
        // Exact tie -> Python's round-half-to-even; `None` (NaN) cannot reach here.
        _ => {
            let whole = floor as i64;
            if whole % 2 == 0 { whole } else { whole + 1 }
        }
    }
}

/// Literal port of `format_elapsed` (`:147-153`): `12.4s` / `2m05s`.
pub fn format_elapsed(seconds: f64) -> String {
    let seconds = seconds.max(0.0);
    if seconds < 60.0 {
        return format!("{seconds:.1}s");
    }
    let total = py_round(seconds);
    let minutes = total / 60;
    let rest = total % 60;
    format!("{minutes}m{rest:02}s")
}

/// The segment-building slice of `format_turn_summary` (`:172-184`): priority verbs first in
/// fixed order, remaining verbs in first-seen order, line deltas only on the edited segment,
/// and the generic "called N tools" bucket last. Zero counts are skipped.
pub fn build_segments(tally: &TurnTally) -> Vec<String> {
    let mut ordered: Vec<&str> = Vec::new();
    for verb in VERB_PRIORITY {
        if tally.verbs.iter().any(|(known, _)| known == verb) {
            ordered.push(verb);
        }
    }
    for (verb, _) in &tally.verbs {
        if !VERB_PRIORITY.contains(&verb.as_str()) {
            ordered.push(verb.as_str());
        }
    }

    let mut segments = Vec::new();
    for verb in ordered {
        let Some((_, nouns)) = tally.verbs.iter().find(|(known, _)| known == verb) else {
            continue;
        };
        let parts: Vec<String> = nouns
            .iter()
            .filter(|(_, count)| *count != 0)
            .map(|(plural, count)| pluralize(*count, plural))
            .collect();
        if parts.is_empty() {
            continue;
        }
        let mut segment = format!("{verb} {}", parts.join(", "));
        if verb == EDIT_VERB && tally.has_line_deltas {
            segment.push_str(&format!(" +{} -{}", tally.lines_added, tally.lines_removed));
        }
        segments.push(segment);
    }
    if tally.other_tools != 0 {
        segments.push(format!("called {}", pluralize(tally.other_tools, "tools")));
    }
    segments
}

/// The real outcome vocabulary of `format_turn_summary` (`:166-193`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SummaryVerdict {
    /// `""` — a tool-less turn faster than [`MIN_TOOLLESS_SECONDS`] (a plain chat reply),
    /// rendered as the empty string by Python (`:186-187`).
    Suppressed,
    /// A rendered summary line (`:193`), with the truncation copy decision attached.
    Rendered {
        /// The exact line, `SUMMARY_PREFIX + " " + " · ".join([elapsed] + segments)`.
        line: String,
        /// Number of segments actually shown (after a `+N more` collapse, if any).
        segment_count: usize,
        /// Whether the `+N more` collapse was applied (`:189-191`).
        truncated: bool,
    },
}

impl SummaryVerdict {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Suppressed => "suppressed",
            Self::Rendered { .. } => "rendered",
        }
    }

    /// The exact Python return value: `""` when suppressed, else the rendered line.
    pub fn render(&self) -> String {
        match self {
            Self::Suppressed => String::new(),
            Self::Rendered { line, .. } => line.clone(),
        }
    }

    pub fn is_suppressed(&self) -> bool {
        matches!(self, Self::Suppressed)
    }
}

/// Port of `format_turn_summary` (`:166-193`) over injected facts. Returns the real outcome
/// vocabulary rather than a bare string so the eligibility and truncation decisions are
/// observable; [`SummaryVerdict::render`] yields Python's exact return value.
pub fn format_turn_summary(
    elapsed_seconds: f64,
    tally: &TurnTally,
    max_segments: i64,
) -> SummaryVerdict {
    let segments = build_segments(tally);
    if segments.is_empty() && tally.total_tools() == 0 && elapsed_seconds < MIN_TOOLLESS_SECONDS {
        return SummaryVerdict::Suppressed;
    }

    let (segments, truncated) = if max_segments > 0 && segments.len() as i64 > max_segments {
        let keep = max_segments as usize;
        let hidden = segments.len() - keep;
        let mut shortened = segments[..keep].to_vec();
        shortened.push(format!("+{hidden} more"));
        (shortened, true)
    } else {
        (segments, false)
    };

    let segment_count = segments.len();
    let mut pieces = Vec::with_capacity(segments.len() + 1);
    pieces.push(format_elapsed(elapsed_seconds));
    pieces.extend(segments);
    let line = format!("{SUMMARY_PREFIX} {}", pieces.join(SEGMENT_SEPARATOR));
    SummaryVerdict::Rendered {
        line,
        segment_count,
        truncated,
    }
}

/// Python's `int()` coercion for `format_token_flow` (`:199-202`), restricted to the JSON
/// subset the fixtures use: integers, floats (truncated toward zero), booleans and numeric
/// strings (trimmed). Everything else is `None`, which Python turns into `""`.
fn parse_py_int(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|f| f as i64)),
        Value::Bool(flag) => Some(i64::from(*flag)),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
}

/// Literal port of `format_token_flow` (`:196-209`): the spinner's cumulative token readout
/// (`↓ 1.2k tok`), or `""` for a non-positive/unparseable count so nothing misleading shows
/// before the first response.
pub fn format_token_flow(output_tokens: &Value, arrow: &str) -> String {
    let Some(count) = parse_py_int(output_tokens) else {
        return String::new();
    };
    if count <= 0 {
        return String::new();
    }
    if count < 1_000 {
        return format!("{arrow} {count} tok");
    }
    if count < 1_000_000 {
        return format!("{arrow} {:.1}k tok", count as f64 / 1_000.0);
    }
    format!("{arrow} {:.1}M tok", count as f64 / 1_000_000.0)
}

/// All injected facts for the pure turn-summary decisions.
///
/// The tally is reconstructed by replaying `events` through [`record_tool`] so the real
/// collection decisions (skip / group / bucket / deltas) are exercised, not injected as a
/// pre-baked tally. The remaining fields are literal inputs to the two formatters.
#[derive(Debug, Clone, PartialEq)]
pub struct SummaryFacts {
    pub elapsed_seconds: f64,
    pub tally: TurnTally,
    pub max_segments: i64,
    pub arrow: String,
    pub output_tokens: Value,
}

/// Rebuild a `TurnTally` from an injected array of `{"name", "result", "is_error"}` events.
fn tally_from_events(value: &Value) -> Option<TurnTally> {
    let events = value.get("events")?.as_array()?;
    let mut tally = TurnTally::new();
    for event in events {
        let name = event.get("name").and_then(Value::as_str);
        let result = event.get("result").cloned().unwrap_or(Value::Null);
        let is_error = event
            .get("is_error")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        record_tool(&mut tally, name, &result, is_error);
    }
    Some(tally)
}

impl SummaryFacts {
    /// Parse injected facts from a JSON object. `elapsed` and `events` are required; the
    /// formatter knobs default to the real Python constants when absent.
    pub fn from_value(value: &Value) -> Option<Self> {
        let elapsed_seconds = value.get("elapsed")?.as_f64()?;
        let tally = tally_from_events(value)?;
        let max_segments = value
            .get("max_segments")
            .and_then(Value::as_i64)
            .unwrap_or(MAX_SEGMENTS);
        let arrow = value
            .get("arrow")
            .and_then(Value::as_str)
            .unwrap_or(TOKEN_ARROW)
            .to_string();
        let output_tokens = value.get("tokens").cloned().unwrap_or(Value::Null);
        Some(Self {
            elapsed_seconds,
            tally,
            max_segments,
            arrow,
            output_tokens,
        })
    }
}
