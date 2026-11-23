//! Pure auxiliary Codex-response decisions (F3).
//!
//! Ports the *only* top-level helper in `agent/auxiliary_codex_response.py`:
//! `_parse_codex_final_response`. There is no other helper in that module
//! (verified by grep). Its inner normalizer —
//! `agent/codex_responses_adapter.py::_normalize_codex_response` called with
//! `recover_leaked_tool_call=False` — is a DIFFERENT function in a DIFFERENT
//! module. That function's result (`content`, `tool_calls`, `finish_reason`) is
//! injected in [`AuxNormalized`] rather than re-implemented here, exactly as
//! the other F3 modules inject their impure dependencies. The Python registry
//! read in `_untrusted_completed_issuers()` is therefore outside this layer.
//! No network, clock, env, filesystem, config or LLM call happens here.
//!
//! Python decisions actually ported:
//!   * the `getattr(final, "output", None) or []` /
//!     `output or [SimpleNamespace(type="message", content=[])]` pre-synthesis;
//!   * the `finish_reason != "tool_calls" and (finish_reason == "incomplete"
//!     or _lower_or_none(status) == "incomplete") -> "length"` remap;
//!   * `text_parts = [message.content] if message.content else []`;
//!   * `usage = SimpleNamespace(prompt_tokens=_u("input_tokens"), ...)` from
//!     `final.usage`, with `_u` reading object attributes or dict keys.
//!
//! Notably, a normalized `content_filter` can never reach an aux caller:
//! `_normalize_codex_response` only emits it when the response status is
//! `incomplete`, and the aux remap above then turns it into `length`. The real
//! outcome vocabulary is therefore exactly `stop`, `length`, `tool_calls`,
//! which is what [`AuxCodexVerdict`] models.
//!
//! Byte-parity lives in `tests/aux_codex_response_parity.rs` against
//! `migration/fixtures/aux_codex_response.json`.

#![forbid(unsafe_code)]

use serde_json::{Value, json};

/// The three finish reasons `_parse_codex_final_response` can actually return.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuxCodexVerdict {
    /// A completed answer with no tool calls.
    Stop,
    /// A provider-incomplete answer (or an `incomplete` response status): aux
    /// consumers activate their partial-summary rejection/fallback here.
    Length,
    /// A completed tool call; dispatchers (e.g. MCP sampling) still run it.
    ToolCalls,
}

impl AuxCodexVerdict {
    /// The exact string Python returns for this verdict.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stop => "stop",
            Self::Length => "length",
            Self::ToolCalls => "tool_calls",
        }
    }

    /// Classify a returned finish reason. `None` only for a value outside the
    /// real Python vocabulary (i.e. inconsistent injected facts).
    pub fn from_finish_reason(reason: &str) -> Option<Self> {
        match reason {
            "stop" => Some(Self::Stop),
            "length" => Some(Self::Length),
            "tool_calls" => Some(Self::ToolCalls),
            _ => None,
        }
    }
}

/// `_lower_or_none`: `value.strip().lower()` for strings, else `None`.
/// ASCII lower-casing is sufficient for the status vocabulary.
pub fn lower_or_none(value: Option<&str>) -> Option<String> {
    value.map(|text| text.trim().to_ascii_lowercase())
}

/// Injected result of the inner normalizer (the only dependency of
/// `_parse_codex_final_response` that lives in another module).
#[derive(Debug, Clone, PartialEq)]
pub struct AuxNormalized<'a> {
    /// `_normalize_codex_response`'s `message.content` (`final_text`).
    pub content: &'a str,
    /// `_normalize_codex_response`'s `message.tool_calls` (a list).
    pub tool_calls: &'a Value,
    /// Its raw `finish_reason` (`stop` / `incomplete` / `tool_calls` /
    /// `content_filter`), before the aux remap.
    pub finish_reason: &'a str,
}

/// All facts the aux post-processing needs. Every value is injected by the
/// caller; `status` is retained because the aux remap reads it directly, while
/// `output_text` / `incomplete_details` / `error` / issuer stamps are already
/// folded into [`AuxNormalized`] and do not affect this layer's decision.
#[derive(Debug, Clone, PartialEq)]
pub struct AuxCodexFacts<'a> {
    /// `getattr(final, "output", None)`; null/absent/empty is synthesized.
    pub output: &'a Value,
    /// `final.status`, before `_lower_or_none`.
    pub status: Option<&'a str>,
    /// Injected inner-normalizer result.
    pub normalized: AuxNormalized<'a>,
    /// `final.usage` as a JSON value (`None` means absent / `None`).
    pub usage: Option<&'a Value>,
    /// Whether Python's `resp_usage` was a dict: an empty dict is falsy, an
    /// empty attribute object is not.
    pub usage_is_dict: bool,
}

