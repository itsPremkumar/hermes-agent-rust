//! Anthropic Messages wire codec — F3.7.
//!
//! Pure, deterministic request/response conversion for `api_mode="anthropic_messages"`.
//! Mirrors `agent/transports/anthropic.py`, `agent/anthropic_message_convert.py` and the
//! request-assembly part of `agent/anthropic_adapter.py`. No I/O, no credentials, no clock:
//! endpoint-derived thinking policy is injected by the caller (`ThinkingRoute`), exactly as
//! the other `hermes_providers` modules inject env/time facts. Byte-parity is enforced by
//! `tests/anthropic_codec_parity.rs` against fixtures recorded from the pinned Python.
//!
//! Deferred to later F3 waves (tracked in the §17.5 ledger): screenshot eviction on
//! many-image requests, OAuth/Claude-Code identity transforms, SDK client construction,
//! streaming and retries.

#![forbid(unsafe_code)]

use serde_json::{Map, Value, json};

const EMPTY: &str = "(empty)";
const EMPTY_MESSAGE: &str = "(empty message)";
const EMPTY_NO_OUTPUT: &str = "(no output)";
const EMPTY_TOOL_REMOVED: &str = "(tool call removed)";
const EMPTY_TOOL_RESULT_REMOVED: &str = "(tool result removed)";
const BEDROCK_PREFIXES: [&str; 12] = [
    "global.",
    "us.",
    "eu.",
    "apac.",
    "ap.",
    "au.",
    "jp.",
    "ca.",
    "sa.",
    "me.",
    "af.",
    "anthropic.",
];
const THINKING_TYPES: [&str; 2] = ["thinking", "redacted_thinking"];
const CACHEABLE_TYPES: [&str; 2] = ["text", "tool_use"];

/// Which thinking-replay contract an Anthropic Messages request follows. The Python original
/// derives this from `base_url`/`model` via `agent.anthropic_thinking_policy`; callers of this
/// pure codec pass it explicitly so no host/network facts enter the conversion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThinkingRoute {
    Native,
    Minimax,
    Kimi,
    Deepseek,
    ThirdParty,
}

