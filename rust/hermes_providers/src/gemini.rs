//! Gemini native (`generateContent`) wire codec — F3-Gemini.
//!
//! Pure, deterministic request/response conversion for the native Gemini REST
//! wire. Mirrors `agent/gemini_native_adapter.py` (request build, contents/tools
//! conversion, response translation, native stream translation, prompt-block
//! predicate) and `agent/transports/chat_completions.py::_build_gemini_thinking_config`.
//! No I/O, no credentials, no clock: generated ids, `created`, and usage on
//! normalized responses are projected out (fixtures record what is replayed).
//! Byte-parity is enforced by `tests/gemini_codec_parity.rs` against fixtures
//! recorded from the pinned Python by `migration/gen_gemini_codec_fixtures.py`.
//!
//! Deliberately out of scope (PARTIAL — see the generator docstring and the
//! F3-Gemini report): the Interactions wire (`plugins/model-providers/gemini/
//! interactions.py`: typed steps, long-decode hops, `StreamState`), tool-config
//! and response-format request fields (no parameters for them in this codec),
//! `uuid4`-minted call ids for functionCall parts without an explicit id, and
//! Python `str()` rendering of nested dict/list content parts.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

const SKIP_SIGNATURE: &str = "skip_thought_signature_validator";
const INTERRUPTED_PLACEHOLDER: &str =
    "[The previous response was interrupted before it completed.]";
const DEFAULT_MAX_OUTPUT_TOKENS: i64 = 65_535;
const EFFORT_LADDER: [&str; 8] = [
    "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
];
const GEMINI4_LEVELS: [&str; 3] = ["low", "medium", "high"];
const HIGH_EFFORTS: [&str; 4] = ["high", "xhigh", "max", "ultra"];
const IMAGE_MIMES: [&str; 9] = [
    "image/png",
    "image/jpeg",
    "image/webp",
    "image/heic",
    "image/heif",
    "image/gif",
    "image/bmp",
    "image/tiff",
    "image/jpg",
];
const SCHEMA_KEYS: [&str; 19] = [
    "type",
    "format",
    "title",
    "description",
    "nullable",
    "enum",
    "maxItems",
    "minItems",
    "properties",
    "required",
    "minProperties",
    "maxProperties",
    "minLength",
    "maxLength",
    "pattern",
    "example",
    "anyOf",
    "propertyOrdering",
    "default",
];
const SCHEMA_EXTRA_KEYS: [&str; 3] = ["items", "minimum", "maximum"];

/// Shared normalized shape used by the other provider codecs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeminiNormalized {
    pub content: Option<String>,
    pub tool_calls: Option<Vec<Value>>,
    pub finish_reason: String,
    pub reasoning: Option<String>,
    pub provider_data: Option<Value>,
}

impl GeminiNormalized {
    pub fn as_json(&self) -> Value {
        json!({
            "content": self.content,
            "tool_calls": self.tool_calls,
            "finish_reason": self.finish_reason,
            "reasoning": self.reasoning,
            "provider_data": self.provider_data,
        })
    }
}

/// One native stream event's projected output (an event may yield several chunks;
/// they are folded into this single delta by kind).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StreamDelta {
    pub content: Option<String>,
    pub reasoning: Option<String>,
    pub tool_calls: Option<Vec<Value>>,
    pub text_signature: Option<String>,
    pub finish_reason: Option<String>,
    pub usage: Option<Value>,
}

