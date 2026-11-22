//! Pure classification / routing decisions for tool-result payloads (F4).
//!
//! Every fact is injected: no filesystem, environment, clock, config, network, lock, DB or LLM
//! read. This module ports the leaf helpers of `agent/tool_result_classification.py` verbatim:
//!
//! * [`tool_may_have_side_effect`] — `tool_may_have_side_effect` (`:23-24`) over
//!   [`NO_EFFECT_TOOL_NAMES`] (`:16-21`).
//! * [`is_guardrail_refusal`] — `is_guardrail_refusal` (`:34-42`) over
//!   [`GUARDRAIL_REFUSAL_KEY`] (`:31`).
//! * [`has_failure_marker`] — `has_failure_marker` (`:52-56`) over `_FAILURE_MARKER_RE`
//!   (`:48-50`). Rust's regex crate has no lookahead, so the pattern is matched by hand.
//! * [`is_rate_limited`] — `is_rate_limited` (`:67-84`) over `_RATE_LIMIT_RE` (`:62`),
//!   `_RETRY_AFTER_KEYS` (`:63`) and [`RETRY_AFTER_KEYS`] (this module's re-export).
//! * [`shape_failure_error`] — `shape_failure_error` (`:86-101`) over [`FAILED_STATUSES`]
//!   (`:59`).
//! * [`file_mutation_result_landed`] — `file_mutation_result_landed` (`:104-118`) over
//!   [`FILE_MUTATING_TOOL_NAMES`] (`:10`).
//!
//! The composed [`classify_tool_result`] decision and the [`ToolResultClass`] vocabulary are a
//! Rust-side grouping of the *real* category booleans those helpers drive in
//! `agent/tool_guardrails.py:210-236` (`classify_tool_failure`) and
//! `agent/display.py:1028-1078` (`_detect_tool_failure`). Python has no single `ToolResultClass`
//! enum; the variants name genuine outcomes of those classifiers (a landed mutation, a guardrail
//! refusal, a failure, a throttle, or success). No side-effect copy (`" [error]"`,
//! `" [exit N]"`) is fabricated.

use serde_json::{Map, Value};

/// `FILE_MUTATING_TOOL_NAMES` (`tool_result_classification.py:10`).
pub const FILE_MUTATING_TOOL_NAMES: [&str; 2] = ["write_file", "patch"];

/// `NO_EFFECT_TOOL_NAMES` (`tool_result_classification.py:16-21`).
pub const NO_EFFECT_TOOL_NAMES: [&str; 12] = [
    "read_file",
    "search_files",
    "session_search",
    "skill_view",
    "skills_list",
    "web_extract",
    "web_search",
    "vision_analyze",
    "browser_snapshot",
    "browser_get_images",
    "browser_console",
    "read_terminal",
];

/// `GUARDRAIL_REFUSAL_KEY` (`tool_result_classification.py:31`).
pub const GUARDRAIL_REFUSAL_KEY: &str = "guardrail_refusal";

/// `_FAILED_STATUSES` (`tool_result_classification.py:59`).
pub const FAILED_STATUSES: [&str; 2] = ["failed", "error"];

/// `_RETRY_AFTER_KEYS` (`tool_result_classification.py:63`).
pub const RETRY_AFTER_KEYS: [&str; 4] = [
    "retry_after",
    "retryAfter",
    "retry_after_seconds",
    "retry_after_ms",
];

/// Real category vocabulary of the tool-result classifiers (Rust-side grouping of the booleans
/// in `classify_tool_failure` / `_detect_tool_failure`; see module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolResultClass {
    /// Result is clean: neither a failure marker nor a failed shape.
    Success,
    /// A harness refusal of a redundant call (`is_guardrail_refusal`); not a failure.
    GuardrailRefusal,
    /// A file mutation result that proves the write landed; progress, not a failure.
    MutationLanded,
    /// A failed call (error marker / failed shape / non-zero terminal exit).
    Failure,
    /// A failed call whose backend throttled it (`is_rate_limited`): do not replay unchanged.
    RateLimited,
}

impl ToolResultClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::GuardrailRefusal => "guardrail_refusal",
            Self::MutationLanded => "mutation_landed",
            Self::Failure => "failure",
            Self::RateLimited => "rate_limited",
        }
    }
}

