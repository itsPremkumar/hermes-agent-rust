//! Pure Rust port of self-contained helpers from `agent/context_compressor.py`.
//!
//! Only helpers with NO external runtime dependency (no redaction service, no
//! image-token-cost provider, no agent object) are ported here. The port must
//! not change prompt caching or compaction behaviour: every function is a pure
//! transform verified by byte-for-byte parity tests.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

static RE_REFUSAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)^\s*(?:(?:sorry|i(?:['’]m| am)\s+sorry|i\s+apologi[sz]e|as\s+an\s+ai)",
        r"\s*[,;:]?\s*(?:but\s+)?)?(?:i|we)\s+",
        r"(?:can(?:\s*not|['’]t)|could\s*not|couldn['’]t|won['’]t|will\s+not|must\s+decline|",
        r"refuse\s+to|am\s+unable\s+to|am\s+not\s+able\s+to)\b",
        r"|^\s*(?:i['’]?m|i\s+am)\s+(?:unable|not\s+able)\b",
    ))
    .expect("summary refusal regex is valid")
});
static RE_HEADING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^##\s").expect("heading regex is valid"));
static RE_PRUNED_SKILL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\[SKILL_PRUNED:[^\]]*?reload with skill_view\(name='([^']+)'\)")
        .expect("pruned skill marker regex is valid")
});

pub const SKILL_PRUNED_MARKER_PREFIX: &str = "[SKILL_PRUNED:";

/// `_is_summary_refusal`: whether a complete summary response is a refusal.
pub fn is_summary_refusal(content: &str) -> bool {
    let normalized: String = content.split_whitespace().collect::<Vec<_>>().join(" ");
    if !RE_REFUSAL.is_match(&normalized) {
        return false;
    }
    if RE_HEADING.is_match(content) {
        return false;
    }
    let opener: String = normalized.chars().take(400).collect();
    let folded = opener.to_lowercase();
    folded.contains("summar") || folded.contains("checkpoint")
}

/// `_short_error_text`: error text (or a caller-supplied class-name fallback),
/// capped for durable cooldown rows and telemetry.
pub fn short_error_text(text: &str, fallback: &str, limit: usize) -> String {
    let trimmed = text.trim();
    let text = if trimmed.is_empty() {
        fallback
    } else {
        trimmed
    };
    let len = text.chars().count();
    if len <= limit {
        return text.to_string();
    }
    // Python `text[:limit-3]`: a negative bound means "all but the last N".
    let keep = limit as isize - 3;
    let chars: Vec<char> = text.chars().collect();
    let head: String = if keep >= 0 {
        chars.iter().take(keep as usize).collect()
    } else {
        let n = chars.len().saturating_sub((-keep) as usize);
        chars.iter().take(n).collect()
    };
    format!("{}...", head.trim_end())
}

/// `_skill_pruned_marker`: the single canonical prune marker.
pub fn skill_pruned_marker(skill_name: &str) -> String {
    format!(
        "{SKILL_PRUNED_MARKER_PREFIX} content lost in compression; reload with skill_view(name='{skill_name}')]"
    )
}

/// `_extract_pruned_skill_names`: names in marker order, de-duplicated.
pub fn extract_pruned_skill_names(text: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for caps in RE_PRUNED_SKILL.captures_iter(text) {
        if let Some(g) = caps.get(1) {
            let name = g.as_str().to_string();
            if seen.insert(name.clone()) {
                out.push(name);
            }
        }
    }
    out
}

/// `_dedupe_append` as a pure function: append a stripped, non-blank, unseen
/// value when under `limit`.
pub fn dedupe_append(items: Vec<String>, value: &str, limit: usize) -> Vec<String> {
    let mut out = items;
    let v = value.trim();
    if !v.is_empty() && !out.iter().any(|x| x == v) && out.len() < limit {
        out.push(v.to_string());
    }
    out
}

/// `_bullets`: markdown bullets of the first `limit` distinct non-blank items.
pub fn bullets(items: &[String], limit: usize) -> String {
    let mut seen = BTreeSet::new();
    let mut unique: Vec<&str> = Vec::new();
    for item in items {
        let trimmed = item.trim();
        if !trimmed.is_empty() && seen.insert(trimmed) {
            unique.push(trimmed);
        }
    }
    unique.truncate(limit);
    if unique.is_empty() {
        "None.".to_string()
    } else {
        unique
            .iter()
            .map(|i| format!("- {i}"))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Serialize a JSON value the way Python `json.dumps(..., ensure_ascii=False,
/// sort_keys=True)` does (spaced separators). serde_json's default Map is a
/// BTreeMap, so object keys are already sorted.
fn py_json(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(_) | Value::String(_) => {
            out.push_str(&serde_json::to_string(value).expect("Value is serializable"))
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                py_json(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (i, (key, val)) in map.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(&serde_json::to_string(key).expect("key is serializable"));
                out.push_str(": ");
                py_json(val, out);
            }
            out.push('}');
        }
    }
}

/// `_serialized_length_for_budget`: stable char-length of a metadata value.
pub fn serialized_length_for_budget(value: &Value) -> usize {
    match value {
        Value::String(s) => s.chars().count(),
        Value::Null => 0,
        other => {
            let mut s = String::new();
            py_json(other, &mut s);
            s.chars().count()
        }
    }
}

/// `_reasoning_details_text_chars`: thinking-text chars only, never envelopes.
pub fn reasoning_details_text_chars(value: &Value) -> usize {
    fn from_part(part: &Value) -> usize {
        match part {
            Value::String(s) => s.chars().count(),
            Value::Object(map) => ["thinking", "text", "summary"]
                .iter()
                .filter_map(|k| map.get(*k))
                .filter_map(|v| v.as_str())
                .map(|s| s.chars().count())
                .sum(),
            _ => 0,
        }
    }
    match value {
        Value::String(s) => s.chars().count(),
        Value::Object(_) => from_part(value),
        Value::Array(parts) => parts.iter().map(from_part).sum(),
        _ => 0,
    }
}

/// Python truthiness for the JSON values used by failure-suffix logic.
fn is_falsy(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Bool(b) => !*b,
        Value::Number(n) => n.as_f64() == Some(0.0),
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
    }
}