impl StreamDelta {
    pub fn as_json(&self) -> Value {
        json!({
            "content": self.content,
            "reasoning": self.reasoning,
            "tool_calls": self.tool_calls,
            "text_signature": self.text_signature,
            "finish_reason": self.finish_reason,
            "usage": self.usage,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ToolSlot {
    index: usize,
    id: String,
    last_arguments: String,
}

#[derive(Debug, Clone, Default)]
pub struct GeminiStreamState {
    indices: BTreeMap<String, ToolSlot>,
}

impl GeminiStreamState {
    /// Seed the slot map from a recorded Python `tool_call_indices` dict.
    pub fn from_indices(value: &Value) -> Self {
        let mut indices = BTreeMap::new();
        if let Some(map) = value.as_object() {
            for (key, slot) in map {
                let index = obj_get(slot, "index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let id = str_of(obj_get(slot, "id").unwrap_or(&Value::Null))
                    .unwrap_or("")
                    .to_string();
                let last_arguments =
                    str_of(obj_get(slot, "last_arguments").unwrap_or(&Value::Null))
                        .unwrap_or("")
                        .to_string();
                indices.insert(
                    key.clone(),
                    ToolSlot {
                        index,
                        id,
                        last_arguments,
                    },
                );
            }
        }
        Self { indices }
    }

    pub fn indices_as_json(&self) -> Value {
        let mut out = Map::new();
        for (key, slot) in &self.indices {
            out.insert(
                key.clone(),
                json!({
                    "index": slot.index,
                    "id": slot.id,
                    "last_arguments": slot.last_arguments,
                }),
            );
        }
        Value::Object(out)
    }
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

fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "None".to_string(),
        Value::Bool(b) => {
            if *b {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Value::Number(n) => n.to_string(),
        other => py_dump(other, false, true),
    }
}

fn is_true(v: Option<&Value>) -> bool {
    v == Some(&Value::Bool(true))
}

fn is_false(v: Option<&Value>) -> bool {
    v == Some(&Value::Bool(false))
}

fn count(v: Option<&Value>) -> i64 {
    match v {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse::<i64>().unwrap_or(0),
        _ => 0,
    }
}

/// Python `json.dumps` with configurable `sort_keys`/`ensure_ascii` (the wire
/// uses `", "` / `": "` separators, so separator bytes matter).
fn py_dump(v: &Value, sort_keys: bool, ensure_ascii: bool) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => py_quote(s, ensure_ascii),
        Value::Array(a) => format!(
            "[{}]",
            a.iter()
                .map(|item| py_dump(item, sort_keys, ensure_ascii))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Object(m) => {
            let mut entries: Vec<(&String, &Value)> = m.iter().collect();
            if sort_keys {
                entries.sort_by(|a, b| a.0.cmp(b.0));
            }
            let parts: Vec<String> = entries
                .into_iter()
                .map(|(k, value)| {
                    format!(
                        "{}: {}",
                        py_quote(k, ensure_ascii),
                        py_dump(value, sort_keys, ensure_ascii)
                    )
                })
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
    }
}

fn py_quote(s: &str, ensure_ascii: bool) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c if ensure_ascii && (c as u32) > 0x7f => {
                for u in c.encode_utf16(&mut [0u16; 2]) {
                    out.push_str(&format!("\\u{:04x}", u));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

// ---------------------------------------------------------------------------
// Finish reasons, model/version helpers, thinking config.
// ---------------------------------------------------------------------------

/// `_FINISH_REASON_MAP` from `gemini_native_adapter.py` with the shared default
/// of `"stop"` for unknown/empty reasons.
pub fn map_finish_reason(status: Option<&str>) -> String {
    match status.unwrap_or("").to_ascii_uppercase().as_str() {
        "STOP" | "OTHER" => "stop",
        "MAX_TOKENS" | "CONTINUATION" => "length",
        "SAFETY" | "RECITATION" => "content_filter",
        _ => "stop",
    }
    .to_string()
}

fn bare_model(model: &str) -> String {
    let lower = model.trim().to_ascii_lowercase();
    for prefix in ["google/", "gemini/"] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            return if rest.trim().is_empty() {
                lower.clone()
            } else {
                rest.trim().to_string()
            };
        }
    }
    lower
}

fn gemini_version(model: &str) -> (i64, i64) {
    let bare = bare_model(model);
    let Some(rest) = bare.strip_prefix("gemini-") else {
        return (0, 0);
    };
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return (0, 0);
    }
    let major = digits.parse::<i64>().unwrap_or(0);
    let minor = rest[digits.len()..]
        .strip_prefix('.')
        .map(|tail| {
            let m: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
            m.parse::<i64>().unwrap_or(0)
        })
        .unwrap_or(0);
    (major, minor)
}

fn uses_thinking_level(model: &str) -> bool {
    let bare = bare_model(model);
    (bare.starts_with("gemini-") && bare.ends_with("-latest")) || gemini_version(&bare) >= (3, 0)
}

fn clamp_effort(effort: &str, supported: &[&str]) -> String {
    let requested = effort.trim().to_ascii_lowercase();
    let ladder: Vec<&str> = supported
        .iter()
        .copied()
        .filter(|level| EFFORT_LADDER.contains(level))
        .collect();
    if requested.is_empty() || ladder.is_empty() || ladder.contains(&requested.as_str()) {
        return effort.to_string();
    }
    if !EFFORT_LADDER.contains(&requested.as_str()) {
        return effort.to_string();
    }
    let candidates: Vec<&str> = ladder
        .into_iter()
        .filter(|level| *level != "none")
        .collect();
    if candidates.is_empty() {
        return effort.to_string();
    }
    let position = |level: &str| EFFORT_LADDER.iter().position(|l| *l == level).unwrap_or(0);
    let idx = position(&requested);
    let below: Vec<&str> = candidates
        .iter()
        .copied()
        .filter(|l| position(l) < idx)
        .collect();
    below
        .into_iter()
        .max_by_key(|l| position(l))
        .or_else(|| candidates.into_iter().min_by_key(|l| position(l)))
        .unwrap_or("low")
        .to_string()
}

/// `_build_gemini_thinking_config` from `agent/transports/chat_completions.py`.
fn build_thinking_config(model: &str, reasoning_config: Option<&Value>) -> Option<Value> {
    let config = as_object(reasoning_config?)?;
    let normalized = bare_model(model);
    if !normalized.starts_with("gemini") {
        return None;
    }
    let effort_raw = config.get("effort").filter(|v| !is_falsey(v));
    let effort = effort_raw
        .map(py_str)
        .unwrap_or_else(|| "medium".to_string())
        .trim()
        .to_ascii_lowercase();
    let disabled = is_false(config.get("enabled")) || effort == "none";

    if normalized.starts_with("gemini-4") {
        let level = if disabled {
            "low".to_string()
        } else {
            clamp_effort(&effort, &GEMINI4_LEVELS)
        };
        let level = if GEMINI4_LEVELS.contains(&level.as_str()) {
            level
        } else {
            "medium".to_string()
        };
        return Some(json!({"includeThoughts": !disabled, "thinkingLevel": level}));
    }

    if disabled {
        let mut out = Map::new();
        out.insert("includeThoughts".to_string(), Value::Bool(false));
        if normalized.starts_with("gemini-2.5-") {
            out.insert("thinkingBudget".to_string(), json!(0));
        } else if uses_thinking_level(&normalized) {
            out.insert(
                "thinkingLevel".to_string(),
                Value::String("low".to_string()),
            );
        }
        return Some(Value::Object(out));
    }

    if normalized.starts_with("gemini-2.5-") {
        return Some(json!({"includeThoughts": true}));
    }
    let effort = if EFFORT_LADDER.contains(&effort.as_str()) {
        effort
    } else {
        "medium".to_string()
    };
    if uses_thinking_level(&normalized) {
        let level = if normalized.contains("pro") {
            if HIGH_EFFORTS.contains(&effort.as_str()) {
                "high"
            } else {
                "low"
            }
        } else if effort == "minimal" || effort == "low" {
            "low"
        } else if HIGH_EFFORTS.contains(&effort.as_str()) {
            "high"
        } else {
            "medium"
        };
        return Some(json!({"includeThoughts": true, "thinkingLevel": level}));
    }
    Some(json!({"includeThoughts": true}))
}

fn is_falsey(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Bool(b) => !b,
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(m) => m.is_empty(),
        Value::Number(n) => n.as_i64() == Some(0),
    }
}

// ---------------------------------------------------------------------------
// Tool schemas (OpenAPI-subset sanitizer, mirrors agent/gemini_schema.py).
// ---------------------------------------------------------------------------

fn schema_key_allowed(key: &str) -> bool {
    SCHEMA_KEYS.contains(&key) || SCHEMA_EXTRA_KEYS.contains(&key)
}

fn stringify_enum_value(v: &Value) -> Option<Value> {
    match v {
        Value::String(s) => Some(Value::String(s.clone())),
        Value::Bool(b) => Some(Value::String(b.to_string())),
        Value::Number(n) => n
            .as_f64()
            .filter(|f| f.is_finite())
            .map(|_| Value::String(n.to_string())),
        _ => None,
    }
}

fn normalize_type_array(types: &[Value], out: &mut Map<String, Value>) {
    let has_null = types.iter().any(|t| str_of(t) == Some("null"));
    let non_null: Vec<String> = types
        .iter()
        .filter_map(str_of)
        .filter(|t| *t != "null")
        .map(str::to_string)
        .collect();
    if non_null.is_empty() {
        out.insert(
            "type".to_string(),
            Value::String(if has_null { "null" } else { "object" }.to_string()),
        );
        return;
    }
    if non_null.len() == 1 {
        out.insert("type".to_string(), Value::String(non_null[0].clone()));
    } else {
        out.insert(
            "anyOf".to_string(),
            Value::Array(non_null.into_iter().map(|t| json!({"type": t})).collect()),
        );
    }
    if has_null && !out.contains_key("nullable") {
        out.insert("nullable".to_string(), Value::Bool(true));
    }
}

fn sanitize_schema(schema: &Value) -> Map<String, Value> {
    let Some(input) = as_object(schema) else {
        return Map::new();
    };
    let mut cleaned = Map::new();
    let mut type_array: Option<Vec<Value>> = None;
    for (key, value) in input {
        if !schema_key_allowed(key) {
            continue;
        }
        if key == "type" {
            if let Some(types) = value.as_array() {
                type_array = Some(types.clone());
            } else {
                cleaned.insert(key.clone(), value.clone());
            }
            continue;
        }
        match key.as_str() {
            "properties" => {
                if let Some(props) = as_object(value) {
                    let mut out = Map::new();
                    for (name, sub) in props {
                        if !name.is_empty() {
                            out.insert(name.clone(), Value::Object(sanitize_schema(sub)));
                        }
                    }
                    cleaned.insert(key.clone(), Value::Object(out));
                }
            }
            "items" => {
                cleaned.insert(key.clone(), Value::Object(sanitize_schema(value)));
            }
            "anyOf" => {
                if let Some(items) = value.as_array() {
                    cleaned.insert(
                        key.clone(),
                        Value::Array(
                            items
                                .iter()
                                .filter(|item| as_object(item).is_some())
                                .map(|item| Value::Object(sanitize_schema(item)))
                                .collect(),
                        ),
                    );
                }
            }
            _ => {
                cleaned.insert(key.clone(), value.clone());
            }
        }
    }
    let had_type_array = type_array.is_some();
    if let Some(ref types) = type_array {
        normalize_type_array(types, &mut cleaned);
    }
    let cleaned_view = Value::Object(cleaned.clone());
    let enum_eligible = had_type_array
        || matches!(
            obj_get(&cleaned_view, "type").and_then(str_of),
            Some("integer" | "number" | "boolean")
        );
    if enum_eligible {
        if let Some(items) = cleaned.get("enum").and_then(Value::as_array) {
            let mut seen = Vec::new();
            let strings: Vec<Value> = items
                .iter()
                .filter_map(stringify_enum_value)
                .filter(|v| {
                    let key = py_dump(v, false, true);
                    if seen.contains(&key) {
                        false
                    } else {
                        seen.push(key);
                        true
                    }
                })
                .collect();
            if strings.is_empty() {
                cleaned.remove("enum");
            } else {
                cleaned.insert("enum".to_string(), Value::Array(strings));
            }
        }
    }
    if let Some(required) = cleaned.get("required").and_then(Value::as_array) {
        let cleaned_view = Value::Object(cleaned.clone());
        let props = obj_get(&cleaned_view, "properties").and_then(as_object);
        let prop_names: Vec<&str> = props
            .map(|m| m.keys().map(String::as_str).collect())
            .unwrap_or_default();
        let valid: Vec<&str> = required
            .iter()
            .filter_map(str_of)
            .filter(|name| prop_names.contains(name))
            .collect();
        if valid.is_empty() {
            cleaned.remove("required");
        } else if valid.len() != required.len() {
            cleaned.insert(
                "required".to_string(),
                Value::Array(
                    valid
                        .into_iter()
                        .map(|n| Value::String(n.to_string()))
                        .collect(),
                ),
            );
        }
    }
    cleaned
}

fn sanitize_tool_parameters(parameters: &Value) -> Value {
    let cleaned = sanitize_schema(parameters);
    if cleaned.is_empty() {
        json!({"type": "object", "properties": {}})
    } else {
        Value::Object(cleaned)
    }
}

/// Mirror of `_translate_tools_to_gemini` (legacy `parameters` subset).
pub fn convert_tools(tools: &[Value]) -> Vec<Value> {
    let mut declarations = Vec::new();
    for item in tools {
        let Some(fn_obj) = obj_get(item, "function").filter(|v| as_object(v).is_some()) else {
            continue;
        };
        let Some(name) = nonblank(obj_get(fn_obj, "name")) else {
            continue;
        };
        let mut decl = Map::new();
        decl.insert("name".to_string(), Value::String(name.to_string()));
        if let Some(description) = nonblank(obj_get(fn_obj, "description")) {
            decl.insert(
                "description".to_string(),
                Value::String(description.to_string()),
            );
        }
        if let Some(parameters) = obj_get(fn_obj, "parameters").filter(|v| as_object(v).is_some()) {
            decl.insert(
                "parameters".to_string(),
                sanitize_tool_parameters(parameters),
            );
        }
        declarations.push(Value::Object(decl));
    }
    if declarations.is_empty() {
        Vec::new()
    } else {
        vec![json!({"functionDeclarations": declarations})]
    }
}

// ---------------------------------------------------------------------------
// Message conversion (chat history -> native contents).
// ---------------------------------------------------------------------------

fn text_of(item: &Value) -> Option<&str> {
    if let Some(m) = as_object(item) {
        if nonblank(m.get("type")) == Some("text") {
            return str_of(m.get("text").unwrap_or(&Value::Null));
        }
        return None;
    }
    str_of(item)
}

fn coerce_content_to_text(content: &Value) -> String {
    match content {
        Value::Null => String::new(),
        Value::Array(items) => items
            .iter()
            .filter_map(text_of)
            .collect::<Vec<_>>()
            .join("\n"),
        other => py_str(other),
    }
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = 0u32;
    let mut bits = 0u32;
    let mut padded = false;
    for b in s.bytes() {
        if b == b'=' {
            padded = true;
            continue;
        }
        if padded {
            return None;
        }
        let value = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32;
        buf = (buf << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1u32 << bits) - 1;
        }
    }
    Some(out)
}

fn b64_encode(bytes: &[u8]) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i + 3 <= bytes.len() {
        let n = ((bytes[i] as u32) << 16) | ((bytes[i + 1] as u32) << 8) | bytes[i + 2] as u32;
        for shift in [18, 12, 6, 0] {
            out.push(B64[((n >> shift) & 63) as usize] as char);
        }
        i += 3;
    }
    let remaining = bytes.len() - i;
    if remaining == 1 {
        let n = (bytes[i] as u32) << 16;
        out.push(B64[((n >> 18) & 63) as usize] as char);
        out.push(B64[((n >> 12) & 63) as usize] as char);
        out.push_str("==");
    } else if remaining == 2 {
        let n = ((bytes[i] as u32) << 16) | ((bytes[i + 1] as u32) << 8);
        for shift in [18, 12, 6] {
            out.push(B64[((n >> shift) & 63) as usize] as char);
        }
        out.push('=');
    }
    out
}

fn inline_data_part(item: &Value) -> Option<Value> {
    if nonblank(obj_get(item, "type")) != Some("image_url") {
        return None;
    }
    let url = str_of(
        obj_get(obj_get(item, "image_url").unwrap_or(&Value::Null), "url").unwrap_or(&Value::Null),
    )?;
    let data_url = url.strip_prefix("data:")?;
    let (header, encoded) = data_url.split_once(',')?;
    let mime = header
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if !IMAGE_MIMES.contains(&mime.as_str()) {
        return None;
    }
    let data = b64_encode(&b64_decode(encoded)?);
    Some(json!({"inlineData": {"mimeType": mime, "data": data}}))
}

fn extract_multimodal_parts(content: &Value) -> Vec<Value> {
    match content {
        Value::Array(items) => items
            .iter()
            .filter_map(|item| {
                if let Some(text) = text_of(item) {
                    if !text.is_empty() || str_of(item).is_some() {
                        return Some(json!({"text": text}));
                    }
                }
                inline_data_part(item)
            })
            .collect(),
        other => {
            let text = coerce_content_to_text(other);
            if text.is_empty() {
                Vec::new()
            } else {
                vec![json!({"text": text})]
            }
        }
    }
}

fn tool_call_extra_signature(tool_call: &Value) -> Option<String> {
    let extra = obj_get(tool_call, "extra_content").filter(|v| as_object(v).is_some())?;
    let mut sig = obj_get(extra, "google").or_else(|| obj_get(extra, "thought_signature"))?;
    if as_object(sig).is_some() {
        sig = obj_get(sig, "thought_signature")
            .or_else(|| obj_get(sig, "thoughtSignature"))
            .unwrap_or(&Value::Null);
    }
    nonblank(Some(sig)).map(str::to_string)
}

fn tool_call_id(tool_call: &Value) -> String {
    obj_get(tool_call, "id")
        .or_else(|| obj_get(tool_call, "call_id"))
        .map(py_str)
        .unwrap_or_default()
}

fn parse_json_object(raw: &str) -> Option<Map<String, Value>> {
    let trimmed = raw.trim();
    if !trimmed.starts_with(['{', '[']) {
        return None;
    }
    serde_json::from_str::<Value>(trimmed)
        .ok()
        .and_then(|v| as_object(&v).cloned())
}

fn tool_call_to_part(tool_call: &Value, include_ids: bool) -> Value {
    let fn_obj = obj_get(tool_call, "function").unwrap_or(&Value::Null);
    let name = str_of(obj_get(fn_obj, "name").unwrap_or(&Value::Null)).unwrap_or("");
    let args_raw = obj_get(fn_obj, "arguments").unwrap_or(&Value::Null);
    let args = match args_raw {
        Value::String(s) => parse_json_object(s).map(Value::Object).unwrap_or_else(|| {
            if s.is_empty() {
                json!({})
            } else {
                json!({"_raw": s})
            }
        }),
        Value::Object(_) => args_raw.clone(),
        Value::Null => json!({}),
        other => json!({"_value": py_str(other)}),
    };
    let mut call = Map::new();
    call.insert("name".to_string(), Value::String(name.to_string()));
    call.insert("args".to_string(), args);
    if include_ids {
        let id = tool_call_id(tool_call);
        if !id.is_empty() {
            call.insert("id".to_string(), Value::String(id));
        }
    }
    let mut part = Map::new();
    part.insert("functionCall".to_string(), Value::Object(call));
    part.insert(
        "thoughtSignature".to_string(),
        Value::String(
            tool_call_extra_signature(tool_call).unwrap_or_else(|| SKIP_SIGNATURE.to_string()),
        ),
    );
    Value::Object(part)
}

fn looks_like_json_schema(node: &Value) -> bool {
    match node {
        Value::Object(m) => m.iter().any(|(key, value)| {
            (key == "$ref" && str_of(value).is_some_and(|s| s.starts_with("#/")))
                || looks_like_json_schema(value)
        }),
        Value::Array(items) => items.iter().any(looks_like_json_schema),
        _ => false,
    }
}

fn tool_result_part(
    message: &Value,
    names: &BTreeMap<String, String>,
    include_ids: bool,
    is_gemini3: bool,
) -> Value {
    let call_id = obj_get(message, "tool_call_id")
        .filter(|v| !is_falsey(v))
        .map(py_str)
        .unwrap_or_default();
    let name = names
        .get(&call_id)
        .cloned()
        .or_else(|| nonblank(obj_get(message, "name")).map(str::to_string))
        .unwrap_or(call_id.clone());
    let name = if name.is_empty() {
        "tool".to_string()
    } else {
        name
    };
    let raw_content = obj_get(message, "content").unwrap_or(&Value::Null);
    let content = coerce_content_to_text(raw_content);
    let parsed = parse_json_object(&content);
    let structured = parsed.as_ref().and_then(|m| {
        let object = Value::Object(m.clone());
        (!looks_like_json_schema(&object)).then_some(object)
    });
    let mut response = Map::new();
    response.insert("name".to_string(), Value::String(name));
    match structured {
        Some(object) => {
            response.insert("response".to_string(), object);
        }
        None => {
            response.insert("response".to_string(), json!({"output": content}));
        }
    }
    if include_ids && !call_id.is_empty() {
        response.insert("id".to_string(), Value::String(call_id));
    }
    if is_gemini3 {
        let images: Vec<Value> = extract_multimodal_parts(raw_content)
            .into_iter()
            .filter(|part| obj_get(part, "inlineData").is_some())
            .collect();
        if !images.is_empty() {
            response.insert("parts".to_string(), Value::Array(images));
        }
    }
    json!({"functionResponse": response})
}

fn has_function_response(content: &Value) -> bool {
    obj_get(content, "parts")
        .and_then(Value::as_array)
        .is_some_and(|parts| {
            parts
                .iter()
                .any(|part| obj_get(part, "functionResponse").is_some())
        })
}

fn merge_alternating(contents: Vec<Value>) -> Vec<Value> {
    let mut merged: Vec<Value> = Vec::new();
    for content in contents {
        let same_role = merged
            .last()
            .is_some_and(|prev| obj_get(prev, "role") == obj_get(&content, "role"));
        let same_role = if same_role
            && obj_get(&content, "role") == Some(&Value::String("user".to_string()))
            && has_function_response(merged.last().unwrap_or(&Value::Null))
                != has_function_response(&content)
        {
            merged.push(json!({"role": "model", "parts": [{"text": INTERRUPTED_PLACEHOLDER}]}));
            false
        } else {
            same_role
        };
        if same_role {
            if let (Some(prev), Some(parts)) = (
                merged.last_mut(),
                obj_get(&content, "parts").and_then(Value::as_array),
            ) {
                if let Some(prev_parts) = obj_get(prev, "parts").and_then(Value::as_array).cloned()
                {
                    let mut combined = prev_parts;
                    combined.extend(parts.iter().cloned());
                    if let Value::Object(map) = prev {
                        map.insert("parts".to_string(), Value::Array(combined));
                    }
                }
            }
        } else {
            merged.push(content);
        }
    }
    merged
}

/// Mirror of `_build_gemini_contents`: `(contents, system_instruction)`.
pub fn convert_messages(
    messages: &[Value],
    include_ids: bool,
    is_gemini3: bool,
) -> (Vec<Value>, Option<Value>) {
    let mut system_parts: Vec<String> = Vec::new();
    let mut contents: Vec<Value> = Vec::new();
    let mut names: BTreeMap<String, String> = BTreeMap::new();
    for msg in messages {
        if as_object(msg).is_none() {
            continue;
        }
        let role = nonblank(obj_get(msg, "role")).unwrap_or("user").to_string();
        if role == "system" {
            system_parts.push(coerce_content_to_text(
                obj_get(msg, "content").unwrap_or(&Value::Null),
            ));
            continue;
        }
        if role == "tool" || role == "function" {
            contents.push(json!({
                "role": "user",
                "parts": [tool_result_part(msg, &names, include_ids, is_gemini3)],
            }));
            continue;
        }
        let mut parts = extract_multimodal_parts(obj_get(msg, "content").unwrap_or(&Value::Null));
        if let Some(tool_calls) = obj_get(msg, "tool_calls").and_then(Value::as_array) {
            for tool_call in tool_calls.iter().filter(|tc| as_object(tc).is_some()) {
                let name = str_of(
                    obj_get(
                        obj_get(tool_call, "function").unwrap_or(&Value::Null),
                        "name",
                    )
                    .unwrap_or(&Value::Null),
                )
                .unwrap_or("");
                let id = tool_call_id(tool_call);
                if !id.is_empty() && !name.is_empty() {
                    names.insert(id, name.to_string());
                }
                parts.push(tool_call_to_part(tool_call, include_ids));
            }
        }
        if role == "assistant" {
            if let Some(sig) = tool_call_extra_signature(msg) {
                if let Some(last) = parts.last_mut() {
                    if obj_get(last, "functionCall").is_none() {
                        if let Value::Object(map) = last {
                            map.insert("thoughtSignature".to_string(), Value::String(sig));
                        }
                    }
                }
            }
        }
        if !parts.is_empty() {
            contents.push(json!({
                "role": if role == "assistant" { "model" } else { "user" },
                "parts": parts,
            }));
        }
    }
    let joined = system_parts
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string();
    let system = if joined.is_empty() {
        None
    } else {
        Some(json!({"role": "system", "parts": [{"text": joined}]}))
    };
    (merge_alternating(contents), system)
}

// ---------------------------------------------------------------------------
// Response normalization.
// ---------------------------------------------------------------------------

fn text_part_signature(part: &Value) -> Option<String> {
    if obj_get(part, "functionCall").is_some() {
        return None;
    }
    nonblank(obj_get(part, "thoughtSignature")).map(str::to_string)
}

fn extra_from_signature(sig: Option<&str>) -> Option<Value> {
    sig.filter(|s| !s.is_empty())
        .map(|s| json!({"google": {"thought_signature": s}}))
}

fn call_arguments(fc: &Value) -> String {
    let args = obj_get(fc, "args").unwrap_or(&Value::Null);
    let value = if as_object(args).is_some() || args.is_array() {
        args.clone()
    } else {
        json!({})
    };
    py_dump(&value, false, false)
}

/// `raise_on_prompt_block` as a total predicate: any non-empty `blockReason`.
pub fn prompt_feedback_blocked(raw: &Value) -> bool {
    let feedback = obj_get(raw, "promptFeedback").filter(|v| as_object(v).is_some());
    feedback
        .and_then(|f| obj_get(f, "blockReason"))
        .is_some_and(|reason| match reason {
            Value::Null => false,
            Value::Bool(b) => *b,
            Value::String(s) => !s.is_empty(),
            Value::Array(a) => !a.is_empty(),
            Value::Object(m) => !m.is_empty(),
            Value::Number(n) => n.as_i64() != Some(0),
        })
}

/// Mirror of `translate_gemini_response` projected to the shared normalized shape.
pub fn normalize_response(raw: &Value) -> GeminiNormalized {
    let candidates = obj_get(raw, "candidates").and_then(Value::as_array);
    let cand = candidates
        .and_then(|items| items.first())
        .filter(|item| as_object(item).is_some())
        .or_else(|| Some(&Value::Null));
    let cand = if cand.is_some_and(|c| as_object(c).is_some()) {
        cand
    } else {
        None
    };
    let parts = cand
        .and_then(|c| obj_get(c, "content"))
        .and_then(|c| obj_get(c, "parts"))
        .and_then(Value::as_array);

    let mut visible: Vec<String> = Vec::new();
    let mut thinking: Vec<String> = Vec::new();
    let mut tool_calls: Vec<Value> = Vec::new();
    let mut text_signature: Option<String> = None;
    for (index, part) in parts.into_iter().flatten().enumerate() {
        if as_object(part).is_none() {
            continue;
        }
        if let Some(text) = str_of(obj_get(part, "text").unwrap_or(&Value::Null)) {
            if is_true(obj_get(part, "thought")) {
                thinking.push(text.to_string());
            } else {
                visible.push(text.to_string());
                text_signature = text_part_signature(part).or(text_signature);
            }
            continue;
        }
        let fc = obj_get(part, "functionCall").filter(|v| as_object(v).is_some());
        if let Some(fc) = fc {
            if nonblank(obj_get(fc, "name")).is_some() {
                let id = nonblank(obj_get(fc, "id"))
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("call_{index:012x}"));
                let name = str_of(obj_get(fc, "name").unwrap_or(&Value::Null)).unwrap_or("");
                let sig = str_of(obj_get(part, "thoughtSignature").unwrap_or(&Value::Null));
                tool_calls.push(json!({
                    "id": id,
                    "name": name,
                    "arguments": call_arguments(fc),
                    "provider_data": extra_from_signature(sig),
                }));
            }
        }
    }

    let mapped = map_finish_reason(
        cand.and_then(|c| obj_get(c, "finishReason"))
            .and_then(Value::as_str),
    );
    let finish_reason = if !tool_calls.is_empty() && mapped == "stop" {
        "tool_calls".to_string()
    } else {
        mapped
    };
    let content = if !visible.is_empty() {
        Some(visible.concat())
    } else if candidates.is_none() {
        Some(String::new())
    } else {
        None
    };
    GeminiNormalized {
        content,
        tool_calls: if tool_calls.is_empty() {
            None
        } else {
            Some(tool_calls)
        },
        finish_reason,
        reasoning: if thinking.is_empty() {
            None
        } else {
            Some(thinking.concat())
        },
        provider_data: extra_from_signature(text_signature.as_deref()),
    }
}

// ---------------------------------------------------------------------------
// Native stream translation.
// ---------------------------------------------------------------------------

fn slot_key_for_call(fc: &Value) -> Option<String> {
    let id = nonblank(obj_get(fc, "id"))?;
    Some(py_dump(&json!({"provider_call_id": id}), true, false))
}

fn slot_key_for_part(index: usize, name: &str, signature: &str) -> String {
    py_dump(
        &json!({"part_index": index, "name": name, "thought_signature": signature}),
        true,
        false,
    )
}

fn resolve_slot(
    state: &mut GeminiStreamState,
    fc: &Value,
    part: &Value,
    index: usize,
    name: &str,
    args: &str,
) -> (String, Option<ToolSlot>) {
    if let Some(key) = slot_key_for_call(fc) {
        let slot = state.indices.get(&key).cloned();
        return (key, slot);
    }
    let signature = str_of(obj_get(part, "thoughtSignature").unwrap_or(&Value::Null)).unwrap_or("");
    let key = slot_key_for_part(index, name, signature);
    if let Some(slot) = state.indices.get(&key) {
        if args.starts_with(&slot.last_arguments) {
            return (key, Some(slot.clone()));
        }
    } else {
        return (key, None);
    }
    let prefix = format!("{key}#");
    for (other_key, slot) in &state.indices {
        if other_key.starts_with(&prefix) && args.starts_with(&slot.last_arguments) {
            return (other_key.clone(), Some(slot.clone()));
        }
    }
    (format!("{prefix}{}", state.indices.len()), None)
}

fn usage_from_metadata(meta: &Value) -> Option<Value> {
    as_object(meta)?;
    let thoughts = count(obj_get(meta, "thoughtsTokenCount"));
    let mut out = Map::new();
    out.insert(
        "prompt_tokens".to_string(),
        json!(count(obj_get(meta, "promptTokenCount"))),
    );
    out.insert(
        "completion_tokens".to_string(),
        json!(count(obj_get(meta, "candidatesTokenCount")) + thoughts),
    );
    out.insert(
        "total_tokens".to_string(),
        json!(count(obj_get(meta, "totalTokenCount"))),
    );
    out.insert(
        "prompt_tokens_details".to_string(),
        json!({"cached_tokens": count(obj_get(meta, "cachedContentTokenCount"))}),
    );
    out.insert(
        "completion_tokens_details".to_string(),
        json!({"reasoning_tokens": thoughts}),
    );
    if obj_get(meta, "initialPromptTokenCount").is_some() {
        out.insert(
            "initial_prompt_tokens".to_string(),
            json!(count(obj_get(meta, "initialPromptTokenCount"))),
        );
        out.insert(
            "initial_cached_tokens".to_string(),
            json!(count(obj_get(meta, "initialCachedContentTokenCount"))),
        );
    }
    Some(Value::Object(out))
}

/// Mirror of native `translate_stream_event`: one event -> projected deltas.
/// A blocked prompt yields no deltas (Python raises; the codec stays total).
pub fn translate_stream_event(raw: &Value, state: &mut GeminiStreamState) -> Vec<StreamDelta> {
    if prompt_feedback_blocked(raw) {
        return Vec::new();
    }
    let Some(candidates) = obj_get(raw, "candidates").and_then(Value::as_array) else {
        return Vec::new();
    };
    let Some(cand) = candidates.first().filter(|c| as_object(c).is_some()) else {
        return Vec::new();
    };
    let parts = obj_get(cand, "content")
        .and_then(|c| obj_get(c, "parts"))
        .and_then(Value::as_array);
    let mut deltas: Vec<StreamDelta> = Vec::new();
    for (index, part) in parts.into_iter().flatten().enumerate() {
        if as_object(part).is_none() {
            continue;
        }
        let text = str_of(obj_get(part, "text").unwrap_or(&Value::Null));
        if is_true(obj_get(part, "thought")) {
            deltas.push(StreamDelta {
                reasoning: text.filter(|s| !s.is_empty()).map(str::to_string),
                ..StreamDelta::default()
            });
            continue;
        }
        if let Some(text) = text.filter(|s| !s.is_empty()) {
            deltas.push(StreamDelta {
                content: Some(text.to_string()),
                ..StreamDelta::default()
            });
        }
        if let Some(sig) = text_part_signature(part) {
            deltas.push(StreamDelta {
                text_signature: Some(sig),
                ..StreamDelta::default()
            });
        }
        let fc = obj_get(part, "functionCall").filter(|v| as_object(v).is_some());
        if let Some(fc) = fc {
            if nonblank(obj_get(fc, "name")).is_none() {
                continue;
            }
            let name = str_of(obj_get(fc, "name").unwrap_or(&Value::Null)).unwrap_or("");
            let args_value = obj_get(fc, "args").unwrap_or(&Value::Null);
            let args_value = if as_object(args_value).is_some() || args_value.is_array() {
                args_value.clone()
            } else {
                json!({})
            };
            let args_str = py_dump(&args_value, true, false);
            let (key, slot) = resolve_slot(state, fc, part, index, name, &args_str);
            let slot = match slot {
                Some(slot) => slot,
                None => {
                    let slot = ToolSlot {
                        index: state.indices.len(),
                        id: nonblank(obj_get(fc, "id"))
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("call_{index:012x}")),
                        last_arguments: String::new(),
                    };
                    state.indices.insert(key, slot.clone());
                    slot
                }
            };
            let suffix = args_str
                .strip_prefix(&slot.last_arguments)
                .unwrap_or(&args_str)
                .to_string();
            if let Some(slot_mut) = state
                .indices
                .iter_mut()
                .find(|(_, s)| s.index == slot.index)
            {
                slot_mut.1.last_arguments = args_str.clone();
            }
            deltas.push(StreamDelta {
                tool_calls: Some(vec![json!({
                    "index": slot.index,
                    "id": slot.id,
                    "name": name,
                    "arguments": suffix,
                    "extra_content": extra_from_signature(
                        str_of(obj_get(part, "thoughtSignature").unwrap_or(&Value::Null))
                    ),
                })]),
                ..StreamDelta::default()
            });
        }
    }
    if let Some(raw_finish) = nonblank(obj_get(cand, "finishReason")) {
        let mapped = map_finish_reason(Some(raw_finish));
        let finish = if !state.indices.is_empty() && mapped == "stop" {
            "tool_calls".to_string()
        } else {
            mapped
        };
        deltas.push(StreamDelta {
            finish_reason: Some(finish),
            usage: usage_from_metadata(obj_get(raw, "usageMetadata").unwrap_or(&Value::Null)),
            ..StreamDelta::default()
        });
    }
    deltas
}

