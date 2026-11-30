//! OpenAI-compatible chat-completions client.
//!
//! The wire shapes here intentionally match the Python agent's transports so
//! providers, tool schemas, and message envelopes stay compatible.

use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::{BackendError, Result};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl Message {
    pub fn text(role: &str, text: &str) -> Self {
        Self {
            role: role.to_string(),
            content: Some(Value::String(text.to_string())),
            tool_calls: None,
            tool_call_id: None,
        }
    }

    pub fn tool(tool_call_id: String, output: String) -> Self {
        Self {
            role: "tool".to_string(),
            content: Some(Value::String(output)),
            tool_calls: None,
            tool_call_id: Some(tool_call_id),
        }
    }

    /// Best-effort plain text of a message content field.
    pub fn text_content(&self) -> &str {
        match &self.content {
            Some(Value::String(s)) => s.as_str(),
            _ => "",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub function: FunctionCall,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FunctionCall {
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolSpec {
    #[serde(rename = "type")]
    pub kind: String,
    pub function: FunctionSpec,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FunctionSpec {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

impl ToolSpec {
    pub fn new(name: &str, description: &str, parameters: Value) -> Self {
        Self {
            kind: "function".to_string(),
            function: FunctionSpec {
                name: name.to_string(),
                description: description.to_string(),
                parameters,
            },
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct ChatResponse {
    pub choices: Vec<Choice>,
}

#[derive(Debug, Deserialize)]
pub struct Choice {
    pub message: Message,
    pub finish_reason: Option<String>,
}

pub struct LlmClient {
    /// The native binary now uses the parity-verified transport from
    /// `hermes_providers` rather than its own hand-rolled HTTP code.
    transport: hermes_providers::Transport,
}

impl LlmClient {
    pub fn new(base_url: &str, api_key: &str) -> Result<Self> {
        Self::with_mode(
            base_url,
            api_key,
            hermes_providers::ApiMode::ChatCompletions,
        )
    }

    /// Build a client for an explicit wire dialect. The backend's `Config`
    /// derives the mode from the configured model/endpoint (F3.8).
    pub fn with_mode(
        base_url: &str,
        api_key: &str,
        mode: hermes_providers::ApiMode,
    ) -> Result<Self> {
        let provider = match mode {
            hermes_providers::ApiMode::ChatCompletions => "openai",
            hermes_providers::ApiMode::AnthropicMessages => "anthropic",
        };
        let transport = hermes_providers::Transport::new(base_url, api_key, "", provider)
            .map_err(|e| BackendError::Llm(format!("client build failed: {e}")))?
            .with_api_mode(mode);
        Ok(Self { transport })
    }

    /// Async chat seam (F4.4): lets the turn loop be exercised against recorded
    /// responses without network or credentials.
    pub fn complete(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolSpec],
    ) -> impl std::future::Future<Output = Result<ChatResponse>> + Send {
        self.chat(model, messages, tools)
    }

    pub async fn chat(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolSpec],
    ) -> Result<ChatResponse> {
        let (values, specs) = wire_parts(messages, tools)?;
        let response = self
            .transport
            .with_model(model)
            .chat(&values, Some(&specs))
            .await
            .map_err(|e| BackendError::Llm(e.to_string()))?;
        Ok(serde_json::from_value(response)?)
    }

    /// Streaming chat completion. Each text delta from the provider is handed to
    /// `on_delta` as it arrives (mid-turn), before the full text is returned.
    ///
    /// Message/tool conversion is shared with [`Self::chat`] through
    /// [`wire_parts`], so the wire shape is identical on both paths. The
    /// transport's cancellation flag is created locally: a never-cancelled turn
    /// (cancellation is owned by the host, which may wrap this method).
    pub async fn chat_stream<F>(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolSpec],
        on_delta: &mut F,
    ) -> Result<String>
    where
        F: FnMut(&str),
    {
        let (values, specs) = wire_parts(messages, tools)?;
        let cancelled = AtomicBool::new(false);
        self.transport
            .with_model(model)
            .chat_stream(&values, Some(&specs), on_delta, &cancelled)
            .await
            .map_err(|e| BackendError::Llm(e.to_string()))
    }
}

/// The one wire conversion shared by `chat` and `chat_stream`. Keeping it in a
/// single place is what makes the streaming path byte-identical to the
/// non-streaming path (no second, drifting serializer).
fn wire_parts(messages: &[Message], tools: &[ToolSpec]) -> Result<(Vec<Value>, Vec<Value>)> {
    let values = messages
        .iter()
        .map(serde_json::to_value)
        .collect::<std::result::Result<_, _>>()?;
    let specs = tools
        .iter()
        .map(serde_json::to_value)
        .collect::<std::result::Result<_, _>>()?;
    Ok((values, specs))
}

/// Testable core of the streaming callback path. Performs the same conversion
/// as `chat`/`chat_stream`, then drives a synchronous stand-in for the provider
/// with the identical `FnMut(&str)` callback. The async transport call itself
/// is a thin `await` over this shape, so a fake provider can exercise the
/// conversion and callback delivery without network or credentials.
#[cfg(test)]
pub(crate) fn drive_stream_with<F>(
    messages: &[Message],
    tools: &[ToolSpec],
    on_delta: &mut F,
    provider: impl FnOnce(&[Value], Option<&[Value]>, &mut F) -> std::result::Result<String, String>,
) -> Result<String>
where
    F: FnMut(&str),
{
    let (values, specs) = wire_parts(messages, tools)?;
    provider(&values, Some(&specs), on_delta).map_err(BackendError::Llm)
}

/// Build the canonical system prompt for the Rust backend core.
pub fn system_prompt() -> String {
    "You are Hermes, a helpful AI agent. Use the provided tools when they help \
     answer the user. Be concise and accurate."
        .to_string()
}

/// A minimal user message envelope used by the CLI (kept separate from the
/// transport so richer multimodal content can be added later).
pub fn user_message(text: &str) -> Message {
    Message::text("user", text)
}

/// Empty JSON object schema for tools that take no arguments.
pub fn empty_schema() -> Value {
    json!({"type": "object", "properties": {}})
}

// ─── Turn-phase message utilities (F4-Loop phases A+C) ────────────────────────────────────
//
// Deterministic, message-shape helpers the Python turn loop runs on every request copy
// before the transport call. Each function names its Python owner; the parity contract
// is `migration/fixtures/turn_loop_phases.json` replayed by
// `tests/turn_loop_phases_parity.rs`. Python messages are JSON dicts, so these operate
// on `serde_json::Value` (the crate enables `preserve_order` to mirror dict key order).

/// Roles the OpenAI-compatible APIs accept. Owner: `run_agent.py::AIAgent._VALID_API_ROLES`.
const VALID_API_ROLES: [&str; 6] = [
    "system",
    "user",
    "assistant",
    "tool",
    "function",
    "developer",
];

/// Placeholder substituted into empty non-final wire rows. Owner:
/// `agent/agent_runtime_helpers_placeholders.py::_INTERRUPTED_PLACEHOLDER`.
pub const INTERRUPTED_PLACEHOLDER: &str = "[interrupt: no assistant output for this turn]";

/// Stub content injected for a positionally unanswered tool call. Owner:
/// `agent/agent_runtime_helpers.py::_pair_tool_calls_positionally`.
const RESULT_UNAVAILABLE_STUB: &str = "[Result unavailable — see context summary above]";

/// Sentinel tool name for a blank/missing call name. Owner:
/// `agent/message_sanitization.py::coerce_tool_name`.
const INVALID_TOOL_CALL: &str = "invalid_tool_call";

/// Fold a wire `finish_reason` to the lowercase OpenAI contract value. Owner:
/// `agent/message_sanitization.py::normalize_finish_reason` (`_FINISH_REASON_ALIASES`).
pub fn normalize_finish_reason(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    if raw.is_empty() {
        return Some(raw.to_string());
    }
    let lowered = raw.to_lowercase();
    let folded = match lowered.as_str() {
        "max_tokens" => "length", // Gemini-native / Anthropic-style cap reason
        "end" => "stop",          // some gateways' clean-completion spelling
        "function_call" => "tool_calls", // OpenAI legacy pre-tools spelling
        _ => lowered.as_str(),
    };
    Some(folded.to_string())
}

/// CJK/Hangul/Kana codepoints priced ~1 token each. Owner:
/// `agent/model_metadata.py::_CJK_DENSE_RE`.
fn is_cjk_token_dense(c: char) -> bool {
    matches!(c as u32,
        0x1100..=0x11FF | 0x2E80..=0x9FFF | 0xA960..=0xA97F | 0xAC00..=0xD7AF
        | 0xF900..=0xFAFF | 0xFF00..=0xFFEF)
}

/// Rough token estimate: CJK-dense codepoints ~1 token each, everything else
/// `ceil(UTF-8 bytes / 4)`. Owner: `agent/model_metadata.py::estimate_tokens_rough`.
pub fn estimate_tokens_rough(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    if text.is_ascii() {
        return text.len().div_ceil(4);
    }
    let mut dense = 0usize;
    let mut rest_bytes = 0usize;
    for c in text.chars() {
        if is_cjk_token_dense(c) {
            dense += 1;
        } else {
            rest_bytes += c.len_utf8();
        }
    }
    dense + rest_bytes.div_ceil(4)
}

/// Exact serialized byte size of the request payload (a 413 is a BYTE-size error the
/// token estimator cannot score). Owner:
/// `agent/message_sanitization.py::serialized_messages_bytes` (`json.dumps(..., separators=(",",":"))`).
pub fn serialized_messages_bytes(messages: &[Value]) -> usize {
    match serde_json::to_string(messages) {
        Ok(text) => text.len(),
        // Non-serializable values fall back so a malformed message can never crash recovery.
        Err(_) => messages.iter().map(|m| m.to_string().len()).sum(),
    }
}

/// Recursively sort object keys: the canonical wire form of tool-call argument JSON
/// (`json.dumps(obj, sort_keys=True, separators=(",", ":"))`). Owner:
/// `agent/conversation_loop.py::_canonicalize_tool_call_arguments`.
pub fn canonicalize_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = serde_json::Map::new();
            for key in keys {
                out.insert(key.clone(), canonicalize_json(&map[key]));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_json).collect()),
        other => other.clone(),
    }
}

/// Canonical wire form of a tool-call arguments JSON string; `None` on malformed input
/// (the caller falls back to [`repair_tool_call_arguments`]). Owner:
/// `agent/conversation_loop.py::_canonicalize_tool_call_arguments`.
pub fn canonicalize_tool_call_arguments(raw: &str) -> Option<String> {
    let parsed: Value = serde_json::from_str(raw).ok()?;
    Some(compact(&parsed))
}

/// Repair malformed tool_call argument JSON (truncation, trailing commas, control
/// chars); `"{}"` when unrepairable so the request succeeds. Owner:
/// `agent/message_sanitization.py::_repair_tool_call_arguments` (passes 2-5; pass 0's
/// `strict=False` control-char tolerance is folded into the escape pass because
/// `serde_json` rejects raw control chars outright).
pub fn repair_tool_call_arguments(raw: &str, tool_name: &str) -> String {
    let raw_stripped = raw.trim();
    if raw_stripped.is_empty() || raw_stripped == "None" {
        return "{}".to_string();
    }
    // Pass 0/5 combined: parse as-is, else with control chars escaped as \uXXXX.
    if let Ok(parsed) = serde_json::from_str::<Value>(raw_stripped) {
        return compact(&parsed);
    }
    // Pass 2: strip trailing commas before structural closers.
    let without_trailing_commas = strip_trailing_commas(raw_stripped);
    // Pass 3: close the JSON prefix's open braces/brackets in stack order; `None`
    // when the text ends inside an unterminated string (unrecoverable).
    let rebalanced = rebalance_json_closers(&without_trailing_commas)
        .unwrap_or_else(|| without_trailing_commas.clone());
    // Pass 4: trim excess closers (bounded at 50 like Python).
    let mut fixed = rebalanced;
    for _ in 0..50 {
        let loads_ok = serde_json::from_str::<Value>(&fixed).is_ok();
        let excess_closer = (fixed.ends_with('}')
            && fixed.matches('}').count() > fixed.matches('{').count())
            || (fixed.ends_with(']') && fixed.matches(']').count() > fixed.matches('[').count());
        if loads_ok || !excess_closer {
            break;
        }
        fixed.pop();
    }
    if serde_json::from_str::<Value>(&fixed).is_ok() {
        return fixed;
    }
    // Pass 5: escape control chars inside strings, then retry.
    let escaped = escape_control_chars_in_json_strings(&fixed);
    if escaped != fixed && serde_json::from_str::<Value>(&escaped).is_ok() {
        return escaped;
    }
    tracing::debug!("unrepairable tool_call arguments for {tool_name}; replaced with empty object");
    "{}".to_string()
}

/// Compact separators (`,`/`:`) with Python's `ensure_ascii=False` byte shape.
fn compact(value: &Value) -> String {
    canonicalize_json(value).to_string()
}

/// `re.sub(r",\s*([}\]])", r"\1", raw)`. Owner:
/// `agent/message_sanitization.py::_repair_tool_call_arguments` pass 2.
fn strip_trailing_commas(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        // Byte-level scan is safe here: `,`/`}`/`]` are ASCII, and multi-byte UTF-8
        // continuation bytes are >= 0x80, so they can never match these arms.
        if b == b',' {
            let mut j = i + 1;
            while j < bytes.len() && (bytes[j] as char).is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && (bytes[j] == b'}' || bytes[j] == b']') {
                i += 1; // drop the comma; whitespace before the closer stays
                continue;
            }
        }
        let ch_len = utf8_char_len(b);
        out.push_str(&raw[i..i + ch_len]);
        i += ch_len;
    }
    out
}

fn utf8_char_len(b: u8) -> usize {
    match b {
        0x00..=0x7F => 1,
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF7 => 4,
        _ => 1, // invalid continuation start: copy one byte to keep the scan moving
    }
}

/// Close a JSON prefix's open braces/brackets in stack order, ignoring delimiters
/// inside string values; `None` when the text ends inside an unterminated string.
/// Owner: `agent/message_sanitization.py::_rebalance_json_closers`.
fn rebalance_json_closers(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len() + 8);
    let mut stack: Vec<char> = Vec::new();
    let mut in_string = false;
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_string {
            if ch == '\\' {
                out.push(ch);
                if let Some(next) = chars.next() {
                    out.push(next);
                }
                continue;
            }
            if ch == '"' {
                in_string = false;
            }
        } else if ch == '"' {
            in_string = true;
        } else if ch == '{' || ch == '[' {
            stack.push(ch);
        } else if ch == '}' || ch == ']' {
            let closer_for = |open: char| if open == '{' { '}' } else { ']' };
            if stack.iter().rev().any(|&open| closer_for(open) == ch) {
                while stack.last().is_some_and(|&open| closer_for(open) != ch) {
                    let open = stack.pop()?;
                    out.push(closer_for(open));
                }
                stack.pop();
            }
        }
        out.push(ch);
    }
    if in_string {
        return None;
    }
    for open in stack.into_iter().rev() {
        out.push(if open == '{' { '}' } else { ']' });
    }
    Some(out)
}

