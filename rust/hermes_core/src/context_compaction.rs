//! Pure turn-level context-compaction decisions over injected facts — the no-LLM
//! decision core of `agent/turn_context_compaction.py` (and the pure predicates it
//! calls in `agent/turn_context.py`).
//!
//! # What this module is
//!
//! [`preflight_verdict`] is the trigger/eligibility decision tree of
//! `_preflight_compression` (lines 230-345): compression-disabled, cheap-estimate
//! gate, real-usage deferral, summary-failure cooldown, codex-native route,
//! over-threshold block reason and local-window growth. [`pass_progress_verdict`]
//! is the post-compact decision tree of `_run_preflight_passes` (lines 383-433):
//! lock defer, no progress, below-threshold stop and sub-5% insufficient progress.
//! Each small helper keeps its Python name and is a byte-for-byte port of the
//! cited pure function.
//!
//! # Purity contract
//!
//! No clock, environment, filesystem, config, network or LLM read. The wall-clock
//! idle gap, message token prices, engine answers (`should_compress`,
//! `should_compress_info`, `should_defer_preflight_to_real_usage`, cooldown) and
//! post-pass sizes are all injected in [`CompactionFacts`] / its sub-bundles.
//! Deterministic inputs give deterministic outputs; the replay fixtures were
//! recorded from the pinned Python (`migration/gen_context_compaction_fixtures.py`).
//!
//! This is the *decision* layer only. Boundary selection, tail protection and
//! tool-result pruning already live in [`crate::compression_plan`] and are not
//! duplicated here. Summary generation and the live cache break stay in Python:
//! compression remains the ONLY sanctioned cache break in the agent.
//!
//! # PARTIAL — intentionally not ported
//!
//! * No summary generation, `_compress_context` call, state mutation or status
//!   emission: the helpers return decisions, not rebuilt transcripts.
//! * `estimate_messages_tokens_rough` / `_preflight_request_tokens` (which read
//!   image-cost state and model config) are injected as `rough_tokens` /
//!   `preflight_tokens` instead of recomputed.
//! * `_review_fork_first_request_pending`, `lift_structural_backoff_if_grown`,
//!   display-token snapshot/seed and engine maintenance are injected as facts;
//!   their side effects are out of scope.

/// `_blocked_compress_reason` (`turn_context_compaction.py:67-86`) inputs.
///
/// `has_should_compress_info` models whether the compressor exposes a callable
/// `should_compress_info`; `info_raises` models that call raising (the Python
/// helper catches `Exception` and returns `None`). `should_now` / `reason` are
/// the `(bool, str|None)` pair the engine returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockedCompressFacts {
    pub has_should_compress_info: bool,
    pub info_raises: bool,
    pub should_now: bool,
    pub reason: Option<String>,
    pub attempts_spent: Option<usize>,
}

impl BlockedCompressFacts {
    /// Build from an injected JSON value; missing keys take the Python defaults
    /// (no method, no raise, no answer, no reason, no attempts spent).
    pub fn from_value(value: &serde_json::Value) -> Self {
        Self {
            has_should_compress_info: field_bool(value, "has_should_compress_info", false),
            info_raises: field_bool(value, "info_raises", false),
            should_now: field_bool(value, "should_now", false),
            reason: field_opt_str(value, "reason"),
            attempts_spent: field_usize_opt(value, "attempts_spent"),
        }
    }
}

/// `_should_idle_compact` (`turn_context.py:516-542`) inputs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IdleCompactionFacts {
    pub enabled: bool,
    pub idle_after_seconds: i64,
    pub idle_gap_seconds: f64,
    pub tokens: i64,
    pub floor_tokens: i64,
    pub cooldown_active: bool,
    pub last_compaction_tokens: i64,
}

impl IdleCompactionFacts {
    /// Build from an injected JSON value with Python-equivalent defaults.
    pub fn from_value(value: &serde_json::Value) -> Self {
        Self {
            enabled: field_bool(value, "enabled", false),
            idle_after_seconds: field_i64(value, "idle_after_seconds", 0),
            idle_gap_seconds: field_f64(value, "idle_gap_seconds", 0.0),
            tokens: field_i64(value, "tokens", 0),
            floor_tokens: field_i64(value, "floor_tokens", 0),
            cooldown_active: field_bool(value, "cooldown_active", false),
            last_compaction_tokens: field_i64(value, "last_compaction_tokens", 0),
        }
    }
}