// ---------------------------------------------------------------------------
// Request assembly.
// ---------------------------------------------------------------------------

/// Mirror of `build_gemini_request` with `reasoning_config` projected to
/// `thinking_config` exactly as the profile does (`tool_choice`, temperature,
/// top_p, stop and response_format are not parameters of this pure slice).
pub fn build_request(
    model: &str,
    messages: &[Value],
    tools: Option<&[Value]>,
    reasoning_config: Option<&Value>,
) -> Value {
    let thinking = build_thinking_config(model, reasoning_config);
    let gemini3 = gemini_version(model) >= (3, 0);
    let (contents, system) = convert_messages(messages, gemini3, gemini3);
    let mut request = Map::new();
    request.insert("contents".to_string(), Value::Array(contents));
    if let Some(system) = system {
        request.insert("systemInstruction".to_string(), system);
    }
    if let Some(tools) = tools {
        let converted = convert_tools(tools);
        if !converted.is_empty() {
            request.insert("tools".to_string(), Value::Array(converted));
        }
    }
    let mut generation = Map::new();
    generation.insert(
        "maxOutputTokens".to_string(),
        json!(DEFAULT_MAX_OUTPUT_TOKENS),
    );
    if let Some(thinking) = thinking {
        let normalized = normalize_thinking_config(&thinking);
        if let Some(normalized) = normalized {
            generation.insert("thinkingConfig".to_string(), normalized);
        }
    }
    request.insert("generationConfig".to_string(), Value::Object(generation));
    Value::Object(request)
}

