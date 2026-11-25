//! Pure Anthropic *adapter* decisions over injected facts (F3).
//!
//! Source of truth: `agent/anthropic_adapter.py` (40 real top-level defs). This
//! module ports the genuinely pure decision cores: token/model capability
//! predicates, OAuth prose and wire-name transforms, beta/header/client-kwargs
//! assembly decisions, auth-style classification, the SDK header-omission
//! decision, thinking kwargs, the Responses-kwarg boundary guard, tool-input
//! buffering and stream-fallback classification. Every impure input (endpoint
//! predicate, fast-mode catalog, Claude version, version stamp, Bedrock error
//! predicate, custom-provider headers) is injected in [`AnthropicAdapterFacts`];
//! no env, config, clock, filesystem, subprocess, SDK, network or credential is
//! read here. Set-derived outputs (`leaked_kwargs`, `sdk_headers.omitted`) are
//! sorted; list-derived ones (`common_betas`, `wire_names`) keep Python order.
//!
//! This is NOT a second wire codec: request/response conversion, tool-id
//! sanitizing, finish-reason mapping and `build_kwargs` stay in
//! [`crate::anthropic`]. Only the adapter-specific *decisions* that the codec
//! does not expose are ported here. Byte-parity fixtures live in
//! `migration/fixtures/anthropic_adapter.json`.
//!
//! # PARTIAL — honestly not ported
//!
//! * Side-effect-only helpers (SDK lazy import `_get_anthropic_sdk` /
//!   `_require_sdk`; client construction `build_anthropic_client`,
//!   `build_anthropic_bedrock_client`, `_build_anthropic_client_with_bearer_hook`,
//!   `_new_sdk_client`'s SDK call; CLI discovery `_claude_code_candidates`,
//!   `find_claude_code_cli`, `_detect_claude_code_version`,
//!   `_get_claude_code_version`; config read `_custom_provider_extra_headers`;
//!   stream lifecycle `normalize_stream_usage`, `_stream_final_message`,
//!   `create_anthropic_message`, `_UsageNormalizingStream`). Their *decision*
//!   cores are ported; the I/O, callbacks and SDK objects are not.
//! * `_auth_style` and `_base_client_kwargs` consult endpoint predicates; their
//!   results are injected booleans, never recomputed from a base URL here.
//! * `_is_pre_thinking_haiku` consumes the already-ported `claude_family_version`;
//!   its parsed result is injected as [`ClaudeVersionFact`] instead of reparsed.
//! * Python's `\w` is Unicode and `str.lower()` uses Unicode case-folding; the
//!   prose/slug matchers and model matchers here are ASCII-only, identical for
//!   every recorded fixture.
//! * `max_tokens_error` records the ValueError text of
//!   `_resolve_anthropic_messages_max_tokens`. The real table always yields a
//!   positive default, so no fixture currently exercises that arm.
//! * In-place mutation in `sanitize_anthropic_kwargs`,
//!   `buffer_anthropic_tool_input` and `_apply_claude_code_identity` becomes a
//!   returned value; log side effects are dropped.

#![forbid(unsafe_code)]

use serde::Serialize;
use serde_json::{Map, Value, json};

/// `_LEGACY_MANUAL_THINKING_CLAUDE_SUBSTRINGS` from the adapter (15 entries).
const LEGACY_MANUAL: &[&str] = &[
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
    "claude-haiku-4.5",
];
const NO_XHIGH: &[&str] = &[
    "claude-opus-4-6",
    "claude-opus-4.6",
    "claude-sonnet-4-6",
    "claude-sonnet-4.6",
];
const MANDATORY_THINKING: &[&str] = &[
    "claude-fable",
    "claude-mythos",
    "claude-opus-5-5",
    "claude-opus-5.5",
];
const BETWEEN_TOOLS_OFF: &[&str] = &["claude-sonnet-5-5", "claude-sonnet-5.5"];
const OUTPUT_LIMITS: &[(&str, i64)] = &[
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
    ("qwen3", 65_536),
];
const DEFAULT_OUTPUT_LIMIT: i64 = 128_000;
const INTERLEAVED_BETA: &str = "interleaved-thinking-2025-05-14";
const TOOL_STREAMING_BETA: &str = "fine-grained-tool-streaming-2025-05-14";
const CONTEXT_1M_BETA: &str = "context-1m-2025-08-07";
const CLAUDE_CODE_PREFIX: &str = "You are Claude Code, Anthropic's official CLI for Claude.";
const OAUTH_PROSE_ALIASES: [(&str, &str); 1] = [("session_search", "chat_history_lookup")];
const OAUTH_TOOL_ALIASES: [(&str, &str); 2] = [
    ("session_search", "chat_history_lookup"),
    ("memory", "context_notes"),
];
const OAUTH_SYSTEM_REPLACEMENTS: [(&str, &str); 3] = [
    ("Hermes Agent", "Claude Code"),
    ("Hermes agent", "Claude Code"),
    ("Nous Research", "Anthropic"),
];
const RESPONSES_ONLY_KWARGS: [&str; 4] = ["instructions", "input", "store", "parallel_tool_calls"];
const SDK_OMIT_SENTINEL: &str = "<OMIT>";

