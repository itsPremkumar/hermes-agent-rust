//! Codex / OpenAI Responses API wire codec — F3-Codex.
//!
//! Pure, deterministic request/response conversion for `api_mode="codex_responses"`.
//! Mirrors `agent/transports/codex.py` (`ResponsesApiTransport`) and the stateless
//! helpers it delegates to in `agent/codex_responses_adapter.py`. No I/O, no
//! credentials, no clock: endpoint/host decisions are intentionally fixed to the
//! generic Responses wire here, exactly as the other `hermes_providers` modules
//! inject env/time facts. Byte-parity is enforced by
//! `tests/codex_codec_parity.rs` against fixtures recorded from the pinned Python.
//!
//! Deliberately out of scope (tracked as PARTIAL — see the F3 ledger and the
//! generator docstring): SHA-1/SHA-256 derived id synthesis for missing or
//! over-64-char call ids, content-addressed `prompt_cache_key`,
//! `instructions`/headers/timeout/`request_overrides`, native compaction
//! pruning, SVG rasterization, the xAI `<response>` salvage, the shell-JSON
//! flavour of leaked-tool-call recovery, the request-time tool aliasing
//! (`_alias_wire_tools`: its web-search native/client swap is driven by the
//! runtime web-search registry probe) and Azure-Foundry handling.
//!
//! The host/profile-derived endpoint predicates and the effort vocabulary they
//! feed (`tests/codex_quirks_parity.rs`, fixtures recorded by
//! `migration/gen_codex_quirks_fixtures.py`) ARE in scope: they are pure
//! functions of injected facts — provider id, base URL, resolved web-search
//! backend — and never read config or env, like every other `hermes_providers`
//! module.

#![forbid(unsafe_code)]

use serde_json::{Map, Value, json};

use crate::py_json_dumps;

const ASSISTANT_IMAGE_PLACEHOLDER: &str = "[Assistant image omitted during replay]";
const TEXT_PART_TYPES: [&str; 3] = ["text", "input_text", "output_text"];
const IMAGE_PART_TYPES: [&str; 2] = ["image_url", "input_image"];
const OUTPUT_TEXT_TYPES: [&str; 2] = ["output_text", "text"];
const INCOMPLETE_STATUSES: [&str; 3] = ["queued", "in_progress", "incomplete"];
const RESPONSE_MESSAGE_STATUSES: [&str; 3] = ["completed", "incomplete", "in_progress"];
const ROLE_MESSAGE_PHASES: [&str; 2] = ["commentary", "final_answer"];
const SERVER_SIDE_TOOL_CALL_TYPES: [&str; 7] = [
    "web_search_call",
    "file_search_call",
    "code_interpreter_call",
    "image_generation_call",
    "computer_call",
    "local_shell_call",
    "mcp_call",
];
const EFFORT_LADDER: [&str; 8] = [
    "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
];
const CODEX_LEGACY_EFFORTS: [&str; 5] = ["none", "low", "medium", "high", "xhigh"];
const CODEX_GPT56_EFFORTS: [&str; 6] = ["none", "low", "medium", "high", "xhigh", "max"];
const CODEX_ASTRA_EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedResponse {
    pub content: Option<String>,
    pub tool_calls: Option<Vec<Value>>,
    pub finish_reason: String,
    pub reasoning: Option<String>,
    pub provider_data: Option<Value>,
}

// ---------------------------------------------------------------------------
// Total JSON helpers (no panics on malformed input).
// ---------------------------------------------------------------------------

fn as_object(v: &Value) -> Option<&Map<String, Value>> {
    match v {
        Value::Object(m) => Some(m),
        _ => None,
    }
}

fn obj_get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    as_object(v).and_then(|m| m.get(key))
}

fn str_of(v: &Value) -> Option<&str> {
    match v {
        Value::String(s) => Some(s.as_str()),
        _ => None,
    }
}

fn nonblank(v: Option<&Value>) -> Option<&str> {
    let trimmed = str_of(v?)?.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn nonblank_owned(s: &str) -> Option<String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn lower_trim(v: Option<&Value>) -> Option<String> {
    nonblank(v).map(|s| s.to_ascii_lowercase())
}

fn str_or_empty(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(other) => py_json_dumps(other),
    }
}

fn is_bool_false(v: Option<&Value>) -> bool {
    v == Some(&Value::Bool(false))
}

// ---------------------------------------------------------------------------
// Call-id and tool-name helpers (pure; hash-based fallbacks are out of scope).
// ---------------------------------------------------------------------------

fn split_tool_id(raw: Option<&Value>) -> (Option<String>, Option<String>) {
    let Some(value) = str_of(raw.unwrap_or(&Value::Null)) else {
        return (None, None);
    };
    let value = value.trim();
    if let Some((call, item)) = value.split_once('|') {
        return (nonblank_owned(call), nonblank_owned(item));
    }
    if value.is_empty() {
        (None, None)
    } else if value.starts_with("fc_") {
        (None, Some(value.to_string()))
    } else {
        (Some(value.to_string()), None)
    }
}

fn canonical_call_id_from_fc(item: Option<&str>) -> Option<String> {
    let id = item?;
    if id.starts_with("fc_") && id.len() > 3 {
        Some(format!("call_{}", &id[3..]))
    } else {
        None
    }
}

fn resolve_call_id(
    raw_call: Option<&Value>,
    raw_item: Option<&Value>,
    canonicalize: bool,
) -> Option<String> {
    let (embedded_call, embedded_item) = split_tool_id(raw_item);
    let call = nonblank(raw_call).map(str::to_string).or(embedded_call);
    let call = if call.is_none() && canonicalize {
        canonical_call_id_from_fc(embedded_item.as_deref())
    } else {
        call
    };
    call.and_then(|c| nonblank_owned(&c))
}

fn clamp_call_id(id: String) -> String {
    // Python hashes ids longer than 64 chars with SHA-256. That slice needs a
    // crypto dependency; fixtures stay on short ids so the wire is byte-identical.
    id
}

fn derive_fc_id(call_id: &str, raw_item_id: Option<&str>) -> String {
    if let Some(id) = raw_item_id {
        let id = id.trim();
        if id.starts_with("fc_") {
            return id.to_string();
        }
    }
    let source = call_id.trim();
    if source.starts_with("fc_") {
        return source.to_string();
    }
    if source.starts_with("call_") && source.len() > "call_".len() {
        return format!("fc_{}", &source["call_".len()..]);
    }
    // GAP: Python falls back to sha1(source)[:24]; no hash dependency here.
    let sanitized: String = source
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    format!("fc_{}", sanitized.chars().take(48).collect::<String>())
}