fn normalize_thinking_config(config: &Value) -> Option<Value> {
    let input = as_object(config)?;
    let mut out = Map::new();
    if let Some(budget) = input
        .get("thinkingBudget")
        .or_else(|| input.get("thinking_budget"))
    {
        if let Some(n) = budget
            .as_i64()
            .or_else(|| budget.as_f64().map(|f| f as i64))
        {
            out.insert("thinkingBudget".to_string(), json!(n));
        }
    }
    if let Some(include) = input
        .get("includeThoughts")
        .or_else(|| input.get("include_thoughts"))
    {
        if let Some(b) = include.as_bool() {
            out.insert("includeThoughts".to_string(), Value::Bool(b));
        }
    }
    if let Some(level) = input
        .get("thinkingLevel")
        .or_else(|| input.get("thinking_level"))
    {
        if let Some(level) = nonblank(Some(level)) {
            out.insert(
                "thinkingLevel".to_string(),
                Value::String(level.to_ascii_lowercase()),
            );
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(Value::Object(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finish_reason_mapping() {
        assert_eq!(map_finish_reason(Some("MAX_TOKENS")), "length");
        assert_eq!(map_finish_reason(Some("safety")), "content_filter");
        assert_eq!(map_finish_reason(Some("other")), "stop");
        assert_eq!(map_finish_reason(None), "stop");
    }

    #[test]
    fn prompt_block_predicate() {
        assert!(prompt_feedback_blocked(
            &json!({"promptFeedback": {"blockReason": "SAFETY"}})
        ));
        assert!(!prompt_feedback_blocked(&json!({"promptFeedback": {}})));
    }

    #[test]
    fn empty_tools_are_empty() {
        assert!(convert_tools(&[]).is_empty());
    }
}