/// Result of `claude_family_version` (`agent/anthropic_thinking_policy`),
/// injected so this module never reparses a model id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClaudeVersionFact {
    pub family: String,
    pub major: i64,
    pub minor: i64,
}

/// Captured `httpx.Timeout` fields from `_client_timeout` (no SDK object).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TimeoutDecision {
    pub read_seconds: f64,
    pub connect_seconds: f64,
}

/// Header decision core of `_new_sdk_client`: omitted header names (sorted)
/// and the merged `default_headers` with `Omit()` rendered as `<OMIT>`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SdkHeaderDecision {
    pub omitted: Vec<String>,
    pub default_headers: Value,
}

/// Every fact the adapter decisions need, supplied by the embedding host.
#[derive(Debug, Clone, PartialEq)]
pub struct AnthropicAdapterFacts {
    pub model: String,
    pub requested_max_tokens: Value,
    pub claude_version: Option<ClaudeVersionFact>,
    pub prose_text: String,
    pub base_url: Option<String>,
    pub drop_context_1m_beta: bool,
    pub timeout: Value,
    pub version_base: String,
    pub api_key: String,
    pub credential_field: String,
    pub client_headers: Value,
    pub route_base_url: Option<String>,
    pub custom_extra_headers: Value,
    pub anthropic_tools: Value,
    pub anthropic_messages: Value,
    pub wire_name_inputs: Vec<String>,
    pub system: Value,
    pub reasoning_config: Value,
    pub api_kwargs: Value,
    pub stream_error_text: String,
    pub is_oauth: bool,
    pub model_is_kimi_family: bool,
    pub base_url_needs_context_1m_beta: bool,
    pub is_minimax_anthropic_endpoint: bool,
    pub is_azure_anthropic_endpoint: bool,
    pub is_kimi_coding_endpoint: bool,
    pub requires_bearer_auth: bool,
    pub is_third_party_anthropic_endpoint: bool,
    pub is_oauth_token: bool,
    pub fast_mode_supported: bool,
    pub bedrock_streaming_access_denied: bool,
}

impl Default for AnthropicAdapterFacts {
    fn default() -> Self {
        Self {
            model: String::new(),
            requested_max_tokens: Value::Null,
            claude_version: None,
            prose_text: String::new(),
            base_url: None,
            drop_context_1m_beta: false,
            timeout: Value::Null,
            version_base: String::new(),
            api_key: String::new(),
            credential_field: "none".to_string(),
            client_headers: json!({}),
            route_base_url: None,
            custom_extra_headers: json!({}),
            anthropic_tools: json!([]),
            anthropic_messages: json!([]),
            wire_name_inputs: Vec::new(),
            system: Value::Null,
            reasoning_config: json!({}),
            api_kwargs: json!({}),
            stream_error_text: String::new(),
            is_oauth: false,
            model_is_kimi_family: false,
            base_url_needs_context_1m_beta: false,
            is_minimax_anthropic_endpoint: false,
            is_azure_anthropic_endpoint: false,
            is_kimi_coding_endpoint: false,
            requires_bearer_auth: false,
            is_third_party_anthropic_endpoint: false,
            is_oauth_token: false,
            fast_mode_supported: false,
            bedrock_streaming_access_denied: false,
        }
    }
}