/// Injected facts for the composed tool-result classifier: the tool name and the result exactly
/// as handed to the Python helpers (JSON `null` → `None`, a JSON string → a `str` that may hold
/// JSON, a JSON object → a parsed `dict`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolResultFacts {
    pub tool_name: String,
    pub result: Value,
}

impl ToolResultFacts {
    pub fn from_value(value: &Value) -> Option<Self> {
        Some(Self {
            tool_name: value.get("tool_name")?.as_str()?.to_string(),
            result: value.get("result")?.clone(),
        })
    }
}

/// Python `str()` for the scalar values the failure helpers stringify. Container values are
/// serialized as compact JSON (deterministic fixtures only use scalars here).
fn py_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Array(_) | Value::Object(_) => serde_json::to_string(value).unwrap_or_default(),
    }
}

/// Python truthiness, used by `any(data.get(k) ...)`, `all(errors)` and the `or` fallbacks.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_none_or(|n| n != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

fn first_truthy<'a>(a: Option<&'a Value>, b: Option<&'a Value>) -> Option<&'a Value> {
    a.filter(|value| truthy(value))
        .or_else(|| b.filter(|value| truthy(value)))
}

/// `(result: str | dict) -> dict | None`: a string is stripped and parsed as JSON
/// (`json.loads`), a dict passes through, everything else has no top-level data.
fn parsed_data(result: &Value) -> Option<Value> {
    match result {
        Value::String(text) => serde_json::from_str(text.trim()).ok(),
        other => Some(other.clone()),
    }
}

fn as_object(data: Option<&Value>) -> Option<&Map<String, Value>> {
    data.and_then(Value::as_object)
}

/// `tool_may_have_side_effect` (`tool_result_classification.py:23-24`): only the known no-effect
/// tools are safe to discard; unknown/plugin/MCP tools stay effect-capable by default.
pub fn tool_may_have_side_effect(tool_name: &str) -> bool {
    !NO_EFFECT_TOOL_NAMES.contains(&tool_name)
}

/// `is_guardrail_refusal` (`tool_result_classification.py:34-42`): a harness refusal carries
/// `guardrail_refusal: true`. Python uses `data.get(...) is True`, so only the JSON boolean `true`
/// counts (an integer `1` does not) and a non-JSON string is not a refusal.
pub fn is_guardrail_refusal(result: &Value) -> bool {
    let data = match result {
        Value::String(text) => match serde_json::from_str::<Value>(text.trim()) {
            Ok(value) => value,
            Err(_) => return false,
        },
        other => other.clone(),
    };
    as_object(Some(&data))
        .and_then(|map| map.get(GUARDRAIL_REFUSAL_KEY))
        .is_some_and(|value| *value == Value::Bool(true))
}

/// Lowercase chars for the case-insensitive (`re.IGNORECASE`) literal scans below.
fn lower_chars(text: &str) -> Vec<char> {
    text.chars().map(|c| c.to_ascii_lowercase()).collect()
}

/// Does `lit` occur at exactly `at` in the (already lowered) chars?
fn matches_literal(chars: &[char], at: usize, lit: &str) -> bool {
    let needle: Vec<char> = lit.chars().collect();
    at + needle.len() <= chars.len() && chars[at..at + needle.len()] == needle[..]
}

/// Does `lit` occur anywhere in the (already lowered) chars?
fn contains_literal(chars: &[char], lit: &str) -> bool {
    let needle: Vec<char> = lit.chars().collect();
    if needle.is_empty() || needle.len() > chars.len() {
        return false;
    }
    (0..=chars.len() - needle.len()).any(|at| chars[at..at + needle.len()] == needle[..])
}

