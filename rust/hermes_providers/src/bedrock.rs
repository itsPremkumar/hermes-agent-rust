//! AWS Bedrock Converse wire codec — F3-Bedrock.
//!
//! Pure, deterministic request/response conversion for the Bedrock Converse
//! wire. Mirrors `agent/bedrock_adapter.py` (message/tool conversion, request
//! assembly, response normalization, stop-reason map, cross-region profile
//! prefixes, guardrail predicate). No boto3, no network, no credentials, no
//! clock: every fact is injected by the caller. Byte-parity is enforced by
//! `tests/bedrock_codec_parity.rs` against fixtures recorded from the pinned
//! Python by `migration/gen_bedrock_codec_fixtures.py`.
//!
//! Deliberately out of scope (PARTIAL — see the generator docstring): prompt
//! cachePoint injection, guardrailConfig / additionalModelRequestFields
//! (reasoning switches), application-inference-profile ARN resolution (needs a
//! live control-plane call), the InvokeModel `model_extra` envelope, and the
//! `anthropic_content_blocks` carrier's argument re-sourcing from redacted
//! tool_calls. Images and redacted blobs are represented as base64 strings in
//! the JSON projection (boto3 carries raw bytes on the real wire).

#![forbid(unsafe_code)]

use serde_json::{Map, Value, json};

const EMPTY_PLACEHOLDER: &str = "(empty)";
/// Geo/global cross-region inference-profile prefixes Bedrock prepends to a
/// model id (`_BEDROCK_PROFILE_PREFIXES` + the OpenAI-only India `in` prefix).
const PROFILE_PREFIXES: [&str; 12] = [
    "global", "us", "eu", "apac", "ap", "au", "jp", "ca", "sa", "me", "af", "in",
];
const GUARDRAIL_ACTION_FIELD: &str = "amazon-bedrock-guardrailAction";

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

/// Python `str()` of a JSON value (used where the source concatenates arbitrary
/// values, e.g. `str(thinking_text)`).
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

/// Python truthiness of a JSON value (`if value:`).
fn py_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
    }
}

/// Python `json.dumps` with configurable `sort_keys` / `ensure_ascii`
/// (`", "` / `": "` separators — the bytes matter for tool argument strings).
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

// ---------------------------------------------------------------------------
// Model-id / region helpers and finish reasons.
// ---------------------------------------------------------------------------

fn first_prefix(model_id: &str) -> (String, bool, String) {
    let normalized = model_id.trim().to_ascii_lowercase();
    match normalized.split_once('.') {
        Some((prefix, rest)) => (prefix.to_string(), true, rest.to_string()),
        None => (normalized, false, String::new()),
    }
}

/// Geo/global cross-region inference-profile prefix of a model id (lowercased),
/// or `""` when the first segment is not a known prefix. Mirrors the prefix
/// half of `parse_bedrock_openai_model_id`, generalized to every model family.
pub fn region_prefix_for(model_id: &str) -> String {
    let (prefix, had_sep, _) = first_prefix(model_id);
    if had_sep && PROFILE_PREFIXES.contains(&prefix.as_str()) {
        prefix
    } else {
        String::new()
    }
}

/// Bare model id with a recognized geo/global prefix stripped (lowercased).
pub fn normalize_model_id(model_id: &str) -> String {
    let normalized = model_id.trim().to_ascii_lowercase();
    let (prefix, had_sep, rest) = first_prefix(model_id);
    if had_sep && PROFILE_PREFIXES.contains(&prefix.as_str()) {
        rest
    } else {
        normalized
    }
}

/// `_STOP_REASON_TO_FINISH_REASON`: Converse stopReason -> OpenAI
/// finish_reason (unknown / empty -> "stop"). The tool-call override is applied
/// by `normalize_response`, matching `_ResponseParts.build`.
pub fn map_finish_reason(stop_reason: Option<&str>) -> String {
    match stop_reason.unwrap_or("") {
        "end_turn" | "stop_sequence" => "stop",
        "tool_use" => "tool_calls",
        "max_tokens" => "length",
        "content_filtered" | "guardrail_intervened" => "content_filter",
        _ => "stop",
    }
    .to_string()
}

