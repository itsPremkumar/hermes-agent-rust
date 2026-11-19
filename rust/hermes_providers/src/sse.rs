//! SSE parsing + provider error normalization — the Rust port of
//! `agent/chat_completion_helpers.py` lines 110-368 (the pure functions).
//!
//! Every rule below mirrors the Python original exactly, including the
//! status-code regex semantics (`(?:HTTP_STATUS/)?\b([1-5]\d\d)\b`), the
//! keepalive-frame distinction (an EMPTY `data:` frame is a degraded-gateway
//! signature with its own error code), and the streamed-error qualification
//! rules (finish_reason gate → event scan → whole-text JSON → raw text).

use serde_json::Value;

/// `agent/error_classifier.py:23`.
pub const NON_JSON_ERROR_CODE: &str = "provider_stream_non_json_data";
/// `agent/error_classifier.py:30`.
pub const EMPTY_FRAME_ERROR_CODE: &str = "provider_stream_empty_frame";
/// `chat_completion_helpers.py:61`.
pub const ERROR_FINISH_REASONS: [&str; 2] = ["error", "error_finish"];
/// `chat_completion_helpers.py:62`.
pub const SSE_FIELDS: [&str; 4] = ["event", "data", "id", "retry"];
/// `chat_completion_helpers.py:63`.
pub const STREAM_ERROR_TEXT_LIMIT: usize = 4096;

/// `ProviderStreamError`: the provider encoded an API error as streaming
/// content instead of raising an SDK-level HTTP failure.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderStreamError {
    pub status_code: Option<i64>,
    pub body: Value,
    pub raw_text: String,
}

impl ProviderStreamError {
    /// `ProviderStreamError._format_message`.
    pub fn format_message(&self) -> String {
        let error_obj = self.body.get("error").cloned().unwrap_or(Value::Null);
        let error_obj = error_obj.as_object().cloned().unwrap_or_default();
        let mut parts = vec!["Provider stream returned an error event".to_string()];
        if let Some(code) = self.status_code {
            parts.push(format!("HTTP {code}"));
        }
        if let Some(code) = error_obj.get("code") {
            parts.push(match code {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            });
        }
        let mut text = parts.join(" - ");
        if let Some(Value::String(message)) = error_obj.get("message") {
            text.push_str(": ");
            text.push_str(message);
        }
        text
    }
}

/// `_status_code_from_value`: a 1xx–5xx int, or any string carrying a
/// `(?:HTTP_STATUS/)?\b([1-5]\d\d)\b` match (case-insensitive).
pub fn status_code_from_value(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => {
            let v = n.as_i64()?;
            (100..600).contains(&v).then_some(v)
        }
        Value::String(s) => status_code_from_text(s),
        _ => None,
    }
}

/// The `(?:HTTP_STATUS/)?\b([1-5]\d\d)\b` scan over a string.
pub fn status_code_from_text(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        // Try the optional `HTTP_STATUS/` prefix first, then a bare boundary
        // match of [1-5]\d\d — regex word-boundary semantics: the char before
        // and after the 3 digits must not be [A-Za-z0-9_].
        for (skip, pattern) in [(13usize, "HTTP_STATUS/"), (0usize, "")] {
            let mut j = i;
            if pattern.len() <= bytes.len() - i
                && text[i..].len() >= pattern.len()
                && text[i..i + pattern.len()].eq_ignore_ascii_case(pattern)
            {
                j = i + pattern.len();
            } else if skip > 0 {
                continue;
            }
            if j + 3 > bytes.len() {
                continue;
            }
            let is_digit = |c: u8| c.is_ascii_digit();
            let is_word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
            let d0 = bytes[j];
            if !(b'1'..=b'5').contains(&d0)
                || !is_digit(bytes.get(j + 1).copied().unwrap_or(0))
                || !is_digit(bytes.get(j + 2).copied().unwrap_or(0))
            {
                continue;
            }
            let before_ok = j == 0 || !is_word(bytes[j - 1]);
            let after = bytes.get(j + 3).copied();
            let after_ok = after.is_none_or(|c| !is_word(c));
            if before_ok && after_ok {
                return Some(text[j..j + 3].parse::<i64>().expect("three digits"));
            }
        }
        i += 1;
    }
    None
}