fn valid_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn coerce_tool_name(name: Option<&Value>, fallback: &str) -> String {
    let Some(raw) = name.and_then(str_of) else {
        return fallback.to_string();
    };
    if valid_tool_name(raw) {
        return raw.to_string();
    }
    let mut out = String::new();
    let mut prev_underscore = false;
    for c in raw.trim().chars() {
        if c.is_ascii_alphanumeric() || c == '-' {
            out.push(c);
            prev_underscore = false;
        } else if !prev_underscore {
            out.push('_');
            prev_underscore = true;
        }
    }
    let coerced: String = out.trim_matches('_').chars().take(64).collect();
    if coerced.is_empty() {
        fallback.to_string()
    } else {
        coerced
    }
}

fn legacy_alias(name: &str) -> &str {
    const ALIASES: [(&str, &str); 6] = [
        ("hermes_web_search", "web_search"),
        ("hermes_search_files", "search_files"),
        ("hermes_fetch_url", "fetch_url"),
        ("hermes_people_search", "people_search"),
        ("hermes_finance_search", "finance_search"),
        ("hermes_tool_search", "tool_search"),
    ];
    ALIASES
        .iter()
        .find(|(wire, _)| *wire == name)
        .map(|(_, original)| *original)
        .unwrap_or(name)
}

// ---------------------------------------------------------------------------
// Tool schemas.
// ---------------------------------------------------------------------------

/// Mirror of `_responses_tools`: chat-completions tool schemas -> Responses
/// function tools. `None` for an empty input (the SDK rejects an empty list).
pub fn convert_tools(tools: &[Value]) -> Option<Vec<Value>> {
    let mut out = Vec::new();
    for item in tools {
        let function = if as_object(item).is_some() {
            obj_get(item, "function").filter(|v| as_object(v).is_some())
        } else {
            None
        };
        let Some(fn_obj) = function else {
            continue;
        };
        let Some(name) = str_of(obj_get(fn_obj, "name").unwrap_or(&Value::Null))
            .filter(|s| !s.trim().is_empty())
        else {
            continue;
        };
        let description =
            str_of(obj_get(fn_obj, "description").unwrap_or(&Value::Null)).unwrap_or("");
        let strict = obj_get(fn_obj, "strict")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let parameters = match obj_get(fn_obj, "parameters") {
            Some(p) => p.clone(),
            None => json!({"type": "object", "properties": {}}),
        };
        out.push(json!({
            "type": "function",
            "name": name,
            "description": description,
            "strict": strict,
            "parameters": parameters,
        }));
    }
    if out.is_empty() { None } else { Some(out) }
}

// ---------------------------------------------------------------------------
// Message conversion (chat history -> Responses input items).
// ---------------------------------------------------------------------------

fn text_type_for(assistant: bool) -> &'static str {
    if assistant {
        "output_text"
    } else {
        "input_text"
    }
}

fn unsupported_inline_mime(url: &str) -> Option<String> {
    let data = url.strip_prefix("data:")?;
    let mime = data
        .split(';')
        .next()
        .unwrap_or("")
        .split(',')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if mime.is_empty()
        || mime == "image/png"
        || mime == "image/jpeg"
        || mime == "image/jpg"
        || mime == "image/webp"
        || mime == "image/gif"
    {
        None
    } else {
        Some(mime)
    }
}

fn input_image_part(part: &Value, assistant: bool) -> Option<Value> {
    if assistant {
        return Some(json!({"type": "output_text", "text": ASSISTANT_IMAGE_PLACEHOLDER}));
    }
    let raw_url = obj_get(part, "image_url");
    let mut url = raw_url.and_then(str_of).map(str::to_string);
    let mut detail = obj_get(part, "detail").and_then(str_of).map(str::to_string);
    if let Some(m) = raw_url.and_then(as_object) {
        if let Some(u) = m.get("url").and_then(str_of) {
            url = Some(u.to_string());
        }
        if let Some(d) = m.get("detail").and_then(str_of) {
            detail = Some(d.to_string());
        }
    }
    let url = nonblank_owned(&url?)?;
    if let Some(mime) = unsupported_inline_mime(&url) {
        return Some(json!({
            "type": "input_text",
            "text": format!("[image omitted: {mime} is not a supported image format]"),
        }));
    }
    let mut out = Map::new();
    out.insert("type".to_string(), Value::String("input_image".to_string()));
    out.insert("image_url".to_string(), Value::String(url));
    if let Some(d) = detail.and_then(|d| nonblank_owned(&d)) {
        out.insert("detail".to_string(), Value::String(d));
    }
    Some(Value::Object(out))
}

fn chat_content_to_parts(content: &Value, assistant: bool) -> Vec<Value> {
    let Some(parts) = content.as_array() else {
        return Vec::new();
    };
    let text_type = text_type_for(assistant);
    let mut out = Vec::new();
    for part in parts {
        if let Some(s) = str_of(part) {
            if !s.is_empty() {
                out.push(json!({"type": text_type, "text": s}));
            }
            continue;
        }
        let Some(m) = as_object(part) else { continue };
        let ptype = nonblank(m.get("type"))
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if TEXT_PART_TYPES.contains(&ptype.as_str()) {
            if let Some(text) = m.get("text").and_then(str_of) {
                if !text.is_empty() {
                    out.push(json!({"type": text_type, "text": text}));
                }
            }
        } else if IMAGE_PART_TYPES.contains(&ptype.as_str()) {
            if let Some(image) = input_image_part(part, assistant) {
                out.push(image);
            }
        }
    }
    out
}

fn normalize_message_status(value: Option<String>) -> String {
    let cleaned = value.map(|s| s.replace(['-', ' '], "_"));
    match cleaned.as_deref() {
        Some(s) if RESPONSE_MESSAGE_STATUSES.contains(&s) => s.to_string(),
        _ => "completed".to_string(),
    }
}

fn output_message_item(
    content: Vec<Value>,
    status: String,
    id: Option<String>,
    phase: Option<String>,
) -> Value {
    let mut m = Map::new();
    m.insert("type".to_string(), Value::String("message".to_string()));
    m.insert("role".to_string(), Value::String("assistant".to_string()));
    m.insert("status".to_string(), Value::String(status));
    m.insert("content".to_string(), Value::Array(content));
    if let Some(id) = id.filter(|s| !s.is_empty()) {
        m.insert("id".to_string(), Value::String(id));
    }
    if let Some(phase) = phase.filter(|s| !s.is_empty()) {
        m.insert("phase".to_string(), Value::String(phase));
    }
    Value::Object(m)
}

fn role_message_item(role: &str, content: Value, phase: Option<&str>) -> Value {
    let mut m = Map::new();
    m.insert("type".to_string(), Value::String("message".to_string()));
    m.insert("role".to_string(), Value::String(role.to_string()));
    m.insert("content".to_string(), content);
    if role == "assistant" {
        if let Some(p) = phase {
            let cleaned = p.trim().to_ascii_lowercase();
            if ROLE_MESSAGE_PHASES.contains(&cleaned.as_str()) {
                m.insert("phase".to_string(), Value::String(cleaned));
            }
        }
    }
    Value::Object(m)
}