/// True when Bedrock substituted the reply with guardrail messaging: either a
/// Converse `stopReason` of `guardrail_intervened` / `content_filtered`, or the
/// InvokeModel `amazon-bedrock-guardrailAction == "INTERVENED"` field (top
/// level or under a `model_extra` wrapper).
pub fn guardrail_intervened(raw: &Value) -> bool {
    if let Some(reason) = str_of(obj_get(raw, "stopReason").unwrap_or(&Value::Null)) {
        if reason == "guardrail_intervened" || reason == "content_filtered" {
            return true;
        }
    }
    let action = obj_get(raw, GUARDRAIL_ACTION_FIELD).or_else(|| {
        obj_get(
            obj_get(raw, "model_extra").unwrap_or(&Value::Null),
            GUARDRAIL_ACTION_FIELD,
        )
    });
    matches!(str_of(action.unwrap_or(&Value::Null)), Some(value) if value.eq_ignore_ascii_case("INTERVENED"))
}

// ---------------------------------------------------------------------------
// Tool conversion.
// ---------------------------------------------------------------------------

/// `convert_tools_to_converse`: OpenAI `{"function": {...}}` -> Converse
/// `{"toolSpec": {...}}`.
pub fn convert_tools(tools: &[Value]) -> Vec<Value> {
    tools
        .iter()
        .map(|tool| {
            let function = obj_get(tool, "function").unwrap_or(&Value::Null);
            let name = str_of(obj_get(function, "name").unwrap_or(&Value::Null)).unwrap_or("");
            let description =
                str_of(obj_get(function, "description").unwrap_or(&Value::Null)).unwrap_or("");
            let parameters = obj_get(function, "parameters")
                .cloned()
                .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
            json!({
                "toolSpec": {
                    "name": name,
                    "description": description,
                    "inputSchema": {"json": parameters},
                }
            })
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Message conversion (OpenAI -> Converse).
// ---------------------------------------------------------------------------

fn empty_block() -> Value {
    json!({"text": EMPTY_PLACEHOLDER})
}

fn safe_text(text: &Value) -> String {
    let value = match text {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => py_str(other),
    };
    if value.trim().is_empty() {
        EMPTY_PLACEHOLDER.to_string()
    } else {
        value
    }
}

fn image_block_from_data_url(url: &str) -> Value {
    let (header, data) = url.split_once(',').unwrap_or((url, ""));
    let media_type = if let Some(rest) = header.strip_prefix("data:") {
        rest.split(';').next().unwrap_or("")
    } else {
        ""
    };
    let media_type = if media_type.is_empty() {
        "image/jpeg"
    } else {
        media_type
    };
    let raw = b64_decode(data).unwrap_or_else(|| data.as_bytes().to_vec());
    let format = media_type
        .rsplit('/')
        .next()
        .filter(|_| media_type.contains('/'))
        .unwrap_or("jpeg");
    json!({
        "image": {
            "format": format,
            "source": {"bytes": b64_encode(&raw)},
        }
    })
}

/// `_convert_content_to_converse`: OpenAI content -> Converse blocks; blank
/// text -> placeholder, remote image URLs -> text reference, data URLs -> image.
fn convert_content_to_converse(content: &Value) -> Vec<Value> {
    let Some(items) = content.as_array() else {
        return vec![json!({"text": safe_text(content)})];
    };
    let mut blocks = Vec::new();
    for part in items {
        if let Some(text) = str_of(part) {
            blocks.push(json!({"text": safe_text(&Value::String(text.to_string()))}));
            continue;
        }
        let Some(map) = as_object(part) else { continue };
        match str_of(map.get("type").unwrap_or(&Value::Null)).unwrap_or("") {
            "text" => {
                blocks.push(json!({"text": safe_text(map.get("text").unwrap_or(&Value::Null))}))
            }
            "image_url" => {
                let image_url = map.get("image_url").unwrap_or(&Value::Null);
                let url = str_of(obj_get(image_url, "url").unwrap_or(&Value::Null)).unwrap_or("");
                if url.starts_with("data:") {
                    blocks.push(image_block_from_data_url(url));
                } else {
                    blocks.push(json!({"text": format!("[Image: {url}]")}));
                }
            }
            _ => {}
        }
    }
    if blocks.is_empty() {
        vec![empty_block()]
    } else {
        blocks
    }
}

/// `_system_blocks`: system content -> text blocks; blank parts are dropped.
fn system_blocks(content: &Value) -> Vec<Value> {
    let parts: Vec<&Value> = if str_of(content).is_some() {
        vec![content]
    } else if let Some(items) = content.as_array() {
        items.iter().collect()
    } else {
        Vec::new()
    };
    let mut out = Vec::new();
    for part in parts {
        let text = if let Some(map) = as_object(part) {
            if str_of(map.get("type").unwrap_or(&Value::Null)) == Some("text") {
                map.get("text").cloned().unwrap_or(Value::Null)
            } else {
                part.clone()
            }
        } else {
            part.clone()
        };
        if let Some(text) = str_of(&text) {
            if !text.trim().is_empty() {
                out.push(json!({"text": text}));
            }
        }
    }
    out
}

fn tool_use_block(id: &str, name: &str, input: &Value) -> Value {
    json!({"toolUse": {"toolUseId": id, "name": name, "input": input}})
}

fn parse_tool_args(args: &Value) -> Value {
    match args {
        Value::String(raw) => serde_json::from_str::<Value>(raw).unwrap_or_else(|_| json!({})),
        Value::Null => json!({}),
        other => other.clone(),
    }
}

fn decode_redacted(encoded: Option<&Value>) -> Option<Vec<u8>> {
    let text = str_of(encoded?)?;
    if text.is_empty() {
        return None;
    }
    b64_decode(text)
}

fn redacted_reasoning_block(encoded: Option<&Value>) -> Option<Value> {
    let redacted = decode_redacted(encoded)?;
    Some(json!({"reasoningContent": {"redactedContent": b64_encode(&redacted)}}))
}

fn reasoning_text_block(text: &Value, signature: Option<&Value>) -> Value {
    let mut reasoning_text = Map::new();
    reasoning_text.insert(
        "text".to_string(),
        Value::String(str_of(text).unwrap_or("").to_string()),
    );
    if let Some(signature) = signature.and_then(str_of) {
        if !signature.is_empty() {
            reasoning_text.insert(
                "signature".to_string(),
                Value::String(signature.to_string()),
            );
        }
    }
    json!({"reasoningContent": {"reasoningText": Value::Object(reasoning_text)}})
}

/// `_replay_ordered_blocks`: rebuild the exact Bedrock block sequence captured
/// at normalization time; undecodable redacted entries are skipped.
fn replay_ordered_blocks(ordered: &[Value]) -> Vec<Value> {
    let mut blocks = Vec::new();
    for block in ordered {
        let Some(map) = as_object(block) else {
            continue;
        };
        if let Some(text) = map.get("text").and_then(str_of) {
            blocks.push(json!({"text": text}));
            continue;
        }
        if let Some(reasoning) = map
            .get("reasoningContent")
            .filter(|v| as_object(v).is_some())
        {
            if let Some(text) = reasoning.get("text").and_then(str_of) {
                let signature = reasoning
                    .get("signature")
                    .filter(|v| !str_of(v).is_none_or(str::is_empty));
                blocks.push(reasoning_text_block(
                    &Value::String(text.to_string()),
                    signature,
                ));
            }
            let encoded = reasoning.get("redactedContentBase64");
            if encoded.and_then(str_of).is_some_and(|s| !s.is_empty()) {
                if let Some(block) = redacted_reasoning_block(encoded) {
                    blocks.push(block);
                }
            }
            continue;
        }
        if let Some(tu) = map.get("toolUse").filter(|v| as_object(v).is_some()) {
            let id = str_of(tu.get("toolUseId").unwrap_or(&Value::Null)).unwrap_or("");
            let name = str_of(tu.get("name").unwrap_or(&Value::Null)).unwrap_or("");
            let input = tu.get("input").cloned().unwrap_or_else(|| json!({}));
            blocks.push(tool_use_block(id, name, &input));
        }
    }
    blocks
}

/// `_reasoning_details_blocks`: thinking from the persisted `reasoning_details`
/// in stored order (Anthropic shape, as Converse captures it).
fn reasoning_details_blocks(msg: &Value, claude: bool, own: bool) -> Vec<Value> {
    let mut blocks = Vec::new();
    let details = obj_get(msg, "reasoning_details").and_then(Value::as_array);
    for detail in details.into_iter().flatten() {
        let Some(map) = as_object(detail) else {
            continue;
        };
        match str_of(map.get("type").unwrap_or(&Value::Null)).unwrap_or("") {
            "thinking" => {
                let thinking = map.get("thinking").unwrap_or(&Value::Null);
                if str_of(thinking).is_some_and(|s| !s.trim().is_empty()) {
                    let signature = map
                        .get("signature")
                        .filter(|v| !str_of(v).is_none_or(str::is_empty));
                    if (claude || own) && signature.is_some() {
                        blocks.push(reasoning_text_block(thinking, signature));
                    } else if !claude {
                        blocks.push(reasoning_text_block(thinking, None));
                    }
                }
            }
            "redacted_thinking" => {
                let encoded = map
                    .get("data")
                    .filter(|v| !str_of(v).is_none_or(str::is_empty))
                    .or_else(|| map.get("redactedContentBase64"));
                if let Some(block) = redacted_reasoning_block(encoded) {
                    blocks.push(block);
                }
            }
            _ => {}
        }
    }
    let text = obj_get(msg, "reasoning_content").unwrap_or(&Value::Null);
    if blocks.is_empty() && !claude && str_of(text).is_some_and(|s| !s.trim().is_empty()) {
        blocks.push(reasoning_text_block(text, None));
    }
    blocks
}

/// Anthropic Messages block -> Converse block (thinking / redacted_thinking /
/// text / tool_use). Tool-use input is re-sourced from the redacted
/// `tool_calls` arguments.
fn anthropic_ordered_blocks(msg: &Value) -> Vec<Value> {
    let mut args = Map::new();
    for tc in obj_get(msg, "tool_calls")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(map) = as_object(tc) {
            if let Some(id) = str_of(map.get("id").unwrap_or(&Value::Null)) {
                let raw = obj_get(map.get("function").unwrap_or(&Value::Null), "arguments")
                    .cloned()
                    .unwrap_or_else(|| json!("{}"));
                args.insert(id.to_string(), parse_tool_args(&raw));
            }
        }
    }
    let mut blocks = Vec::new();
    for block in obj_get(msg, "anthropic_content_blocks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(map) = as_object(block) else {
            continue;
        };
        match str_of(map.get("type").unwrap_or(&Value::Null)).unwrap_or("") {
            "thinking" => blocks.push(reasoning_text_block(
                map.get("thinking").unwrap_or(&Value::Null),
                map.get("signature"),
            )),
            "redacted_thinking" => {
                if let Some(block) = redacted_reasoning_block(map.get("data")) {
                    blocks.push(block);
                }
            }
            "text" => {
                let text = map.get("text").unwrap_or(&Value::Null);
                if str_of(text).is_some_and(|s| !s.trim().is_empty()) {
                    blocks.push(json!({"text": text}));
                }
            }
            "tool_use" => {
                let id = str_of(map.get("id").unwrap_or(&Value::Null)).unwrap_or("");
                let name = str_of(map.get("name").unwrap_or(&Value::Null)).unwrap_or("");
                let input = args
                    .get(id)
                    .cloned()
                    .or_else(|| map.get("input").cloned())
                    .unwrap_or_else(|| json!({}));
                blocks.push(tool_use_block(id, name, &input));
            }
            _ => {}
        }
    }
    blocks
}

/// `_assistant_blocks`: assistant message -> Converse blocks from the first
/// carrier that yields any.
fn assistant_blocks(msg: &Value, content: &Value, claude: bool, own: bool) -> Vec<Value> {
    if let Some(ordered) = obj_get(msg, "bedrock_content_blocks").and_then(Value::as_array) {
        let blocks = replay_ordered_blocks(ordered);
        if !blocks.is_empty() {
            return blocks;
        }
    }
    if claude {
        let blocks = anthropic_ordered_blocks(msg);
        if !blocks.is_empty() {
            return blocks;
        }
    }
    let mut blocks = reasoning_details_blocks(msg, claude, own);
    if let Some(text) = str_of(content) {
        if !text.trim().is_empty() {
            blocks.push(json!({"text": text}));
        }
    } else if content.is_array() {
        blocks.extend(convert_content_to_converse(content));
    }
    for tc in obj_get(msg, "tool_calls")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(map) = as_object(tc) else { continue };
        let function = map.get("function").unwrap_or(&Value::Null);
        let name = str_of(obj_get(function, "name").unwrap_or(&Value::Null)).unwrap_or("");
        let args = obj_get(function, "arguments")
            .cloned()
            .unwrap_or_else(|| json!("{}"));
        let id = str_of(map.get("id").unwrap_or(&Value::Null)).unwrap_or("");
        blocks.push(tool_use_block(id, name, &parse_tool_args(&args)));
    }
    blocks
}

