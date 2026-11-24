//! Pure init-time compression-notice decisions over injected facts (F4-Context).
//!
//! Source: `agent/agent_init_compression_notice.py`. Its real defs (found by grep,
//! no invented helpers) are `_build_codex_gpt5_autoraise_notice` (:11-33),
//! `_codex_gpt55_autoraise_notice_marker` (:36-38),
//! `_codex_gpt55_autoraise_notice_state` (:41-50),
//! `_codex_gpt55_autoraise_notice_seen` (:53-61),
//! `_record_codex_gpt55_autoraise_notice` (:64-69) and `_emit_compression_summary`
//! (:72-113). This module ports their pure decisions; every read is injected.
//! No clock, environment, filesystem, config, network, agent, print or LLM access
//! happens here. Fixture source: `migration/gen_compression_notice_fixtures.py`.
//!
//! # What is ported (with source citations)
//!
//! * [`notice_text`] — `_build_codex_gpt5_autoraise_notice` (:11-33): model
//!   normalization (`or` default, `strip().lower().rsplit("/", 1)[-1]`), the live
//!   `round(context_length / 1000)` cap with the static 128K/272K fallback, the
//!   two half-to-even percentages and the exact two-line banner (including the
//!   opt-back-out command).
//! * [`notice_state`] — `_codex_gpt55_autoraise_notice_state` (:41-50): the
//!   `"model:from:to"` identity key (empty-string model default, `float(...)`).
//! * [`notice_seen`] — decision core of `_codex_gpt55_autoraise_notice_seen`
//!   (:53-61): marker text `.strip() == current`; unreadable marker or an
//!   uncomputable state means unseen (Python's `except` branches).
//! * [`summary_line`] — the `📊` line of `_emit_compression_summary` (:90-102):
//!   quiet gate, enabled/disabled wording, `int(pct * 100)`, thousands separators
//!   and the cap note only when `_effective_threshold_cap == threshold_tokens`.
//! * [`compression_notice_verdict`] — the emit gate (:77-88), `quiet_mode`
//!   display gate (:90, :104-105), stash (:109) and record (:110-111) decisions.
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! * `_codex_gpt55_autoraise_notice_marker` calls `get_hermes_home()`; `_seen` reads
//!   that file and `_record` writes it. Rust receives the marker contents as
//!   [`NoticeFacts::marker_contents`] (`None` = unreadable) and reports
//!   [`NoticeVerdict::record_notice`] instead of writing anything.
//! * `_emit_compression_summary` prints, calls `_safe_print`, mutates agent state
//!   (`_compression_warning`, `_compression_feasibility_checked`) and resolves
//!   attributes off a live compressor. Those attributes are injected facts; the
//!   state reset is a constant, not a decision, so it is not in the verdict.
//! * Malformed autoraise (missing/non-numeric `from`/`to`) would raise in Python;
//!   Rust suppresses the notice instead. Non-string `model` values and a
//!   `_effective_threshold_cap` binding without a `threshold_tokens_cap` value
//!   (which would raise `TypeError` in Python's `:,` format) are likewise treated
//!   as suppressed, never as an error path that can panic.
//! * Compression remains the sole sanctioned prompt-cache break in Python; this
//!   module only decides what banner text to show at init.

use std::cmp::Ordering;

use serde_json::Value;

/// Python's `round(x)` (half-to-even, unlike Rust's half-away-from-zero `f64::round`).
/// Reproduces the `round()` used for the cap and both autoraise percentages.
pub fn py_round_half_even(value: f64) -> i64 {
    let floor = value.floor();
    match (value - floor).partial_cmp(&0.5) {
        Some(Ordering::Less) => floor as i64,
        Some(Ordering::Greater) => (floor + 1.0) as i64,
        _ => {
            let whole = floor as i64;
            if whole % 2 == 0 { whole } else { whole + 1 }
        }
    }
}

/// Python `f"{n:,}"` for a signed integer (used for token counts in the banner).
fn py_comma_i64(number: i64) -> String {
    let digits = number.unsigned_abs().to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(digit);
    }
    if number < 0 { format!("-{out}") } else { out }
}

