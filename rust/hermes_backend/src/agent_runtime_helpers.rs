//! F4 — pure runtime-helper decisions over injected facts.
//!
//! Source of truth: `agent/agent_runtime_helpers.py`. This module ports the genuinely pure
//! decision cores of twelve real `def`s (found by grep — no invented helpers):
//!
//! * [`flatten_content_text`] — `_flatten_content_text` (:401-419): list/dict content flattening,
//!   dropping thinking/reasoning blocks;
//! * [`trajectory_gpt_prefix`] — `_trajectory_gpt_prefix` (:108-112): leading `<think>` block;
//! * [`with_think_block`] — `_with_think_block` (:115-117): idempotent think-block prefix;
//! * [`merge_user_content`] — `_merge_user_content` (:777-788): adjacent-user merge, `None` for
//!   unknown shapes (an equivalent private twin already exists in `llm.rs`; this is the public,
//!   fact-driven copy for the runtime-helper surface and is deliberately kept isolated);
//! * [`cache_ttl_means_disabled`] — `cache_ttl_means_disabled` (:1167-1172);
//! * [`has_litellm_token`] / [`is_litellm_route`] — `_has_litellm_token` / `_is_litellm_route`
//!   (:1252-1262). `base_url_hostname` is a separate pure `utils` helper, so its result is injected
//!   as the `litellm_hostname` fact — no URL parsing happens here;
//! * [`looks_like_degenerate_final`] — `looks_like_degenerate_final` (:2856-2871). The pure
//!   `_summarize_user_message_for_log` result is injected as `degenerate_user_text`;
//! * [`tool_results_this_turn`] — `tool_results_this_turn` (:2874-2889);
//! * [`trailing_continue_intent`] — `trailing_continue_intent` (:2904-2909), hand-rolled regex;
//! * [`duration_string_seconds`] — `_duration_string_seconds` (:3147-3158), hand-rolled regex;
//! * [`intent_ack_continuation_mode`] — `intent_ack_continuation_mode` (:2954-2967).
//!
//! Every read is injected via [`RuntimeHelperFacts`]: no env, filesystem, clock, network, LLM,
//! credential, config or agent-object read is performed. Fixtures and source citations are in
//! `migration/gen_agent_runtime_helpers_fixtures.py`; replay is
//! `rust/hermes_backend/tests/agent_runtime_helpers_parity.rs`.
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! The module's side-effect-only helpers are documented, not invented: message repair/sanitize
//! loops (`sanitize_tool_call_arguments`, `sanitize_api_messages`, `repair_empty_non_final_messages`),
//! client construction / provider switching (`create_openai_client`, `switch_model`,
//! `try_recover_primary_transport`), credential-pool recovery, turn tripwires (`note_turn_start` /
//! `note_turn_persisted`), socket walks / force-close, prompt-cache planning with live config and
//! request dumping. Their decision layers depend on real agent state, clock, config or I/O and must
//! stay behind sinks with their own E2E fixtures. The dead-connection slices
//! (`_socket_is_dead`, `_count_dead_pool_sockets`, `cleanup_dead_connections`) are already ported in
//! `hermes_core::dead_connections` and are deliberately not duplicated here.
//!
//! Additional fidelity limits: Python float grammar extras (underscores, `Infinity` spelling) and
//! `str(dict)` rendering of non-scalar content are out of scope; recorded cases stay inside the
//! ported grammar. Case-insensitive matching uses Rust's Unicode folding rather than Python `re`
//! flags on exotic scripts; fixtures use ASCII/known Unicode.

#![forbid(unsafe_code)]

use serde_json::Value;

/// Stable wire names of the twelve real helpers whose decisions are recorded per case.
pub const HELPER_NAMES: [&str; 12] = [
    "flatten_content_text",
    "trajectory_gpt_prefix",
    "with_think_block",
    "merge_user_content",
    "cache_ttl_means_disabled",
    "has_litellm_token",
    "is_litellm_route",
    "looks_like_degenerate_final",
    "tool_results_this_turn",
    "trailing_continue_intent",
    "duration_string_seconds",
    "intent_ack_continuation_mode",
];