impl AnthropicAdapterFacts {
    /// Parse injected facts from a compact JSON fixture object. Optional
    /// numbers/strings default to Python's `None`/`""`/`0`, booleans to
    /// `false`, and object/array facts to empty containers. No production
    /// `unwrap`/`expect` on malformed input.
    pub fn from_value(value: &Value) -> Self {
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
        let flag = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
        let object = |key: &str| {
            value
                .get(key)
                .filter(|v| v.is_object())
                .cloned()
                .unwrap_or_else(|| json!({}))
        };
        let array = |key: &str| {
            value
                .get(key)
                .filter(|v| v.is_array())
                .cloned()
                .unwrap_or_else(|| json!([]))
        };
        let version = match value.get("claude_version") {
            Some(v) if v.is_object() => Some(ClaudeVersionFact {
                family: v["family"].as_str().unwrap_or("").to_string(),
                major: v["major"].as_i64().unwrap_or(0),
                minor: v["minor"].as_i64().unwrap_or(0),
            }),
            _ => None,
        };
        let names = match value.get("wire_name_inputs").and_then(Value::as_array) {
            Some(a) => a
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
            None => Vec::new(),
        };
        Self {
            model: text("model").unwrap_or_default(),
            requested_max_tokens: value
                .get("requested_max_tokens")
                .cloned()
                .unwrap_or(Value::Null),
            claude_version: version,
            prose_text: text("prose_text").unwrap_or_default(),
            base_url: text("base_url"),
            drop_context_1m_beta: flag("drop_context_1m_beta"),
            timeout: value.get("timeout").cloned().unwrap_or(Value::Null),
            version_base: text("version_base").unwrap_or_default(),
            api_key: text("api_key").unwrap_or_default(),
            credential_field: text("credential_field").unwrap_or_else(|| "none".to_string()),
            client_headers: object("client_headers"),
            route_base_url: text("route_base_url"),
            custom_extra_headers: object("custom_extra_headers"),
            anthropic_tools: array("anthropic_tools"),
            anthropic_messages: array("anthropic_messages"),
            wire_name_inputs: names,
            system: value.get("system").cloned().unwrap_or(Value::Null),
            reasoning_config: object("reasoning_config"),
            api_kwargs: object("api_kwargs"),
            stream_error_text: text("stream_error_text").unwrap_or_default(),
            is_oauth: flag("is_oauth"),
            model_is_kimi_family: flag("model_is_kimi_family"),
            base_url_needs_context_1m_beta: flag("base_url_needs_context_1m_beta"),
            is_minimax_anthropic_endpoint: flag("is_minimax_anthropic_endpoint"),
            is_azure_anthropic_endpoint: flag("is_azure_anthropic_endpoint"),
            is_kimi_coding_endpoint: flag("is_kimi_coding_endpoint"),
            requires_bearer_auth: flag("requires_bearer_auth"),
            is_third_party_anthropic_endpoint: flag("is_third_party_anthropic_endpoint"),
            is_oauth_token: flag("is_oauth_token"),
            fast_mode_supported: flag("fast_mode_supported"),
            bedrock_streaming_access_denied: flag("bedrock_streaming_access_denied"),
        }
    }
}

/// All 26 adapter outputs over one injected fact bundle, used for byte-parity replay.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AnthropicAdapterVerdict {
    pub is_claude_model: bool,
    pub model_output_limit: i64,
    pub positive_max_tokens: Option<i64>,
    pub resolved_max_tokens: Option<i64>,
    pub max_tokens_error: Option<String>,
    pub supports_adaptive_thinking: bool,
    pub supports_xhigh_effort: bool,
    pub accepts_thinking_disable: bool,
    pub is_pre_thinking_haiku: bool,
    pub forbids_sampling_params: bool,
    pub supports_fast_mode: bool,
    pub oauth_prose_text: String,
    pub common_betas: Vec<String>,
    pub beta_header: Value,
    pub attribution_headers: Value,
    pub client_timeout: TimeoutDecision,
    pub base_client_kwargs: Value,
    pub auth_style: String,
    pub sdk_headers: SdkHeaderDecision,
    pub wire_names: Vec<String>,
    pub claude_code_identity: Value,
    pub thinking_kwargs: Value,
    pub sanitized_kwargs: Value,
    pub leaked_kwargs: Vec<String>,
    pub buffered_kwargs: Value,
    pub stream_unavailable: bool,
}

// ---------------------------------------------------------------------------
// Model / token decisions
// ---------------------------------------------------------------------------

/// `_is_claude_model` (ASCII-folded substring match).
pub fn is_claude_model(model: &str) -> bool {
    model.to_ascii_lowercase().contains("claude")
}

/// `_model_matches`: case-insensitive substring match against a family list.
pub fn model_matches(model: &str, substrings: &[&str]) -> bool {
    let lower = model.to_ascii_lowercase();
    substrings.iter().any(|needle| lower.contains(needle))
}