/// `_should_run_preflight_estimate` (`turn_context.py:503-513`) inputs. The
/// expensive rough estimate is injected as `rough_tokens`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreflightEstimateFacts {
    pub message_count: usize,
    pub protect_first_n: usize,
    pub protect_last_n: usize,
    pub threshold_tokens: i64,
    pub rough_tokens: i64,
}

impl PreflightEstimateFacts {
    /// Build from an injected JSON value with zero defaults.
    pub fn from_value(value: &serde_json::Value) -> Self {
        Self {
            message_count: field_usize(value, "message_count", 0),
            protect_first_n: field_usize(value, "protect_first_n", 0),
            protect_last_n: field_usize(value, "protect_last_n", 0),
            threshold_tokens: field_i64(value, "threshold_tokens", 0),
            rough_tokens: field_i64(value, "rough_tokens", 0),
        }
    }
}

/// One message's contribution to the cheap raw-character gate in
/// `_rearm_uncompressed_overflow_warn` (`turn_context_compaction.py:489-500`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverflowContentFact {
    /// A non-dict row: the Python loop skips it entirely.
    NotDict,
    /// `str` content: contributes `len(content)` characters.
    Text(usize),
    /// Falsy non-string content (`None` / `""` / `0`): contributes nothing.
    NonTextEmpty,
    /// Truthy non-string content (multimodal): defeats the char count.
    NonTextNonEmpty,
}

/// `_rearm_uncompressed_overflow_warn` (`turn_context_compaction.py:479-512`)
/// inputs. `context_length: None` models a missing/non-int compressor length
/// (early return). `uncompressed_tokens` is the injected route-aware estimate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverflowWarnFacts {
    pub context_length: Option<i64>,
    pub messages: Vec<OverflowContentFact>,
    pub uncompressed_tokens: i64,
}

impl OverflowWarnFacts {
    /// Build from an injected JSON value. Each message is one of `"not_dict"`,
    /// `{"text": <chars>}`, `"non_text_empty"` or `"non_text_nonempty"`.
    pub fn from_value(value: &serde_json::Value) -> Self {
        let messages = value
            .get("messages")
            .and_then(serde_json::Value::as_array)
            .map(|rows| rows.iter().map(overflow_content_from_value).collect())
            .unwrap_or_default();
        Self {
            context_length: value
                .get("context_length")
                .and_then(serde_json::Value::as_i64),
            messages,
            uncompressed_tokens: field_i64(value, "uncompressed_tokens", 0),
        }
    }
}

/// Observable outcome of `_rearm_uncompressed_overflow_warn`: whether the
/// overflow-warning dedup is re-armed (cleared). No-op and over-window both
/// map to `NoClear`, exactly as the Python function's external behaviour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverflowWarnDecision {
    Clear,
    NoClear,
}

/// Post-pass decision inputs from `_run_preflight_passes`
/// (`turn_context_compaction.py:383-433`). `unchanged` models the identity
/// check `out.messages is _preflight_input`; `lock_held` models
/// `compression_skipped_due_to_lock(agent)`; `should_compress_after_pass`
/// models the engine's `should_compress(new_tokens)` (plugins may override it).
/// Token sizes are injected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PassProgressFacts {
    pub orig_len: usize,
    pub new_len: usize,
    pub orig_tokens: i64,
    pub new_tokens: i64,
    pub threshold_tokens: i64,
    pub should_compress_after_pass: bool,
    pub unchanged: bool,
    pub lock_held: bool,
}

impl PassProgressFacts {
    /// Build from an injected JSON value with zero/false defaults.
    pub fn from_value(value: &serde_json::Value) -> Self {
        Self {
            orig_len: field_usize(value, "orig_len", 0),
            new_len: field_usize(value, "new_len", 0),
            orig_tokens: field_i64(value, "orig_tokens", 0),
            new_tokens: field_i64(value, "new_tokens", 0),
            threshold_tokens: field_i64(value, "threshold_tokens", 0),
            should_compress_after_pass: field_bool(value, "should_compress_after_pass", false),
            unchanged: field_bool(value, "unchanged", false),
            lock_held: field_bool(value, "lock_held", false),
        }
    }
}