/// `_RETRY_AFTER_KEYS` / `_RATE_LIMIT_RE` (`tool_result_classification.py:62-63`) without the
/// `regex` crate: `rate[\s_-]?limit|too many requests|\b429\b`, case-insensitive. `\b` uses Python's
/// `\w` definition (`[A-Za-z0-9_]` plus Unicode word chars).
fn rate_limit_text_match(text: &str) -> bool {
    let chars = lower_chars(text);
    for i in 0..chars.len() {
        if matches_literal(&chars, i, "rate") {
            let mut j = i + 4;
            if j < chars.len() && (chars[j].is_whitespace() || chars[j] == '_' || chars[j] == '-') {
                j += 1;
            }
            if matches_literal(&chars, j, "limit") {
                return true;
            }
        }
    }
    if contains_literal(&chars, "too many requests") {
        return true;
    }
    let digits = ['4', '2', '9'];
    for i in 0..chars.len() {
        if i + 3 <= chars.len() && chars[i..i + 3] == digits[..] {
            let word_before = i > 0 && (chars[i - 1].is_alphanumeric() || chars[i - 1] == '_');
            let word_after =
                i + 3 < chars.len() && (chars[i + 3].is_alphanumeric() || chars[i + 3] == '_');
            if !word_before && !word_after {
                return true;
            }
        }
    }
    false
}

fn chars_prefix(text: &str, count: usize) -> String {
    text.chars().take(count).collect()
}

/// `is_rate_limited` (`tool_result_classification.py:67-84`): only meaningful for an already-failed
/// result. A replay of a throttled call is the correct move, so the guardrail keeps it out of the
/// exact-args streak. A `429` status only counts as an *integer* (Python `429 in (...)`).
pub fn is_rate_limited(result: &Value) -> bool {
    let raw_text = match result {
        Value::String(text) => Some(text.as_str()),
        _ => None,
    };
    let Some(data) = parsed_data(result) else {
        // json.loads failed on a string: Python falls back to `_RATE_LIMIT_RE.search(result[:500])`.
        return raw_text.is_some_and(|text| rate_limit_text_match(&chars_prefix(text, 500)));
    };
    let Some(map) = as_object(Some(&data)) else {
        return false;
    };
    if RETRY_AFTER_KEYS
        .iter()
        .any(|key| map.get(*key).is_some_and(truthy))
    {
        return true;
    }
    let status_is_429 = ["status", "status_code", "code"]
        .iter()
        .any(|key| map.get(*key).and_then(Value::as_i64) == Some(429));
    if status_is_429 {
        return true;
    }
    let error = map.get("error");
    let text = match error {
        Some(Value::Object(err)) => first_truthy(err.get("message"), err.get("code")),
        other => other.filter(|value| truthy(value)),
    };
    text.and_then(Value::as_str)
        .is_some_and(rate_limit_text_match)
}

/// The empty-ish JSON values the negative lookahead of `_FAILURE_MARKER_RE` exempts:
/// `\s*:\s*(null|false|0|""|\[\]|\{\})\s*(?:[,}\]]|$)` (case-insensitive).
fn empty_value_follows(chars: &[char], at: usize) -> bool {
    let mut i = at;
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    if i >= chars.len() || chars[i] != ':' {
        return false;
    }
    i += 1;
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    let alternatives = ["null", "false", "0", "\"\"", "[]", "{}"];
    let mut matched = false;
    for alt in alternatives {
        if matches_literal(chars, i, alt) {
            i += alt.chars().count();
            matched = true;
            break;
        }
    }
    if !matched {
        return false;
    }
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    i >= chars.len() || matches!(chars[i], ',' | '}' | ']')
}

/// `has_failure_marker` (`tool_result_classification.py:52-56`): a `"error"`/`"failed"` key whose
/// value is NOT empty, starting in the first 500 chars of the head, or a body starting with
/// `Error`. The value is read up to char 600 so an empty value straddling 500 is not mistaken for
/// a truncated failure.
pub fn has_failure_marker(result: &str) -> bool {
    if result.starts_with("Error") {
        return true;
    }
    let chars: Vec<char> = result
        .chars()
        .take(600)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let mut pos = 0usize;
    while pos < chars.len() {
        let mut found = None;
        let mut i = pos;
        while i < chars.len() {
            if chars[i] == '"' {
                if matches_literal(&chars, i + 1, "error")
                    && i + 6 < chars.len()
                    && chars[i + 6] == '"'
                {
                    found = Some((i, 7usize));
                    break;
                }
                if matches_literal(&chars, i + 1, "failed")
                    && i + 7 < chars.len()
                    && chars[i + 7] == '"'
                {
                    found = Some((i, 8usize));
                    break;
                }
            }
            i += 1;
        }
        let Some((start, len)) = found else {
            break;
        };
        if empty_value_follows(&chars, start + len) {
            // Negative lookahead rejected this match: re.finditer keeps scanning from start+1.
            pos = start + 1;
            continue;
        }
        if start < 500 {
            return true;
        }
        pos = start + len;
    }
    false
}