/// Python truthiness of a JSON value (used by `_flatten_content_text`'s `or` expressions).
fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|value| value != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// Approximation of Python `str(value)` for a JSON scalar; objects/arrays use compact JSON.
/// Fixtures only exercise scalar branches where the two agree exactly.
fn py_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_owned(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Array(_) | Value::Object(_) => serde_json::to_string(value).unwrap_or_default(),
    }
}

/// `str(value or "")` as the real helper spells it in `_flatten_content_text`.
fn py_str_or_empty(value: Option<&Value>) -> String {
    match value {
        Some(candidate) if py_truthy(candidate) => py_str(candidate),
        _ => String::new(),
    }
}

/// Decision core of `_flatten_content_text` (:401-419).
pub fn flatten_content_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => {
            let mut out = String::new();
            for part in parts {
                if let Some(text) = part.as_str() {
                    out.push_str(text);
                    continue;
                }
                let Some(map) = part.as_object() else {
                    continue;
                };
                let kind = py_str_or_empty(map.get("type")).trim().to_lowercase();
                let is_thinking = matches!(
                    kind.as_str(),
                    "thinking" | "reasoning" | "redacted_thinking"
                );
                if is_thinking {
                    continue;
                }
                if let Some(text) = map.get("text").and_then(Value::as_str) {
                    if !text.is_empty() {
                        out.push_str(text);
                    }
                }
            }
            out
        }
        Value::Object(map) => py_str_or_empty(
            map.get("text")
                .filter(|value| py_truthy(value))
                .or_else(|| map.get("content").filter(|value| py_truthy(value))),
        ),
        scalar => py_str(scalar),
    }
}

/// Decision core of `_trajectory_gpt_prefix` (:108-112).
pub fn trajectory_gpt_prefix(reasoning: Option<&str>) -> String {
    match reasoning {
        Some(text) if !text.is_empty() && !text.trim().is_empty() => {
            format!("<think>\n{text}\n</think>\n")
        }
        _ => String::new(),
    }
}

/// Decision core of `_with_think_block` (:115-117).
pub fn with_think_block(content: &str) -> String {
    if content.contains("<think>") {
        content.to_owned()
    } else {
        format!("<think>\n</think>\n{content}")
    }
}

/// Decision core of `_merge_user_content` (:777-788). `None` is Python's `_UNMERGEABLE`.
pub fn merge_user_content(prev: &Value, cur: &Value) -> Option<Value> {
    match (prev, cur) {
        (Value::String(first), Value::String(second)) => {
            let separator = if !first.is_empty() && !second.is_empty() {
                "\n\n"
            } else {
                ""
            };
            Some(Value::String(format!("{first}{separator}{second}")))
        }
        (Value::Array(first), Value::Array(second)) => {
            let mut merged = first.clone();
            merged.extend(second.iter().cloned());
            Some(Value::Array(merged))
        }
        (Value::Array(first), Value::String(second)) => {
            let mut merged = first.clone();
            if !second.is_empty() {
                merged.push(serde_json::json!({"type": "text", "text": second}));
            }
            Some(Value::Array(merged))
        }
        (Value::String(first), Value::Array(second)) => {
            let mut merged = Vec::new();
            if !first.is_empty() {
                merged.push(serde_json::json!({"type": "text", "text": first}));
            }
            merged.extend(second.iter().cloned());
            Some(Value::Array(merged))
        }
        _ => None,
    }
}

/// Decision core of `cache_ttl_means_disabled` (:1167-1172).
pub fn cache_ttl_means_disabled(ttl: &Value) -> bool {
    if matches!(ttl.as_str(), Some("5m" | "1h")) {
        return false;
    }
    if ttl.is_null() || matches!(ttl.as_bool(), Some(false)) {
        return true;
    }
    matches!(
        py_str(ttl).to_lowercase().as_str(),
        "off" | "false" | "disabled" | "no" | "none"
    )
}

/// Decision core of `_has_litellm_token` (:1258-1262): delimiters become spaces, then a
/// whole-token `litellm` check.
pub fn has_litellm_token(value: &str, delimiters: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    let translated: String = value
        .chars()
        .map(|ch| if delimiters.contains(ch) { ' ' } else { ch })
        .collect();
    translated
        .split_whitespace()
        .any(|token| token == "litellm")
}