/// The `"model"` normalization shared by both real helpers: `or` default,
/// `str(...)`, `.strip()`, `.lower()`, `.rsplit("/", 1)[-1]`.
pub fn normalize_autoraise_model(model: Option<&str>, default: &str) -> String {
    let raw = model.filter(|text| !text.is_empty()).unwrap_or(default);
    raw.trim()
        .to_lowercase()
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_string()
}

/// Every read the six real helpers make, injected as literal facts.
#[derive(Debug, Clone, PartialEq)]
pub struct NoticeFacts {
    /// Truthiness of `agent._compression_threshold_autoraised or {}` (:75).
    pub autoraise_present: bool,
    /// `autoraise.get("model")` (:20, :47); `None` means the key is absent.
    pub autoraise_model: Option<String>,
    /// `autoraise["from"]` (:26, :48); `None` means missing/non-numeric.
    pub autoraise_from: Option<f64>,
    /// `autoraise["to"]` (:27, :49); `None` means missing/non-numeric.
    pub autoraise_to: Option<f64>,
    /// `_cc.context_length` (:87, :97, :100) for both the notice cap and the line.
    pub context_length: i64,
    /// Marker file text; `None` means missing/unreadable (the real `except OSError`).
    pub marker_contents: Option<String>,
    /// `cs.enabled` (:82, :92).
    pub cs_enabled: bool,
    /// `cs.autoraise_notice_enabled` (:83).
    pub autoraise_notice_enabled: bool,
    /// `agent.quiet_mode` (:90).
    pub quiet_mode: bool,
    /// `getattr(_cc, "threshold_percent", cs.threshold)` (:94); `None` uses the fallback.
    pub threshold_percent: Option<f64>,
    /// `cs.threshold` (:94) fallback for the percentage.
    pub cs_threshold: f64,
    /// `_cc.threshold_tokens` (:98, :100).
    pub threshold_tokens: i64,
    /// `getattr(_cc, "threshold_tokens_cap", None)` (:95).
    pub threshold_tokens_cap: Option<i64>,
    /// `getattr(_cc, "_effective_threshold_cap", lambda _ctx: None)(ctx)` (:97).
    pub effective_threshold_cap: Option<i64>,
}

impl NoticeFacts {
    /// Parse a fixture/injected row. Missing or wrong-typed keys take safe
    /// defaults; no panicking parse is used on a production path.
    pub fn from_value(value: &Value) -> Option<Self> {
        let bool_field = |key: &str| matches!(value.get(key), Some(Value::Bool(true)));
        let str_field = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
        let f64_field = |key: &str| value.get(key).and_then(Value::as_f64);
        let i64_field = |key: &str| value.get(key).and_then(Value::as_i64);
        Some(Self {
            autoraise_present: bool_field("autoraise_present"),
            autoraise_model: str_field("autoraise_model"),
            autoraise_from: f64_field("autoraise_from"),
            autoraise_to: f64_field("autoraise_to"),
            context_length: i64_field("context_length").unwrap_or(0),
            marker_contents: str_field("marker_contents"),
            cs_enabled: bool_field("cs_enabled"),
            autoraise_notice_enabled: bool_field("autoraise_notice_enabled"),
            quiet_mode: bool_field("quiet_mode"),
            threshold_percent: f64_field("threshold_percent"),
            cs_threshold: f64_field("cs_threshold").unwrap_or(0.5),
            threshold_tokens: i64_field("threshold_tokens").unwrap_or(0),
            threshold_tokens_cap: i64_field("threshold_tokens_cap"),
            effective_threshold_cap: i64_field("effective_threshold_cap"),
        })
    }
}

/// Port of `_build_codex_gpt5_autoraise_notice` (:11-33). `None` when there is no
/// autoraise or a required numeric field is absent (Python would raise there).
pub fn notice_text(facts: &NoticeFacts) -> Option<String> {
    if !facts.autoraise_present {
        return None;
    }
    let model = normalize_autoraise_model(facts.autoraise_model.as_deref(), "gpt-5.4/5.5");
    let cap = if facts.context_length > 0 {
        format!(
            "{}K",
            py_round_half_even(facts.context_length as f64 / 1000.0)
        )
    } else if model.starts_with("gpt-5.3-codex-spark") {
        "128K".to_string()
    } else {
        "272K".to_string()
    };
    let from = facts.autoraise_from?;
    let to = facts.autoraise_to?;
    Some(format!(
        "ℹ Codex {model} caps context at {cap}, so auto-compaction was raised to {}% (from {}%) to use more of the window before summarizing.\n  Opt back out: hermes config set compression.codex_gpt55_autoraise false",
        py_round_half_even(to * 100.0),
        py_round_half_even(from * 100.0),
    ))
}