#[derive(Default)]
struct WireIds {
    seen: Vec<(String, usize)>,
    queue: Vec<(String, Vec<String>)>,
}

impl WireIds {
    fn for_call(&mut self, id: String) -> String {
        let base = clamp_call_id(id);
        let n = self
            .seen
            .iter()
            .find(|(key, _)| key == &base)
            .map(|(_, count)| *count)
            .unwrap_or(0);
        if let Some((_, count)) = self.seen.iter_mut().find(|(key, _)| key == &base) {
            *count = n + 1;
        } else {
            self.seen.push((base.clone(), 1));
        }
        let wire = if n == 0 {
            base.clone()
        } else {
            clamp_call_id(format!("{base}_dup{n}"))
        };
        if let Some((_, queue)) = self.queue.iter_mut().find(|(key, _)| key == &base) {
            queue.push(wire.clone());
        } else {
            self.queue.push((base, vec![wire.clone()]));
        }
        wire
    }

    fn for_output(&mut self, id: String) -> String {
        let base = clamp_call_id(id);
        if let Some((_, queue)) = self.queue.iter_mut().find(|(key, _)| key == &base) {
            if !queue.is_empty() {
                return queue.remove(0);
            }
        }
        base
    }
}

fn coerce_arguments(raw: Option<&Value>) -> String {
    let value = raw.unwrap_or(&Value::Null);
    let rendered = match value {
        Value::String(s) => s.trim().to_string(),
        Value::Object(_) => py_json_dumps(value),
        other => str_or_empty(Some(other)).trim().to_string(),
    };
    if rendered.is_empty() {
        "{}".to_string()
    } else {
        rendered
    }
}

fn replay_reasoning_items(msg: &Value, seen: &mut Vec<String>) -> Vec<Value> {
    let Some(items) = obj_get(msg, "codex_reasoning_items").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let Some(m) = as_object(item) else { continue };
        if !m
            .get("encrypted_content")
            .and_then(str_of)
            .is_some_and(|s| !s.is_empty())
        {
            continue;
        }
        let id = m.get("id").and_then(str_of).map(str::to_string);
        if id.as_ref().is_some_and(|i| seen.contains(i)) {
            continue;
        }
        if nonblank(m.get("type")) == Some("compaction") {
            continue;
        }
        let mut clean = Map::new();
        for (key, value) in m {
            if key != "id" && key != "_issuer_kind" && key != "_issuer_model" {
                clean.insert(key.clone(), value.clone());
            }
        }
        if let Some(id) = id {
            seen.push(id);
        }
        out.push(Value::Object(clean));
    }
    out
}

fn replay_message_items(msg: &Value) -> Vec<Value> {
    let Some(items) = obj_get(msg, "codex_message_items").and_then(Value::as_array) else {
        return Vec::new();
    };
    let linked = obj_get(msg, "codex_reasoning_trimmed") == Some(&Value::Bool(true))
        || obj_get(msg, "codex_reasoning_items")
            .and_then(Value::as_array)
            .is_some_and(|items| {
                items.iter().any(|item| {
                    as_object(item).is_some_and(|m| {
                        m.get("encrypted_content")
                            .and_then(str_of)
                            .is_some_and(|s| !s.is_empty())
                    })
                })
            });
    let mut out = Vec::new();
    for raw in items {
        let Some(m) = as_object(raw) else { continue };
        if nonblank(m.get("type")) != Some("message")
            || nonblank(m.get("role")) != Some("assistant")
        {
            continue;
        }
        let Some(parts) = obj_get(raw, "content").and_then(Value::as_array) else {
            continue;
        };
        let content: Vec<Value> = parts
            .iter()
            .filter_map(|part| {
                let pm = as_object(part)?;
                let ptype = nonblank(pm.get("type"))?.to_ascii_lowercase();
                if OUTPUT_TEXT_TYPES.contains(&ptype.as_str()) {
                    Some(json!({"type": "output_text", "text": str_or_empty(pm.get("text"))}))
                } else {
                    None
                }
            })
            .collect();
        if content.is_empty() {
            continue;
        }
        let mut item = raw.clone();
        if linked {
            if let Value::Object(map) = &mut item {
                map.remove("id");
            }
        }
        let id = nonblank(obj_get(&item, "id")).map(str::to_string);
        let phase = nonblank(obj_get(&item, "phase")).map(str::to_string);
        out.push(output_message_item(
            content,
            normalize_message_status(lower_trim(obj_get(&item, "status"))),
            id,
            phase,
        ));
    }
    out
}

fn replay_tool_call_items(msg: &Value, wire: &mut WireIds) -> Vec<Value> {
    let Some(calls) = obj_get(msg, "tool_calls").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for tc in calls {
        let fn_obj = obj_get(tc, "function").filter(|v| as_object(v).is_some());
        let Some(fn_obj) = fn_obj else { continue };
        let Some(name) = nonblank(obj_get(fn_obj, "name")) else {
            continue;
        };
        let args = coerce_arguments(obj_get(fn_obj, "arguments"));
        let call_id =
            resolve_call_id(obj_get(tc, "call_id"), obj_get(tc, "id"), true).unwrap_or_default();
        out.push(json!({
            "type": "function_call",
            "call_id": wire.for_call(call_id),
            "name": coerce_tool_name(Some(&json!(name)), "fn"),
            "arguments": args,
        }));
    }
    out
}

fn tool_output_item(msg: &Value, wire: &mut WireIds) -> Option<Value> {
    let raw = obj_get(msg, "tool_call_id");
    let (embedded_call, embedded_item) = split_tool_id(raw);
    let raw_str = str_of(raw.unwrap_or(&Value::Null)).unwrap_or("");
    let mut call_id = embedded_call;
    if call_id.is_none() {
        call_id = canonical_call_id_from_fc(embedded_item.as_deref());
    }
    if call_id.is_none() {
        call_id = nonblank_owned(raw_str);
    }
    let call_id = call_id?;
    let content = obj_get(msg, "content").unwrap_or(&Value::Null);
    let output = if content.is_array() {
        let parts = chat_content_to_parts(content, false);
        if parts.is_empty() {
            Value::String(String::new())
        } else {
            Value::Array(parts)
        }
    } else {
        Value::String(str_or_empty(Some(content)))
    };
    Some(json!({
        "type": "function_call_output",
        "call_id": wire.for_output(call_id),
        "output": output,
    }))
}