/// Decision core of `_is_litellm_route` (:1252-1255) with the hostname injected.
pub fn is_litellm_route(provider_lower: &str, hostname: &str) -> bool {
    has_litellm_token(provider_lower, ":-_/") || has_litellm_token(hostname, ".-")
}

const DEGENERATE_MAX_CHARS: usize = 24;
const DEGENERATE_TERMINALS: [char; 6] = ['.', '!', '?', '\u{3002}', '\u{ff01}', '\u{ff1f}'];
const DEGENERATE_LEADING_PUNCT: &str = "?!,;:)]}";

/// Decision core of `looks_like_degenerate_final` (:2856-2871). `user_text` is the injected,
/// already-flattened user message (the real helper's `_summarize_user_message_for_log` result).
pub fn looks_like_degenerate_final(text: &str, user_text: &str) -> bool {
    let trimmed = text.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.is_empty()
        || chars.len() > DEGENERATE_MAX_CHARS
        || DEGENERATE_TERMINALS.iter().any(|ch| trimmed.ends_with(*ch))
    {
        return false;
    }
    if DEGENERATE_LEADING_PUNCT.contains(chars[0]) && chars.len() > 1 && chars[1].is_alphabetic() {
        return true;
    }
    if !chars.iter().any(|ch| ch.is_alphabetic())
        || chars.iter().any(|ch| ch.is_ascii() && ch.is_alphanumeric())
    {
        return false;
    }
    !user_text
        .chars()
        .any(|ch| ch.is_alphabetic() && !ch.is_ascii())
}

/// Decision core of `tool_results_this_turn` (:2874-2889): count tool rows after the most
/// recent user row; any user row ends the window.
pub fn tool_results_this_turn(messages: &[Value]) -> usize {
    let mut count = 0;
    for message in messages.iter().rev() {
        let Some(map) = message.as_object() else {
            continue;
        };
        match map.get("role").and_then(Value::as_str) {
            Some("user") => break,
            Some("tool") => count += 1,
            _ => {}
        }
    }
    count
}

fn is_word_char(ch: char) -> bool {
    ch == '_' || ch.is_alphanumeric()
}

/// Does a case-insensitive trigger match at `start..end` of the lowercased tail satisfy the
/// `\\b ... \\b` boundaries and the `[^.!?\\n]{0,100}[.:…]?\\s*$` continuation of the real regex?
fn trailing_trigger_fits(lower: &str, start: usize, end: usize) -> bool {
    let before_ok = lower[..start]
        .chars()
        .next_back()
        .is_none_or(|ch| !is_word_char(ch));
    let after_ok = lower[end..]
        .chars()
        .next()
        .is_none_or(|ch| !is_word_char(ch));
    if !before_ok || !after_ok {
        return false;
    }
    let rest = &lower[end..];
    if rest.contains('\n') || rest.contains('!') || rest.contains('?') {
        return false;
    }
    let core = match rest.chars().next_back() {
        Some(last) if matches!(last, '.' | ':' | '\u{2026}') => {
            &rest[..rest.len() - last.len_utf8()]
        }
        _ => rest,
    };
    !(core.contains('.') || core.chars().count() > 100)
}

/// Decision core of `trailing_continue_intent` (:2904-2909), a hand-rolled replay of
/// `_TRAILING_CONTINUE_INTENT_RE` over the last 160 characters of the stripped text.
pub fn trailing_continue_intent(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 400 {
        return false;
    }
    let tail: String = trimmed
        .chars()
        .rev()
        .take(160)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let lower = tail.to_lowercase();
    let triggers = [
        "let me now",
        "i'll now",
        "i\u{2019}ll now",
        "ill now",
        "i will now",
        "now i'll",
        "now i\u{2019}ll",
        "now i will",
        "next, i",
        "next: i",
    ];
    triggers.iter().any(|trigger| {
        lower
            .match_indices(trigger)
            .any(|(start, _)| trailing_trigger_fits(&lower, start, start + trigger.len()))
    })
}