const CONVERSE_ISSUER_TYPE: &str = "bedrock.native_assistant";
const REPLAY_STRIP: [&str; 3] = ["deepseek.r1", "deepseek-r1", "moonshotai.kimi-k3"];
const REPLAY_ISSUER: [&str; 1] = ["openai.gpt-6"];

#[derive(Clone, Copy)]
enum ReplayPolicy {
    Signed,
    Strip,
    Unsigned,
    Issuer,
}

fn replay_policy(model: &str) -> ReplayPolicy {
    let lowered = model.to_ascii_lowercase();
    if lowered.contains("claude") {
        ReplayPolicy::Signed
    } else if REPLAY_ISSUER.iter().any(|p| lowered.contains(p)) {
        ReplayPolicy::Issuer
    } else if REPLAY_STRIP.iter().any(|p| lowered.contains(p)) {
        ReplayPolicy::Strip
    } else {
        ReplayPolicy::Unsigned
    }
}

fn issuer_of(msg: &Value) -> Option<String> {
    obj_get(msg, "reasoning_details")
        .and_then(Value::as_array)?
        .iter()
        .find_map(|detail| {
            let map = as_object(detail)?;
            if str_of(map.get("type").unwrap_or(&Value::Null)) == Some(CONVERSE_ISSUER_TYPE) {
                str_of(map.get("model").unwrap_or(&Value::Null)).map(str::to_string)
            } else {
                None
            }
        })
}