/// Mirror of `_chat_messages_to_responses_input` on the generic Responses wire.
pub fn convert_messages(messages: &[Value]) -> Vec<Value> {
    let mut items = Vec::new();
    let mut wire_ids = WireIds::default();
    let mut seen_ids = Vec::new();
    for msg in messages {
        let Some(m) = as_object(msg) else { continue };
        let role = nonblank(m.get("role")).unwrap_or("");
        if role == "tool" {
            if let Some(item) = tool_output_item(msg, &mut wire_ids) {
                items.push(item);
            }
            continue;
        }
        if role != "user" && role != "assistant" {
            continue;
        }
        let assistant = role == "assistant";
        let content = m.get("content").unwrap_or(&Value::Null);
        let parts = chat_content_to_parts(content, assistant);
        let text_type = text_type_for(assistant);
        let content_text = if content.is_array() {
            parts
                .iter()
                .filter(|p| nonblank(obj_get(p, "type")) == Some(text_type))
                .filter_map(|p| str_of(obj_get(p, "text").unwrap_or(&Value::Null)))
                .collect::<String>()
        } else {
            str_or_empty(Some(content))
        };
        if !assistant {
            let value = if parts.is_empty() {
                Value::String(content_text)
            } else {
                Value::Array(parts)
            };
            items.push(role_message_item("user", value, None));
            continue;
        }
        let reasoning_items = replay_reasoning_items(msg, &mut seen_ids);
        items.extend(reasoning_items.iter().cloned());
        let message_items = replay_message_items(msg);
        items.extend(message_items.iter().cloned());
        let fallback = if message_items.is_empty() {
            if !parts.is_empty() {
                Some(Value::Array(parts))
            } else if !content_text.trim().is_empty() {
                Some(Value::String(content_text))
            } else if !reasoning_items.is_empty() {
                Some(Value::String(String::new()))
            } else {
                None
            }
        } else {
            None
        };
        let tool_items = replay_tool_call_items(msg, &mut wire_ids);
        if let Some(fallback) = fallback.as_ref() {
            let is_empty = fallback.as_str() == Some("");
            if !is_empty || tool_items.is_empty() {
                let value = if is_empty {
                    Value::String(" ".to_string())
                } else {
                    fallback.clone()
                };
                items.push(role_message_item(
                    "assistant",
                    value,
                    nonblank(m.get("phase")),
                ));
            }
        }
        items.extend(tool_items);
    }
    items
}

// ---------------------------------------------------------------------------
// Response normalization.
// ---------------------------------------------------------------------------

/// `_STOP_REASON_MAP` from `ResponsesApiTransport`, with the shared default of
/// `"stop"` for unknown/None statuses.
pub fn map_finish_reason(status: Option<&str>) -> String {
    match status.unwrap_or("") {
        "completed" | "failed" | "cancelled" => "stop",
        "incomplete" => "length",
        _ => "stop",
    }
    .to_string()
}

#[derive(Default)]
struct Scan {
    content_parts: Vec<String>,
    reasoning_parts: Vec<String>,
    tool_calls: Vec<Value>,
    reasoning_items: Vec<Value>,
    message_items: Vec<Value>,
    has_incomplete_items: bool,
    streaming_incomplete: bool,
    saw_commentary: bool,
    saw_final_answer: bool,
    saw_reasoning: bool,
}

fn extract_message_text(item: &Value) -> String {
    let Some(parts) = obj_get(item, "content").and_then(Value::as_array) else {
        return String::new();
    };
    let mut chunks = Vec::new();
    for part in parts {
        let ptype = nonblank(obj_get(part, "type")).unwrap_or("");
        let text = if ptype == "refusal" {
            obj_get(part, "refusal")
        } else if OUTPUT_TEXT_TYPES.contains(&ptype) {
            obj_get(part, "text")
        } else {
            None
        };
        if let Some(s) = text.and_then(str_of) {
            if !s.is_empty() {
                chunks.push(s);
            }
        }
    }
    chunks.concat().trim().to_string()
}

fn extract_reasoning_text(item: &Value) -> String {
    let chunks: Vec<&str> = obj_get(item, "summary")
        .and_then(Value::as_array)
        .map(|parts| {
            parts
                .iter()
                .filter_map(|p| {
                    obj_get(p, "text")
                        .and_then(str_of)
                        .filter(|s| !s.is_empty())
                })
                .collect()
        })
        .unwrap_or_default();
    if !chunks.is_empty() {
        chunks.join("\n").trim().to_string()
    } else {
        obj_get(item, "text")
            .and_then(str_of)
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    }
}

fn capture_encrypted_item(item: &Value, item_type: &str) -> Option<Value> {
    let encrypted = obj_get(item, "encrypted_content")
        .and_then(str_of)
        .filter(|s| !s.is_empty())?;
    let mut raw = Map::new();
    raw.insert("type".to_string(), Value::String(item_type.to_string()));
    raw.insert(
        "encrypted_content".to_string(),
        Value::String(encrypted.to_string()),
    );
    if item_type != "reasoning" {
        return Some(Value::Object(raw));
    }
    let item_id = obj_get(item, "id").and_then(str_of);
    if item_id.is_some_and(|id| id.starts_with("rs_tmp_")) {
        return None;
    }
    if let Some(id) = item_id.filter(|id| !id.is_empty()) {
        raw.insert("id".to_string(), Value::String(id.to_string()));
    }
    if let Some(summary) = obj_get(item, "summary").and_then(Value::as_array) {
        let texts: Vec<Value> = summary
            .iter()
            .filter_map(|p| obj_get(p, "text").and_then(str_of))
            .map(|text| json!({"type": "summary_text", "text": text}))
            .collect();
        raw.insert("summary".to_string(), Value::Array(texts));
    }
    Some(Value::Object(raw))
}

fn scan_tool_call(item: &Value, item_type: &str) -> Value {
    let fn_name = obj_get(item, "name").and_then(str_of).unwrap_or("");
    let raw_args = if item_type == "function_call" {
        obj_get(item, "arguments")
    } else {
        obj_get(item, "input")
    }
    .unwrap_or(&Value::Null);
    let arguments = match raw_args {
        Value::String(s) => s.clone(),
        Value::Object(_) => py_json_dumps(raw_args),
        other => str_or_empty(Some(other)),
    };
    let raw_item_id = obj_get(item, "id").and_then(str_of);
    let call_id = resolve_call_id(obj_get(item, "call_id"), obj_get(item, "id"), false)
        .unwrap_or_else(|| legacy_alias(fn_name).to_string());
    let fc_id = derive_fc_id(&call_id, raw_item_id);
    json!({
        "id": call_id,
        "call_id": call_id,
        "response_item_id": fc_id,
        "type": "function",
        "function": {"name": fn_name, "arguments": arguments},
    })
}

impl Scan {
    fn scan(&mut self, output: &[Value]) {
        for item in output {
            let item_type = nonblank(obj_get(item, "type")).unwrap_or("");
            let item_status = lower_trim(obj_get(item, "status"));
            if item_status
                .as_deref()
                .is_some_and(|s| INCOMPLETE_STATUSES.contains(&s))
                && !SERVER_SIDE_TOOL_CALL_TYPES.contains(&item_type)
            {
                self.has_incomplete_items = true;
                self.streaming_incomplete = true;
            }
            match item_type {
                "message" => self.scan_message(item, item_status.as_deref()),
                "reasoning" | "compaction" => {
                    if item_type == "reasoning" {
                        self.saw_reasoning = true;
                        let text = extract_reasoning_text(item);
                        if !text.is_empty() {
                            self.reasoning_parts.push(text);
                        }
                    }
                    if let Some(raw) = capture_encrypted_item(item, item_type) {
                        self.reasoning_items.push(raw);
                    }
                }
                "custom_tool_call" => self.tool_calls.push(scan_tool_call(item, item_type)),
                "function_call" => {
                    let incomplete = item_status
                        .as_deref()
                        .is_some_and(|s| INCOMPLETE_STATUSES.contains(&s));
                    if !incomplete {
                        self.tool_calls.push(scan_tool_call(item, item_type));
                    }
                }
                _ => {}
            }
        }
    }