/// Every fact consulted by the turn-level compaction decision core. All fields
/// are injected by the caller; see the individual sub-bundles for citations.
#[derive(Debug, Clone, PartialEq)]
pub struct CompactionFacts {
    pub compression_enabled: bool,
    pub review_fork_first_request_pending: bool,
    pub message_count: usize,
    pub protect_first_n: usize,
    pub protect_last_n: usize,
    pub threshold_tokens: i64,
    pub rough_tokens: i64,
    pub preflight_tokens: i64,
    pub request_pressure_anchored: bool,
    pub defer_to_real_usage: bool,
    pub api_mode: Option<String>,
    pub codex_app_server_auto_compaction: Option<String>,
    pub cooldown_active: bool,
    pub cooldown_remaining_seconds: f64,
    pub should_compress: bool,
    pub grown_window: bool,
    pub should_compress_after_growth: bool,
    pub blocked: BlockedCompressFacts,
    pub idle: IdleCompactionFacts,
    pub overflow: OverflowWarnFacts,
    pub pass: PassProgressFacts,
    pub api_call_count: i64,
}

impl CompactionFacts {
    /// Build from an injected JSON value; nested bundles fall back to their
    /// Python defaults when absent. No panics on malformed input.
    pub fn from_value(value: &serde_json::Value) -> Self {
        Self {
            compression_enabled: field_bool(value, "compression_enabled", false),
            review_fork_first_request_pending: field_bool(
                value,
                "review_fork_first_request_pending",
                false,
            ),
            message_count: field_usize(value, "message_count", 0),
            protect_first_n: field_usize(value, "protect_first_n", 0),
            protect_last_n: field_usize(value, "protect_last_n", 0),
            threshold_tokens: field_i64(value, "threshold_tokens", 0),
            rough_tokens: field_i64(value, "rough_tokens", 0),
            preflight_tokens: field_i64(value, "preflight_tokens", 0),
            request_pressure_anchored: field_bool(value, "request_pressure_anchored", false),
            defer_to_real_usage: field_bool(value, "defer_to_real_usage", false),
            api_mode: field_opt_str(value, "api_mode"),
            codex_app_server_auto_compaction: field_opt_str(
                value,
                "codex_app_server_auto_compaction",
            ),
            cooldown_active: field_bool(value, "cooldown_active", false),
            cooldown_remaining_seconds: field_f64(value, "cooldown_remaining_seconds", 0.0),
            should_compress: field_bool(value, "should_compress", false),
            grown_window: field_bool(value, "grown_window", false),
            should_compress_after_growth: field_bool(value, "should_compress_after_growth", false),
            blocked: BlockedCompressFacts::from_value(nested_value(value, "blocked")),
            idle: IdleCompactionFacts::from_value(nested_value(value, "idle")),
            overflow: OverflowWarnFacts::from_value(nested_value(value, "overflow")),
            pass: PassProgressFacts::from_value(nested_value(value, "pass")),
            api_call_count: field_i64(value, "api_call_count", 0),
        }
    }
}

/// The real outcome vocabulary of the turn-level compaction core: the
/// `_preflight_compression` branch decisions plus the `out.compressed` /
/// `out.blocked` results of `_run_preflight_passes`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompactionVerdict {
    /// `compression_enabled` is false (only the uncompressed guard re-arms).
    CompressionDisabled,
    /// Review fork pending or the cheap estimate gate said no: no estimate run.
    EstimateSkipped,
    /// Rough estimate not anchored on real usage: defer to the next response.
    DeferredToRealUsage,
    /// Compression-failure cooldown active and request below threshold.
    CooldownSkipped,
    /// Cooldown active and request over threshold: deduped warning with reason.
    CooldownBlocked { reason: String },
    /// Codex app-server thread compacts natively; Hermes does not start one.
    CodexNativeAuto,
    /// Over threshold but the engine declined with a reason (or attempts spent).
    Blocked { reason: String },
    /// Sub-threshold and unblocked: clear the overflow warning, maybe maintain.
    SubThreshold,
    /// Decide to run the preflight passes (also "continue another pass").
    ShouldCompress,
    /// A pass actually rebuilt the transcript (and now fits, or loop continues).
    Compressed,
    /// Compression lock held by another path: DEFER, not proof of incompressibility.
    LockDeferred,
    /// A pass reclaimed neither rows nor material tokens.
    NoProgress,
    /// Sub-5% progress on a request still over the threshold.
    InsufficientProgress,
}