fn minted_outside_claude(issuer: Option<&str>) -> bool {
    match issuer {
        None => false,
        Some(value) => !matches!(replay_policy(value), ReplayPolicy::Signed),
    }
}

#[derive(Clone, Copy)]
enum Keep {
    Verbatim,
    Without,
    Unsigned,
}

fn reasoning_filter(policy: ReplayPolicy, issuer: Option<&str>, own: bool, in_loop: bool) -> Keep {
    let (prior, loop_keep) = match policy {
        ReplayPolicy::Signed => (Keep::Verbatim, Keep::Verbatim),
        ReplayPolicy::Strip => (Keep::Without, Keep::Verbatim),
        ReplayPolicy::Unsigned => (Keep::Unsigned, Keep::Verbatim),
        ReplayPolicy::Issuer => (Keep::Without, Keep::Without),
    };
    if own {
        return if in_loop || matches!(policy, ReplayPolicy::Unsigned | ReplayPolicy::Issuer) {
            Keep::Verbatim
        } else {
            prior
        };
    }
    if let Some(issuer) = issuer {
        return if matches!(policy, ReplayPolicy::Signed) && minted_outside_claude(Some(issuer)) {
            Keep::Without
        } else {
            prior
        };
    }
    if in_loop { loop_keep } else { prior }
}

