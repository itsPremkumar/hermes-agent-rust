//! Pure response-intake helpers: content-field normalization, reasoning-preview extraction and
//! the message-shape / continuation decisions of `normalize_model_response` (F4).
//!
//! Every fact is injected: no filesystem, environment, clock, config, network, lock, agent or DB
//! read and no LLM call. This module ports the decision *core* of `agent/turn_response_intake.py`
//! plus the pure helpers whose rules it uses. Source citations, per function, are in the doc
//! comments.
//!
//! # What is ported (with source citations)
//!
//! * [`coerce_content_text`] — `_coerce_content_text` (`turn_response_intake.py:48-63`): the
//!   dict/list/scalar content-field normalization that keeps downstream `.strip()` safe.
//! * [`reasoning_tags_stripped`] / [`thinking_first_line`] — the pure `_REASONING_TAG_RE.sub(...)`
//!   and 80-char first-line computation of `_relay_thinking` (`:139-144`).
//! * [`reasoning_preview`] — the pure core of `_reasoning_preview` (`:116-136`): structured
//!   extractor result injected as an `Option<&str>`, else the inline think-block regex.
//! * [`has_incomplete_scratchpad`] — the guard of `normalize_model_response` (`:217`), whose real
//!   implementation lives in `agent/trajectory.py:75-77`.
//! * [`response_intake_verdict`] — the action core of `normalize_model_response` (`:170-252`):
//!   incomplete-scratchpad retry, Codex-incomplete continuation and the fallthrough path.
//! * [`IntakeVerdict`] — the real `ResponseIntakeVerdict.action` vocabulary (`:34-45`).
//!
//! The two regexes are built from the shared `THINK_TAG_NAMES`
//! (`agent/think_scrubber.py:24-27`) exactly as the Python module builds its `_THINK_TAG_ALT`.
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! * Hooks (`post_api_request`), provider projection splicing, vprint/status buffering,
//!   progress callbacks, session persistence, task cleanup and the Codex system-prompt identity
//!   rebind are side effects of the real call site; each is replaced by an injected fact or
//!   represented only by its action. In particular `FallbackActivated` means "continue AND
//!   rebind the cached system prompt" — the rebind itself is a caller-side effect.
//! * Tool-call intake (`assistant_message.tool_calls`) happens inside
//!   `continue_codex_incomplete` (`turn_truncation.py:563-...`), which needs the agent, message
//!   list and budget; only its three-way *outcome* is injected via [`CodexContinuation`].
//! * Finish-reason derivation (`_codex_finish_reason` / `_derive_finish_reason`) is already
//!   ported in `response_check.rs`; this module consumes the derived reason as a fact.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

/// The one list of reasoning tag names shared by every surface
/// (`agent/think_scrubber.py:24-27`). Kept in source order; the trailing `>` each pattern
/// requires makes alternation order irrelevant.
const TAG_ALT: &str = concat!(
    "think|thinking|reasoning|thought|REASONING_SCRATCHPAD|",
    "思考|反思|推理|推敲|mm:think",
);

/// `_REASONING_TAG_RE` (`turn_response_intake.py:27`): matches any open or close reasoning tag.
static REASONING_TAG_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(&format!("(?i)</?(?:{TAG_ALT})>")).ok());

/// `_INLINE_REASONING_RE` (`turn_response_intake.py:28-31`): a non-greedy inline think block.
/// The open and close alternations are independent, matching the Python pattern.
static INLINE_REASONING_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(&format!("(?is)<(?:{TAG_ALT})>(.*?)</(?:{TAG_ALT})>")).ok());

/// `ResponseIntakeVerdict.action` (`turn_response_intake.py:36-39`): process the normalized
/// assistant message, retry the iteration, or end the turn with a result dict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntakeVerdict {
    Fallthrough,
    Continue,
    Return,
}

impl IntakeVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fallthrough => "fallthrough",
            Self::Continue => "continue",
            Self::Return => "return",
        }
    }
}

/// Injected three-way outcome of `continue_codex_incomplete`
/// (`turn_truncation.py:563-...`, sentinel at `:560`):
/// * `None` → retry the iteration,
/// * `"codex_fallback_activated"` (the sentinel's value) → retry after rebinding the cached
///   system prompt identity,
/// * any other non-`None` value (a terminal `partial` result) → end the turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexContinuation {
    Continue,
    FallbackActivated,
    Terminal,
}