impl CompactionVerdict {
    /// Stable tag used by the replay fixtures (matches the Python branch name).
    pub fn tag(&self) -> &'static str {
        match self {
            CompactionVerdict::CompressionDisabled => "CompressionDisabled",
            CompactionVerdict::EstimateSkipped => "EstimateSkipped",
            CompactionVerdict::DeferredToRealUsage => "DeferredToRealUsage",
            CompactionVerdict::CooldownSkipped => "CooldownSkipped",
            CompactionVerdict::CooldownBlocked { .. } => "CooldownBlocked",
            CompactionVerdict::CodexNativeAuto => "CodexNativeAuto",
            CompactionVerdict::Blocked { .. } => "Blocked",
            CompactionVerdict::SubThreshold => "SubThreshold",
            CompactionVerdict::ShouldCompress => "ShouldCompress",
            CompactionVerdict::Compressed => "Compressed",
            CompactionVerdict::LockDeferred => "LockDeferred",
            CompactionVerdict::NoProgress => "NoProgress",
            CompactionVerdict::InsufficientProgress => "InsufficientProgress",
        }
    }

    /// The block reason carried by `Blocked` / `CooldownBlocked`, if any.
    pub fn reason(&self) -> Option<&str> {
        match self {
            CompactionVerdict::CooldownBlocked { reason }
            | CompactionVerdict::Blocked { reason } => Some(reason),
            _ => None,
        }
    }
}

/// Port of `_blocked_compress_reason` (`turn_context_compaction.py:67-86`).
/// `None` below threshold, when the engine lacks the method, or when its call
/// raises; `attempts_exhausted:<n>` when the engine says RUN but the caller
/// skipped it with a spent attempt budget (#101889).
pub fn blocked_compress_reason(facts: &BlockedCompressFacts) -> Option<String> {
    if !facts.has_should_compress_info || facts.info_raises {
        return None;
    }
    match (
        facts.attempts_spent,
        facts.should_now,
        facts.reason.as_deref(),
    ) {
        (Some(attempts), true, None) | (Some(attempts), true, Some("")) => {
            Some(format!("attempts_exhausted:{attempts}"))
        }
        _ => facts.reason.clone(),
    }
}

/// Port of `_codex_native_auto_compaction`
/// (`turn_context_compaction.py:217-227`): Codex app-server threads are compacted
/// by the codex agent itself in `native` / `off` mode; Hermes only initiates
/// compaction in `hermes` mode. A falsy mode string falls back to `"native"`.
pub fn codex_native_auto_compaction(
    api_mode: Option<&str>,
    codex_app_server_auto_compaction: Option<&str>,
) -> bool {
    if api_mode != Some("codex_app_server") {
        return false;
    }
    let raw = match codex_app_server_auto_compaction {
        Some(value) if !value.is_empty() => value,
        _ => "native",
    };
    matches!(raw.to_ascii_lowercase().as_str(), "native" | "off")
}

/// Port of `_refund_api_call` (`turn_context_compaction.py:103-113`): refund the
/// provisional call count for a pass that never reached the provider. Signed so
/// the Python `count - 1` result is preserved at zero.
pub fn refund_api_call(api_call_count: i64) -> i64 {
    api_call_count - 1
}

/// Port of `_should_idle_compact` (`turn_context.py:516-542`). The optional
/// idle trigger (wall-clock gap, injected here) never fires at/below the
/// effective floor — raised to `last_compaction_tokens + floor_tokens` after a
/// real pass — nor during a compression-failure cooldown.
pub fn should_idle_compact(facts: &IdleCompactionFacts) -> bool {
    if !facts.enabled
        || facts.idle_after_seconds <= 0
        || facts.idle_gap_seconds < facts.idle_after_seconds as f64
        || facts.cooldown_active
    {
        return false;
    }
    let mut effective_floor = facts.floor_tokens;
    if facts.last_compaction_tokens > 0 {
        effective_floor = effective_floor.max(facts.last_compaction_tokens + facts.floor_tokens);
    }
    facts.tokens > effective_floor
}

/// Port of `_should_run_preflight_estimate` (`turn_context.py:503-513`). The
/// cheap gate runs the full estimate when either the message count exceeds the
/// protected ranges or the rough char-based tokens cross the threshold.
pub fn should_run_preflight_estimate(facts: &PreflightEstimateFacts) -> bool {
    facts.message_count
        > facts
            .protect_first_n
            .saturating_add(facts.protect_last_n)
            .saturating_add(1)
        || facts.rough_tokens >= facts.threshold_tokens
}