    fn scan_message(&mut self, item: &Value, item_status: Option<&str>) {
        let phase = lower_trim(obj_get(item, "phase"));
        let commentary = phase
            .as_deref()
            .is_some_and(|p| p == "commentary" || p == "analysis");
        self.saw_commentary |= commentary;
        self.saw_final_answer |= phase
            .as_deref()
            .is_some_and(|p| p == "final_answer" || p == "final");
        let text = extract_message_text(item);
        if text.is_empty() {
            return;
        }
        if commentary {
            self.reasoning_parts.push(text.clone());
        } else {
            self.content_parts.push(text.clone());
        }
        let id = obj_get(item, "id").and_then(str_of).map(str::to_string);
        self.message_items.push(output_message_item(
            vec![json!({"type": "output_text", "text": text})],
            normalize_message_status(item_status.map(str::to_string)),
            id,
            phase,
        ));
    }
}

fn leaked_tool_call_text(text: &str) -> bool {
    const PREFIX: &str = "to=functions.";
    for (idx, _) in text.match_indices(PREFIX) {
        let prev_ok = idx == 0
            || text[..idx]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_whitespace() || c == '>' || c == '|');
        let mut chars = text[idx + PREFIX.len()..].chars();
        let name_ok = chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && chars
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
        if prev_ok && name_ok {
            return true;
        }
    }
    false
}

/// Mirror of `ResponsesApiTransport.normalize_response` over
/// `_normalize_codex_response` (generic endpoint, no wire aliases).
pub fn normalize_response(raw: &Value) -> NormalizedResponse {
    let status = lower_trim(obj_get(raw, "status"));
    let incomplete_reason = lower_trim(obj_get(
        obj_get(raw, "incomplete_details").unwrap_or(&Value::Null),
        "reason",
    ))
    .unwrap_or_default();
    let content_filter =
        status.as_deref() == Some("incomplete") && incomplete_reason == "content_filter";

    let output_owned: Vec<Value>;
    let output: &[Value] = match obj_get(raw, "output").and_then(Value::as_array) {
        Some(items) if !items.is_empty() => items,
        _ => {
            let out_text = obj_get(raw, "output_text")
                .and_then(str_of)
                .unwrap_or("")
                .trim()
                .to_string();
            if !out_text.is_empty() {
                output_owned = vec![json!({
                    "type": "message", "role": "assistant", "status": "completed",
                    "content": [{"type": "output_text", "text": out_text}],
                })];
                &output_owned
            } else if content_filter {
                output_owned = Vec::new();
                &output_owned
            } else {
                // Python raises RuntimeError here; the codec stays total.
                return NormalizedResponse {
                    content: Some(String::new()),
                    tool_calls: None,
                    finish_reason: map_finish_reason(status.as_deref()),
                    reasoning: None,
                    provider_data: None,
                };
            }
        }
    };

    let mut scan = Scan::default();
    scan.scan(output);

    let mut final_text = scan.content_parts.join("\n").trim().to_string();
    if final_text.is_empty() && (scan.saw_final_answer || !scan.saw_commentary) {
        final_text = obj_get(raw, "output_text")
            .and_then(str_of)
            .unwrap_or("")
            .trim()
            .to_string();
    }
    let leaked =
        !final_text.is_empty() && scan.tool_calls.is_empty() && leaked_tool_call_text(&final_text);
    if leaked {
        final_text.clear();
    }

    let mut tool_calls = Vec::new();
    for tc in &scan.tool_calls {
        let name = obj_get(obj_get(tc, "function").unwrap_or(&Value::Null), "name")
            .and_then(str_of)
            .unwrap_or("");
        let arguments = obj_get(obj_get(tc, "function").unwrap_or(&Value::Null), "arguments")
            .and_then(str_of)
            .unwrap_or("{}")
            .to_string();
        let id = obj_get(tc, "id").and_then(str_of).unwrap_or("").to_string();
        let provider_data = json!({
            "call_id": obj_get(tc, "call_id").cloned().unwrap_or(Value::Null),
            "response_item_id": obj_get(tc, "response_item_id").cloned().unwrap_or(Value::Null),
        });
        tool_calls.push(json!({
            "id": id,
            "name": legacy_alias(name),
            "arguments": arguments,
            "provider_data": provider_data,
        }));
    }

    let reasoning = if scan.reasoning_parts.is_empty() {
        None
    } else {
        Some(scan.reasoning_parts.join("\n\n").trim().to_string())
    };

    let mut provider_data = Map::new();
    if !scan.reasoning_items.is_empty() {
        provider_data.insert(
            "codex_reasoning_items".to_string(),
            Value::Array(scan.reasoning_items.clone()),
        );
    }
    if !leaked && !scan.message_items.is_empty() {
        provider_data.insert(
            "codex_message_items".to_string(),
            Value::Array(scan.message_items.clone()),
        );
    }

    let reasoning_only = (!scan.reasoning_items.is_empty()
        || !scan.reasoning_parts.is_empty()
        || scan.saw_reasoning)
        && final_text.is_empty();
    let finish_reason = if !tool_calls.is_empty() {
        "tool_calls".to_string()
    } else if content_filter {
        "content_filter".to_string()
    } else if leaked
        || scan.streaming_incomplete
        || ((scan.has_incomplete_items || scan.saw_commentary) && !scan.saw_final_answer)
        || (reasoning_only && status.as_deref() != Some("completed"))
    {
        "incomplete".to_string()
    } else {
        "stop".to_string()
    };

    NormalizedResponse {
        content: Some(final_text),
        tool_calls: if tool_calls.is_empty() {
            None
        } else {
            Some(tool_calls)
        },
        finish_reason,
        reasoning,
        provider_data: if provider_data.is_empty() {
            None
        } else {
            Some(Value::Object(provider_data))
        },
    }
}

// ---------------------------------------------------------------------------
// Endpoint / backend predicates (F3 quirks).
//
// Pure: provider ids, base URLs and resolved web-search facts are INJECTED by
// the caller — nothing here reads config, env or a registry, matching the
// Python functions' contracts (`agent/transports/codex.py`, `utils/urls.py`,
// `agent/codex_headers.py`, `hermes_cli/models.py`, `agent/reasoning_effort.py`,
// `agent/model_metadata.py`). Byte-parity: tests/codex_quirks_parity.rs against
// migration/fixtures/codex_quirks.json.
// ---------------------------------------------------------------------------