impl ThinkingRoute {
    pub fn from_label(value: &str) -> Self {
        match value {
            "native" => Self::Native,
            "minimax" => Self::Minimax,
            "kimi" => Self::Kimi,
            "deepseek" => Self::Deepseek,
            _ => Self::ThirdParty,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Minimax => "minimax",
            Self::Kimi => "kimi",
            Self::Deepseek => "deepseek",
            Self::ThirdParty => "third_party",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedResponse {
    pub content: Option<String>,
    pub tool_calls: Option<Vec<Value>>,
    pub finish_reason: String,
    pub reasoning: Option<String>,
    pub provider_data: Option<Value>,
}

// ---------------------------------------------------------------------------
// Small JSON helpers (all total; no panics on malformed input).
// ---------------------------------------------------------------------------

fn as_object(v: &Value) -> Option<&Map<String, Value>> {
    if let Value::Object(m) = v {
        Some(m)
    } else {
        None
    }
}

fn as_object_mut(v: &mut Value) -> Option<&mut Map<String, Value>> {
    if let Value::Object(m) = v {
        Some(m)
    } else {
        None
    }
}

fn obj_get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    as_object(v).and_then(|m| m.get(key))
}

fn str_of(v: &Value) -> Option<&str> {
    if let Value::String(s) = v {
        Some(s.as_str())
    } else {
        None
    }
}

fn block_type(v: &Value) -> Option<&str> {
    obj_get(v, "type").and_then(str_of)
}

fn is_blank_text_block(v: &Value) -> bool {
    block_type(v) == Some("text")
        && !str_of(obj_get(v, "text").unwrap_or(&Value::Null)).is_some_and(|s| !s.trim().is_empty())
}

fn has_block_type(blocks: &[Value], types: &[&str]) -> bool {
    blocks
        .iter()
        .any(|b| block_type(b).is_some_and(|t| types.contains(&t)))
}

fn cache_control_of(v: &Value) -> Option<Value> {
    let cc = obj_get(v, "cache_control")?;
    if as_object(cc).is_some() {
        Some(cc.clone())
    } else {
        None
    }
}

fn text_block(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

fn carry_cache_control(out: &mut Map<String, Value>, src: &Value) {
    if let Some(cc) = cache_control_of(src) {
        out.insert("cache_control".to_string(), cc);
    }
}

fn apply_cache_marker(blocks: &mut [Value], cc: Option<&Value>) {
    let Some(cc) = cc else { return };
    for block in blocks.iter_mut().rev() {
        if block_type(block).is_some_and(|t| CACHEABLE_TYPES.contains(&t)) {
            let m = match block {
                Value::Object(m) => m,
                _ => continue,
            };
            m.entry("cache_control".to_string())
                .or_insert_with(|| cc.clone());
            return;
        }
    }
}

fn split_blank_text_blocks(blocks: &[Value]) -> (Vec<Value>, Option<Value>, Vec<usize>) {
    let mut kept = Vec::new();
    let mut relocated = None;
    let mut dropped = Vec::new();
    for (i, b) in blocks.iter().enumerate() {
        if is_blank_text_block(b) {
            dropped.push(i);
            if let Some(cc) = cache_control_of(b) {
                relocated = Some(cc);
            }
        } else {
            kept.push(b.clone());
        }
    }
    (kept, relocated, dropped)
}

fn parse_tool_args(raw: &Value) -> Value {
    match raw {
        Value::String(s) => serde_json::from_str(s).unwrap_or_else(|_| json!({})),
        _ => raw.clone(),
    }
}

pub fn sanitize_tool_id(id: &str) -> String {
    let cleaned: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "tool_0".to_string()
    } else {
        cleaned
    }
}

fn json_truthy(v: Option<&Value>) -> bool {
    match v {
        None => false,
        Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
        Some(Value::Number(_)) | Some(Value::Bool(true)) => true,
    }
}

/// Python `json.dumps` rendering: `", "` / `": "` separators (tool-call arguments are a JSON
/// *string* on the wire, so separator bytes matter).
pub fn py_json_dumps(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => py_quote(s),
        Value::Array(a) => format!(
            "[{}]",
            a.iter().map(py_json_dumps).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(m) => {
            let parts: Vec<String> = m
                .iter()
                .map(|(k, v)| format!("{}: {}", py_quote(k), py_json_dumps(v)))
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
    }
}

fn py_quote(s: &str) -> String {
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
            c if (c as u32) > 0x7f => {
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
// Model names, tool schemas
// ---------------------------------------------------------------------------

pub fn normalize_model_name(model: &str, preserve_dots: bool) -> String {
    let lower = model.to_ascii_lowercase();
    let mut name = if lower.starts_with("anthropic/") {
        model["anthropic/".len()..].to_string()
    } else {
        model.to_string()
    };
    let l = name.to_ascii_lowercase();
    let bedrock = BEDROCK_PREFIXES.iter().any(|p| l.starts_with(p));
    if !preserve_dots && !bedrock && (l.starts_with("claude-") || l.starts_with("anthropic/")) {
        name = name.replace('.', "-");
    }
    name
}

fn is_null_branch(v: &Value) -> bool {
    block_type(v) == Some("null")
        || as_object(v).is_some_and(|m| m.get("type") == Some(&Value::String("null".into())))
}

/// Collapse `anyOf`/`oneOf` nullable unions to the single non-null branch (`keep_nullable_hint=False`).
fn strip_nullable_unions(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut out = Map::new();
            for (k, val) in m.iter() {
                out.insert(k.clone(), strip_nullable_unions(val));
            }
            for key in ["anyOf", "oneOf"] {
                let Some(Value::Array(variants)) = out.get(key) else {
                    continue;
                };
                let non_null: Vec<Value> = variants
                    .iter()
                    .filter(|x| !is_null_branch(x))
                    .cloned()
                    .collect();
                if non_null.len() == 1 && non_null.len() != variants.len() {
                    let mut replacement = match &non_null[0] {
                        Value::Object(x) => x.clone(),
                        _ => Map::new(),
                    };
                    // Carry outer metadata not present on the surviving branch.
                    for (k, val) in m.iter() {
                        if k == key || k == "default" {
                            continue;
                        }
                        replacement
                            .entry(k.clone())
                            .or_insert_with(|| strip_nullable_unions(val));
                    }
                    return strip_nullable_unions(&Value::Object(replacement));
                }
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(strip_nullable_unions).collect()),
        _ => v.clone(),
    }
}

fn normalize_tool_schema(schema: &Value) -> Value {
    let normalized = strip_nullable_unions(schema);
    let mut m = match normalized {
        Value::Object(m) => m,
        _ => return json!({"type": "object", "properties": {}}),
    };
    for banned in ["oneOf", "allOf", "anyOf"] {
        m.remove(banned);
    }
    if !m.contains_key("type") {
        m.insert("type".to_string(), Value::String("object".to_string()));
    }
    if m.get("type") == Some(&Value::String("object".to_string()))
        && !as_object(m.get("properties").unwrap_or(&Value::Null)).is_some()
    {
        m.insert("properties".to_string(), json!({}));
    }
    Value::Object(m)
}

pub fn convert_tools(tools: &[Value]) -> Vec<Value> {
    let mut seen = Vec::<String>::new();
    let mut out = Vec::new();
    for t in tools {
        let function = obj_get(t, "function").unwrap_or(&Value::Null);
        let name = str_of(obj_get(function, "name").unwrap_or(&Value::Null))
            .unwrap_or("")
            .to_string();
        if !name.is_empty() && seen.contains(&name) {
            continue;
        }
        if !name.is_empty() {
            seen.push(name.clone());
        }
        let description =
            str_of(obj_get(function, "description").unwrap_or(&Value::Null)).unwrap_or("");
        let parameters = obj_get(function, "parameters").unwrap_or(&Value::Null);
        let schema = if as_object(parameters).is_some_and(|m| !m.is_empty()) {
            parameters.clone()
        } else {
            json!({})
        };
        let mut tool = Map::new();
        tool.insert("name".to_string(), Value::String(name));
        tool.insert(
            "description".to_string(),
            Value::String(description.to_string()),
        );
        tool.insert("input_schema".to_string(), normalize_tool_schema(&schema));
        carry_cache_control(&mut tool, t);
        out.push(Value::Object(tool));
    }
    out
}

// ---------------------------------------------------------------------------
// Block whitelist (response replay safety)
// ---------------------------------------------------------------------------

fn sanitize_replay_block(b: &Value) -> Option<Value> {
    let t = block_type(b)?;
    let mut out = Map::new();
    match t {
        "text" => {
            let text = obj_get(b, "text")?;
            if !is_blank_text_block(b) {
                out.insert("type".to_string(), Value::String("text".to_string()));
                out.insert("text".to_string(), text.clone());
                if let Some(cits) = obj_get(b, "citations") {
                    if cits.as_array().is_some_and(|a| !a.is_empty()) {
                        out.insert("citations".to_string(), cits.clone());
                    }
                }
                carry_cache_control(&mut out, b);
                return Some(Value::Object(out));
            }
            None
        }
        "thinking" => {
            out.insert("type".to_string(), Value::String("thinking".to_string()));
            out.insert(
                "thinking".to_string(),
                obj_get(b, "thinking").cloned().unwrap_or(Value::Null),
            );
            if let Some(sig) = obj_get(b, "signature") {
                if json_truthy(Some(sig)) {
                    out.insert("signature".to_string(), sig.clone());
                }
            }
            Some(Value::Object(out))
        }
        "redacted_thinking" => {
            let data = obj_get(b, "data")?;
            if !json_truthy(Some(data)) {
                return None;
            }
            out.insert(
                "type".to_string(),
                Value::String("redacted_thinking".to_string()),
            );
            out.insert("data".to_string(), data.clone());
            Some(Value::Object(out))
        }
        "tool_use" => {
            let id = str_of(obj_get(b, "id").unwrap_or(&Value::Null)).unwrap_or("");
            let name = obj_get(b, "name").cloned().unwrap_or(Value::Null);
            let input = obj_get(b, "input").cloned().unwrap_or_else(|| json!({}));
            out.insert("type".to_string(), Value::String("tool_use".to_string()));
            out.insert("id".to_string(), Value::String(sanitize_tool_id(id)));
            out.insert("name".to_string(), name);
            out.insert("input".to_string(), input);
            carry_cache_control(&mut out, b);
            Some(Value::Object(out))
        }
        "image" => {
            let src = obj_get(b, "source")?;
            if as_object(src).is_some() {
                out.insert("type".to_string(), Value::String("image".to_string()));
                out.insert("source".to_string(), src.clone());
                Some(Value::Object(out))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn replay_ordered_blocks(message: &Value, ordered: &[Value]) -> Vec<Value> {
    let mut redacted_by_id: Vec<(String, Value)> = Vec::new();
    if let Some(tcs) = obj_get(message, "tool_calls").and_then(Value::as_array) {
        for tc in tcs {
            let id = str_of(
                obj_get(obj_get(tc, "function").unwrap_or(&Value::Null), "name")
                    .unwrap_or(&Value::Null),
            );
            let _ = id;
            let raw_id = str_of(obj_get(tc, "id").unwrap_or(&Value::Null)).unwrap_or("");
            let args = obj_get(obj_get(tc, "function").unwrap_or(&Value::Null), "arguments")
                .unwrap_or(&Value::Null);
            redacted_by_id.push((sanitize_tool_id(raw_id), parse_tool_args(args)));
        }
    }
    let mut replayed = Vec::new();
    let mut relocated = None;
    let mut dropped_blank = false;
    for b in ordered {
        let Some(mut clean) = sanitize_replay_block(b) else {
            if block_type(b) == Some("text") {
                dropped_blank = true;
            }
            if let Some(cc) = cache_control_of(b) {
                relocated = Some(cc);
            }
            continue;
        };
        if block_type(&clean) == Some("tool_use") {
            let id = str_of(obj_get(&clean, "id").unwrap_or(&Value::Null)).unwrap_or("");
            if let Some((_, input)) = redacted_by_id.iter().find(|(k, _)| k == id) {
                if let Value::Object(m) = &mut clean {
                    m.insert("input".to_string(), input.clone());
                }
            }
        }
        replayed.push(clean);
    }
    if !has_block_type(&replayed, &CACHEABLE_TYPES) && (dropped_blank || relocated.is_some()) {
        replayed.push(text_block(EMPTY));
    }
    if replayed.is_empty() {
        return Vec::new();
    }
    apply_cache_marker(&mut replayed, relocated.as_ref());
    apply_cache_marker(&mut replayed, obj_get(message, "cache_control"));
    if let Some(Value::Array(content)) = obj_get(message, "content") {
        let inline = content.iter().find_map(cache_control_of);
        apply_cache_marker(&mut replayed, inline.as_ref());
    }
    replayed
}

fn preserved_thinking(message: &Value) -> Vec<Value> {
    let Some(details) = obj_get(message, "reasoning_details").and_then(Value::as_array) else {
        return Vec::new();
    };
    details
        .iter()
        .filter(|d| {
            str_of(obj_get(d, "type").unwrap_or(&Value::Null))
                .is_some_and(|t| THINKING_TYPES.contains(&t.to_ascii_lowercase().as_str()))
        })
        .map(|d| {
            let mut m = Map::new();
            m.insert(
                "type".to_string(),
                obj_get(d, "type").cloned().unwrap_or(Value::Null),
            );
            m.insert(
                "thinking".to_string(),
                obj_get(d, "thinking").cloned().unwrap_or(Value::Null),
            );
            if let Some(sig) = obj_get(d, "signature") {
                if json_truthy(Some(sig)) {
                    m.insert("signature".to_string(), sig.clone());
                }
            }
            if let Some(data) = obj_get(d, "data") {
                if json_truthy(Some(data)) {
                    m.insert("data".to_string(), data.clone());
                }
            }
            Value::Object(m)
        })
        .collect()
}

fn convert_content_part(part: &Value) -> Option<Value> {
    if part.is_null() {
        return None;
    }
    let Some(m) = as_object(part) else {
        return Some(text_block(str_of(part).unwrap_or("")));
    };
    let ptype = str_of(m.get("type").unwrap_or(&Value::Null)).unwrap_or("");
    let mut block = match ptype {
        "input_text" | "text" => {
            let mut b = Map::new();
            b.insert("type".to_string(), Value::String("text".to_string()));
            b.insert(
                "text".to_string(),
                m.get("text").cloned().unwrap_or(Value::Null),
            );
            if ptype == "text" {
                if let Some(cits) = m.get("citations") {
                    if cits.as_array().is_some_and(|a| !a.is_empty()) {
                        b.insert("citations".to_string(), cits.clone());
                    }
                }
            }
            Value::Object(b)
        }
        "image_url" | "input_image" => {
            let iv = m.get("image_url").unwrap_or(&Value::Null);
            let url = str_of(obj_get(iv, "url").unwrap_or(&Value::Null)).unwrap_or("");
            let mut source = Map::new();
            if let Some(data) = url.strip_prefix("data:") {
                let header = data.split(',').next().unwrap_or("");
                let mime = header.split(';').next().unwrap_or("").trim();
                let media = if mime.starts_with("image/") {
                    mime
                } else {
                    "image/jpeg"
                };
                let payload = data.split_once(',').map(|(_, p)| p).unwrap_or("");
                source.insert("type".to_string(), Value::String("base64".to_string()));
                source.insert(
                    "media_type".to_string(),
                    Value::String(
                        if media.eq_ignore_ascii_case("image/jpg") {
                            "image/jpeg"
                        } else {
                            media
                        }
                        .to_string(),
                    ),
                );
                source.insert("data".to_string(), Value::String(payload.to_string()));
            } else {
                source.insert("type".to_string(), Value::String("url".to_string()));
                source.insert("url".to_string(), Value::String(url.to_string()));
            }
            json!({"type": "image", "source": Value::Object(source)})
        }
        _ => part.clone(),
    };
    if let Some(cc) = cache_control_of(part) {
        if let Value::Object(ref mut b) = block {
            b.entry("cache_control".to_string()).or_insert(cc);
        }
    }
    Some(block)
}

fn convert_content_to_blocks(content: &Value) -> Vec<Value> {
    match content {
        Value::Array(a) => a.iter().filter_map(convert_content_part).collect(),
        _ => Vec::new(),
    }
}

fn id_set(blocks: &[Value], btype: &str, key: &str) -> Vec<String> {
    blocks
        .iter()
        .filter(|b| block_type(b) == Some(btype))
        .filter_map(|b| str_of(obj_get(b, key).unwrap_or(&Value::Null)).map(str::to_string))
        .collect()
}

fn replace_content(msg: &mut Value, blocks: Vec<Value>) {
    if let Value::Object(m) = msg {
        m.insert("content".to_string(), Value::Array(blocks));
    }
}

fn convert_assistant(message: &Value) -> Value {
    // Ordered sidecar carrier wins when it yields any block.
    if let Some(ordered) = obj_get(message, "anthropic_content_blocks").and_then(Value::as_array) {
        if !ordered.is_empty() {
            let replayed = replay_ordered_blocks(message, ordered);
            if !replayed.is_empty() {
                return json!({"role": "assistant", "content": replayed});
            }
        }
    }
    let mut blocks = preserved_thinking(message);
    let mut relocated = None;
    match obj_get(message, "content").unwrap_or(&Value::Null) {
        Value::Array(content) => {
            let (kept, cc, _) =
                split_blank_text_blocks(&convert_content_to_blocks(&Value::Array(content.clone())));
            blocks.extend(kept);
            relocated = cc;
        }
        Value::String(s) if !s.trim().is_empty() => blocks.push(text_block(s)),
        _ => {}
    }
    if let Some(tcs) = obj_get(message, "tool_calls").and_then(Value::as_array) {
        for tc in tcs {
            if as_object(tc).is_none() {
                continue;
            }
            let function = obj_get(tc, "function").unwrap_or(&Value::Null);
            let id = str_of(obj_get(tc, "id").unwrap_or(&Value::Null)).unwrap_or("");
            let name = obj_get(function, "name").cloned().unwrap_or(Value::Null);
            let args = obj_get(function, "arguments").unwrap_or(&Value::Null);
            let mut m = Map::new();
            m.insert("type".to_string(), Value::String("tool_use".to_string()));
            m.insert("id".to_string(), Value::String(sanitize_tool_id(id)));
            m.insert("name".to_string(), name);
            m.insert("input".to_string(), parse_tool_args(args));
            blocks.push(Value::Object(m));
        }
    }
    if let Some(Value::String(reasoning)) = obj_get(message, "reasoning_content") {
        if !has_block_type(&blocks, &THINKING_TYPES) {
            blocks.insert(0, json!({"type": "thinking", "thinking": reasoning}));
        }
    }
    if blocks.is_empty() {
        blocks.push(text_block(EMPTY));
    }
    apply_cache_marker(&mut blocks, relocated.as_ref());
    apply_cache_marker(&mut blocks, obj_get(message, "cache_control"));
    json!({"role": "assistant", "content": blocks})
}

fn tool_result_content(message: &Value) -> Value {
    let content = obj_get(message, "content").unwrap_or(&Value::Null);
    let mut multimodal: Option<Vec<Value>> = None;
    if as_object(content).is_some_and(|m| m.get("_multimodal") == Some(&Value::Bool(true))) {
        let blocks = convert_content_to_blocks(obj_get(content, "content").unwrap_or(&Value::Null));
        let blocks: Vec<Value> = blocks
            .iter()
            .filter(|b| block_type(b) == Some("text") || block_type(b) == Some("image"))
            .cloned()
            .collect();
        if blocks.is_empty() {
            if let Some(summary) = obj_get(content, "text_summary") {
                multimodal = Some(vec![text_block(&summary.to_string())]);
            }
        } else {
            multimodal = Some(blocks);
        }
    } else if let Value::Array(parts) = content {
        let blocks = convert_content_to_blocks(content);
        if has_block_type(&blocks, &["image"]) {
            multimodal = Some(blocks);
        }
        let _ = parts;
    }
    if multimodal.is_none() {
        if let Some(stashed) =
            obj_get(message, "_anthropic_content_blocks").and_then(Value::as_array)
        {
            if !stashed.is_empty() {
                let mut blocks = Vec::new();
                if let Value::String(s) = content {
                    if !s.trim().is_empty() {
                        blocks.push(text_block(s));
                    }
                }
                blocks.extend(stashed.iter().cloned());
                multimodal = Some(blocks);
            }
        }
    }
    if let Some(blocks) = multimodal {
        if !blocks.is_empty() {
            return Value::Array(blocks);
        }
    }
    match content {
        Value::String(s) => {
            if s.is_empty() {
                Value::String(EMPTY_NO_OUTPUT.to_string())
            } else {
                content.clone()
            }
        }
        Value::Null | Value::Bool(false) => Value::String(EMPTY_NO_OUTPUT.to_string()),
        other => {
            if json_truthy(Some(other)) {
                Value::String(py_json_dumps(other))
            } else {
                Value::String(EMPTY_NO_OUTPUT.to_string())
            }
        }
    }
}

fn convert_tool_message(result: &mut Vec<Value>, message: &Value) {
    let id = str_of(obj_get(message, "tool_call_id").unwrap_or(&Value::Null)).unwrap_or("");
    let mut m = Map::new();
    m.insert("type".to_string(), Value::String("tool_result".to_string()));
    m.insert(
        "tool_use_id".to_string(),
        Value::String(sanitize_tool_id(id)),
    );
    m.insert("content".to_string(), tool_result_content(message));
    carry_cache_control(&mut m, message);
    let block = Value::Object(m);
    let merge = result.last().is_some_and(|last| {
        obj_get(last, "role") == Some(&Value::String("user".to_string()))
            && obj_get(last, "content")
                .and_then(Value::as_array)
                .is_some_and(|c| c.first().and_then(block_type) == Some("tool_result"))
    });
    if merge {
        if let Some(last) = result.last_mut() {
            if let Some(Value::Array(content)) =
                as_object_mut(last).and_then(|o| o.get_mut("content"))
            {
                content.push(block);
            }
        }
    } else {
        result.push(json!({"role": "user", "content": [block]}));
    }
}

fn convert_user_message(content: &Value) -> Value {
    match content {
        Value::Array(_) => {
            let blocks = convert_content_to_blocks(content);
            let (kept, relocated, _) = split_blank_text_blocks(&blocks);
            let mut fixed = if kept.is_empty() {
                vec![text_block(EMPTY_MESSAGE)]
            } else {
                kept
            };
            apply_cache_marker(&mut fixed, relocated.as_ref());
            json!({"role": "user", "content": fixed})
        }
        Value::String(s) if s.trim().is_empty() => {
            json!({"role": "user", "content": EMPTY_MESSAGE})
        }
        Value::Null => json!({"role": "user", "content": EMPTY_MESSAGE}),
        other => json!({"role": "user", "content": other}),
    }
}

fn strip_orphaned_tool_blocks(result: &mut [Value]) {
    let mut tool_use_ids = Vec::<(usize, Vec<String>)>::new();
    for (idx, msg) in result.iter().enumerate() {
        if obj_get(msg, "role") == Some(&Value::String("assistant".to_string())) {
            if let Some(Value::Array(content)) = obj_get(msg, "content") {
                tool_use_ids.push((idx, id_set(content, "tool_use", "id")));
            }
        }
    }
    for (assistant_idx, ids) in tool_use_ids.iter() {
        if ids.is_empty() {
            continue;
        }
        let adjacent: Vec<String> = result
            .get(assistant_idx + 1)
            .filter(|n| obj_get(n, "role") == Some(&Value::String("user".to_string())))
            .and_then(|n| obj_get(n, "content").and_then(Value::as_array))
            .map(|c| id_set(c, "tool_result", "tool_use_id"))
            .unwrap_or_default();
        let orphaned: Vec<String> = ids
            .iter()
            .filter(|id| !adjacent.contains(id))
            .cloned()
            .collect();
        if orphaned.is_empty() {
            continue;
        }
        let idx = *assistant_idx;
        let mut invalidate = false;
        let became_empty;
        if let Some(Value::Array(content)) =
            as_object_mut(&mut result[idx]).and_then(|m| m.get_mut("content"))
        {
            let before = content.len();
            content.retain(|b| {
                !(block_type(b) == Some("tool_use")
                    && str_of(obj_get(b, "id").unwrap_or(&Value::Null))
                        .is_some_and(|id| orphaned.iter().any(|o| o == id)))
            });
            invalidate = content.len() != before && has_block_type(content, &THINKING_TYPES);
            became_empty = content.is_empty();
            if became_empty {
                *content = vec![text_block(EMPTY_TOOL_REMOVED)];
            }
        }
        if invalidate {
            if let Value::Object(m) = &mut result[idx] {
                m.insert(
                    "_thinking_signature_invalidated".to_string(),
                    Value::Bool(true),
                );
            }
        }
    }
    let mut surviving = Vec::new();
    for msg in result.iter() {
        if obj_get(msg, "role") == Some(&Value::String("assistant".to_string())) {
            if let Some(Value::Array(content)) = obj_get(msg, "content") {
                surviving.extend(id_set(content, "tool_use", "id"));
            }
        }
    }
    for msg in result.iter_mut() {
        if obj_get(msg, "role") != Some(&Value::String("user".to_string())) {
            continue;
        }
        if let Some(Value::Array(content)) = as_object_mut(msg).and_then(|m| m.get_mut("content")) {
            let before = content.len();
            content.retain(|b| {
                block_type(b) != Some("tool_result")
                    || str_of(obj_get(b, "tool_use_id").unwrap_or(&Value::Null))
                        .is_none_or(|id| surviving.iter().any(|s| s == id))
            });
            if content.len() != before && content.is_empty() {
                *content = vec![text_block(EMPTY_TOOL_RESULT_REMOVED)];
            }
        }
    }
}

fn content_as_blocks(content: &Value) -> Vec<Value> {
    match content {
        Value::String(s) => vec![text_block(s)],
        Value::Array(a) => a.clone(),
        _ => Vec::new(),
    }
}

fn merge_consecutive_roles(result: Vec<Value>) -> Vec<Value> {
    let mut fixed: Vec<Value> = Vec::new();
    for mut msg in result {
        let role = obj_get(&msg, "role")
            .and_then(str_of)
            .unwrap_or("")
            .to_string();
        let same = fixed
            .last()
            .and_then(|l| obj_get(l, "role").and_then(str_of))
            == Some(role.as_str());
        if !same {
            fixed.push(msg);
            continue;
        }
        if role != "user" {
            let invalidated = as_object(&msg)
                .and_then(|m| m.get("_thinking_signature_invalidated"))
                == Some(&Value::Bool(true));
            if invalidated {
                if let Value::Object(m) = fixed.last_mut().unwrap_or(&mut msg) {
                    m.insert(
                        "_thinking_signature_invalidated".to_string(),
                        Value::Bool(true),
                    );
                }
            }
            if let Some(Value::Array(content)) =
                as_object_mut(&mut msg).and_then(|m| m.get_mut("content"))
            {
                content.retain(|b| !block_type(b).is_some_and(|t| THINKING_TYPES.contains(&t)));
            }
        }
        let prev_blocks = content_as_blocks(
            obj_get(fixed.last().unwrap_or(&msg), "content").unwrap_or(&Value::Null),
        );
        let curr_blocks = content_as_blocks(obj_get(&msg, "content").unwrap_or(&Value::Null));
        let mut merged = prev_blocks;
        merged.extend(curr_blocks);
        if let Some(last) = fixed.last_mut() {
            replace_content(last, merged);
        }
    }
    fixed
}

fn ensure_leading_user_turn(result: &mut Vec<Value>) {
    if result.first().and_then(|m| obj_get(m, "role")) != Some(&Value::String("user".to_string())) {
        result.insert(0, json!({"role": "user", "content": [text_block(EMPTY)]}));
    }
}

fn keep_valid_thinking(content: &[Value], signature_dead: bool) -> Vec<Value> {
    let mut out = Vec::new();
    for b in content.iter().cloned() {
        let Some(t) = block_type(&b) else {
            out.push(b);
            continue;
        };
        if !THINKING_TYPES.contains(&t) {
            out.push(b);
            continue;
        }
        let is_redacted = t == "redacted_thinking";
        let signed = obj_get(&b, if is_redacted { "data" } else { "signature" })
            .cloned()
            .unwrap_or(Value::Null);
        if json_truthy(Some(&signed)) && !signature_dead {
            out.push(b);
        } else if (signature_dead || !is_redacted) && json_truthy(obj_get(&b, "thinking")) {
            out.push(text_block(
                str_of(obj_get(&b, "thinking").unwrap_or(&Value::Null)).unwrap_or(""),
            ));
        }
    }
    out
}

fn current_tool_loop_start(result: &[Value]) -> usize {
    for (i, msg) in result.iter().enumerate().rev() {
        if obj_get(msg, "role") != Some(&Value::String("user".to_string())) {
            continue;
        }
        let has_result = obj_get(msg, "content")
            .and_then(Value::as_array)
            .is_some_and(|c| has_block_type(c, &["tool_result"]));
        if !has_result {
            return i + 1;
        }
    }
    0
}

fn manage_thinking_signatures(result: &mut [Value], route: ThinkingRoute, preserve_prior: bool) {
    let mut loop_start = current_tool_loop_start(result);
    if let Some(idx) = result
        .iter()
        .rposition(|m| obj_get(m, "role") == Some(&Value::String("assistant".to_string())))
    {
        loop_start = loop_start.min(idx);
    }
    let assistant_positions: Vec<usize> = result
        .iter()
        .enumerate()
        .filter(|(_, m)| {
            obj_get(m, "role") == Some(&Value::String("assistant".to_string()))
                && obj_get(m, "content").and_then(Value::as_array).is_some()
        })
        .map(|(i, _)| i)
        .collect();
    for (pos, idx) in assistant_positions.iter().enumerate() {
        let invalidated = as_object(&result[*idx])
            .and_then(|m| m.get("_thinking_signature_invalidated"))
            == Some(&Value::Bool(true));
        let Some(Value::Object(m)) = result.get_mut(*idx) else {
            continue;
        };
        let Some(Value::Array(content)) = m.get_mut("content") else {
            continue;
        };
        match route {
            ThinkingRoute::Kimi => {}
            ThinkingRoute::Deepseek => {
                content.retain(|b| {
                    !block_type(b).is_some_and(|t| THINKING_TYPES.contains(&t))
                        || !json_truthy(obj_get(b, "signature")) && !json_truthy(obj_get(b, "data"))
                });
                if content.is_empty() {
                    *content = vec![text_block(EMPTY)];
                }
            }
            ThinkingRoute::ThirdParty | ThinkingRoute::Native
                if pos < loop_start && !preserve_prior =>
            {
                content.retain(|b| !block_type(b).is_some_and(|t| THINKING_TYPES.contains(&t)));
                if content.is_empty() {
                    *content = vec![text_block("(thinking elided)")];
                }
            }
            _ => {
                let kept = keep_valid_thinking(content, invalidated);
                *content = kept;
            }
        }
        for b in content.iter_mut() {
            if block_type(b).is_some_and(|t| THINKING_TYPES.contains(&t)) {
                if let Value::Object(m) = b {
                    m.remove("cache_control");
                }
            }
        }
        m.remove("_thinking_signature_invalidated");
    }
}

fn fix_blank_blocks(blocks: &[Value], placeholder: &str) -> Vec<Value> {
    let (kept, relocated, _) = split_blank_text_blocks(blocks);
    let mut fixed = if kept.is_empty() {
        vec![text_block(placeholder)]
    } else {
        kept
    };
    apply_cache_marker(&mut fixed, relocated.as_ref());
    fixed
}

fn scrub_blank_text_blocks(result: &mut [Value]) {
    for msg in result.iter_mut() {
        let role = obj_get(msg, "role")
            .and_then(str_of)
            .unwrap_or("")
            .to_string();
        let placeholder = if role == "assistant" {
            EMPTY
        } else {
            EMPTY_MESSAGE
        };
        if let Some(Value::Array(content)) = as_object_mut(msg).and_then(|m| m.get_mut("content")) {
            let fixed = fix_blank_blocks(content, placeholder);
            *content = fixed;
            for block in content.iter_mut() {
                if block_type(block) != Some("tool_result") {
                    continue;
                }
                if let Some(Value::Array(inner)) =
                    as_object_mut(block).and_then(|m| m.get_mut("content"))
                {
                    *inner = fix_blank_blocks(inner, EMPTY_NO_OUTPUT);
                }
            }
        }
    }
}

fn convert_system_content(content: &Value) -> Value {
    let parts = match content {
        Value::Array(a) => a,
        _ => return content.clone(),
    };
    let has_cache = parts
        .iter()
        .any(|p| obj_get(p, "cache_control").is_some_and(|cc| json_truthy(Some(cc))));
    if !has_cache {
        let text: Vec<String> = parts
            .iter()
            .filter(|p| block_type(p) == Some("text"))
            .filter_map(|p| str_of(obj_get(p, "text").unwrap_or(&Value::Null)).map(str::to_string))
            .collect();
        return Value::String(text.join("\n"));
    }
    let mut out = Vec::new();
    for p in parts {
        if as_object(p).is_none() {
            continue;
        }
        let mut q = p.clone();
        if is_blank_text_block(p) && obj_get(p, "text").is_some_and(|t| t.is_string()) {
            if let Value::Object(m) = &mut q {
                m.insert("text".to_string(), Value::String(EMPTY.to_string()));
            }
        }
        out.push(q);
    }
    Value::Array(out)
}

/// Convert OpenAI-format messages into Anthropic `(system, messages)`. `route` and
/// `preserve_prior` are injected facts from `agent.anthropic_thinking_policy`.
pub fn convert_messages(
    messages: &[Value],
    route: ThinkingRoute,
    preserve_prior: bool,
) -> (Option<Value>, Vec<Value>) {
    let mut system = None;
    let mut result: Vec<Value> = Vec::new();
    for message in messages {
        let role = str_of(obj_get(message, "role").unwrap_or(&Value::Null)).unwrap_or("user");
        match role {
            "system" => {
                system = Some(convert_system_content(
                    obj_get(message, "content").unwrap_or(&Value::Null),
                ))
            }
            "assistant" => result.push(convert_assistant(message)),
            "tool" => convert_tool_message(&mut result, message),
            _ => result.push(convert_user_message(
                obj_get(message, "content").unwrap_or(&Value::Null),
            )),
        }
    }
    strip_orphaned_tool_blocks(&mut result);
    result = merge_consecutive_roles(result);
    ensure_leading_user_turn(&mut result);
    manage_thinking_signatures(&mut result, route, preserve_prior);
    // Screenshot eviction is deferred: its byte/size policy needs image headers and is owned by
    // `agent.image_eviction_policy` (F3 ledger). Requests without many images are unaffected.
    scrub_blank_text_blocks(&mut result);
    (system, result)
}

// ---------------------------------------------------------------------------
// Response normalization
// ---------------------------------------------------------------------------

pub fn map_finish_reason(raw: Option<&str>) -> String {
    match raw.unwrap_or("") {
        "end_turn" | "stop_sequence" => "stop",
        "tool_use" => "tool_calls",
        "max_tokens" | "model_context_window_exceeded" => "length",
        "refusal" => "content_filter",
        other => other,
    }
    .to_string()
}

pub fn normalize_response(response: &Value, strip_tool_prefix: bool) -> NormalizedResponse {
    let empty: Vec<Value> = Vec::new();
    let content = obj_get(response, "content")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let mut text_parts = Vec::<String>::new();
    let mut reasoning_parts = Vec::<String>::new();
    let mut reasoning_details = Vec::<Value>::new();
    let mut tool_calls = Vec::<Value>::new();
    let mut ordered = Vec::<Value>::new();

    for block in content {
        let clean = sanitize_replay_block(block);
        if let Some(c) = clean.as_ref() {
            ordered.push(c.clone());
        }
        match block_type(block).unwrap_or("") {
            "text" => {
                if let Some(t) = str_of(obj_get(block, "text").unwrap_or(&Value::Null)) {
                    text_parts.push(t.to_string());
                }
            }
            t if THINKING_TYPES.contains(&t) => {
                if t == "thinking" {
                    if let Some(x) = str_of(obj_get(block, "thinking").unwrap_or(&Value::Null)) {
                        reasoning_parts.push(x.to_string());
                    }
                }
                let detail = clean
                    .clone()
                    .or_else(|| as_object(block).map(|_| block.clone()));
                if let Some(d) = detail {
                    reasoning_details.push(d);
                }
            }
            "tool_use" => {
                let id = str_of(obj_get(block, "id").unwrap_or(&Value::Null))
                    .unwrap_or("")
                    .to_string();
                let mut name = str_of(obj_get(block, "name").unwrap_or(&Value::Null))
                    .unwrap_or("")
                    .to_string();
                if strip_tool_prefix && name.starts_with("mcp__") {
                    let bare = name["mcp__".len()..].to_string();
                    name = match bare.as_str() {
                        "chat_history_lookup" => "session_search".to_string(),
                        "context_notes" => "memory".to_string(),
                        _ => bare,
                    };
                }
                let args = py_json_dumps(obj_get(block, "input").unwrap_or(&Value::Null));
                tool_calls.push(json!({"id": id, "name": name, "arguments": args}));
            }
            _ => {}
        }
    }

    let mut provider_data = Map::new();
    if !reasoning_details.is_empty() {
        provider_data.insert(
            "reasoning_details".to_string(),
            Value::Array(reasoning_details),
        );
    }
    if let Some(stop) = obj_get(response, "stop_details") {
        if !stop.is_null() {
            provider_data.insert("stop_details".to_string(), stop.clone());
        }
    }
    let signed = ordered.iter().any(|b| {
        block_type(b).is_some_and(|t| THINKING_TYPES.contains(&t))
            && (json_truthy(obj_get(b, "signature")) || json_truthy(obj_get(b, "data")))
    });
    if signed && ordered.iter().any(|b| block_type(b) == Some("tool_use")) {
        provider_data.insert(
            "anthropic_content_blocks".to_string(),
            Value::Array(ordered),
        );
    }
    let finish_reason = map_finish_reason(obj_get(response, "stop_reason").and_then(str_of));

    NormalizedResponse {
        content: if text_parts.is_empty() {
            None
        } else {
            Some(text_parts.join("\n"))
        },
        tool_calls: if tool_calls.is_empty() {
            None
        } else {
            Some(tool_calls)
        },
        finish_reason,
        reasoning: if reasoning_parts.is_empty() {
            None
        } else {
            Some(reasoning_parts.join("\n\n"))
        },
        provider_data: if provider_data.is_empty() {
            None
        } else {
            Some(Value::Object(provider_data))
        },
    }
}

pub fn cache_stats(response: &Value) -> Option<Value> {
    let usage = obj_get(response, "usage")?;
    let num = |k: &str| obj_get(usage, k).and_then(Value::as_i64).unwrap_or(0);
    let cached = num("cache_read_input_tokens");
    let creation = num("cache_creation_input_tokens");
    if cached == 0 && creation == 0 {
        None
    } else {
        Some(json!({"cached_tokens": cached, "creation_tokens": creation}))
    }
}

pub fn validate_response(response: &Value) -> bool {
    match obj_get(response, "content") {
        Some(Value::Array(a)) => {
            !a.is_empty()
                || matches!(
                    obj_get(response, "stop_reason").and_then(str_of),
                    Some("end_turn" | "refusal")
                )
        }
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Request kwargs assembly
// ---------------------------------------------------------------------------

const OUTPUT_LIMITS: [(&str, i64); 18] = [
    ("claude-fable", 128_000),
    ("claude-sonnet-5", 128_000),
    ("claude-opus-4-8", 128_000),
    ("claude-opus-4-7", 128_000),
    ("claude-opus-4-6", 128_000),
    ("claude-sonnet-4-6", 64_000),
    ("claude-opus-4-5", 64_000),
    ("claude-sonnet-4-5", 64_000),
    ("claude-haiku-4-5", 64_000),
    ("claude-opus-4", 32_000),
    ("claude-sonnet-4", 64_000),
    ("claude-3-7-sonnet", 128_000),
    ("claude-3-5-sonnet", 8_192),
    ("claude-3-5-haiku", 8_192),
    ("claude-3-opus", 4_096),
    ("claude-3-sonnet", 4_096),
    ("claude-3-haiku", 4_096),
    ("minimax", 131_072),
];

fn output_limit(model: &str) -> i64 {
    let lower = model.to_ascii_lowercase().replace('.', "-");
    OUTPUT_LIMITS
        .iter()
        .filter(|(key, _)| lower.contains(key))
        .max_by_key(|(key, _)| key.len())
        .map(|(_, v)| *v)
        .unwrap_or(128_000)
}

fn model_is_claude(model: &str) -> bool {
    model.to_ascii_lowercase().contains("claude")
}

fn model_matches(model: &str, needles: &[&str]) -> bool {
    let lower = model.to_ascii_lowercase();
    needles.iter().any(|n| lower.contains(n))
}

fn supports_adaptive_thinking(model: &str) -> bool {
    const LEGACY: [&str; 14] = [
        "claude-3",
        "claude-opus-4-0",
        "claude-opus-4.0",
        "claude-opus-4-1",
        "claude-opus-4.1",
        "claude-sonnet-4-0",
        "claude-sonnet-4.0",
        "claude-opus-4-2025",
        "claude-sonnet-4-2025",
        "claude-opus-4-5",
        "claude-opus-4.5",
        "claude-sonnet-4-5",
        "claude-sonnet-4.5",
        "claude-haiku-4-5",
    ];
    let lower = model.to_ascii_lowercase();
    (lower.contains("kimi") || lower.contains("moonshot"))
        || (model_is_claude(model) && !model_matches(model, &LEGACY))
}

fn thinking_kwargs(config: &Value, model: &str, effective_max: i64) -> Value {
    let mut out = Map::new();
    if obj_get(config, "enabled") == Some(&Value::Bool(false)) {
        if model_matches(model, &["claude-sonnet-5-5", "claude-sonnet-5.5"]) {
            out.insert("thinking".to_string(), json!({"type": "between_tools"}));
        } else {
            out.insert("thinking".to_string(), json!({"type": "disabled"}));
        }
        return Value::Object(out);
    }
    if model.to_ascii_lowercase().contains("haiku")
        && !model_matches(model, &["claude-haiku-5-5", "claude-haiku-5.5"])
    {
        return Value::Object(out);
    }
    let effort = str_of(obj_get(config, "effort").unwrap_or(&Value::Null))
        .unwrap_or("medium")
        .to_ascii_lowercase();
    if supports_adaptive_thinking(model) {
        let adaptive = match effort.as_str() {
            "ultra" | "max" => "max",
            "xhigh"
                if !model_matches(
                    model,
                    &[
                        "claude-opus-4-6",
                        "claude-opus-4.6",
                        "claude-sonnet-4-6",
                        "claude-sonnet-4.6",
                    ],
                ) =>
            {
                "xhigh"
            }
            "xhigh" => "max",
            "low" | "minimal" => "low",
            "high" => "high",
            _ => "medium",
        };
        out.insert(
            "thinking".to_string(),
            json!({"type": "adaptive", "display": "summarized"}),
        );
        out.insert("output_config".to_string(), json!({"effort": adaptive}));
        return Value::Object(out);
    }
    let budget = match effort.as_str() {
        "xhigh" => 32_000,
        "high" => 16_000,
        "low" | "minimal" => 4_000,
        _ => 8_000,
    };
    out.insert(
        "thinking".to_string(),
        json!({"type": "enabled", "budget_tokens": budget}),
    );
    out.insert("temperature".to_string(), Value::Number(1.into()));
    out.insert(
        "max_tokens".to_string(),
        Value::Number(effective_max.max(budget + 4096).into()),
    );
    Value::Object(out)
}

/// Endpoint-derived facts injected by the caller (normally from
/// `agent.anthropic_thinking_policy`). Keeping them in one struct keeps the
/// request builder a pure function with a small argument list.
#[derive(Debug, Clone, Copy)]
pub struct BuildOptions {
    pub route: ThinkingRoute,
    pub preserve_prior: bool,
    pub preserve_dots: bool,
    pub context_length: Option<i64>,
}

impl Default for BuildOptions {
    fn default() -> Self {
        Self {
            route: ThinkingRoute::Native,
            preserve_prior: true,
            preserve_dots: false,
            context_length: None,
        }
    }
}

/// Build the body for `anthropic.messages.create`.
pub fn build_kwargs(
    model: &str,
    messages: &[Value],
    tools: Option<&[Value]>,
    max_tokens: Option<i64>,
    reasoning_config: Option<&Value>,
    tool_choice: Option<&str>,
    options: BuildOptions,
) -> Value {
    let normalized_model = normalize_model_name(model, options.preserve_dots);
    let (system, converted_messages) =
        convert_messages(messages, options.route, options.preserve_prior);
    let converted_tools = tools.map(convert_tools).unwrap_or_default();
    let mut effective = max_tokens
        .filter(|n| *n > 0)
        .unwrap_or_else(|| output_limit(&normalized_model));
    if let Some(ctx) = options.context_length {
        if effective > ctx {
            effective = (ctx - 1).max(1);
        }
    }
    let mut body = Map::new();
    body.insert("model".to_string(), Value::String(normalized_model.clone()));
    body.insert("messages".to_string(), Value::Array(converted_messages));
    body.insert("max_tokens".to_string(), Value::Number(effective.into()));
    if let Some(s) = system {
        if json_truthy(Some(&s)) {
            body.insert("system".to_string(), s);
        }
    }
    if !converted_tools.is_empty() && tool_choice != Some("none") {
        body.insert("tools".to_string(), Value::Array(converted_tools));
        let choice = match tool_choice {
            None | Some("auto") => json!({"type": "auto"}),
            Some("required") => json!({"type": "any"}),
            Some(name) => json!({"type": "tool", "name": name}),
        };
        body.insert("tool_choice".to_string(), choice);
    }
    if let Some(config) = reasoning_config {
        for (k, v) in as_object(&thinking_kwargs(config, &normalized_model, effective))
            .cloned()
            .unwrap_or_default()
        {
            body.insert(k, v);
        }
    }
    Value::Object(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_name_and_tool_id() {
        assert_eq!(
            normalize_model_name("claude-opus-4.6", false),
            "claude-opus-4-6"
        );
        assert_eq!(
            normalize_model_name("claude-opus-4.6", true),
            "claude-opus-4.6"
        );
        assert_eq!(sanitize_tool_id("call 1!"), "call_1_");
        assert_eq!(sanitize_tool_id(""), "tool_0");
    }

    #[test]
    fn python_json_dumps_separators() {
        assert_eq!(
            py_json_dumps(&json!({"path": "a.txt"})),
            "{\"path\": \"a.txt\"}"
        );
        assert_eq!(
            py_json_dumps(&json!({"a": 1, "b": [2, 3]})),
            "{\"a\": 1, \"b\": [2, 3]}"
        );
    }

    #[test]
    fn finish_reason_mapping() {
        assert_eq!(map_finish_reason(Some("end_turn")), "stop");
        assert_eq!(map_finish_reason(Some("tool_use")), "tool_calls");
        assert_eq!(map_finish_reason(Some("max_tokens")), "length");
    }
}