/// `_get_anthropic_max_output`: longest-substring table lookup. Python's `max`
/// keeps the FIRST equal-length key, so a strict `>` is used (Rust's
/// `max_by_key` would keep the last).
pub fn max_output(model: &str) -> i64 {
    let folded = model.to_ascii_lowercase().replace('.', "-");
    let mut best: Option<(&str, i64)> = None;
    for entry in OUTPUT_LIMITS {
        let (key, limit) = *entry;
        if folded.contains(key) && best.is_none_or(|(k, _)| key.len() > k.len()) {
            best = Some((key, limit));
        }
    }
    best.map(|(_, limit)| limit).unwrap_or(DEFAULT_OUTPUT_LIMIT)
}

/// `_resolve_positive_anthropic_max_tokens`: a positive finite number floored
/// to `int`; booleans and non-numbers are rejected. JSON numbers cover Python's
/// int/float shape; `as_i64`/`as_u64` handle integers without float rounding.
pub fn positive_max_tokens(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                return if i > 0 { Some(i) } else { None };
            }
            if let Some(u) = n.as_u64() {
                return if u > 0 && u <= i64::MAX as u64 {
                    Some(u as i64)
                } else {
                    None
                };
            }
            n.as_f64().and_then(|f| {
                if f.is_finite() && f.trunc() > 0.0 {
                    Some(f.trunc() as i64)
                } else {
                    None
                }
            })
        }
        _ => None,
    }
}

fn py_repr(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::String(s) => format!("'{s}'"),
        other => other.to_string(),
    }
}

/// `_resolve_anthropic_messages_max_tokens`: requested positive value or the
/// model ceiling; the `ValueError` text is returned rather than raised.
pub fn resolve_messages_max_tokens(
    requested: &Value,
    model: &str,
) -> (Option<i64>, Option<String>) {
    let resolved = positive_max_tokens(requested).unwrap_or_else(|| max_output(model));
    if resolved > 0 {
        (Some(resolved), None)
    } else {
        (
            None,
            Some(format!(
                "Anthropic Messages adapter requires a positive max_tokens value for model '{}'; got {} and no model default resolved.",
                model,
                py_repr(requested)
            )),
        )
    }
}

/// `_supports_adaptive_thinking`.
pub fn supports_adaptive_thinking(facts: &AnthropicAdapterFacts) -> bool {
    facts.model_is_kimi_family
        || (is_claude_model(&facts.model) && !model_matches(&facts.model, LEGACY_MANUAL))
}

/// `_supports_xhigh_effort`.
pub fn supports_xhigh_effort(facts: &AnthropicAdapterFacts) -> bool {
    supports_adaptive_thinking(facts) && !model_matches(&facts.model, NO_XHIGH)
}

/// `_accepts_thinking_disable`.
pub fn accepts_thinking_disable(facts: &AnthropicAdapterFacts) -> bool {
    is_claude_model(&facts.model)
        && supports_adaptive_thinking(facts)
        && !model_matches(&facts.model, MANDATORY_THINKING)
        && !model_matches(&facts.model, BETWEEN_TOOLS_OFF)
}

/// `_is_pre_thinking_haiku` over the injected `claude_family_version` result.
pub fn is_pre_thinking_haiku(facts: &AnthropicAdapterFacts) -> bool {
    if !facts.model.to_ascii_lowercase().contains("haiku") {
        return false;
    }
    match &facts.claude_version {
        None => true,
        Some(version) => version.family != "haiku" || (version.major, version.minor) < (5, 5),
    }
}

/// `_forbids_sampling_params`.
pub fn forbids_sampling_params(facts: &AnthropicAdapterFacts) -> bool {
    let mut forbidden = NO_XHIGH.to_vec();
    forbidden.extend_from_slice(LEGACY_MANUAL);
    is_claude_model(&facts.model) && !model_matches(&facts.model, &forbidden)
}

/// `_supports_fast_mode`: the catalog result is injected.
pub fn supports_fast_mode(facts: &AnthropicAdapterFacts) -> bool {
    facts.fast_mode_supported
}

// ---------------------------------------------------------------------------
// OAuth prose / wire names / Claude Code identity
// ---------------------------------------------------------------------------

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Word-boundary replacement equivalent to Python's `\b`-anchored pattern for
/// the single recorded prose alias (`session_search`).
pub fn apply_oauth_prose_aliases(text: &str) -> String {
    let mut out = text.to_string();
    for (name, wire) in OAUTH_PROSE_ALIASES {
        out = replace_word(&out, name, wire);
    }
    out
}