/// `_OPENAI_RESPONSES_HOSTS`: hosts that own the native `tool_search` namespace
/// (xAI and OpenAI Responses reject a client function of that name).
pub const OPENAI_RESPONSES_HOSTS: [&str; 2] = ["api.openai.com", "chatgpt.com"];

/// `agent.reasoning_effort.XAI_GROK46_EFFORTS` — Grok 4.6+ accepts `xhigh`.
pub const XAI_GROK46_EFFORTS: [&str; 4] = ["low", "medium", "high", "xhigh"];

/// `agent.reasoning_effort.XAI_LEGACY_EFFORTS` — older Grok tops out at `high`.
pub const XAI_LEGACY_EFFORTS: [&str; 3] = ["low", "medium", "high"];

/// `agent.reasoning_effort.GPT62_MODEL_IDS` — the strict-API GPT-6.2 ids.
pub const GPT62_MODEL_IDS: [&str; 2] = ["gpt-6.2-astra", "gpt-6.2-sol"];

/// Residency hosts accepted beside `api.openai.com` for the GPT-6.2 route.
const OPENAI_RESIDENCY_HOSTS: [&str; 2] = ["us.api.openai.com", "eu.api.openai.com"];

/// `hermes_cli.models._OPENCODE_FAMILIES`.
const OPENCODE_FAMILIES: [&str; 2] = ["opencode-go", "opencode-zen"];

/// The OpenCode-relevant pairs of the bundled `_PROVIDER_ALIASES` table: only
/// aliases whose canonical id is an OpenCode family matter to the predicate.
/// A user-declared custom alias resolves only at runtime in Python; any custom
/// provider id extending a family slug still matches by prefix in
/// [`opencode_provider_family`].
const OPENCODE_ALIASES: [(&str, &str); 4] = [
    ("opencode", "opencode-zen"),
    ("zen", "opencode-zen"),
    ("go", "opencode-go"),
    ("opencode-go-sub", "opencode-go"),
];

/// `utils.urls.base_url_hostname`: lowercased hostname of a base URL ("" when
/// absent). Exact hostnames only — `https://api.openai.com.example/v1` or a
/// URL whose path mentions the host must not match. A bare
/// `host[:port][/path]` is tolerated; like the Rust codec as a whole this is
/// total where Python's `urlparse` raises (an unbalanced bracket yields the
/// raw token rather than an exception).
pub fn base_url_hostname(base_url: &str) -> String {
    let parsed = split_base_url(base_url);
    hostname_of_netloc(parsed.netloc.as_deref().unwrap_or(""))
}

/// `agent.codex_headers.is_official_codex_base_url`: OpenAI's Codex endpoint
/// without matching custom proxies — https scheme, exact `chatgpt.com` host,
/// default or explicit 443 port, and the `/backend-api/codex[...]` path.
pub fn is_official_codex_base_url(base_url: &str) -> bool {
    let parsed = split_base_url(base_url);
    if parsed.scheme != "https" {
        return false;
    }
    let Some(netloc) = parsed.netloc.as_deref() else {
        return false;
    };
    let hostinfo = userinfo_stripped(netloc);
    if hostname_token(hostinfo) != "chatgpt.com" {
        return false;
    }
    // Python: `parsed.port in (None, 443)` with (TypeError, ValueError) -> False.
    match parse_port(hostinfo) {
        Ok(None | Some(443)) => {}
        _ => return false,
    }
    let path = parsed.path.trim_end_matches('/');
    path == "/backend-api/codex" || path.starts_with("/backend-api/codex/")
}

/// `hermes_cli.models.opencode_provider_family`: the OpenCode family of a
/// provider id (canonical, bundled alias, or a custom id extending a family
/// slug), or `None`. Case-insensitive.
pub fn opencode_provider_family(provider: Option<&str>) -> Option<&'static str> {
    let raw = provider?.trim().to_lowercase();
    if raw.is_empty() {
        return None;
    }
    let canonical = OPENCODE_FAMILIES
        .iter()
        .copied()
        .find(|family| *family == raw)
        .or_else(|| {
            OPENCODE_ALIASES
                .iter()
                .find(|(alias, _)| *alias == raw)
                .map(|(_, family)| *family)
        });
    if canonical.is_some() {
        return canonical;
    }
    OPENCODE_FAMILIES
        .iter()
        .copied()
        .find(|family| raw.starts_with(*family))
}

/// `_is_opencode_responses_backend(params)`: an OpenCode family provider or an
/// `opencode.ai` host. `provider`/`base_url` mirror `params["provider"]` /
/// `params["base_url"]` (both optional).
pub fn is_opencode_responses_backend(provider: Option<&str>, base_url: Option<&str>) -> bool {
    if opencode_provider_family(provider).is_some() {
        return true;
    }
    base_url_hostname(base_url.unwrap_or("")) == "opencode.ai"
}

/// `_is_perplexity_responses_backend(params)`: Perplexity's Responses-compatible
/// Agent API host.
pub fn is_perplexity_responses_backend(base_url: Option<&str>) -> bool {
    base_url_hostname(base_url.unwrap_or("")) == "api.perplexity.ai"
}

/// The pure decision of `_xai_prefers_native_web_search` with the two
/// resolution facts injected: the web-search registry's active provider name
/// (compared exactly, as Python compares `provider.name == "xai"`) and the
/// legacy `_get_search_backend()` value (trimmed + lowercased). The Python
/// `except Exception: return True` fail-closed branch is scaffolding around
/// those two reads, not part of the decision.
pub fn xai_prefers_native_web_search(
    active_provider: Option<&str>,
    legacy_backend: Option<&str>,
) -> bool {
    if let Some(name) = active_provider {
        return name == "xai";
    }
    legacy_backend.unwrap_or("").trim().to_lowercase() == "xai"
}

/// `_reserves_tool_search(params, is_xai_responses)`: the endpoint owns the
/// `tool_search` namespace (xAI, the ChatGPT Codex backend, or an OpenAI
/// Responses host).
pub fn reserves_tool_search(
    base_url: Option<&str>,
    is_xai_responses: bool,
    is_codex_backend: bool,
) -> bool {
    if is_xai_responses || is_codex_backend {
        return true;
    }
    let hostname = base_url_hostname(base_url.unwrap_or(""));
    OPENAI_RESPONSES_HOSTS.contains(&hostname.as_str())
}

/// `_is_openai_api_origin(base_url)`: exact host, so a Responses-compatible
/// proxy or a lookalike subdomain keeps the generic contract.
pub fn is_openai_api_origin(base_url: Option<&str>) -> bool {
    base_url_hostname(base_url.unwrap_or("")) == "api.openai.com"
}