/// `shape_failure_error` (`tool_result_classification.py:86-101`): error text when a JSON object
/// failed by shape — a `status` of failed/error, or a `results` batch where EVERY item carries an
/// error. `None` for a clean or partial result.
pub fn shape_failure_error(data: &Value) -> Option<String> {
    let map = data.as_object()?;
    if let Some(status) = map.get("status") {
        if FAILED_STATUSES.contains(&py_str(status).to_lowercase().as_str()) {
            return Some(py_str(status));
        }
    }
    let items = map.get("results")?.as_array()?;
    if items.is_empty() {
        return None;
    }
    let mut errors: Vec<&Value> = Vec::with_capacity(items.len());
    for item in items {
        match item.get("error") {
            Some(value) if truthy(value) => errors.push(value),
            _ => return None,
        }
    }
    let first = errors.first()?;
    if let Some(err) = first.as_object() {
        let message = first_truthy(err.get("message"), None).unwrap_or(*first);
        Some(py_str(message))
    } else {
        Some(py_str(first))
    }
}

/// `file_mutation_result_landed` (`tool_result_classification.py:104-118`): `write_file` needs a
/// `bytes_written` key, `patch` needs `success is True`; a nested lint `error` is ignored.
pub fn file_mutation_result_landed(tool_name: &str, result: &Value) -> bool {
    if !FILE_MUTATING_TOOL_NAMES.contains(&tool_name) {
        return false;
    }
    let Value::String(text) = result else {
        return false;
    };
    let Ok(data) = serde_json::from_str::<Value>(text.trim()) else {
        return false;
    };
    let Some(map) = data.as_object() else {
        return false;
    };
    if map.get("error").is_some_and(truthy) {
        return false;
    }
    match tool_name {
        "write_file" => map.contains_key("bytes_written"),
        "patch" => map.get("success").is_some_and(|v| *v == Value::Bool(true)),
        _ => false,
    }
}

fn exit_code_is_failure(value: &Value) -> bool {
    match value {
        Value::Null => false,
        // In Python `False == 0` and `True != 0`.
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_none_or(|n| n != 0.0),
        _ => true,
    }
}

fn failure_class(result: &Value) -> ToolResultClass {
    if is_rate_limited(result) {
        ToolResultClass::RateLimited
    } else {
        ToolResultClass::Failure
    }
}

/// Pure category decision over injected facts, mirroring `classify_tool_failure`
/// (`tool_guardrails.py:210-236`) and `_detect_tool_failure` (`display.py:1028-1078`). The leaf
/// helpers above are the verbatim port; this composition only names the outcome category.
pub fn classify_tool_result(facts: &ToolResultFacts) -> ToolResultClass {
    let result = &facts.result;
    if result.is_null() {
        return ToolResultClass::Success;
    }
    if file_mutation_result_landed(&facts.tool_name, result) {
        return ToolResultClass::MutationLanded;
    }
    if is_guardrail_refusal(result) {
        return ToolResultClass::GuardrailRefusal;
    }
    let data = parsed_data(result);
    let map = as_object(data.as_ref());
    if facts.tool_name == "terminal"
        && map
            .and_then(|m| m.get("exit_code"))
            .is_some_and(exit_code_is_failure)
    {
        return failure_class(result);
    }
    if let Some(map) = map {
        let failed = map.get("success").is_some_and(|v| *v == Value::Bool(false));
        let error = first_truthy(map.get("error"), map.get("message"));
        let has_error_key = map.contains_key("error");
        let shaped = data.as_ref().and_then(shape_failure_error).is_some();
        if (error.is_some() && (failed || has_error_key)) || shaped {
            return failure_class(result);
        }
        return ToolResultClass::Success;
    }
    if let Value::String(text) = result {
        if has_failure_marker(text) {
            return failure_class(result);
        }
    }
    ToolResultClass::Success
}