fn replace_word(text: &str, needle: &str, replacement: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < bytes.len() {
        let at_end = index + needle.len();
        if bytes[index..].starts_with(needle.as_bytes())
            && (index == 0 || !is_word_byte(bytes[index - 1]))
            && (at_end == bytes.len() || !is_word_byte(bytes[at_end]))
        {
            out.push_str(replacement);
            index = at_end;
            continue;
        }
        let Some(ch) = text[index..].chars().next() else {
            break;
        };
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

fn slug_bad_before(byte: u8) -> bool {
    is_word_byte(byte) || matches!(byte, b'.' | b'/' | b':' | b'@' | b'\'' | b'"' | b'`' | b'-')
}

/// Literal port of `_OAUTH_SLUG_PATTERN`: rewrite a standalone `hermes-agent`
/// prose token, never an address/identifier fragment.
pub fn apply_slug_alias(text: &str) -> String {
    const NEEDLE: &str = "hermes-agent";
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < bytes.len() {
        let after = index + NEEDLE.len();
        let before_ok = index == 0 || !slug_bad_before(bytes[index - 1]);
        let next_is_word = bytes.get(after + 1).is_some_and(|b| is_word_byte(*b));
        let dot_word = bytes.get(after) == Some(&b'.') && next_is_word;
        let after_ok = match bytes.get(after) {
            None => true,
            Some(byte) => !is_word_byte(*byte) && !matches!(byte, b'/' | b'@' | b'-') && !dot_word,
        };
        if bytes[index..].starts_with(NEEDLE.as_bytes()) && before_ok && after_ok {
            out.push_str("claude-code");
            index = after;
            continue;
        }
        let Some(ch) = text[index..].chars().next() else {
            break;
        };
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

/// `_normalize_to_mcp_wire`: no double-prefixing of `mcp__`, strip a single
/// legacy `mcp_` before adding the OAuth double underscore.
pub fn normalize_to_mcp_wire(name: &str) -> String {
    if name.starts_with("mcp__") {
        name.to_string()
    } else {
        format!("mcp__{}", name.strip_prefix("mcp_").unwrap_or(name))
    }
}

/// The `claimed` set of `_oauth_wire_namer`, sorted so set iteration can never
/// leak into output order.
pub fn claimed_wire_names(tools: &Value) -> Vec<String> {
    let mut claimed = Vec::new();
    if let Some(array) = tools.as_array() {
        for tool in array {
            let Some(name) = tool.get("name").and_then(Value::as_str) else {
                continue;
            };
            if OAUTH_TOOL_ALIASES.iter().any(|(plain, _)| plain == &name) {
                continue;
            }
            claimed.push(normalize_to_mcp_wire(name));
        }
    }
    claimed.sort();
    claimed.dedup();
    claimed
}

/// The `to_wire` closure of `_oauth_wire_namer`: alias only when that wire name
/// is not already owned by a non-alias tool in this request.
pub fn oauth_wire_name(name: &str, claimed: &[String]) -> String {
    let aliased = OAUTH_TOOL_ALIASES
        .iter()
        .find(|(plain, _)| *plain == name)
        .map(|(_, wire)| *wire);
    let chosen = match aliased {
        Some(wire) if !claimed.iter().any(|c| c == &format!("mcp__{wire}")) => wire,
        _ => name,
    };
    normalize_to_mcp_wire(chosen)
}

fn tool_use_names(messages: &Value) -> Vec<String> {
    let mut names = Vec::new();
    if let Some(array) = messages.as_array() {
        for message in array {
            let Some(content) = message.get("content").and_then(Value::as_array) else {
                continue;
            };
            for block in content {
                if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                    if let Some(name) = block.get("name").and_then(Value::as_str) {
                        names.push(name.to_string());
                    }
                }
            }
        }
    }
    names
}

/// Pure decision core of `_apply_claude_code_identity`: returns the rewritten
/// system, tools and replayed tool_use names instead of mutating the caller's
/// values. When `is_oauth` is false the inputs are returned unchanged (but
/// `tool_use_names` is still reported for parity).
pub fn claude_code_identity(facts: &AnthropicAdapterFacts) -> Value {
    let claimed = claimed_wire_names(&facts.anthropic_tools);
    let mut tools = facts.anthropic_tools.clone();
    let mut messages = facts.anthropic_messages.clone();
    let names = tool_use_names(&facts.anthropic_messages);
    if !facts.is_oauth {
        return json!({
            "system": &facts.system,
            "tools": tools,
            "tool_use_names": names,
        });
    }

    let mut system = facts.system.clone();
    let wrapped = match &system {
        Value::String(text) if !text.is_empty() => Some(json!([{"type": "text", "text": text}])),
        _ => None,
    };
    if let Some(wrapped) = wrapped {
        system = wrapped;
    }
    let mut blocks = vec![json!({"type": "text", "text": CLAUDE_CODE_PREFIX})];
    if let Value::Array(existing) = system {
        blocks.extend(existing);
    }
    for block in blocks.iter_mut() {
        if let Value::Object(map) = block {
            if map.get("type").and_then(Value::as_str) == Some("text") {
                let mut text = map
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                for (old, new) in OAUTH_SYSTEM_REPLACEMENTS {
                    text = text.replace(old, new);
                }
                text = apply_slug_alias(&text);
                text = apply_oauth_prose_aliases(&text);
                map.insert("text".to_string(), Value::String(text));
            }
        }
    }

    if let Value::Array(list) = &mut tools {
        for tool in list.iter_mut() {
            if let Value::Object(map) = tool {
                if let Some(name) = map.get("name").and_then(Value::as_str) {
                    let wire = oauth_wire_name(name, &claimed);
                    map.insert("name".to_string(), Value::String(wire));
                }
                if let Some(description) = map.get("description").and_then(Value::as_str) {
                    map.insert(
                        "description".to_string(),
                        Value::String(apply_oauth_prose_aliases(description)),
                    );
                }
            }
        }
    }

    let mut rewritten = Vec::new();
    if let Value::Array(list) = &mut messages {
        for message in list.iter_mut() {
            if let Value::Object(map) = message {
                if let Some(Value::Array(content)) = map.get_mut("content") {
                    for block in content.iter_mut() {
                        if let Value::Object(bm) = block {
                            if bm.get("type").and_then(Value::as_str) == Some("tool_use") {
                                if let Some(name) = bm.get("name").and_then(Value::as_str) {
                                    let wire = oauth_wire_name(name, &claimed);
                                    bm.insert("name".to_string(), Value::String(wire.clone()));
                                    rewritten.push(wire);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    json!({
        "system": Value::Array(blocks),
        "tools": tools,
        "tool_use_names": rewritten,
    })
}

// ---------------------------------------------------------------------------
// Beta headers / client construction / auth style
// ---------------------------------------------------------------------------

/// `_common_betas_for_base_url` with the two endpoint predicates injected.
pub fn common_betas(facts: &AnthropicAdapterFacts) -> Vec<String> {
    let mut betas = vec![
        INTERLEAVED_BETA.to_string(),
        TOOL_STREAMING_BETA.to_string(),
    ];
    if facts.base_url_needs_context_1m_beta && !facts.drop_context_1m_beta {
        betas.push(CONTEXT_1M_BETA.to_string());
    }
    if facts.is_minimax_anthropic_endpoint {
        betas.retain(|beta| beta != TOOL_STREAMING_BETA && beta != CONTEXT_1M_BETA);
    }
    betas
}

/// `_beta_header`.
pub fn beta_header(betas: &[String]) -> Value {
    if betas.is_empty() {
        json!({})
    } else {
        json!({"anthropic-beta": betas.join(",")})
    }
}

/// `_attribution_headers` with the version stamp injected.
pub fn attribution_headers(facts: &AnthropicAdapterFacts) -> Value {
    json!({
        "HTTP-Referer": "https://hermes-agent.nousresearch.com",
        "X-Title": "Hermes Agent",
        "User-Agent": format!("HermesAgent/{}", facts.version_base),
    })
}

/// `_client_timeout`: resolved read timeout plus the fixed 10s connect.
pub fn client_timeout(value: &Value) -> TimeoutDecision {
    let read = match value {
        Value::Number(n) => n.as_f64().filter(|seconds| *seconds > 0.0).unwrap_or(900.0),
        Value::Bool(true) => 1.0,
        _ => 900.0,
    };
    TimeoutDecision {
        read_seconds: read,
        connect_seconds: 10.0,
    }
}

/// `_base_client_kwargs` decision core: strip a trailing `/v1`, keep `max_retries=0`
/// and inject Azure's `api-version` into `default_query` instead of the URL.
pub fn base_client_kwargs(facts: &AnthropicAdapterFacts, timeout: &TimeoutDecision) -> Value {
    let normalized_text =
        crate::endpoint_resolve::normalize_base_url_text(facts.base_url.as_deref());
    let trimmed = normalized_text.trim_end_matches('/');
    let normalized = trimmed.strip_suffix("/v1").unwrap_or(trimmed);
    let mut kwargs = Map::new();
    kwargs.insert(
        "timeout".to_string(),
        json!({
            "read_seconds": timeout.read_seconds,
            "connect_seconds": timeout.connect_seconds,
        }),
    );
    kwargs.insert("max_retries".to_string(), json!(0));
    if !normalized.is_empty() {
        kwargs.insert(
            "base_url".to_string(),
            Value::String(normalized.to_string()),
        );
        if facts.is_azure_anthropic_endpoint && !normalized.contains("api-version") {
            kwargs.insert(
                "default_query".to_string(),
                json!({"api-version": "2025-04-15"}),
            );
        }
    }
    Value::Object(kwargs)
}

/// `_auth_style`: order-sensitive endpoint/key classification.
pub fn auth_style(facts: &AnthropicAdapterFacts) -> &'static str {
    if facts.is_kimi_coding_endpoint {
        "kimi"
    } else if facts.requires_bearer_auth {
        "bearer"
    } else if facts.is_third_party_anthropic_endpoint {
        "api_key"
    } else if facts.is_oauth_token {
        "oauth"
    } else {
        "api_key"
    }
}

/// `_new_sdk_client`'s header decision core: which credential header the SDK
/// must `Omit()` and the resulting merged `default_headers`.
pub fn sdk_header_decision(facts: &AnthropicAdapterFacts) -> SdkHeaderDecision {
    let mut headers = match &facts.client_headers {
        Value::Object(map) => map.clone(),
        _ => Map::new(),
    };
    let has_api_key = facts.credential_field == "api_key";
    let has_auth_token = facts.credential_field == "auth_token";
    if has_api_key && !has_auth_token {
        headers.insert(
            "Authorization".to_string(),
            Value::String(SDK_OMIT_SENTINEL.to_string()),
        );
    } else if has_auth_token && !has_api_key {
        headers.insert(
            "X-Api-Key".to_string(),
            Value::String(SDK_OMIT_SENTINEL.to_string()),
        );
    }
    if let Value::Object(extra) = &facts.custom_extra_headers {
        for (key, value) in extra {
            headers.insert(key.clone(), value.clone());
        }
    }
    let mut omitted: Vec<String> = headers
        .iter()
        .filter(|(_, value)| value.as_str() == Some(SDK_OMIT_SENTINEL))
        .map(|(key, _)| key.to_string())
        .collect();
    omitted.sort();
    SdkHeaderDecision {
        omitted,
        default_headers: Value::Object(headers),
    }
}

// ---------------------------------------------------------------------------
// Thinking kwargs / boundary guards / stream fallback
// ---------------------------------------------------------------------------

fn effort_text(config: &Value) -> String {
    match config.get("effort") {
        None | Some(Value::Null) => "medium".to_string(),
        Some(Value::String(s)) => s.to_ascii_lowercase(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(true)) => "true".to_string(),
        Some(Value::Bool(false)) => "false".to_string(),
        Some(other) => other.to_string().to_ascii_lowercase(),
    }
}

/// `_thinking_kwargs` decision core. Wire assembly itself stays in
/// [`crate::anthropic`]; this covers the adapter-specific disabled /
/// between-tools / pre-thinking-haiku branches the codec does not expose.
pub fn thinking_kwargs(
    facts: &AnthropicAdapterFacts,
    model: &str,
    effective_max_tokens: i64,
) -> Value {
    let config = &facts.reasoning_config;
    if config.get("enabled") == Some(&Value::Bool(false)) {
        if model_matches(model, BETWEEN_TOOLS_OFF) {
            return json!({"thinking": {"type": "between_tools"}});
        }
        return if accepts_thinking_disable(facts) {
            json!({"thinking": {"type": "disabled"}})
        } else {
            json!({})
        };
    }
    if is_pre_thinking_haiku(facts) {
        return json!({});
    }
    let effort = effort_text(config);
    if supports_adaptive_thinking(facts) {
        let mut adaptive = match effort.as_str() {
            "ultra" | "max" => "max",
            "xhigh" => "xhigh",
            "high" => "high",
            "low" | "minimal" => "low",
            _ => "medium",
        };
        if adaptive == "xhigh" && !supports_xhigh_effort(facts) {
            adaptive = "max";
        }
        return json!({
            "thinking": {"type": "adaptive", "display": "summarized"},
            "output_config": {"effort": adaptive},
        });
    }
    let budget = match effort.as_str() {
        "xhigh" => 32_000,
        "high" => 16_000,
        "low" | "minimal" => 4_000,
        _ => 8_000,
    };
    json!({
        "thinking": {"type": "enabled", "budget_tokens": budget},
        "temperature": 1,
        "max_tokens": effective_max_tokens.max(budget + 4096),
    })
}

/// `sanitize_anthropic_kwargs` decision core: stripped kwargs plus the sorted
/// set of Responses-only keys that leaked into a Messages call.
pub fn sanitize_kwargs(facts: &AnthropicAdapterFacts) -> (Value, Vec<String>) {
    let mut kwargs = facts.api_kwargs.clone();
    let mut leaked = Vec::new();
    if let Value::Object(map) = &mut kwargs {
        for key in RESPONSES_ONLY_KWARGS {
            if map.remove(key).is_some() {
                leaked.push(key.to_string());
            }
        }
    }
    leaked.sort();
    (kwargs, leaked)
}

/// `buffer_anthropic_tool_input` decision core: returns the kwargs with
/// `eager_input_streaming: false` on every tool when the beta is present.
pub fn buffered_kwargs(facts: &AnthropicAdapterFacts, betas: &[String]) -> Value {
    if !betas
        .iter()
        .any(|beta| beta.as_str() == TOOL_STREAMING_BETA)
    {
        return facts.api_kwargs.clone();
    }
    let mut kwargs = facts.api_kwargs.clone();
    if let Value::Object(map) = &mut kwargs {
        if let Some(Value::Array(tools)) = map.get_mut("tools") {
            for tool in tools.iter_mut() {
                if let Value::Object(tm) = tool {
                    tm.insert("eager_input_streaming".to_string(), Value::Bool(false));
                }
            }
        }
    }
    kwargs
}

/// `_is_stream_unavailable_error` with the Bedrock predicate injected.
pub fn stream_unavailable(facts: &AnthropicAdapterFacts) -> bool {
    let lower = facts.stream_error_text.to_ascii_lowercase();
    if (lower.contains("stream") && lower.contains("not supported"))
        || lower.contains("unexpected event order")
    {
        true
    } else if !lower.contains("invokemodelwithresponsestream") {
        false
    } else {
        facts.bedrock_streaming_access_denied
    }
}

/// Evaluate all 26 outputs over one injected fact bundle.
pub fn evaluate(facts: &AnthropicAdapterFacts) -> AnthropicAdapterVerdict {
    let adaptive = supports_adaptive_thinking(facts);
    let xhigh = supports_xhigh_effort(facts);
    let disable = accepts_thinking_disable(facts);
    let pre_haiku = is_pre_thinking_haiku(facts);
    let (resolved, max_tokens_error) =
        resolve_messages_max_tokens(&facts.requested_max_tokens, &facts.model);
    let betas = common_betas(facts);
    let timeout = client_timeout(&facts.timeout);
    let (sanitized_kwargs, leaked_kwargs) = sanitize_kwargs(facts);
    let claimed = claimed_wire_names(&facts.anthropic_tools);
    let wire_names = facts
        .wire_name_inputs
        .iter()
        .map(|name| oauth_wire_name(name, &claimed))
        .collect();
    let effective = resolved.unwrap_or_else(|| max_output(&facts.model));
    AnthropicAdapterVerdict {
        is_claude_model: is_claude_model(&facts.model),
        model_output_limit: max_output(&facts.model),
        positive_max_tokens: positive_max_tokens(&facts.requested_max_tokens),
        resolved_max_tokens: resolved,
        max_tokens_error,
        supports_adaptive_thinking: adaptive,
        supports_xhigh_effort: xhigh,
        accepts_thinking_disable: disable,
        is_pre_thinking_haiku: pre_haiku,
        forbids_sampling_params: forbids_sampling_params(facts),
        supports_fast_mode: supports_fast_mode(facts),
        oauth_prose_text: apply_oauth_prose_aliases(&facts.prose_text),
        common_betas: betas.clone(),
        beta_header: beta_header(&betas),
        attribution_headers: attribution_headers(facts),
        base_client_kwargs: base_client_kwargs(facts, &timeout),
        client_timeout: timeout,
        auth_style: auth_style(facts).to_string(),
        sdk_headers: sdk_header_decision(facts),
        wire_names,
        claude_code_identity: claude_code_identity(facts),
        thinking_kwargs: thinking_kwargs(facts, &facts.model, effective),
        sanitized_kwargs,
        leaked_kwargs,
        buffered_kwargs: buffered_kwargs(facts, &betas),
        stream_unavailable: stream_unavailable(facts),
    }
}