/// `_status_code_from_payload`: candidates from the payload and its `error`
/// object, first match wins.
pub fn status_code_from_payload(payload: &Value) -> Option<i64> {
    let obj = payload.as_object()?;
    let mut candidates: Vec<Value> = Vec::new();
    for key in ["status_code", "status", "http_status"] {
        candidates.push(obj.get(key).cloned().unwrap_or(Value::Null));
    }
    if let Some(Value::Object(error)) = obj.get("error") {
        for key in ["status_code", "status", "http_status", "code"] {
            candidates.push(error.get(key).cloned().unwrap_or(Value::Null));
        }
    }
    candidates.push(obj.get("code").cloned().unwrap_or(Value::Null));
    candidates.iter().find_map(status_code_from_value)
}

/// `_json_object_from_text`: `{`-leading text that parses to a JSON object.
pub fn json_object_from_text(text: &str) -> Option<Value> {
    let stripped = text.trim();
    if !stripped.starts_with('{') {
        return None;
    }
    serde_json::from_str::<Value>(stripped)
        .ok()
        .filter(|v| v.is_object())
}

/// `_payload_has_error_shape`.
pub fn payload_has_error_shape(payload: &Value) -> bool {
    let Some(obj) = payload.as_object() else {
        return false;
    };
    if matches!(
        obj.get("error"),
        Some(Value::Object(_)) | Some(Value::String(_))
    ) {
        return true;
    }
    let has_message = obj
        .get("message")
        .is_some_and(|m| !m.as_str().unwrap_or_default().is_empty());
    let has_code = obj.get("code").is_some_and(|c| !c.is_null())
        || obj.get("error_code").is_some_and(|c| !c.is_null())
        || status_code_from_payload(payload).is_some();
    has_message && has_code
}

/// `_provider_error_body`: normalize common provider payloads to an
/// OpenAI-style `{"error": {...}}` body.
pub fn provider_error_body(payload: &Value, status_code: Option<i64>) -> Value {
    let obj = payload.as_object().cloned().unwrap_or_default();
    if matches!(obj.get("error"), Some(Value::Object(_))) {
        return payload.clone();
    }
    let code = obj
        .get("code")
        .and_then(as_display)
        .or_else(|| obj.get("error_code").and_then(as_display))
        .or_else(|| obj.get("type").and_then(as_display))
        .unwrap_or_else(|| {
            status_code
                .map(|s| format!("HTTP_{s}"))
                .unwrap_or_else(|| "provider_stream_error".to_string())
        });
    let message = obj
        .get("message")
        .and_then(as_display)
        .or_else(|| obj.get("error_description").and_then(as_display))
        .or_else(|| obj.get("error").and_then(as_display))
        .unwrap_or_else(|| "Provider stream returned an error event.".to_string());
    let mut normalized = serde_json::Map::new();
    normalized.insert("message".into(), Value::String(message));
    if !code.is_empty() {
        normalized.insert("code".into(), Value::String(code));
    }
    for key in ["request_id", "param", "type"] {
        if let Some(v) = obj.get(key) {
            if !v.is_null() && !is_empty_str(v) {
                normalized.insert(key.into(), v.clone());
            }
        }
    }
    serde_json::json!({ "error": Value::Object(normalized) })
}

fn as_display(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn is_empty_str(v: &Value) -> bool {
    v.as_str().is_some_and(|s| s.is_empty())
}

/// One parsed SSE event — `{"event", "data", "comments", "fields",
/// "status_code"}` in the Python shape.
#[derive(Debug, Clone, PartialEq)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
    pub comments: Vec<String>,
    pub fields: std::collections::BTreeMap<String, String>,
    pub status_code: Option<i64>,
}