fn keep_block(block: Value, keep: Keep) -> Option<Value> {
    match keep {
        Keep::Verbatim => Some(block),
        Keep::Without => {
            if obj_get(&block, "reasoningContent").is_some() {
                None
            } else {
                Some(block)
            }
        }
        Keep::Unsigned => {
            let Some(reasoning) =
                obj_get(&block, "reasoningContent").filter(|v| as_object(v).is_some())
            else {
                return Some(block);
            };
            let text = obj_get(
                obj_get(reasoning, "reasoningText").unwrap_or(&Value::Null),
                "text",
            )
            .and_then(str_of)
            .filter(|s| !s.trim().is_empty());
            text.map(|value| json!({"reasoningContent": {"reasoningText": {"text": value}}}))
        }
    }
}

/// `convert_messages_to_converse`: OpenAI messages -> `(system, messages)`.
/// Tool results become `toolResult` user blocks; same-role neighbours merge and
/// user placeholders pad the ends to enforce strict user/assistant alternation.
pub fn convert_messages(model: &str, messages: &[Value]) -> (Option<Vec<Value>>, Vec<Value>) {
    let policy = replay_policy(model);
    let loop_start = messages
        .iter()
        .rposition(|msg| str_of(obj_get(msg, "role").unwrap_or(&Value::Null)) == Some("user"))
        .map(|idx| idx as i64)
        .unwrap_or(-1);
    let mut system: Vec<Value> = Vec::new();
    let mut converse: Vec<Value> = Vec::new();

    let append_turn = |converse: &mut Vec<Value>, role: &str, blocks: Vec<Value>| {
        if let Some(last) = converse.last_mut() {
            if str_of(obj_get(last, "role").unwrap_or(&Value::Null)) == Some(role) {
                if let Some(content) = obj_get(last, "content").and_then(Value::as_array) {
                    // Extend through a clone-rebuild to keep the helper total.
                    let mut combined = content.to_vec();
                    combined.extend(blocks);
                    if let Value::Object(map) = last {
                        map.insert("content".to_string(), Value::Array(combined));
                    }
                    return;
                }
            }
        }
        converse.push(json!({"role": role, "content": blocks}));
    };

    for (idx, msg) in messages.iter().enumerate() {
        let role = str_of(obj_get(msg, "role").unwrap_or(&Value::Null)).unwrap_or("");
        let content = obj_get(msg, "content").unwrap_or(&Value::Null);
        match role {
            "system" => system.extend(system_blocks(content)),
            "tool" => {
                let result_content = if content.is_string() {
                    content.clone()
                } else {
                    Value::String(py_dump(content, false, true))
                };
                let id = str_of(obj_get(msg, "tool_call_id").unwrap_or(&Value::Null)).unwrap_or("");
                let tool_result = json!({
                    "toolResult": {
                        "toolUseId": id,
                        "content": [{"text": safe_text(&result_content)}],
                    }
                });
                append_turn(&mut converse, "user", vec![tool_result]);
            }
            "assistant" => {
                let issuer = issuer_of(msg);
                let own = issuer.as_deref() == Some(model);
                let in_loop = idx as i64 >= loop_start;
                let keep = reasoning_filter(policy, issuer.as_deref(), own, in_loop);
                let blocks =
                    assistant_blocks(msg, content, matches!(policy, ReplayPolicy::Signed), own);
                let blocks: Vec<Value> = blocks
                    .into_iter()
                    .filter_map(|b| keep_block(b, keep))
                    .collect();
                append_turn(
                    &mut converse,
                    "assistant",
                    if blocks.is_empty() {
                        vec![empty_block()]
                    } else {
                        blocks
                    },
                );
            }
            "user" => append_turn(&mut converse, "user", convert_content_to_converse(content)),
            _ => {}
        }
    }
    let first_role = converse
        .first()
        .and_then(|m| str_of(obj_get(m, "role").unwrap_or(&Value::Null)));
    if first_role == Some("assistant") {
        converse.insert(0, json!({"role": "user", "content": [empty_block()]}));
    }
    let last_role = converse
        .last()
        .and_then(|m| str_of(obj_get(m, "role").unwrap_or(&Value::Null)));
    if last_role == Some("assistant") {
        converse.push(json!({"role": "user", "content": [empty_block()]}));
    }
    (
        if system.is_empty() {
            None
        } else {
            Some(system)
        },
        converse,
    )
}

