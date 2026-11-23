//! Pure transcript-repair decisions and tool-history text rendering (F2).
//!
//! CPU-bound, no-I/O ports of the REAL pure helpers in
//! `agent/transcript_repair.py` and `agent/tool_history_as_text.py`. Every fact
//! is injected: no filesystem, environment, clock, config, network, lock, DB or
//! agent read, and no LLM call. All results are fresh values — the Python
//! originals mutate live dicts in place, but past context is never rewritten
//! here; this mirrors the append-only / prompt-cache invariants in `AGENTS.md`.
//!
//! # What is ported (with source citations)
//!
//! * [`repair_flushed_marker`] / [`sync_flushed_message_markers`] — the per-pair
//!   body and `zip` loop of `agent/transcript_repair.py:45-69`
//!   (`sync_flushed_message_markers`), including its real constants:
//!   `_SYNC_FIELDS` (21 fields), `_LIVE_MISSING_METADATA`, `_METADATA_ONLY`,
//!   `_CONTENT_ONLY`, plus `_DB_PERSISTED_MARKER` (`session_rules/turns.py:267`,
//!   imported through `agent/context_compressor.py`), `DB_ROW_SNAPSHOT` /
//!   `CANONICAL_ROW` (`agent/message_metadata.py:22-23`) and
//!   `copy_identity_fields` (`:247-253`, four typed identity fields).
//! * [`text_of`] — `agent/tool_history_as_text.py:16-26` (`_text_of`).
//! * [`tool_history_for_request`] — `agent/tool_history_as_text.py:29-52`
//!   (the tools-free rewrite to assistant-role text). The `tools` argument is
//!   injected as its Python truthiness (`tools_truthy`) because the real helper
//!   only tests `if tools and tool_choice != "none"`.
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! * Python `isinstance(x, int)` admits `bool`; that is mirrored for `_row_id`
//!   and `timestamp`. Python truthy non-string `content`/`text` values are
//!   coerced with a `str()`-like renderer; the real `"\n".join(...)` would raise
//!   `TypeError` there. Fixtures stay in the supported subset.
//! * A `_content_only` canonical row lacking `"content"` would raise `KeyError`
//!   in Python; here it yields JSON `null` (no panic, no `unwrap`).
//! * Non-list `tool_calls` and non-dict `tool_calls` entries are skipped (the
//!   real comprehension filters `isinstance(tc, dict)`); a non-list value is
//!   treated as producing no call lines.

use serde_json::{Map, Value};

/// `session_rules/turns.py:267` — intrinsic "already written to SQLite" stamp.
pub const DB_PERSISTED_MARKER: &str = "_db_persisted";
/// `agent/message_metadata.py:22`.
pub const DB_ROW_SNAPSHOT: &str = "_db_row_snapshot";
/// `agent/message_metadata.py:23`.
pub const CANONICAL_ROW: &str = "_canonical_row";
/// `agent/transcript_repair.py:41`.
pub const METADATA_ONLY: &str = "_metadata_only";
/// `agent/transcript_repair.py:42`.
pub const CONTENT_ONLY: &str = "_content_only";

/// `agent/transcript_repair.py:14-36` — durable payload fields a canonical row
/// hands a live dict (`role` first).
pub const SYNC_FIELDS: &[&str] = &[
    "role",
    "content",
    "tool_call_id",
    "tool_calls",
    "tool_name",
    "effect_disposition",
    "token_count",
    "finish_reason",
    "reasoning",
    "reasoning_content",
    "reasoning_details",
    "codex_reasoning_items",
    "codex_message_items",
    "platform_message_id",
    "observed",
    "_compressed_summary",
    "api_content",
    "display_kind",
    "display_metadata",
    "absorbed_message_uids",
    "tool_call_uids",
];
/// `agent/transcript_repair.py:38` — presentation metadata a matched (ours) row
/// may hand to a live dict that lacks it.
pub const LIVE_MISSING_METADATA: &[&str] = &["display_kind", "display_metadata"];

#[derive(Debug, Clone, Copy)]
enum IdentityKind {
    Str,
    List,
    Dict,
}