/// Escape literal control chars inside JSON string values as `\uXXXX`. Owner:
/// `agent/message_sanitization.py::_escape_invalid_chars_in_json_strings`.
fn escape_control_chars_in_json_strings(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_string = false;
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_string && ch == '\\' {
            out.push(ch);
            if let Some(next) = chars.next() {
                out.push(next);
            }
            continue;
        }
        if ch == '"' {
            in_string = !in_string;
        }
        if in_string && (ch as u32) < 0x20 {
            out.push_str(&format!("\\u{:04x}", ch as u32));
        } else {
            out.push(ch);
        }
    }
    out
}

/// Coerce a replayed tool/function name to `^[A-Za-z0-9_-]{1,64}$`; valid names pass
/// through unchanged (prompt-cache safe), invalid runs collapse to `_` and the result
/// is cut at 64, empty/all-invalid becomes `invalid_tool_call`. Owner:
/// `agent/message_sanitization.py::coerce_tool_name`.
pub fn coerce_tool_name(name: Option<&str>) -> String {
    let Some(name) = name else {
        return INVALID_TOOL_CALL.to_string();
    };
    let valid = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    if !name.is_empty() && name.len() <= 64 && name.chars().all(valid) {
        return name.to_string();
    }
    let coerced: String = name
        .trim()
        .chars()
        .map(|c| if valid(c) { c } else { '_' })
        .collect();
    let collapsed = collapse_underscore_runs(&coerced);
    let trimmed = collapsed.trim_matches('_').to_string();
    let mut cut: String = trimmed.chars().take(64).collect();
    if cut.is_empty() {
        cut = INVALID_TOOL_CALL.to_string();
    }
    cut
}