// ---------------------------------------------------------------------------
// Request assembly.
// ---------------------------------------------------------------------------

/// Pure slice of `build_converse_kwargs`: message/tool conversion plus an
/// injected `inference_config`. CachePoints, guardrailConfig and reasoning
/// switches are PARTIAL (see module docstring).
pub fn build_request(
    model_id: &str,
    messages: &[Value],
    tools: Option<&[Value]>,
    inference_config: &Value,
) -> Value {
    let (system, converse_messages) = convert_messages(model_id, messages);
    let mut request = Map::new();
    request.insert("modelId".to_string(), Value::String(model_id.to_string()));
    request.insert("messages".to_string(), Value::Array(converse_messages));
    if let Some(system) = system {
        request.insert("system".to_string(), Value::Array(system));
    }
    let converted = tools.map(convert_tools).unwrap_or_default();
    if !converted.is_empty() {
        request.insert("toolConfig".to_string(), json!({"tools": converted}));
    }
    if as_object(inference_config).is_some_and(|m| !m.is_empty()) {
        request.insert("inferenceConfig".to_string(), inference_config.clone());
    }
    Value::Object(request)
}

// ---------------------------------------------------------------------------
// Response normalization (Bedrock Converse -> shared normalized shape).
// ---------------------------------------------------------------------------

/// Shared normalized response shape used by the other provider codecs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BedrockNormalized {
    pub content: Option<String>,
    pub tool_calls: Option<Vec<Value>>,
    pub finish_reason: String,
    pub reasoning: Option<String>,
    pub reasoning_details: Option<Value>,
    pub usage: Value,
    pub model: String,
    pub bedrock_content_blocks: Option<Value>,
}