/// `_is_official_openai_responses_route(model, base_url)`: the strict
/// Astra/GPT-6.2 API contract, plus GPT-6.2 on official Codex and residency
/// hosts.
pub fn is_official_openai_responses_route(model: &str, base_url: Option<&str>) -> bool {
    let url = base_url.unwrap_or("");
    let bare = bare_model(model);
    if GPT62_MODEL_IDS.contains(&bare.as_str()) {
        return is_openai_api_origin(Some(url))
            || is_official_codex_base_url(url)
            || OPENAI_RESIDENCY_HOSTS.contains(&base_url_hostname(url).as_str());
    }
    is_astra_model(model) && is_openai_api_origin(Some(url))
}

/// `agent.model_metadata.is_grok_46_family`: a Grok 4.6 family identifier
/// (`_` and `/` normalized away; exact `grok-4.6` or a `grok-4.6-` prefix).
pub fn is_grok_46_family(model: &str) -> bool {
    let name = model
        .trim()
        .to_lowercase()
        .replace('_', "-")
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_string();
    name == "grok-4.6" || name.starts_with("grok-4.6-")
}

/// The xAI branch of `_resolve_reasoning`: Grok 4.6 accepts `xhigh`; older Grok
/// tops out at `high`.
pub fn xai_supported_efforts(model: &str) -> &'static [&'static str] {
    if is_grok_46_family(model) {
        &XAI_GROK46_EFFORTS
    } else {
        &XAI_LEGACY_EFFORTS
    }
}

/// Mirror of `agent.reasoning_effort.clamp_effort` (the shared vocabulary
/// clamp): verbatim when supported, else a declared override, else the nearest
/// WEAKER supported level (never escalates; `none` is never a degradation
/// target), else the weakest supported. Unset stays unset (`None` in,
/// `None` out); unknown bespoke levels and unknown/empty supported sets pass
/// through unchanged.
pub fn clamp_effort_levels(
    effort: Option<&str>,
    supported: &[&str],
    overrides: &[(&str, &str)],
) -> Option<String> {
    let original = effort?;
    let requested = original.trim().to_lowercase();
    if requested.is_empty() || supported.is_empty() {
        return Some(original.to_string());
    }
    let ladder: Vec<&str> = supported
        .iter()
        .copied()
        .filter(|level| EFFORT_LADDER.contains(level))
        .collect();
    if ladder.is_empty() || ladder.contains(&requested.as_str()) {
        return Some(original.to_string());
    }
    if let Some((_, target)) = overrides.iter().find(|(from, _)| *from == requested) {
        if ladder.contains(target) {
            return Some((*target).to_string());
        }
    }
    if !EFFORT_LADDER.contains(&requested.as_str()) {
        return Some(original.to_string());
    }
    // "none" disables reasoning — never a degradation target for an enabled ask.
    let candidates: Vec<&str> = ladder
        .into_iter()
        .filter(|level| *level != "none")
        .collect();
    if candidates.is_empty() {
        return Some(original.to_string());
    }
    let position = |level: &str| EFFORT_LADDER.iter().position(|l| *l == level).unwrap_or(0);
    let requested_idx = position(&requested);
    let below: Vec<&str> = candidates
        .iter()
        .copied()
        .filter(|level| position(level) < requested_idx)
        .collect();
    if let Some(weaker) = below.iter().copied().max_by_key(|level| position(level)) {
        return Some(weaker.to_string());
    }
    Some(
        candidates
            .iter()
            .copied()
            .min_by_key(|level| position(level))
            .unwrap_or("low")
            .to_string(),
    )
}

/// `_sanitize_astra_request_kwargs(kwargs, model, base_url)`: the Astra/GPT-6.2
/// official-API contract, applied after overrides. On the official route only,
/// `reasoning.effort` is clamped onto [`CODEX_ASTRA_EFFORTS`] (an unset effort
/// becomes `low`), sampling and logprob knobs are dropped and `include` loses
/// every logprob item. Python mutates in place; the port returns the sanitized
/// object. Non-string `include` items are matched against their JSON rendering
/// (Python matches its `repr()` — the recorded fixtures use strings only).
pub fn sanitize_astra_request_kwargs(kwargs: &Value, model: &str, base_url: Option<&str>) -> Value {
    if !is_official_openai_responses_route(model, base_url) {
        return kwargs.clone();
    }
    let mut out = kwargs.clone();
    if let Value::Object(object) = &mut out {
        if let Some(Value::Object(reasoning)) = object.get_mut("reasoning") {
            let requested = reasoning
                .get("effort")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_lowercase();
            let clamped = if requested.is_empty() {
                "low".to_string()
            } else {
                clamp_effort_levels(Some(&requested), &CODEX_ASTRA_EFFORTS, &[])
                    .unwrap_or_else(|| requested.clone())
            };
            reasoning.insert("effort".to_string(), Value::String(clamped));
        }
        for key in [
            "temperature",
            "top_p",
            "top_logprobs",
            "logprobs",
            "prompt_cache_retention",
        ] {
            object.remove(key);
        }
        if let Some(Value::Array(items)) = object.get_mut("include") {
            items.retain(|item| match item {
                Value::String(s) => !s.to_lowercase().contains("logprob"),
                other => !py_json_dumps(other).to_lowercase().contains("logprob"),
            });
        }
    }
    out
}

/// urlsplit-shaped decomposition of a base URL: lowered scheme, optional
/// authority, and the path up to `?`/`#`. Mirrors `utils.urls._parse_base_url`
/// (a value without `://` parses as a bare authority) plus Python's scheme
/// detection (an invalid token leaves the whole input as a path).
struct ParsedBaseUrl {
    scheme: String,
    netloc: Option<String>,
    path: String,
}

fn split_base_url(base_url: &str) -> ParsedBaseUrl {
    let raw = base_url.trim();
    let trimmed: String = raw
        .chars()
        .filter(|c| *c != '\t' && *c != '\r' && *c != '\n')
        .collect();
    if !raw.contains("://") {
        // utils._parse_base_url: `//{raw}` so a bare host[:port][/path] parses
        // as authority. The path keeps its leading slash, if any.
        let prefixed = format!("//{trimmed}");
        return split_authority("", &prefixed);
    }
    // urlsplit: an optional scheme token (ASCII-alpha start, alnum/+/-/. rest)
    // consumes everything up to the first ':'; only then can an authority follow.
    let rest: &str = &trimmed;
    if let Some(colon) = rest.find(':') {
        let scheme = &rest[..colon];
        let valid = !scheme.is_empty()
            && scheme
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.');
        if valid {
            let (lowered, remainder) = rest.split_at(colon);
            return split_authority(&lowered.to_lowercase(), &remainder[1..]);
        }
    }
    split_authority("", rest)
}