/// Decision core of `_duration_string_seconds` (:3147-3158): Python `float(raw)` first, then a
/// contiguous `(\d+(?:\.\d+)?)(ms|h|m|s)` component scan.
pub fn duration_string_seconds(text: &str) -> Option<f64> {
    let raw = text.trim().to_lowercase();
    if raw.is_empty() {
        return None;
    }
    if let Ok(value) = raw.parse::<f64>() {
        return Some(value);
    }
    let bytes = raw.as_bytes();
    let mut index = 0;
    let mut total = 0.0;
    let mut components = 0;
    while index < bytes.len() {
        let start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        if index == start {
            return None;
        }
        if index < bytes.len() && bytes[index] == b'.' {
            index += 1;
            let fraction_start = index;
            while index < bytes.len() && bytes[index].is_ascii_digit() {
                index += 1;
            }
            if index == fraction_start {
                return None;
            }
        }
        let number = raw[start..index].parse::<f64>().ok()?;
        let factor = if raw[index..].starts_with("ms") {
            index += 2;
            0.001
        } else if raw[index..].starts_with('h') {
            index += 1;
            3600.0
        } else if raw[index..].starts_with('m') {
            index += 1;
            60.0
        } else if raw[index..].starts_with('s') {
            index += 1;
            1.0
        } else {
            return None;
        };
        total += number * factor;
        components += 1;
    }
    if components == 0 { None } else { Some(total) }
}

const INTENT_ACK_ON: [&str; 4] = ["true", "always", "yes", "on"];
const INTENT_ACK_OFF: [&str; 4] = ["false", "never", "no", "off"];

/// Decision core of `intent_ack_continuation_mode` (:2954-2967).
pub fn intent_ack_continuation_mode(mode: &Value, model: &str, api_mode: &str) -> &'static str {
    if matches!(mode.as_bool(), Some(true))
        || mode
            .as_str()
            .is_some_and(|text| INTENT_ACK_ON.contains(&text.to_lowercase().as_str()))
    {
        return "all";
    }
    if matches!(mode.as_bool(), Some(false))
        || mode
            .as_str()
            .is_some_and(|text| INTENT_ACK_OFF.contains(&text.to_lowercase().as_str()))
    {
        return "off";
    }
    if let Some(patterns) = mode.as_array() {
        let model_lower = model.to_lowercase();
        return if patterns.iter().any(|entry| {
            entry
                .as_str()
                .is_some_and(|pattern| model_lower.contains(&pattern.to_lowercase()))
        }) {
            "all"
        } else {
            "off"
        };
    }
    if api_mode == "codex_responses" {
        "codex_only"
    } else {
        "off"
    }
}

/// Every read the twelve helpers make, injected as literal facts.
#[derive(Debug, Clone, PartialEq)]
pub struct RuntimeHelperFacts {
    pub content: Value,
    pub trajectory_reasoning: Option<String>,
    pub think_content: String,
    pub merge_prev: Value,
    pub merge_cur: Value,
    pub cache_ttl: Value,
    pub litellm_provider_lower: String,
    pub litellm_hostname: String,
    pub degenerate_text: String,
    pub degenerate_user_text: String,
    pub tool_turn_messages: Vec<Value>,
    pub trailing_text: String,
    pub duration_text: String,
    pub intent_mode: Value,
    pub intent_model: String,
    pub intent_api_mode: String,
}