impl BedrockNormalized {
    pub fn as_json(&self) -> Value {
        json!({
            "content": self.content,
            "tool_calls": self.tool_calls,
            "finish_reason": self.finish_reason,
            "reasoning": self.reasoning,
            "reasoning_details": self.reasoning_details,
            "usage": self.usage,
            "model": self.model,
            "bedrock_content_blocks": self.bedrock_content_blocks,
        })
    }
}

fn encode_redacted(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Array(items) => Some(b64_encode(
            &items
                .iter()
                .filter_map(Value::as_u64)
                .map(|n| n as u8)
                .collect::<Vec<_>>(),
        )),
        _ => None,
    }
}

fn absorb_reasoning(reasoning: &Value, block: &mut Map<String, Value>, redacted: &mut Vec<Value>) {
    let Some(mut source) = as_object(reasoning).cloned() else {
        return;
    };
    if let Some(nested) = source
        .get("reasoningText")
        .filter(|v| as_object(v).is_some())
        .cloned()
    {
        if let Some(src) = as_object(&nested) {
            for (key, value) in src {
                source.insert(key.clone(), value.clone());
            }
        }
    }
    // Python: `thinking_text = reasoning.get("text", "")` then `if thinking_text:`.
    // An absent key defaults to "" (falsy) — never `str(None)` == "None".
    let text_value = source
        .get("text")
        .cloned()
        .unwrap_or_else(|| Value::String(String::new()));
    if py_truthy(&text_value) {
        let thinking = py_str(&text_value);
        let prior = match block.get("text") {
            Some(Value::String(s)) => s.clone(),
            Some(other) => py_str(other),
            None => String::new(),
        };
        block.insert("text".to_string(), Value::String(prior + &thinking));
    }
    if let Some(signature) = source.get("signature").and_then(str_of) {
        if !signature.is_empty() {
            let prior = block
                .get("signature")
                .and_then(str_of)
                .unwrap_or("")
                .to_string();
            block.insert("signature".to_string(), Value::String(prior + signature));
        }
    }
    if let Some(encoded) = encode_redacted(source.get("redactedContent").unwrap_or(&Value::Null)) {
        redacted.push(json!({"type": "redacted_thinking", "data": encoded}));
        block.insert("redactedContentBase64".to_string(), Value::String(encoded));
    }
}

fn persisted_reasoning_details(ordered: &[Value]) -> Option<Value> {
    let mut details: Vec<Value> = Vec::new();
    for block in ordered {
        let Some(reasoning) = obj_get(block, "reasoningContent").filter(|v| as_object(v).is_some())
        else {
            continue;
        };
        if let Some(text) = reasoning.get("text").and_then(str_of) {
            if !text.is_empty() {
                let mut detail = Map::new();
                detail.insert("type".to_string(), Value::String("thinking".to_string()));
                detail.insert("thinking".to_string(), Value::String(text.to_string()));
                if let Some(signature) = reasoning.get("signature").and_then(str_of) {
                    if !signature.is_empty() {
                        detail.insert(
                            "signature".to_string(),
                            Value::String(signature.to_string()),
                        );
                    }
                }
                details.push(Value::Object(detail));
            }
        }
        if let Some(encoded) = reasoning.get("redactedContentBase64").and_then(str_of) {
            if !encoded.is_empty() {
                details.push(json!({"type": "redacted_thinking", "data": encoded}));
            }
        }
    }
    if details.is_empty() {
        None
    } else {
        Some(Value::Array(details))
    }
}

fn usage_of(raw: &Value) -> Value {
    let count = |key: &str| -> i64 { obj_get(raw, key).and_then(Value::as_i64).unwrap_or(0) };
    let input = count("inputTokens");
    let cache_read = count("cacheReadInputTokens");
    let cache_write = count("cacheWriteInputTokens");
    let output = count("outputTokens");
    let prompt = input + cache_read + cache_write;
    json!({
        "prompt_tokens": prompt,
        "completion_tokens": output,
        "total_tokens": prompt + output,
        "cache_read_input_tokens": cache_read,
        "cache_creation_input_tokens": cache_write,
    })
}