/// The `output` pre-synthesis in `_parse_codex_final_response`: dict items are
/// already objects on the JSON wire; the observable decision is that a missing
/// or empty output becomes a synthetic empty completed message.
pub fn prepare_output(output: &Value) -> Vec<Value> {
    match output.as_array() {
        Some(items) if !items.is_empty() => items.clone(),
        _ => vec![json!({"type": "message", "content": []})],
    }
}

/// The aux finish-reason remap, ported literally from Python. A completed tool
/// call is never downgraded; any other incomplete signal becomes `length`.
pub fn finish_reason_for_aux(normalized_finish_reason: &str, status: Option<&str>) -> String {
    let response_incomplete = lower_or_none(status).as_deref() == Some("incomplete");
    if normalized_finish_reason != "tool_calls"
        && (normalized_finish_reason == "incomplete" || response_incomplete)
    {
        "length".to_string()
    } else {
        normalized_finish_reason.to_string()
    }
}

/// `text_parts = [message.content] if message.content else []`.
pub fn text_parts(content: &str) -> Vec<String> {
    if content.is_empty() {
        Vec::new()
    } else {
        vec![content.to_string()]
    }
}

/// The three token counts assembled into `SimpleNamespace` by `_u`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuxUsage {
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub total_tokens: i64,
}

fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64() != Some(0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(items) => !items.is_empty(),
    }
}

fn py_int(value: &Value) -> i64 {
    match value {
        Value::Number(number) => number
            .as_i64()
            .unwrap_or_else(|| number.as_f64().map_or(0, |number| number as i64)),
        Value::String(text) => text.trim().parse::<i64>().unwrap_or(0),
        Value::Bool(flag) => i64::from(*flag),
        _ => 0,
    }
}

/// `_u(key)` over the injected `resp_usage`. For a dict Python falls through
/// `getattr(dict, key, 0) or dict.get(key, 0)`; for an attribute object it is
/// `getattr(obj, key, 0) or 0`. Both collapse to the same key lookup on the
/// JSON wire. An empty dict is falsy (`usage = None`); an empty object is not.
pub fn usage_for_aux(resp_usage: Option<&Value>, is_dict: bool) -> Option<AuxUsage> {
    let usage = resp_usage?;
    if is_dict && !is_truthy(usage) {
        return None;
    }
    let pick = |key: &str| -> i64 { usage.get(key).map(py_int).unwrap_or(0) };
    Some(AuxUsage {
        prompt_tokens: pick("input_tokens"),
        completion_tokens: pick("output_tokens"),
        total_tokens: pick("total_tokens"),
    })
}

/// The four-tuple returned by `_parse_codex_final_response`, plus the verdict
/// classification of its finish reason.
#[derive(Debug, Clone, PartialEq)]
pub struct AuxCodexOutcome {
    /// What Python passes into the inner normalizer as `normalized_final.output`.
    pub prepared_output: Vec<Value>,
    /// `[message.content] if message.content else []`.
    pub text_parts: Vec<String>,
    /// `message.tool_calls`, unmodified.
    pub tool_calls: Value,
    /// `final.usage` normalized to token counts, or `None`.
    pub usage: Option<AuxUsage>,
    /// The exact finish reason string Python returns.
    pub finish_reason: String,
    /// The real-vocabulary classification of `finish_reason`.
    pub verdict: Option<AuxCodexVerdict>,
}

/// Port of `agent.auxiliary_codex_response::_parse_codex_final_response`.
pub fn parse_codex_final_response(facts: &AuxCodexFacts<'_>) -> AuxCodexOutcome {
    let prepared_output = prepare_output(facts.output);
    let finish_reason = finish_reason_for_aux(facts.normalized.finish_reason, facts.status);
    let verdict = AuxCodexVerdict::from_finish_reason(&finish_reason);
    AuxCodexOutcome {
        prepared_output,
        text_parts: text_parts(facts.normalized.content),
        tool_calls: facts.normalized.tool_calls.clone(),
        usage: usage_for_aux(facts.usage, facts.usage_is_dict),
        finish_reason,
        verdict,
    }
}