impl RuntimeHelperFacts {
    /// Parse a fixture row's `facts` object. Missing / wrong-typed keys take the same defaults as
    /// the Python signatures (`intent_mode` defaults to `"auto"`; all strings to `""`; absent
    /// optional values to JSON null). No panicking parse is used on a production path.
    pub fn from_value(raw: &Value) -> Self {
        let string = |key: &str| -> String {
            raw.get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let value = |key: &str| -> Value { raw.get(key).cloned().unwrap_or(Value::Null) };
        Self {
            content: value("content"),
            trajectory_reasoning: raw
                .get("trajectory_reasoning")
                .and_then(Value::as_str)
                .map(str::to_owned),
            think_content: string("think_content"),
            merge_prev: value("merge_prev"),
            merge_cur: value("merge_cur"),
            cache_ttl: value("cache_ttl"),
            litellm_provider_lower: string("litellm_provider_lower"),
            litellm_hostname: string("litellm_hostname"),
            degenerate_text: string("degenerate_text"),
            degenerate_user_text: string("degenerate_user_text"),
            tool_turn_messages: raw
                .get("tool_turn_messages")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            trailing_text: string("trailing_text"),
            duration_text: string("duration_text"),
            intent_mode: raw
                .get("intent_mode")
                .cloned()
                .unwrap_or_else(|| Value::String("auto".to_owned())),
            intent_model: string("intent_model"),
            intent_api_mode: string("intent_api_mode"),
        }
    }
}

/// Every observable decision of the twelve ported helpers. `derive(Serialize)` is required by the
/// byte-replay test.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct RuntimeHelperVerdict {
    pub flatten_content_text: String,
    pub trajectory_gpt_prefix: String,
    pub with_think_block: String,
    /// `None` is Python's `_UNMERGEABLE` sentinel.
    pub merge_user_content: Option<Value>,
    pub cache_ttl_disabled: bool,
    pub litellm_provider_token: bool,
    pub litellm_host_token: bool,
    pub litellm_route: bool,
    pub degenerate_final: bool,
    pub tool_results_this_turn: usize,
    pub trailing_continue_intent: bool,
    pub duration_seconds: Option<f64>,
    pub intent_ack_mode: &'static str,
}

/// Compute all twelve decisions from the injected facts.
pub fn resolve_runtime_helpers(facts: &RuntimeHelperFacts) -> RuntimeHelperVerdict {
    let provider_token = has_litellm_token(&facts.litellm_provider_lower, ":-_/");
    let host_token = has_litellm_token(&facts.litellm_hostname, ".-");
    RuntimeHelperVerdict {
        flatten_content_text: flatten_content_text(&facts.content),
        trajectory_gpt_prefix: trajectory_gpt_prefix(facts.trajectory_reasoning.as_deref()),
        with_think_block: with_think_block(&facts.think_content),
        merge_user_content: merge_user_content(&facts.merge_prev, &facts.merge_cur),
        cache_ttl_disabled: cache_ttl_means_disabled(&facts.cache_ttl),
        litellm_provider_token: provider_token,
        litellm_host_token: host_token,
        litellm_route: provider_token || host_token,
        degenerate_final: looks_like_degenerate_final(
            &facts.degenerate_text,
            &facts.degenerate_user_text,
        ),
        tool_results_this_turn: tool_results_this_turn(&facts.tool_turn_messages),
        trailing_continue_intent: trailing_continue_intent(&facts.trailing_text),
        duration_seconds: duration_string_seconds(&facts.duration_text),
        intent_ack_mode: intent_ack_continuation_mode(
            &facts.intent_mode,
            &facts.intent_model,
            &facts.intent_api_mode,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_value_matches_python_defaults() {
        let facts = RuntimeHelperFacts::from_value(&serde_json::json!({}));
        assert_eq!(facts.intent_mode, Value::String("auto".to_owned()));
        assert_eq!(facts.think_content, "");
        assert!(facts.trajectory_reasoning.is_none());
        assert!(facts.tool_turn_messages.is_empty());
        let verdict = resolve_runtime_helpers(&facts);
        assert_eq!(verdict.trajectory_gpt_prefix, "");
        assert_eq!(verdict.with_think_block, "<think>\n</think>\n");
        assert_eq!(verdict.intent_ack_mode, "off");
        assert!(verdict.cache_ttl_disabled);
    }

    #[test]
    fn hand_rolled_matchers_cover_pivotal_rules() {
        // Python's `str.translate` makes `-` a delimiter, so this IS a token.
        assert!(has_litellm_token("not-litellm-proxy", ":-_/"));
        assert!(has_litellm_token("custom-litellm:route", ":-_/"));
        assert!(is_litellm_route("openrouter", "litellm.example.com"));
        assert_eq!(duration_string_seconds("1h2m3s"), Some(3723.0));
        assert_eq!(duration_string_seconds("20ms"), Some(0.02));
        assert_eq!(duration_string_seconds("6m0s"), Some(360.0));
        assert_eq!(duration_string_seconds("garbage"), None);
        assert!(trailing_continue_intent("Let me now run the suite."));
        assert!(!trailing_continue_intent("I will. Done."));
        assert!(looks_like_degenerate_final("?warming up", "hello"));
        assert!(!looks_like_degenerate_final("42", "hello"));
    }
}