/// `agent/message_metadata.py:244` — `_IDENTITY_FIELD_TYPES` in copy order.
const IDENTITY_FIELDS: &[(&str, IdentityKind)] = &[
    ("message_uid", IdentityKind::Str),
    ("_absorbed_message_uids", IdentityKind::List),
    ("_tool_call_uids", IdentityKind::Dict),
    ("_tool_call_uid", IdentityKind::Str),
];

/// Python `bool(value)` for a JSON value (the only truthiness the ports use).
fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_none_or(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `isinstance(v, int)` — Python's `bool` is an `int` subclass.
fn is_py_int(value: &Value) -> bool {
    value.is_boolean() || matches!(value, Value::Number(n) if n.is_i64() || n.is_u64())
}

/// `isinstance(v, (int, float))` — `bool` included, like Python.
fn is_py_number(value: &Value) -> bool {
    value.is_boolean() || value.is_number()
}

fn value_is_kind(value: &Value, kind: IdentityKind) -> bool {
    match kind {
        IdentityKind::Str => value.is_string(),
        IdentityKind::List => value.is_array(),
        IdentityKind::Dict => value.is_object(),
    }
}

/// A Python-`str()`-like rendering for the rare scalar/container cases of
/// `_text_of` (the common case is a plain string, returned verbatim).
fn python_repr(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(b) => (if *b { "True" } else { "False" }).to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'")),
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(python_repr).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(k, v)| format!("'{}': {}", k, python_repr(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn python_str(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => "None".to_string(),
        other => python_repr(other),
    }
}

// ── agent/transcript_repair.py ────────────────────────────────────────────

/// Injected facts for one `(live dict, persisted row)` pair of
/// `sync_flushed_message_markers`.
#[derive(Debug, Clone, PartialEq)]
pub struct RepairFacts {
    /// The live message dict Python mutates in place.
    pub written: Map<String, Value>,
    /// The committed store row the durable fields are read from.
    pub row: Map<String, Value>,
}

impl RepairFacts {
    /// Parse a `{"written": <object>, "row": <object>}` JSON case.
    pub fn from_value(value: &Value) -> Option<Self> {
        Some(Self {
            written: value.get("written")?.as_object().cloned()?,
            row: value.get("row")?.as_object().cloned()?,
        })
    }
}

/// The pure decision for one pair: the resulting live dict plus an ordered
/// `("set" | "pop", key)` trace of the edits.
#[derive(Debug, Clone, PartialEq)]
pub struct RepairVerdict {
    pub written: Map<String, Value>,
    pub ops: Vec<(String, String)>,
}

/// Port of the per-pair body of `agent/transcript_repair.py:47-69`.
pub fn repair_flushed_marker(facts: &RepairFacts) -> RepairVerdict {
    let mut written = facts.written.clone();
    let row = &facts.row;
    let mut ops: Vec<(String, String)> = Vec::new();

    // `written[_DB_PERSISTED_MARKER] = True` is unconditional.
    written.insert(DB_PERSISTED_MARKER.to_string(), Value::Bool(true));
    ops.push(("set".to_string(), DB_PERSISTED_MARKER.to_string()));

    if let Some(row_id) = row.get("_row_id") {
        if is_py_int(row_id) {
            written.insert("_row_id".to_string(), row_id.clone());
            ops.push(("set".to_string(), "_row_id".to_string()));
        }
    }

    // copy_identity_fields(row, written) — typed, non-empty values only.
    for (key, kind) in IDENTITY_FIELDS {
        if let Some(value) = row.get(*key) {
            if value_is_kind(value, *kind) && py_truthy(value) {
                written.insert((*key).to_string(), value.clone());
                ops.push(("set".to_string(), (*key).to_string()));
            }
        }
    }

    if let Some(timestamp) = row.get("timestamp") {
        if is_py_number(timestamp) {
            written.insert("timestamp".to_string(), timestamp.clone());
            ops.push(("set".to_string(), "timestamp".to_string()));
        }
    }

    if let Some(snapshot) = row.get(DB_ROW_SNAPSHOT) {
        if snapshot.is_string() {
            written.insert(DB_ROW_SNAPSHOT.to_string(), snapshot.clone());
            ops.push(("set".to_string(), DB_ROW_SNAPSHOT.to_string()));
        }
    }

    if let Some(canonical) = row.get(CANONICAL_ROW).and_then(Value::as_object) {
        if canonical.get(METADATA_ONLY).is_some_and(py_truthy) {
            // Our own row: hand over only presentation metadata the live dict lacks.
            for key in LIVE_MISSING_METADATA {
                if let Some(value) = canonical.get(*key) {
                    if !value.is_null() && written.get(*key).is_none_or(Value::is_null) {
                        written.insert((*key).to_string(), value.clone());
                        ops.push(("set".to_string(), (*key).to_string()));
                    }
                }
            }
        } else if canonical.get(CONTENT_ONLY).is_some_and(py_truthy) {
            // Legacy no-digest dict over a filled row: adopt only its content.
            let content = canonical.get("content").cloned().unwrap_or(Value::Null);
            written.insert("content".to_string(), content);
            ops.push(("set".to_string(), "content".to_string()));
        } else {
            for key in SYNC_FIELDS {
                match canonical.get(*key) {
                    Some(value) if !value.is_null() => {
                        written.insert((*key).to_string(), value.clone());
                        ops.push(("set".to_string(), (*key).to_string()));
                    }
                    _ if *key != "role" && *key != "content" && written.remove(*key).is_some() => {
                        ops.push(("pop".to_string(), (*key).to_string()));
                    }
                    _ => {}
                }
            }
        }
    }

    RepairVerdict { written, ops }
}

/// Port of `sync_flushed_message_markers`: `zip(batch_msgs, batch_rows)` stops
/// at the shorter input, exactly like the Python loop.
pub fn sync_flushed_message_markers(writtens: &[Value], rows: &[Value]) -> Vec<RepairVerdict> {
    writtens
        .iter()
        .zip(rows.iter())
        .map(|(written, row)| {
            repair_flushed_marker(&RepairFacts {
                written: written.as_object().cloned().unwrap_or_default(),
                row: row.as_object().cloned().unwrap_or_default(),
            })
        })
        .collect()
}

// ── agent/tool_history_as_text.py ─────────────────────────────────────────

/// Port of `_text_of` (`agent/tool_history_as_text.py:16-26`).
pub fn text_of(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .map(|part| match part {
                Value::String(s) => s.clone(),
                Value::Object(map) => {
                    let type_ok = match map.get("type") {
                        None => true,
                        Some(Value::Null) => true, // Python None is in (None, "text")
                        Some(Value::String(t)) => t == "text",
                        Some(_) => false,
                    };
                    if !type_ok {
                        return "[non-text content]".to_string();
                    }
                    match map.get("text") {
                        Some(value) if py_truthy(value) => python_str(value),
                        _ => String::new(),
                    }
                }
                _ => "[non-text content]".to_string(),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Null => String::new(),
        other => python_str(other),
    }
}

/// Injected facts for `tool_history_for_request`. `tools_truthy` is Python's
/// truthiness of the `tools` argument; `tool_choice` is injected as a string or
/// `None` (the only values the real predicate distinguishes).
#[derive(Debug, Clone, Copy)]
pub struct ToolHistoryFacts<'a> {
    pub messages: &'a [Value],
    pub tools_truthy: bool,
    pub tool_choice: Option<&'a str>,
}

/// Port of `tool_history_for_request` (`agent/tool_history_as_text.py:29-52`).
/// Tool results and tool calls are rendered into the ASSISTANT role, never
/// user — text a tool printed must not read as a user turn (#146750).
pub fn tool_history_for_request(facts: &ToolHistoryFacts<'_>) -> Vec<Value> {
    // A request that declares tools (and did not pin tool_choice="none") keeps
    // its real tool blocks untouched.
    if facts.tools_truthy && facts.tool_choice != Some("none") {
        return facts.messages.to_vec();
    }
    let has_toolish = facts.messages.iter().any(|message| {
        message.as_object().is_some_and(|object| {
            object.get("role").and_then(Value::as_str) == Some("tool")
                || object.get("tool_calls").is_some_and(py_truthy)
        })
    });
    if !has_toolish {
        return facts.messages.to_vec();
    }
    facts.messages.iter().map(rewrite_tool_message).collect()
}

fn rewrite_tool_message(message: &Value) -> Value {
    let object = match message.as_object() {
        Some(object) => object,
        None => return message.clone(),
    };
    let role = object.get("role").and_then(Value::as_str);

    if role == Some("tool") {
        let call_id = object
            .get("tool_call_id")
            .filter(|value| py_truthy(value))
            .map(python_str)
            .unwrap_or_default();
        let text = text_of(object.get("content").unwrap_or(&Value::Null));
        let mut rewritten = Map::new();
        rewritten.insert("role".to_string(), Value::String("assistant".to_string()));
        rewritten.insert(
            "content".to_string(),
            Value::String(format!("[Tool result {call_id}]: {text}")),
        );
        return Value::Object(rewritten);
    }

    if role == Some("assistant") {
        if let Some(calls) = object.get("tool_calls").filter(|value| py_truthy(value)) {
            let rendered = calls
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|call| {
                            let call_object = call.as_object()?;
                            let function = call_object
                                .get("function")
                                .filter(|value| py_truthy(value))
                                .and_then(Value::as_object);
                            let name = function
                                .and_then(|f| f.get("name"))
                                .filter(|value| py_truthy(value))
                                .map(python_str)
                                .unwrap_or_else(|| "tool".to_string());
                            let arguments = function
                                .and_then(|f| f.get("arguments"))
                                .filter(|value| py_truthy(value))
                                .map(python_str)
                                .unwrap_or_default();
                            Some(format!("  {name}({arguments})"))
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            let text = text_of(object.get("content").unwrap_or(&Value::Null));
            let mut rewritten = object.clone();
            rewritten.remove("tool_calls");
            let prefix = if text.is_empty() {
                String::new()
            } else {
                format!("{text}\n")
            };
            rewritten.insert(
                "content".to_string(),
                Value::String(format!("{prefix}[Tool calls:\n{rendered}\n]")),
            );
            return Value::Object(rewritten);
        }
    }

    message.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn always_stamps_persisted_marker() {
        let verdict = repair_flushed_marker(&RepairFacts {
            written: Map::new(),
            row: Map::new(),
        });
        assert_eq!(
            verdict.written.get(DB_PERSISTED_MARKER),
            Some(&Value::Bool(true))
        );
        assert_eq!(
            verdict.ops,
            vec![("set".to_string(), DB_PERSISTED_MARKER.to_string())]
        );
    }

    #[test]
    fn content_only_adopts_only_content() {
        let mut row = Map::new();
        let mut canonical = Map::new();
        canonical.insert(CONTENT_ONLY.to_string(), Value::Bool(true));
        canonical.insert("content".to_string(), Value::String("new".to_string()));
        canonical.insert("reasoning".to_string(), Value::String("stale".to_string()));
        row.insert(CANONICAL_ROW.to_string(), Value::Object(canonical));
        let mut written = Map::new();
        written.insert("reasoning".to_string(), Value::String("keep".to_string()));
        let verdict = repair_flushed_marker(&RepairFacts { written, row });
        assert_eq!(
            verdict.written.get("content"),
            Some(&Value::String("new".to_string()))
        );
        assert_eq!(
            verdict.written.get("reasoning"),
            Some(&Value::String("keep".to_string()))
        );
    }

    #[test]
    fn tool_result_never_becomes_a_user_turn() {
        let messages = vec![serde_json::json!({
            "role": "tool",
            "tool_call_id": "call_1",
            "content": "done",
        })];
        let out = tool_history_for_request(&ToolHistoryFacts {
            messages: &messages,
            tools_truthy: false,
            tool_choice: None,
        });
        assert_eq!(out[0]["role"], serde_json::json!("assistant"));
        assert_eq!(
            out[0]["content"],
            serde_json::json!("[Tool result call_1]: done")
        );
    }
}