/// `_parse_provider_sse_events`: line-based SSE parsing over the full
/// accumulated text (Python parses the whole buffered text, so do we).
#[allow(clippy::too_many_lines)]
pub fn parse_provider_sse_events(text: &str) -> Vec<SseEvent> {
    #[derive(Default)]
    struct Current {
        event: Option<String>,
        data: Vec<String>,
        comments: Vec<String>,
        fields: std::collections::BTreeMap<String, String>,
    }
    let mut events: Vec<SseEvent> = Vec::new();
    let mut current = Current::default();

    let flush = |current: &mut Current, events: &mut Vec<SseEvent>| {
        if !current.event.is_none()
            || !current.data.is_empty()
            || !current.comments.is_empty()
            || !current.fields.is_empty()
        {
            let mut status_candidates: Vec<Value> = current
                .comments
                .iter()
                .map(|c| Value::String(c.clone()))
                .collect();
            for key in ["status", "status_code", "http_status"] {
                if let Some(v) = current.fields.get(key) {
                    status_candidates.push(Value::String(v.clone()));
                }
            }
            let status_code = status_candidates.iter().find_map(status_code_from_value);
            events.push(SseEvent {
                event: current.event.clone(),
                data: current.data.join("\n"),
                comments: current.comments.clone(),
                fields: current.fields.clone(),
                status_code,
            });
        }
        *current = Current::default();
    };

    for raw_line in text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() {
            flush(&mut current, &mut events);
            continue;
        }
        if let Some(comment) = line.strip_prefix(':') {
            current.comments.push(comment.trim().to_string());
            continue;
        }
        let (field, sep, value) = partition(line);
        if !sep {
            current
                .fields
                .insert(field.trim().to_lowercase(), String::new());
            continue;
        }
        let field = field.trim().to_lowercase();
        let value = value.strip_prefix(' ').unwrap_or(value);
        if field == "event" {
            current.event = Some(value.trim().to_string());
        } else if field == "data" {
            current.data.push(value.to_string());
        } else {
            current.fields.insert(field, value.to_string());
        }
    }
    flush(&mut current, &mut events);
    events
}

/// Python `str.partition(":")`.
fn partition(line: &str) -> (&str, bool, &str) {
    match line.find(':') {
        Some(idx) => (&line[..idx], true, &line[idx + 1..]),
        None => (line, false, ""),
    }
}

/// `_provider_stream_text_may_be_sse`: True while pending text still looks
/// like an SSE control block (more may be arriving).
pub fn provider_stream_text_may_be_sse(text: &str) -> bool {
    let stripped = text.trim_start();
    if stripped.is_empty() {
        return false;
    }
    let lines: Vec<&str> = stripped.lines().collect();
    let trailing_newline = stripped.ends_with('\n') || stripped.ends_with('\r');
    let mut saw_sse_field = false;
    for (index, raw_line) in lines.iter().enumerate() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() {
            continue;
        }
        if let Some(_comment) = line.strip_prefix(':') {
            saw_sse_field = true;
            continue;
        }
        let (field, sep, _value) = partition(line);
        let field_name = field.trim().to_lowercase();
        if sep && SSE_FIELDS.contains(&field_name.as_str()) {
            saw_sse_field = true;
            continue;
        }
        let is_last_incomplete = index == lines.len() - 1 && !trailing_newline;
        if is_last_incomplete && SSE_FIELDS.iter().any(|f| f.starts_with(&field_name)) {
            return true;
        }
        return false;
    }
    saw_sse_field
}

/// `_provider_stream_error_from_text`: convert provider-streamed error text
/// into a `ProviderStreamError` for the retry logic, or None when the text
/// is not an error under the finish-reason gate.
pub fn provider_stream_error_from_text(
    text: &str,
    finish_reason: Option<&str>,
) -> Option<ProviderStreamError> {
    if text.is_empty() {
        return None;
    }
    let finish = finish_reason.unwrap_or("").to_lowercase();
    if !ERROR_FINISH_REASONS.contains(&finish.as_str()) {
        return None;
    }
    let error = |payload: &Value, status_code: Option<i64>| ProviderStreamError {
        status_code,
        body: provider_error_body(payload, status_code),
        raw_text: text.to_string(),
    };
    for event in parse_provider_sse_events(text) {
        let is_error_event = event
            .event
            .as_deref()
            .unwrap_or("")
            .trim()
            .eq_ignore_ascii_case("error");
        let payload = json_object_from_text(&event.data).unwrap_or(Value::Null);
        let status_code = event
            .status_code
            .or_else(|| status_code_from_payload(&payload));
        if matches!(status_code, Some(code) if code >= 400)
            || is_error_event
            || payload_has_error_shape(&payload)
        {
            return Some(error(&payload, status_code));
        }
    }
    if let Some(payload) = json_object_from_text(text) {
        let status_code = status_code_from_payload(&payload);
        return Some(error(&payload, status_code));
    }
    if !text.trim().is_empty() {
        return Some(error(&Value::Null, None));
    }
    None
}