impl CodexContinuation {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw {
            None => Self::Continue,
            Some("codex_fallback_activated") => Self::FallbackActivated,
            Some(_) => Self::Terminal,
        }
    }
}

/// Injected facts for the action core of `normalize_model_response`
/// (`turn_response_intake.py:170-252`). Each field is one read the real function makes on the
/// normalized assistant message or the agent; here it is supplied by the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntakeFacts {
    /// `assistant_message.content` after [`coerce_content_text`].
    pub content: Option<String>,
    /// `assistant_message.finish_reason` (`:181`).
    pub finish_reason: Option<String>,
    /// `agent.api_mode` (`:234`).
    pub api_mode: String,
    /// `agent._incomplete_scratchpad_retries` before this response (`:218` increments it).
    pub incomplete_scratchpad_retries: i64,
    /// Outcome of `continue_codex_incomplete(...)` (`:235-248`).
    pub codex_result: CodexContinuation,
}

fn opt_string(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

impl IntakeFacts {
    pub fn from_value(value: &Value) -> Option<Self> {
        let api_mode = value.get("api_mode")?.as_str()?.to_string();
        Some(Self {
            content: opt_string(value, "content"),
            finish_reason: opt_string(value, "finish_reason"),
            api_mode,
            incomplete_scratchpad_retries: value
                .get("incomplete_scratchpad_retries")
                .and_then(Value::as_i64)
                .unwrap_or(0),
            codex_result: CodexContinuation::parse(
                value.get("codex_result").and_then(Value::as_str),
            ),
        })
    }
}

/// Python truthiness of a JSON value, used by the `or` chain in `_coerce_content_text`.
fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|f| f != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// The Python `json.dumps` subset used by the dict fallback of `_coerce_content_text`:
/// `", "` / `": "` separators, `ensure_ascii=True`, sorted keys (Python fixtures use
/// single-key or already-sorted dicts, so sorting is identical to the source's default order).
fn push_py_string(text: &str, out: &mut String) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c if (c as u32) > 0x7f => {
                let cp = c as u32;
                if cp <= 0xffff {
                    out.push_str(&format!("\\u{cp:04x}"));
                } else {
                    let v = cp - 0x1_0000;
                    let hi = 0xd800 + (v >> 10);
                    let lo = 0xdc00 + (v & 0x3ff);
                    out.push_str(&format!("\\u{hi:04x}\\u{lo:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn py_json_dumps(value: &Value) -> String {
    fn dump(value: &Value, out: &mut String) {
        match value {
            Value::Null => out.push_str("null"),
            Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
            Value::Number(number) => out.push_str(&number.to_string()),
            Value::String(text) => push_py_string(text, out),
            Value::Array(items) => {
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push_str(", ");
                    }
                    dump(item, out);
                }
                out.push(']');
            }
            Value::Object(map) => {
                let mut entries: Vec<(&str, &Value)> = map
                    .iter()
                    .map(|(key, value)| (key.as_str(), value))
                    .collect();
                entries.sort_by_key(|(key, _)| *key);
                out.push('{');
                for (index, (key, item)) in entries.iter().enumerate() {
                    if index > 0 {
                        out.push_str(", ");
                    }
                    push_py_string(key, out);
                    out.push_str(": ");
                    dump(item, out);
                }
                out.push('}');
            }
        }
    }
    let mut out = String::new();
    dump(value, &mut out);
    out
}

fn py_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "None".to_string(),
        Value::Bool(flag) => (if *flag { "True" } else { "False" }).to_string(),
        Value::Number(number) => number.to_string(),
        // The dict/list branches of `coerce_content_text` handle composites; kept total.
        _ => py_json_dumps(value),
    }
}