/// `re.sub(r"_+", "_", ...)`.
fn collapse_underscore_runs(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_underscore = false;
    for c in s.chars() {
        if c == '_' {
            if !prev_underscore {
                out.push(c);
            }
            prev_underscore = true;
        } else {
            out.push(c);
            prev_underscore = false;
        }
    }
    out
}

/// Every wire spelling of one tool-call identifier: Responses bridges may expose the
/// pairing id and response-item id separately or as `call_id|response_item_id`; all
/// alias ONE call. Owner: `session_rules/turns.py::_expand_tool_id_variants`.
fn expand_tool_id_variants(values: impl IntoIterator<Item = Option<String>>) -> BTreeSet<String> {
    let mut variants = BTreeSet::new();
    for value in values.into_iter().flatten() {
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        variants.insert(value.to_string());
        for part in value.split('|') {
            let part = part.trim();
            if !part.is_empty() {
                variants.insert(part.to_string());
            }
        }
    }
    variants
}

fn string_field(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

/// All pairing-id variants carried by a tool-call entry. Owner:
/// `session_rules/turns.py::tool_call_id_variants`.
pub fn tool_call_id_variants(tool_call: &Value) -> BTreeSet<String> {
    expand_tool_id_variants([
        string_field(tool_call, "call_id"),
        string_field(tool_call, "id"),
        string_field(tool_call, "response_item_id"),
    ])
}

/// All matching variants for a `role:"tool"` `tool_call_id`. Owner:
/// `session_rules/turns.py::tool_result_id_variants`.
pub fn tool_result_id_variants(id: &Value) -> BTreeSet<String> {
    let as_string = match id {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    };
    expand_tool_id_variants([as_string])
}

/// Effective call id of a tool_call entry; `""` when none. Owner:
/// `session_rules/turns.py::coalesce_tool_call_id`.
fn coalesce_tool_call_id(tool_call: &Value) -> String {
    for raw in [
        string_field(tool_call, "call_id"),
        string_field(tool_call, "id"),
    ]
    .into_iter()
    .flatten()
    {
        let value = raw.trim();
        if !value.is_empty() {
            return value.split('|').next().unwrap_or(value).trim().to_string();
        }
    }
    String::new()
}

/// Python truthiness for JSON values (`bool(v)` semantics: `""`/`[]`/`0`/`None`
/// are falsy; everything else truthy).
fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(_) => true,
    }
}