/// Port of `compression_made_progress` (`turn_context.py:413-428`): fewer rows,
/// or a material (>5%) token cut with the same rows.
pub fn compression_made_progress(
    orig_len: usize,
    new_len: usize,
    orig_tokens: i64,
    new_tokens: i64,
) -> bool {
    new_len < orig_len || (orig_tokens > 0 && (new_tokens as f64) < (orig_tokens as f64) * 0.95)
}

/// Port of `_compression_warrants_another_preflight_pass`
/// (`turn_context.py:495-500`): another summary only if still over threshold
/// AND the previous pass cut tokens by >5%.
pub fn compression_warrants_another_preflight_pass(
    orig_tokens: i64,
    new_tokens: i64,
    threshold_tokens: i64,
) -> bool {
    new_tokens >= threshold_tokens
        && orig_tokens > 0
        && (new_tokens as f64) < (orig_tokens as f64) * 0.95
}

/// Pure decision of `_rearm_uncompressed_overflow_warn`
/// (`turn_context_compaction.py:479-512`): re-arm the dedup once back under the
/// window. A non-string, non-empty content defeats the cheap char count and
/// forces the route-aware estimate; an invalid context length is a no-op.
pub fn rearm_uncompressed_overflow_warn(facts: &OverflowWarnFacts) -> OverflowWarnDecision {
    let ctx_len = match facts.context_length {
        Some(len) if len > 0 => len,
        _ => return OverflowWarnDecision::NoClear,
    };
    let mut raw_chars = 0i64;
    for fact in &facts.messages {
        match fact {
            OverflowContentFact::NotDict | OverflowContentFact::NonTextEmpty => {}
            OverflowContentFact::Text(chars) => {
                raw_chars = match i64::try_from(*chars) {
                    Ok(count) => raw_chars.saturating_add(count),
                    Err(_) => i64::MAX,
                };
            }
            OverflowContentFact::NonTextNonEmpty => {
                raw_chars = ctx_len.saturating_add(1);
                break;
            }
        }
    }
    if raw_chars <= ctx_len || facts.uncompressed_tokens <= ctx_len {
        OverflowWarnDecision::Clear
    } else {
        OverflowWarnDecision::NoClear
    }
}

/// The `_preflight_compression` decision tree
/// (`turn_context_compaction.py:230-345`) over injected facts. No pass is run:
/// `ShouldCompress` hands off to [`pass_progress_verdict`] / the Python loop.
pub fn preflight_verdict(facts: &CompactionFacts) -> CompactionVerdict {
    if !facts.compression_enabled {
        return CompactionVerdict::CompressionDisabled;
    }
    let estimate = PreflightEstimateFacts {
        message_count: facts.message_count,
        protect_first_n: facts.protect_first_n,
        protect_last_n: facts.protect_last_n,
        threshold_tokens: facts.threshold_tokens,
        rough_tokens: facts.rough_tokens,
    };
    if facts.review_fork_first_request_pending || !should_run_preflight_estimate(&estimate) {
        return CompactionVerdict::EstimateSkipped;
    }

    let deferred = !facts.request_pressure_anchored && facts.defer_to_real_usage;
    let codex_native_auto = codex_native_auto_compaction(
        facts.api_mode.as_deref(),
        facts.codex_app_server_auto_compaction.as_deref(),
    );

    if !facts.cooldown_active && !deferred && !codex_native_auto {
        let mut should_compress = facts.should_compress;
        if should_compress && facts.grown_window {
            should_compress = facts.should_compress_after_growth;
        }
        if should_compress {
            return CompactionVerdict::ShouldCompress;
        }
        // The real call at line 313 passes no `attempts_spent` (that variant
        // belongs to the pre-API site in turn_preflight.py).
        let mut line_313 = facts.blocked.clone();
        line_313.attempts_spent = None;
        match blocked_compress_reason(&line_313) {
            Some(reason) if !reason.is_empty() => {
                return CompactionVerdict::Blocked { reason };
            }
            _ => return CompactionVerdict::SubThreshold,
        }
    }

    if deferred {
        return CompactionVerdict::DeferredToRealUsage;
    }
    if facts.cooldown_active {
        return if facts.preflight_tokens >= facts.threshold_tokens {
            CompactionVerdict::CooldownBlocked {
                reason: format!("cooldown:{:.0}", facts.cooldown_remaining_seconds),
            }
        } else {
            CompactionVerdict::CooldownSkipped
        };
    }
    CompactionVerdict::CodexNativeAuto
}