/// Port of `_codex_gpt55_autoraise_notice_state` (:41-50): the notice identity key.
pub fn notice_state(facts: &NoticeFacts) -> Option<String> {
    if !facts.autoraise_present {
        return None;
    }
    let model = normalize_autoraise_model(facts.autoraise_model.as_deref(), "");
    let from = facts.autoraise_from?;
    let to = facts.autoraise_to?;
    Some(format!(
        "{}:{}:{}",
        model,
        py_round_half_even(from * 100.0),
        py_round_half_even(to * 100.0),
    ))
}

/// Decision core of `_codex_gpt55_autoraise_notice_seen` (:53-61): the marker's
/// stripped text matches the current state. Unreadable marker, missing state or a
/// malformed autoraise all mean unseen.
pub fn notice_seen(facts: &NoticeFacts) -> bool {
    notice_state(facts).is_some_and(|current| {
        facts
            .marker_contents
            .as_deref()
            .is_some_and(|marker| marker.trim() == current)
    })
}

/// The `📊` summary line of `_emit_compression_summary` (:90-102), or `None` when
/// `quiet_mode` suppresses all display. The cap note is emitted only when the
/// effective cap equals `threshold_tokens` — a ratio below the cap does not name it.
pub fn summary_line(facts: &NoticeFacts) -> Option<String> {
    if facts.quiet_mode {
        return None;
    }
    let context = py_comma_i64(facts.context_length);
    if !facts.cs_enabled {
        return Some(format!(
            "📊 Context limit: {context} tokens (auto-compression disabled)"
        ));
    }
    let pct = facts.threshold_percent.unwrap_or(facts.cs_threshold);
    let int_pct = (pct * 100.0) as i64; // Python `int()` truncates toward zero
    let tokens = py_comma_i64(facts.threshold_tokens);
    let cap_note = match (facts.effective_threshold_cap, facts.threshold_tokens_cap) {
        (Some(effective), Some(cap)) if effective == facts.threshold_tokens => {
            format!(" (capped at {} tokens)", py_comma_i64(cap))
        }
        _ => String::new(),
    };
    Some(format!(
        "📊 Context limit: {context} tokens (compress at {int_pct}% = {tokens}{cap_note})"
    ))
}

/// The full pure verdict over the injected init-time compression-notice facts.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct NoticeVerdict {
    /// `_codex_gpt55_autoraise_notice_state(autoraise)` (:41-50).
    pub notice_state: Option<String>,
    /// `_codex_gpt55_autoraise_notice_seen(autoraise)` (:53-61).
    pub seen: bool,
    /// `_build_codex_gpt5_autoraise_notice(...)` (:11-33), computed even if gated.
    pub notice_text: Option<String>,
    /// The text stashed in `agent._compression_warning` (:76-88, :109).
    pub autoraise_notice: Option<String>,
    /// The captured `print` line (:90-102), `None` in quiet mode.
    pub summary_line: Option<String>,
    /// Whether `_record_codex_gpt55_autoraise_notice` would run (:110-111).
    pub record_notice: bool,
    /// Whether `_safe_print` would run (:104-105).
    pub autoraise_displayed: bool,
}

/// The full pure compression-notice decision, following the source order of
/// `_emit_compression_summary` (:72-113).
pub fn compression_notice_verdict(facts: &NoticeFacts) -> NoticeVerdict {
    let state = notice_state(facts);
    let seen = notice_seen(facts);
    let text = notice_text(facts);
    let autoraise_notice =
        if facts.autoraise_present && facts.cs_enabled && facts.autoraise_notice_enabled && !seen {
            text.clone()
        } else {
            None
        };
    NoticeVerdict {
        notice_state: state,
        seen,
        notice_text: text,
        autoraise_displayed: !facts.quiet_mode && autoraise_notice.is_some(),
        summary_line: summary_line(facts),
        record_notice: autoraise_notice.is_some(),
        autoraise_notice,
    }
}