/// `True` when content carries anything the API treats as non-empty. Owner:
/// `session_rules/turns.py::_content_has_payload`.
fn content_has_payload(content: &Value) -> bool {
    match content {
        Value::String(s) => !s.trim().is_empty(),
        Value::Array(blocks) => blocks.iter().any(|block| match block {
            Value::Object(map) => {
                map.get("type").and_then(Value::as_str) != Some("text")
                    || map
                        .get("text")
                        .and_then(Value::as_str)
                        .is_some_and(|t| !t.trim().is_empty())
            }
            Value::Null => false,
            _ => true,
        }),
        Value::Null => false,
        // Python: `content not in (None, "")` — any other value (number, bool, object) counts.
        _ => true,
    }
}

/// Role-agnostic payload check for the empty-row repair. Owner:
/// `session_rules/turns.py::_msg_has_payload`.
fn msg_has_payload(msg: &Value) -> bool {
    let Some(map) = msg.as_object() else {
        return false;
    };
    content_has_payload(map.get("content").unwrap_or(&Value::Null))
        || map.get("tool_calls").is_some_and(py_truthy)
        || map
            .get("reasoning_content")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        || map.get("reasoning").is_some_and(py_truthy)
        || map.get("reasoning_details").is_some_and(py_truthy)
        || map.get("codex_message_items").is_some_and(py_truthy)
        || map.get("codex_reasoning_items").is_some_and(py_truthy)
}