/// `normalize_converse_response`: map `output.message.content` blocks
/// (text / toolUse / reasoningContent) to the shared normalized response shape.
pub fn normalize_response(raw: &Value) -> BedrockNormalized {
    let content = obj_get(obj_get(raw, "output").unwrap_or(&Value::Null), "message")
        .and_then(|m| obj_get(m, "content"))
        .and_then(Value::as_array);
    let mut text_parts: Vec<String> = Vec::new();
    let mut ordered: Vec<Value> = Vec::new();
    let mut tool_calls: Vec<Value> = Vec::new();
    let mut redacted_details: Vec<Value> = Vec::new();

    for block in content.into_iter().flatten() {
        if let Some(text) = obj_get(block, "text").and_then(str_of) {
            text_parts.push(text.to_string());
            ordered.push(json!({"text": text}));
            continue;
        }
        if let Some(reasoning) =
            obj_get(block, "reasoningContent").filter(|v| as_object(v).is_some())
        {
            let mut ordered_reasoning = Map::new();
            absorb_reasoning(reasoning, &mut ordered_reasoning, &mut redacted_details);
            if !ordered_reasoning.is_empty() {
                ordered.push(json!({"reasoningContent": Value::Object(ordered_reasoning)}));
            }
            continue;
        }
        if let Some(tu) = obj_get(block, "toolUse").filter(|v| as_object(v).is_some()) {
            let id = str_of(tu.get("toolUseId").unwrap_or(&Value::Null)).unwrap_or("");
            let name = str_of(tu.get("name").unwrap_or(&Value::Null)).unwrap_or("");
            let input = tu.get("input").cloned().unwrap_or_else(|| json!({}));
            ordered.push(tool_use_block(id, name, &input));
            tool_calls.push(json!({
                "id": id,
                "name": name,
                "arguments": py_dump(&input, false, true),
            }));
        }
    }

    let content = if text_parts.is_empty() {
        None
    } else {
        Some(text_parts.join("\n"))
    };
    let reasoning = {
        let texts: Vec<&str> = ordered
            .iter()
            .filter_map(|b| obj_get(b, "reasoningContent"))
            .filter_map(|r| obj_get(r, "text").and_then(str_of))
            .filter(|s| !s.is_empty())
            .collect();
        if texts.is_empty() {
            None
        } else {
            Some(texts.join("\n\n"))
        }
    };
    let reasoning_details = persisted_reasoning_details(&ordered).or_else(|| {
        if redacted_details.is_empty() {
            None
        } else {
            Some(Value::Array(redacted_details))
        }
    });
    let stop = obj_get(raw, "stopReason")
        .and_then(str_of)
        .filter(|s| !s.is_empty())
        .unwrap_or("end_turn");
    let mut finish_reason = map_finish_reason(Some(stop));
    if !tool_calls.is_empty() && finish_reason == "stop" {
        finish_reason = "tool_calls".to_string();
    }
    let model = str_of(obj_get(raw, "modelId").unwrap_or(&Value::Null))
        .unwrap_or("")
        .to_string();

    BedrockNormalized {
        content,
        tool_calls: if tool_calls.is_empty() {
            None
        } else {
            Some(tool_calls)
        },
        finish_reason,
        reasoning,
        reasoning_details,
        usage: usage_of(obj_get(raw, "usage").unwrap_or(&Value::Null)),
        model,
        bedrock_content_blocks: if ordered.is_empty() {
            None
        } else {
            Some(Value::Array(ordered))
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finish_reason_mapping() {
        assert_eq!(map_finish_reason(Some("end_turn")), "stop");
        assert_eq!(map_finish_reason(Some("tool_use")), "tool_calls");
        assert_eq!(map_finish_reason(Some("max_tokens")), "length");
        assert_eq!(
            map_finish_reason(Some("guardrail_intervened")),
            "content_filter"
        );
        assert_eq!(map_finish_reason(None), "stop");
    }

    #[test]
    fn model_id_helpers() {
        assert_eq!(region_prefix_for("us.openai.gpt-5.4"), "us");
        assert_eq!(region_prefix_for("anthropic.claude-3"), "");
        assert_eq!(
            normalize_model_id("GLOBAL.OpenAI.GPT-5.4"),
            "openai.gpt-5.4"
        );
    }

    #[test]
    fn guardrail_predicate() {
        assert!(guardrail_intervened(
            &json!({"stopReason": "guardrail_intervened"})
        ));
        assert!(guardrail_intervened(
            &json!({"amazon-bedrock-guardrailAction": "intervened"})
        ));
        assert!(!guardrail_intervened(&json!({"stopReason": "end_turn"})));
    }
}