/// Literal port of `_coerce_content_text` (`turn_response_intake.py:48-63`): some
/// OpenAI-compatible servers return `content` as a dict/list, which breaks downstream
/// `.strip()`; normalize it to text (multimodal lists → text parts joined by `\n`).
pub fn coerce_content_text(raw: &Value) -> String {
    match raw {
        Value::Object(map) => {
            if let Some(text) = map.get("text").filter(|value| py_truthy(value)) {
                return py_str(text);
            }
            if let Some(content) = map.get("content").filter(|value| py_truthy(value)) {
                return py_str(content);
            }
            py_json_dumps(raw)
        }
        Value::Array(parts) => {
            let mut texts: Vec<String> = Vec::new();
            for part in parts {
                match part {
                    Value::String(text) => texts.push(text.clone()),
                    Value::Object(map) => {
                        if map.get("type").and_then(Value::as_str) == Some("text") {
                            let text = map
                                .get("text")
                                .cloned()
                                .unwrap_or_else(|| Value::String(String::new()));
                            texts.push(py_str(&text));
                        } else if let Some(text) = map.get("text") {
                            texts.push(py_str(text));
                        }
                    }
                    _ => {}
                }
            }
            texts.join("\n")
        }
        _ => py_str(raw),
    }
}

/// `_REASONING_TAG_RE.sub('', (content or "").strip()).strip()` from `_relay_thinking`
/// (`turn_response_intake.py:143`). If the regex is unavailable, degrade to the trimmed text.
pub fn reasoning_tags_stripped(content: Option<&str>) -> String {
    let trimmed = content.unwrap_or("").trim();
    match REASONING_TAG_RE.as_ref() {
        Some(re) => re.replace_all(trimmed, "").trim().to_string(),
        None => trimmed.to_string(),
    }
}

/// The subagent / activity-preview first line of `_relay_thinking`
/// (`turn_response_intake.py:143-144`). Python `[:80]` is a code-point slice.
pub fn thinking_first_line(content: Option<&str>) -> String {
    let think_text = reasoning_tags_stripped(content);
    if think_text.is_empty() {
        return String::new();
    }
    think_text
        .split('\n')
        .next()
        .unwrap_or_default()
        .chars()
        .take(80)
        .collect()
}

/// The pure core of `_reasoning_preview` (`turn_response_intake.py:116-136`): a non-blank
/// structured extractor result wins; else inline think blocks are stripped, trimmed, filtered
/// and joined with `\n\n`. Plain reply text is never reasoning.
pub fn reasoning_preview(extracted: Option<&str>, content: &str) -> String {
    if let Some(text) = extracted {
        if !text.trim().is_empty() {
            return text.trim().to_string();
        }
    }
    if content.is_empty() {
        return String::new();
    }
    let Some(re) = INLINE_REASONING_RE.as_ref() else {
        return String::new();
    };
    re.captures_iter(content)
        .filter_map(|caps| caps.get(1))
        .map(|block| block.as_str().trim())
        .filter(|block| !block.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// `has_incomplete_scratchpad` (`agent/trajectory.py:75-77`), the guard used by
/// `normalize_model_response:217`: an opening tag with no closing tag means the model ran out
/// of output tokens mid-reasoning.
pub fn has_incomplete_scratchpad(content: &str) -> bool {
    !content.is_empty()
        && content.contains("<REASONING_SCRATCHPAD>")
        && !content.contains("</REASONING_SCRATCHPAD>")
}

/// The action core of `normalize_model_response` (`turn_response_intake.py:170-252`) over
/// injected facts: an incomplete scratchpad retries twice then saves a partial; a Codex
/// `incomplete` finish follows the injected continuation outcome; everything else falls through
/// to process the normalized assistant message.
pub fn response_intake_verdict(facts: &IntakeFacts) -> IntakeVerdict {
    if has_incomplete_scratchpad(facts.content.as_deref().unwrap_or("")) {
        return if facts.incomplete_scratchpad_retries < 2 {
            IntakeVerdict::Continue
        } else {
            IntakeVerdict::Return
        };
    }
    if facts.api_mode == "codex_responses" && facts.finish_reason.as_deref() == Some("incomplete") {
        return match facts.codex_result {
            CodexContinuation::Terminal => IntakeVerdict::Return,
            CodexContinuation::Continue | CodexContinuation::FallbackActivated => {
                IntakeVerdict::Continue
            }
        };
    }
    IntakeVerdict::Fallthrough
}