/// The `//authority/path?query#fragment` half of urlsplit: `None` netloc when
/// there is no leading `//` (Python then treats the remainder as a path).
fn split_authority(scheme: &str, url: &str) -> ParsedBaseUrl {
    let Some(authority) = url.strip_prefix("//") else {
        return ParsedBaseUrl {
            scheme: scheme.to_string(),
            netloc: None,
            path: url.to_string(),
        };
    };
    let end = authority.find(['/', '?', '#']).unwrap_or(authority.len());
    let (netloc, path) = authority.split_at(end);
    ParsedBaseUrl {
        scheme: scheme.to_string(),
        netloc: Some(netloc.to_string()),
        path: path.to_string(),
    }
}

/// `netloc.rpartition('@')` — everything after the last `@`.
fn userinfo_stripped(netloc: &str) -> &str {
    netloc
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(netloc)
}

/// The `_hostinfo` hostname token: the bracketed IPv6 content when `[` leads,
/// else everything before the first `:`.
fn hostname_token(hostinfo: &str) -> &str {
    match hostinfo.strip_prefix('[') {
        Some(bracketed) => bracketed.split(']').next().unwrap_or(bracketed),
        None => hostinfo.split(':').next().unwrap_or(hostinfo),
    }
}

/// `urlparse(...).port`: `Ok(None)` absent, `Ok(Some(port))` a valid 0-65535
/// port, `Err(())` the ValueError Python raises (non-numeric or out of range;
/// an unbalanced bracket never reaches the port because the whole parse fails).
fn parse_port(hostinfo: &str) -> Result<Option<u16>, ()> {
    let raw_port = match hostinfo.strip_prefix('[') {
        Some(bracketed) => match bracketed.split_once(']') {
            Some((_, rest)) => rest.strip_prefix(':'),
            None => return Err(()),
        },
        None => hostinfo.split_once(':').map(|(_, rest)| rest),
    };
    let Some(text) = raw_port.filter(|t| !t.is_empty()) else {
        return Ok(None);
    };
    if !text.chars().all(|c| c.is_ascii_digit()) {
        return Err(());
    }
    text.parse::<u32>()
        .ok()
        .filter(|n| *n <= 65535)
        .map(|n| Some(n as u16))
        .ok_or(())
}

/// `_hostname_of`: lowered, trailing FQDN dots stripped.
fn hostname_of_netloc(netloc: &str) -> String {
    hostname_token(userinfo_stripped(netloc))
        .to_lowercase()
        .trim_end_matches('.')
        .to_string()
}

// ---------------------------------------------------------------------------
// Request assembly.
// ---------------------------------------------------------------------------

fn bare_model(model: &str) -> String {
    model
        .trim()
        .to_ascii_lowercase()
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_string()
}

/// `agent.reasoning_effort.is_astra_model`: `gpt-6-astra` or its Hermes-side
/// `-900k` picker alias, with or without a `vendor/` prefix. The single home
/// for the slug set — picker gating, effort vocabulary and the Astra request
/// sanitizer all key off it.
pub fn is_astra_model(model: &str) -> bool {
    matches!(
        bare_model(model).as_str(),
        "gpt-6-astra" | "gpt-6-astra-900k"
    )
}

/// `codex_supported_efforts` minus the astra-on-generic-route special case
/// (`_codex_efforts_for_route` falls back to the legacy ladder off the official
/// OpenAI origin). The generic codec has no base URL, so that is always the case.
fn supported_efforts(model: &str) -> Vec<&'static str> {
    let bare = bare_model(model);
    if is_astra_model(model) {
        return CODEX_LEGACY_EFFORTS.to_vec();
    }
    if bare == "gpt-6.2-astra" || bare == "gpt-6.2-sol" || bare.starts_with("gpt-6.1-sol") {
        CODEX_ASTRA_EFFORTS.to_vec()
    } else if bare.contains("gpt-5.6")
        || bare.starts_with("gpt-6-sol")
        || bare.starts_with("gpt-6-luna")
        || bare == "gpt-daybreak-blue-latest"
        || bare == "gpt-daybreak-blue-latest-900k"
    {
        CODEX_GPT56_EFFORTS.to_vec()
    } else {
        CODEX_LEGACY_EFFORTS.to_vec()
    }
}

fn clamp_effort(effort: &str, supported: &[&str]) -> String {
    clamp_effort_levels(Some(effort), supported, &[]).unwrap_or_else(|| effort.to_string())
}

/// Build the generic Responses API `/responses` body projection implemented by
/// this codec: `model`, `input`, `store`, tools, reasoning and `include`.
/// Host/cache/header fields from the full `ResponsesApiTransport.build_kwargs`
/// are intentionally not part of this pure slice (see the module docstring).
pub fn build_request(
    model: &str,
    messages: &[Value],
    tools: Option<&[Value]>,
    reasoning_config: Option<&Value>,
) -> Value {
    let mut body = Map::new();
    body.insert("model".to_string(), Value::String(model.to_string()));
    body.insert(
        "input".to_string(),
        Value::Array(convert_messages(messages)),
    );
    body.insert("store".to_string(), Value::Bool(false));
    if let Some(converted) = tools.and_then(convert_tools).filter(|t| !t.is_empty()) {
        body.insert("tools".to_string(), Value::Array(converted));
        body.insert("tool_choice".to_string(), Value::String("auto".to_string()));
        body.insert("parallel_tool_calls".to_string(), Value::Bool(true));
    }

    let mut enabled = true;
    let mut effort = "medium".to_string();
    if let Some(config) = reasoning_config.filter(|v| as_object(v).is_some()) {
        if is_bool_false(obj_get(config, "enabled")) {
            enabled = false;
        }
        if let Some(requested) = nonblank(obj_get(config, "effort")) {
            effort = requested.to_string();
        }
    }
    let supported = supported_efforts(model);
    let resolved = if enabled {
        Some(clamp_effort(&effort, &supported))
    } else if supported.contains(&"none") {
        Some("none".to_string())
    } else {
        None
    };
    if enabled {
        body.insert(
            "reasoning".to_string(),
            json!({"effort": resolved.unwrap_or(effort), "summary": "auto"}),
        );
        body.insert(
            "include".to_string(),
            json!(["reasoning.encrypted_content"]),
        );
    } else {
        body.insert("include".to_string(), json!([]));
        if let Some(effort) = resolved {
            body.insert("reasoning".to_string(), json!({"effort": effort}));
        }
    }
    Value::Object(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finish_reason_mapping() {
        assert_eq!(map_finish_reason(Some("completed")), "stop");
        assert_eq!(map_finish_reason(Some("incomplete")), "length");
        assert_eq!(map_finish_reason(Some("unknown")), "stop");
        assert_eq!(map_finish_reason(None), "stop");
    }

    #[test]
    fn empty_tools_become_none() {
        assert_eq!(convert_tools(&[]), None);
    }

    #[test]
    fn tool_name_coercion() {
        assert_eq!(
            coerce_tool_name(Some(&json!("read-file")), "fn"),
            "read-file"
        );
        assert_eq!(
            coerce_tool_name(Some(&json!("bad name!")), "fn"),
            "bad_name"
        );
        assert_eq!(coerce_tool_name(Some(&json!(123)), "fn"), "fn");
    }
}