/// Python `repr`-style rendering for values nested inside containers
/// (single-quoted strings, `True`/`False`/`None`).
fn py_repr(value: &Value) -> String {
    match value {
        Value::String(s) => format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'")),
        Value::Null => "None".to_string(),
        Value::Bool(b) => (if *b { "True" } else { "False" }).to_string(),
        Value::Number(_) => serde_json::to_string(value).expect("number is serializable"),
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(py_repr).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(k, v)| format!("{}: {}", py_repr(&Value::String(k.clone())), py_repr(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// Python `str(value)` for failure-suffix reasons.
fn py_display(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => py_repr(other),
    }
}

/// `_failure_suffix`: one-line ` FAILED: <reason>` (or plain ` FAILED`).
pub fn failure_suffix(reason: &str, label: &str) -> String {
    let preview: String = reason.split_whitespace().collect::<Vec<_>>().join(" ");
    let preview: String = preview.chars().take(80).collect();
    if preview.is_empty() {
        format!(" {label}")
    } else {
        format!(" {label}: {preview}")
    }
}

/// `_payload_failure_suffix` for an already-parsed payload.
pub fn payload_failure_suffix(payload: &Value) -> String {
    let error = payload.get("error");
    let has_error = error.map(|v| !is_falsy(v)).unwrap_or(false);
    let success_false = matches!(payload.get("success"), Some(Value::Bool(false)));
    if !has_error && !success_false {
        return String::new();
    }
    let reason = match error {
        Some(v) if !is_falsy(v) => py_display(v),
        _ => String::new(),
    };
    failure_suffix(&reason, "FAILED")
}

/// `_result_failure_suffix`: parse a JSON object payload, else empty.
pub fn result_failure_suffix(content: &str) -> String {
    if content.is_empty() {
        return String::new();
    }
    match serde_json::from_str::<Value>(content) {
        Ok(Value::Object(_)) => {
            let payload = serde_json::from_str::<Value>(content).expect("already parsed");
            payload_failure_suffix(&payload)
        }
        _ => String::new(),
    }
}

const SYNTHETIC_USER_ROW_PREFIXES: [&str; 9] = [
    "[System:",
    "[CONTEXT",
    "[PRIOR CONTEXT",
    "[IMPORTANT: Background",
    "[Your active task list",
    "[Planning state preserved",
    "[ASYNC DELEGATION",
    "[OUT-OF-BAND",
    "Cronjob Response:",
];

/// `_synthetic_user_row`: scaffolding user rows carry no real user words.
pub fn synthetic_user_row(content: &str) -> bool {
    let trimmed = content.trim();
    trimmed.is_empty()
        || SYNTHETIC_USER_ROW_PREFIXES
            .iter()
            .any(|p| trimmed.starts_with(p))
}

/// Index of the newest message with `role`, or -1.
pub fn last_index_with_role(messages: &[Value], role: &str) -> i64 {
    let mut found = -1;
    for (i, msg) in messages.iter().enumerate() {
        if msg.get("role").and_then(Value::as_str) == Some(role) {
            found = i as i64;
        }
    }
    found
}

/// Newest assistant message index, or -1.
pub fn last_assistant_index(messages: &[Value]) -> i64 {
    last_index_with_role(messages, "assistant")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusal_detection() {
        assert!(is_summary_refusal(
            "Sorry, I cannot summarize that conversation."
        ));
        assert!(!is_summary_refusal(
            "I cannot see earlier turns, but here is the summary:\n\n## Context"
        ));
        assert!(!is_summary_refusal("A normal summary with no refusal."));
    }

    #[test]
    fn short_error_cap() {
        assert_eq!(short_error_text("  boom  ", "RuntimeError", 220), "boom");
        assert_eq!(short_error_text("", "RuntimeError", 220), "RuntimeError");
        let s = short_error_text(&"x".repeat(300), "E", 10);
        assert_eq!(s, "xxxxxxx...");
    }

    #[test]
    fn skill_marker_roundtrip() {
        let m = skill_pruned_marker("research");
        assert_eq!(extract_pruned_skill_names(&m), vec!["research"]);
        assert_eq!(
            extract_pruned_skill_names(&format!("{m}{m}")),
            vec!["research"]
        );
    }

    #[test]
    fn bullets_dedupe_and_cap() {
        assert_eq!(
            bullets(&[" a ".into(), "a".into(), "".into(), "b".into()], 2),
            "- a\n- b"
        );
        assert_eq!(bullets(&[], 8), "None.");
    }

    #[test]
    fn failure_suffixes() {
        assert_eq!(failure_suffix("bad thing", "FAILED"), " FAILED: bad thing");
        assert_eq!(failure_suffix("", "FAILED"), " FAILED");
        assert_eq!(result_failure_suffix(r#"{"success":false}"#), " FAILED");
        assert_eq!(
            result_failure_suffix(r#"{"error":"oops"}"#),
            " FAILED: oops"
        );
        assert_eq!(result_failure_suffix("not json"), "");
    }

    #[test]
    fn reasoning_chars() {
        let v: Value = serde_json::from_str(r#"[{"thinking":"abc"},"de",{"text":"fgh"}]"#).unwrap();
        assert_eq!(reasoning_details_text_chars(&v), 8);
    }
}