/// True when an assistant turn's only payload is reasoning (no text, no tool_calls).
/// Owner: `run_agent.py::AIAgent._is_thinking_only_assistant` (the native-compaction
/// checkpoint guard reads the same sidecar shape `agent/native_compaction.py::
/// has_compaction_checkpoint` checks).
fn is_thinking_only_assistant(msg: &Value, drop_codex_reasoning_items: bool) -> bool {
    let Some(map) = msg.as_object() else {
        return false;
    };
    if map.get("role").and_then(Value::as_str) != Some("assistant") {
        return false;
    }
    if map.get("tool_calls").is_some_and(py_truthy) {
        return false;
    }
    if map.get("_thinking_prefill").is_some_and(py_truthy) {
        return true;
    }
    if content_has_payload(map.get("content").unwrap_or(&Value::Null)) {
        return false;
    }
    let has_checkpoint = map.get("codex_reasoning_items").is_some_and(|items| {
        items.as_array().is_some_and(|items| {
            items.iter().any(|item| {
                item.get("type").and_then(Value::as_str) == Some("compaction")
                    && item
                        .get("encrypted_content")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty())
            })
        })
    });
    if has_checkpoint {
        return false;
    }
    let reasoning = map
        .get("reasoning_content")
        .or_else(|| map.get("reasoning"));
    if reasoning
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
    {
        return true;
    }
    if map
        .get("reasoning_details")
        .is_some_and(|rd| rd.as_array().is_some_and(|a| !a.is_empty()))
    {
        return true;
    }
    if drop_codex_reasoning_items {
        if let Some(items) = map.get("codex_reasoning_items").and_then(Value::as_array) {
            return items
                .iter()
                .any(|item| item.get("type").and_then(Value::as_str) == Some("reasoning"));
        }
    }
    false
}

/// Merged content for two adjacent user messages (`None` for unknown shapes). Owner:
/// `agent/agent_runtime_helpers.py::_merge_user_content`.
fn merge_user_content(prev: &Value, cur: &Value) -> Option<Value> {
    match (prev, cur) {
        (Value::String(a), Value::String(b)) => {
            let separator = if !a.is_empty() && !b.is_empty() {
                "\n\n"
            } else {
                ""
            };
            Some(Value::String(format!("{a}{separator}{b}")))
        }
        (Value::Array(a), Value::Array(b)) => {
            let mut merged = a.clone();
            merged.extend(b.iter().cloned());
            Some(Value::Array(merged))
        }
        (Value::Array(a), Value::String(b)) => {
            let mut merged = a.clone();
            if !b.is_empty() {
                merged.push(json!({"type": "text", "text": b}));
            }
            Some(Value::Array(merged))
        }
        (Value::String(a), Value::Array(b)) => {
            let mut merged = Vec::new();
            if !a.is_empty() {
                merged.push(json!({"type": "text", "text": a}));
            }
            merged.extend(b.iter().cloned());
            Some(Value::Array(merged))
        }
        _ => None,
    }
}

/// Fix orphaned tool_call / tool_result pairs before every LLM call; runs
/// unconditionally. Owner: `agent/agent_runtime_helpers.py::sanitize_api_messages`
/// (pass order is load-bearing).
pub fn sanitize_api_messages(messages: &mut Vec<Value>) {
    drop_invalid_roles(messages);
    repair_empty_non_final_messages(messages);
    drop_empty_tool_calls_arrays(messages);
    repair_invalid_tool_call_names(messages);
    drop_results_without_ids(messages);
    pair_tool_calls_positionally(messages);
    dedupe_tool_call_ids(messages);
    realign_tool_result_names(messages);
}