/// The post-compact decision tree of `_run_preflight_passes`
/// (`turn_context_compaction.py:383-433`). The lock skip is a DEFER (never arms
/// the insufficient-progress blocker); progress is measured by rows or by a
/// >5% token cut; a pass that lands below threshold stops the loop.
pub fn pass_progress_verdict(facts: &PassProgressFacts) -> CompactionVerdict {
    if facts.unchanged && facts.lock_held {
        return CompactionVerdict::LockDeferred;
    }
    if !compression_made_progress(
        facts.orig_len,
        facts.new_len,
        facts.orig_tokens,
        facts.new_tokens,
    ) {
        return CompactionVerdict::NoProgress;
    }
    if !facts.should_compress_after_pass {
        return CompactionVerdict::Compressed;
    }
    if !compression_warrants_another_preflight_pass(
        facts.orig_tokens,
        facts.new_tokens,
        facts.threshold_tokens,
    ) {
        return CompactionVerdict::InsufficientProgress;
    }
    CompactionVerdict::ShouldCompress
}

// ---- injected JSON parsing helpers (no panics) -----------------------------

fn nested_value<'a>(value: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    value.get(name).unwrap_or(&serde_json::Value::Null)
}

fn field_bool(value: &serde_json::Value, key: &str, default: bool) -> bool {
    value
        .get(key)
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(default)
}

fn field_i64(value: &serde_json::Value, key: &str, default: i64) -> i64 {
    value
        .get(key)
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(default)
}

fn field_usize(value: &serde_json::Value, key: &str, default: usize) -> usize {
    value
        .get(key)
        .and_then(serde_json::Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(default)
}

fn field_usize_opt(value: &serde_json::Value, key: &str) -> Option<usize> {
    value
        .get(key)
        .and_then(serde_json::Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
}

fn field_f64(value: &serde_json::Value, key: &str, default: f64) -> f64 {
    value
        .get(key)
        .and_then(serde_json::Value::as_f64)
        .unwrap_or(default)
}

fn field_opt_str(value: &serde_json::Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

fn overflow_content_from_value(value: &serde_json::Value) -> OverflowContentFact {
    match value.as_str() {
        Some("not_dict") => OverflowContentFact::NotDict,
        Some("non_text_empty") => OverflowContentFact::NonTextEmpty,
        Some("non_text_nonempty") => OverflowContentFact::NonTextNonEmpty,
        _ => OverflowContentFact::Text(
            value
                .get("text")
                .and_then(serde_json::Value::as_u64)
                .and_then(|n| usize::try_from(n).ok())
                .unwrap_or(0),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_defaults_are_safe_on_null() {
        let null = serde_json::Value::Null;
        let facts = CompactionFacts::from_value(&null);
        assert_eq!(facts.blocked, BlockedCompressFacts::from_value(&null));
        assert_eq!(facts.idle, IdleCompactionFacts::from_value(&null));
        assert_eq!(facts.overflow, OverflowWarnFacts::from_value(&null));
        assert_eq!(facts.pass, PassProgressFacts::from_value(&null));
        assert_eq!(
            preflight_verdict(&facts),
            CompactionVerdict::CompressionDisabled
        );
    }

    #[test]
    fn role_free_facts_drive_every_verdict() {
        let base = CompactionFacts {
            compression_enabled: true,
            message_count: 12,
            protect_first_n: 1,
            protect_last_n: 2,
            threshold_tokens: 100,
            rough_tokens: 500,
            preflight_tokens: 120,
            should_compress: true,
            ..CompactionFacts::from_value(&serde_json::Value::Null)
        };
        assert_eq!(preflight_verdict(&base), CompactionVerdict::ShouldCompress);
        assert_eq!(
            preflight_verdict(&CompactionFacts {
                grown_window: true,
                should_compress_after_growth: false,
                ..base.clone()
            }),
            CompactionVerdict::SubThreshold
        );
        assert_eq!(
            preflight_verdict(&CompactionFacts {
                defer_to_real_usage: true,
                ..base.clone()
            }),
            CompactionVerdict::DeferredToRealUsage
        );
        assert_eq!(
            preflight_verdict(&CompactionFacts {
                cooldown_active: true,
                ..base.clone()
            }),
            CompactionVerdict::CooldownBlocked {
                reason: "cooldown:0".to_string()
            }
        );
        assert_eq!(
            preflight_verdict(&CompactionFacts {
                api_mode: Some("codex_app_server".to_string()),
                ..base
            }),
            CompactionVerdict::CodexNativeAuto
        );
    }
}