/// Drop messages whose role the API won't accept. Owner:
/// `agent/agent_runtime_helpers.py::_drop_invalid_roles`.
fn drop_invalid_roles(messages: &mut Vec<Value>) {
    messages.retain(|msg| {
        msg.get("role")
            .and_then(Value::as_str)
            .is_some_and(|role| VALID_API_ROLES.contains(&role))
    });
}

/// Substitute a placeholder for empty-content non-final messages on the request copy.
/// Owner: `agent/agent_runtime_helpers.py::repair_empty_non_final_messages`.
fn repair_empty_non_final_messages(messages: &mut [Value]) {
    if messages.len() < 2 {
        return;
    }
    let last_idx = messages.len() - 1;
    for (idx, msg) in messages.iter_mut().enumerate() {
        let heals = idx != last_idx
            && msg
                .get("role")
                .and_then(Value::as_str)
                .is_some_and(|role| role == "assistant" || role == "user")
            && !msg_has_payload(msg);
        if heals {
            if let Some(map) = msg.as_object_mut() {
                map.insert(
                    "content".to_string(),
                    Value::String(INTERRUPTED_PLACEHOLDER.to_string()),
                );
            }
        }
    }
}

/// Drop empty/malformed `tool_calls` arrays on assistant messages (strict providers
/// 400 on `[]`). Owner: `agent/agent_runtime_helpers.py::_drop_empty_tool_calls_arrays`.
fn drop_empty_tool_calls_arrays(messages: &mut [Value]) {
    for msg in messages.iter_mut() {
        let drops = msg.get("role").and_then(Value::as_str) == Some("assistant")
            && msg
                .get("tool_calls")
                .is_some_and(|tc| tc.as_array().is_none_or(|a| a.is_empty()));
        if drops {
            if let Some(map) = msg.as_object_mut() {
                map.remove("tool_calls");
            }
        }
    }
}

/// Coerce every `function.name` to the provider-safe shape. Owner:
/// `agent/agent_runtime_helpers.py::_repair_invalid_tool_call_names`.
fn repair_invalid_tool_call_names(messages: &mut [Value]) {
    for msg in messages.iter_mut() {
        if msg.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let Some(calls) = msg.get_mut("tool_calls").and_then(Value::as_array_mut) else {
            continue;
        };
        for tc in calls.iter_mut() {
            let current = tc
                .get("function")
                .and_then(|fn_value| fn_value.get("name"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let coerced = coerce_tool_name(current.as_deref());
            if Some(coerced.as_str()) == current.as_deref() {
                continue;
            }
            if let Some(fn_map) = tc.get_mut("function").and_then(Value::as_object_mut) {
                fn_map.insert("name".to_string(), Value::String(coerced));
            } else if let Some(map) = tc.as_object_mut() {
                // A tool_call with no function object gets a minimal shape.
                map.insert(
                    "function".to_string(),
                    json!({"name": coerced, "arguments": "{}"}),
                );
            }
        }
    }
}

/// Drop tool results with a missing/empty `tool_call_id`. Owner:
/// `agent/agent_runtime_helpers.py::_drop_results_without_ids`.
fn drop_results_without_ids(messages: &mut Vec<Value>) {
    messages.retain(|msg| {
        msg.get("role").and_then(Value::as_str) != Some("tool")
            || msg
                .get("tool_call_id")
                .and_then(Value::as_str)
                .is_some_and(|id| !id.trim().is_empty())
    });
}

/// Positional tool_call <-> tool_result pairing (strict providers require results
/// IMMEDIATELY after their call): drops positional orphans, stubs unanswered declared
/// ids, alias-aware. Owner: `agent/agent_runtime_helpers.py::_pair_tool_calls_positionally`.
fn pair_tool_calls_positionally(messages: &mut Vec<Value>) {
    let mut paired: Vec<Value> = Vec::with_capacity(messages.len());
    // key -> (tool_call value, variants); keyed on min(variants) like Python.
    let mut declared: Vec<(String, Value, BTreeSet<String>)> = Vec::new();
    let mut changed = false;
    let flush_unanswered = |paired: &mut Vec<Value>,
                            declared: &mut Vec<(String, Value, BTreeSet<String>)>,
                            changed: &mut bool| {
        declared.sort_by(|a, b| a.0.cmp(&b.0));
        for (key, tc, _variants) in declared.iter() {
            let name = tc
                .get("function")
                .and_then(|f| f.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let id = {
                let coalesced = coalesce_tool_call_id(tc);
                if coalesced.is_empty() {
                    key.clone()
                } else {
                    coalesced
                }
            };
            paired.push(json!({
                "role": "tool",
                "name": name,
                "content": RESULT_UNAVAILABLE_STUB,
                "tool_call_id": id,
            }));
            *changed = true;
        }
        declared.clear();
    };

    for msg in messages.drain(..) {
        match msg.get("role").and_then(Value::as_str) {
            Some("assistant") => {
                flush_unanswered(&mut paired, &mut declared, &mut changed);
                if let Some(calls) = msg.get("tool_calls").and_then(Value::as_array) {
                    for tc in calls {
                        let variants = tool_call_id_variants(tc);
                        if !variants.is_empty() {
                            let key = variants.iter().next().cloned().unwrap_or_default();
                            declared.push((key, tc.clone(), variants));
                        }
                    }
                }
                paired.push(msg);
            }
            Some("tool") => {
                let variants =
                    tool_result_id_variants(msg.get("tool_call_id").unwrap_or(&Value::Null));
                let matched = declared
                    .iter()
                    .position(|(_, _, v)| v.iter().any(|variant| variants.contains(variant)));
                match matched {
                    None => {
                        changed = true; // positional orphan: dropped
                    }
                    Some(idx) => {
                        declared.remove(idx);
                        paired.push(msg);
                    }
                }
            }
            Some("user") => {
                flush_unanswered(&mut paired, &mut declared, &mut changed);
                paired.push(msg);
            }
            _ => paired.push(msg),
        }
    }
    flush_unanswered(&mut paired, &mut declared, &mut changed);
    *messages = paired;
}

/// Deduplicate tool_call_ids (strict providers 400 on duplicates): collapse duplicates
/// within an assistant message, drop results answering no OUTSTANDING call; whole
/// alias groups are consumed together. Owner:
/// `agent/agent_runtime_helpers.py::_dedupe_tool_call_ids`.
fn dedupe_tool_call_ids(messages: &mut Vec<Value>) {
    // variant -> group id, plus group id -> variants.
    let mut outstanding: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    let mut groups: std::collections::HashMap<usize, Vec<String>> =
        std::collections::HashMap::new();
    let mut next_group = 0usize;
    let mut removed = false;
    let mut deduped: Vec<Value> = Vec::with_capacity(messages.len());
    for msg in messages.drain(..) {
        match msg.get("role").and_then(Value::as_str) {
            Some("assistant") if msg.get("tool_calls").is_some() => {
                let calls = msg
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let mut kept: Vec<Value> = Vec::new();
                let mut dropped_any = false;
                for tc in &calls {
                    let variants = tool_call_id_variants(tc);
                    if !variants.is_empty()
                        && variants
                            .iter()
                            .any(|variant| outstanding.contains_key(variant))
                    {
                        dropped_any = true;
                        removed = true;
                        continue;
                    }
                    if !variants.is_empty() {
                        let group_id = next_group;
                        next_group += 1;
                        groups.insert(group_id, variants.iter().cloned().collect());
                        for variant in &variants {
                            outstanding.insert(variant.clone(), group_id);
                        }
                    }
                    kept.push(tc.clone());
                }
                let mut msg = msg;
                if dropped_any {
                    if let Some(map) = msg.as_object_mut() {
                        if kept.is_empty() {
                            map.remove("tool_calls");
                        } else {
                            map.insert("tool_calls".to_string(), Value::Array(kept));
                        }
                    }
                }
                deduped.push(msg);
            }
            Some("tool") => {
                let variants =
                    tool_result_id_variants(msg.get("tool_call_id").unwrap_or(&Value::Null));
                let candidate_groups: std::collections::BTreeSet<usize> = variants
                    .iter()
                    .filter_map(|variant| outstanding.get(variant).copied())
                    .collect();
                if !variants.is_empty() && candidate_groups.is_empty() {
                    removed = true;
                    continue; // result answers no outstanding call: dropped
                }
                if let Some(&group_id) = candidate_groups.iter().next() {
                    for variant in groups.remove(&group_id).unwrap_or_default() {
                        if outstanding.get(&variant) == Some(&group_id) {
                            outstanding.remove(&variant);
                        }
                    }
                }
                deduped.push(msg);
            }
            _ => deduped.push(msg),
        }
    }
    if removed {
        *messages = deduped;
    } else {
        // Python returns the ORIGINAL list when nothing was removed.
        *messages = deduped;
    }
}

/// Align each tool result's wire `name` with its call's function name. Owner:
/// `agent/agent_runtime_helpers.py::_realign_tool_result_names`.
fn realign_tool_result_names(messages: &mut [Value]) {
    let mut call_names: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    for msg in messages.iter() {
        if msg.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        if let Some(calls) = msg.get("tool_calls").and_then(Value::as_array) {
            for tc in calls {
                let id = coalesce_tool_call_id(tc);
                let name = tc
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if !id.is_empty() && !name.is_empty() {
                    call_names.insert(id, name);
                }
            }
        }
    }
    for msg in messages.iter_mut() {
        if msg.get("role").and_then(Value::as_str) != Some("tool") {
            continue;
        }
        let expected = msg
            .get("tool_call_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .and_then(|id| call_names.get(id).cloned());
        let current = msg.get("name").and_then(Value::as_str).map(str::to_string);
        if let (Some(expected), Some(current)) = (expected, current) {
            if expected != current {
                if let Some(map) = msg.as_object_mut() {
                    map.insert("name".to_string(), Value::String(expected));
                }
            }
        }
    }
}

/// Drop thinking-only assistant turns and merge adjacent user messages left behind, on
/// the request copy only. Owner:
/// `agent/agent_runtime_helpers.py::drop_thinking_only_and_merge_users`.
pub fn drop_thinking_only_and_merge_users(
    messages: &mut Vec<Value>,
    drop_nudge_marker: Option<&str>,
) {
    if messages.is_empty() {
        return;
    }
    let mut kept: Vec<Value> = Vec::with_capacity(messages.len());
    for msg in messages.drain(..) {
        let drops_nudge = drop_nudge_marker.is_some_and(|marker| {
            msg.get("role").and_then(Value::as_str) == Some("user")
                && msg.get("content").and_then(Value::as_str) == Some(marker)
        });
        if drops_nudge || is_thinking_only_assistant(&msg, true) {
            continue;
        }
        kept.push(msg);
    }
    // Merge adjacent users.
    let mut merged: Vec<Value> = Vec::with_capacity(kept.len());
    for msg in kept {
        let can_merge = merged.last().is_some_and(|prev| {
            prev.get("role").and_then(Value::as_str) == Some("user")
                && msg.get("role").and_then(Value::as_str) == Some("user")
        });
        if can_merge {
            let prev = merged.last().cloned().expect("checked above");
            let merged_content = merge_user_content(
                prev.get("content").unwrap_or(&Value::Null),
                msg.get("content").unwrap_or(&Value::Null),
            );
            if let Some(content) = merged_content {
                if let Some(map) = merged.last_mut().and_then(Value::as_object_mut) {
                    map.insert("content".to_string(), content);
                }
                continue;
            }
        }
        merged.push(msg);
    }
    *messages = merged;
}

/// Strip lone surrogates (U+D800-U+DFFF). Owner:
/// `agent/message_sanitization.py::_sanitize_messages_surrogates`. Rust `String` is
/// valid UTF-8, so lone surrogates are unrepresentable after JSON parse (serde_json
/// already replaces them with U+FFFD); the walk stays for ladder completeness and is a
/// no-op by construction.
pub fn sanitize_messages_surrogates(messages: &mut [Value]) {
    let _ = messages; // valid-UTF-8 invariant; see doc comment
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_serialization_matches_openai_shape() {
        let m = Message::text("user", "hello");
        let v = serde_json::to_value(&m).expect("serializable");
        assert_eq!(v["role"], "user");
        assert_eq!(v["content"], "hello");
        assert!(v.get("tool_calls").is_none());
    }

    #[test]
    fn tool_message_carries_call_id() {
        let m = Message::tool("call_1".to_string(), "ok".to_string());
        assert_eq!(m.tool_call_id.as_deref(), Some("call_1"));
    }

    // A fake provider drives the callback path with recorded deltas; no network
    // and no credentials. This is the same conversion + callback seam that
    // `LlmClient::chat_stream` drives through the async transport.
    #[test]
    fn stream_callback_receives_fake_provider_deltas() {
        let messages = vec![Message::text("system", "SYS"), Message::text("user", "go")];
        let tools = vec![ToolSpec::new("echo", "echo text", empty_schema())];
        let mut seen = Vec::new();
        let full = drive_stream_with(
            &messages,
            &tools,
            &mut |delta: &str| seen.push(delta.to_string()),
            |values, specs, callback| {
                // Conversion is the shared one: wire rows carry the same shape
                // `chat` would send (tool specs included).
                assert_eq!(values.len(), 2);
                assert_eq!(values[0]["role"], "system");
                let specs = specs.expect("tool specs present");
                assert_eq!(specs.len(), 1);
                assert_eq!(specs[0]["function"]["name"], "echo");
                callback("Hel");
                callback("lo");
                callback(" world");
                Ok("Hello world".to_string())
            },
        )
        .expect("fake stream succeeded");

        assert_eq!(full, "Hello world");
        assert_eq!(seen, vec!["Hel", "lo", " world"]);
    }

    #[test]
    fn stream_provider_error_yields_no_deltas() {
        let messages = vec![Message::text("user", "go")];
        let mut seen = Vec::new();
        let result = drive_stream_with(
            &messages,
            &[],
            &mut |delta: &str| seen.push(delta.to_string()),
            |_values, _specs, _callback| Err("provider down".to_string()),
        );
        assert!(result.is_err());
        assert!(seen.is_empty());
    }
}
