//! Pure context-compaction / checkpointing decisions over injected facts.
//!
//! This module complements (never duplicates) the two existing pure compression
//! cores:
//! * `hermes_core::context_compaction` owns the *preflight trigger tree*
//!   (disable / estimate gate / cooldown / codex-native / pass progress).
//! * `hermes_core::compression_plan` owns the *tail boundary and tool-result
//!   pruning* walk (`tail_protection_span`, `select_compression_boundary`).
//!
//! What is left was the real Python decision surface the two cores consume and
//! the boundary bookkeeping after a commit. This module ports exactly that:
//!
//! * [`trigger_verdict`] / [`usage_verdict`] / [`need_verdict`] -- the token
//!   threshold math (`context_compressor.py::_derive_trigger`), injected real
//!   usage (`_apply_real_prompt_verdict`), and the need/defer/block verdict
//!   (`should_compress_info`, `should_defer_preflight_to_real_usage`).
//! * [`prefix_verdict`] -- which rows are in the *protected head* and which fall
//!   inside the token-protected tail (whose boundary is computed by
//!   `hermes_core::compression_plan` and injected as `tail_start`).
//! * [`drop_shadowed_checkpoints`], [`watermark_verdict`], [`walk_chain`] --
//!   checkpoint sidecar ordering, held-row watermark cap and root-first chain.
//! * [`lock_verdict`] -- compression-lock acquire / renew / release / publish
//!   gates (`coordination.py` + `conversation_compression.py`).
//! * [`boundary_verdict`] -- the post-commit prompt-cache decision of
//!   `_rebuild_system_prompt_at_boundary`. **Compression is the one sanctioned
//!   cache break**: no other action in this module ever reports `cache_break`.
//!
//! # Purity contract
//!
//! No clock, environment, filesystem, config, store, socket, thread or LLM read.
//! Even "now", expiry, PID liveness, token prices and rebuilt prompt bytes are
//! injected facts. Deterministic inputs give deterministic outputs; the replay
//! fixtures are generated from the pinned Python shapes with `ast` asserts plus
//! a Python mirror (`migration/gen_gateway_compaction_fixtures.py`).
//!
//! # PARTIAL -- intentionally not ported
//!
//! No summary generation, no transcript rebuild, no DB write, no lease/stamp
//! mutation, no status emission and no live fence. A `Reclaimed` / `Acquired`
//! verdict is only the decision the host must still execute; it never claims
//! a lease is held. Missing or malformed injected facts fail closed.

#![forbid(unsafe_code)]

use serde_json::Value;

/// `ContextCompressor.__init__` default (`context_compressor.py:2691`).
pub const DEFAULT_THRESHOLD_PERCENT: f64 = 0.50;
/// `compression.protect_first_n` default (`config_defaults.py:646`).
pub const DEFAULT_PROTECT_FIRST_N: usize = 3;
/// `ContextCompressor.__init__` default (`context_compressor.py:2691`).
pub const DEFAULT_PROTECT_LAST_N: usize = 20;
/// `context_compressor.py:1068`.
pub const MAX_TAIL_MESSAGE_FLOOR: usize = 8;
/// `context_compressor.py:4614` (`max(3, min(protect_last_n, floor))`).
pub const MIN_TAIL_MESSAGE_FLOOR: usize = 3;
/// `agent/model_metadata.py:281`.
pub const MINIMUM_CONTEXT_LENGTH: i64 = 64_000;
/// `context_compressor.py:1083`.
pub const SMALL_CTX_WINDOW_LIMIT: i64 = 512_000;
/// `context_compressor.py:1084`.
pub const SMALL_CTX_THRESHOLD_PERCENT: f64 = 0.75;
/// `ContextCompressor._MIN_CTX_TRIGGER_RATIO`.
pub const MIN_CTX_TRIGGER_RATIO: f64 = 0.85;
/// `context_compressor.py:861`.
pub const TAIL_MAX_CONTEXT_FRACTION: f64 = 0.20;
/// `context_compressor_tail.py:23`.
pub const TAIL_MAX_THRESHOLD_FRACTION: f64 = 0.50;
/// `context_compressor.py:856`.
pub const LEAN_TAIL_FLOOR_TOKENS: i64 = 10_000;
/// `context_compressor.py:857`.
pub const LEAN_TAIL_CAP_TOKENS: i64 = 25_000;
/// `context_compressor.py:608`.
pub const RESTART_HANDOFF_PROBE_EXTRA_MESSAGES: usize = 4;
/// `ContextCompressor._ANTI_THRASH_RECOVERY_SECONDS`.
pub const ANTI_THRASH_RECOVERY_SECONDS: f64 = 300.0;
/// `coordination.py::try_acquire_compression_lock` default TTL.
pub const COMPRESSION_LOCK_TTL_SECONDS: f64 = 300.0;
/// `persistence/.../_store/compression.py:56`.
pub const CHAIN_CAP: usize = 1000;
/// The only sidecar key `drop_shadowed_checkpoints` prunes by default.
pub const SIDECAR_KEY: &str = "codex_reasoning_items";
/// Wire discriminator of a checkpoint item (`context_compressor.py:453`).
pub const CHECKPOINT_TYPE: &str = "compaction";
/// Session end stamp that marks a compression parent (`_CHAIN_STEP_SQL`).
pub const COMPRESSION_END_REASON: &str = "compression";

// ---- shared injected-JSON helpers (no panics, Python-equivalent defaults) ----

fn field_bool(value: &Value, key: &str, default: bool) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn field_i64(value: &Value, key: &str, default: i64) -> i64 {
    value.get(key).and_then(Value::as_i64).unwrap_or(default)
}

fn field_f64(value: &Value, key: &str, default: f64) -> f64 {
    value.get(key).and_then(Value::as_f64).unwrap_or(default)
}

fn field_usize(value: &Value, key: &str, default: usize) -> usize {
    value
        .get(key)
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(default)
}

fn field_str(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn field_opt_i64(value: &Value, key: &str) -> Option<i64> {
    value.get(key).and_then(Value::as_i64)
}

fn field_opt_str(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

// ---- roles ----------------------------------------------------------------

/// OpenAI wire roles used by the compression walk. Unknown strings fall back to
/// `System`, matching the Python helpers which only special-case the four roles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Tool => "tool",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "user" => Self::User,
            "assistant" => Self::Assistant,
            "tool" => Self::Tool,
            _ => Self::System,
        }
    }

    pub fn from_value(value: &Value) -> Self {
        Self::parse(value.get("role").and_then(Value::as_str).unwrap_or(""))
    }
}

// ---- token threshold / injected usage -------------------------------------

/// Inputs of `ContextCompressor._derive_trigger` (`context_compressor.py:2538-2550`).
/// All config values and the model/provider names are injected; no config read.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ThresholdFacts {
    pub model: String,
    pub provider: String,
    /// `(model_thresholds key, percent)` pairs; scope is based on `provider`.
    pub model_thresholds: Vec<(String, f64)>,
    pub default_threshold_percent: f64,
    pub context_length: i64,
    pub max_tokens: Option<i64>,
    pub threshold_tokens_cap: Option<i64>,
}

impl ThresholdFacts {
    pub fn from_value(value: &Value) -> Self {
        let mut model_thresholds = Vec::new();
        if let Some(map) = value.get("model_thresholds").and_then(Value::as_object) {
            for (key, raw) in map {
                if let Some(percent) = raw.as_f64() {
                    model_thresholds.push((key.clone(), percent));
                }
            }
        }
        Self {
            model: field_str(value, "model"),
            provider: field_str(value, "provider"),
            model_thresholds,
            default_threshold_percent: field_f64(value, "default", DEFAULT_THRESHOLD_PERCENT),
            context_length: field_i64(value, "context_length", 0),
            max_tokens: field_opt_i64(value, "max_tokens"),
            threshold_tokens_cap: field_opt_i64(value, "threshold_tokens_cap"),
        }
    }
}

/// The three numbers `_derive_trigger` publishes, in source order.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ThresholdVerdict {
    pub base_percent: f64,
    pub effective_percent: f64,
    pub threshold_tokens: i64,
}

/// `_model_threshold_key_rank` (`context_compressor.py:1949-1958`): bare keys are
/// model substrings; `<provider>:<substr>` keys only apply on that route. Rank is
/// `(substring length, scoped)` -- longest wins, scope breaks ties.
pub fn model_threshold_rank(key: &str, model: &str, provider: &str) -> Option<(usize, u8)> {
    match key.split_once(':') {
        None => model.contains(key).then_some((key.len(), 0)),
        Some((scope, substr)) => (scope.trim().to_ascii_lowercase() == provider
            && model.contains(substr))
        .then_some((substr.len(), 1)),
    }
}

/// `resolve_model_threshold` (`context_compressor.py:1961-1973`). Ties are broken
/// by the key's lexical order exactly as Python's `(rank, key)` `max` does.
pub fn resolve_model_threshold(facts: &ThresholdFacts) -> f64 {
    if facts.model_thresholds.is_empty() || facts.model.is_empty() {
        return facts.default_threshold_percent;
    }
    let provider = facts.provider.trim().to_ascii_lowercase();
    let mut best: Option<((usize, u8), &str, f64)> = None;
    for (key, percent) in &facts.model_thresholds {
        if let Some(rank) = model_threshold_rank(key, &facts.model, &provider) {
            let better = best.is_none_or(|(best_rank, best_key, _)| {
                (rank, key.as_str()) > (best_rank, best_key)
            });
            if better {
                best = Some((rank, key.as_str(), *percent));
            }
        }
    }
    best.map(|(_, _, value)| value)
        .unwrap_or(facts.default_threshold_percent)
}

/// `_effective_threshold_percent` (`context_compressor.py:2642-2646`): small
/// windows trigger at >= 75%; the floor never lowers an explicit percentage.
pub fn effective_threshold_percent(context_length: i64, threshold_percent: f64) -> f64 {
    if context_length != 0 && context_length < SMALL_CTX_WINDOW_LIMIT {
        threshold_percent.max(SMALL_CTX_THRESHOLD_PERCENT)
    } else {
        threshold_percent
    }
}

/// `_effective_input_window` (`context_compressor.py:2649-2653`): the output
/// reservation comes out of the same window; an unset / exhausting reservation
/// keeps the whole window.
pub fn effective_input_window(context_length: i64, max_tokens: Option<i64>) -> i64 {
    let effective = context_length.saturating_sub(max_tokens.unwrap_or(0));
    if effective > 0 {
        effective
    } else {
        context_length
    }
}

/// `_compute_threshold_tokens` (`context_compressor.py:2656-2688`): percentage of
/// the effective input budget, floored at `MINIMUM_CONTEXT_LENGTH`, with the
/// 85% trigger cap when that floor would consume the whole small window.
pub fn compute_threshold_tokens(
    context_length: i64,
    threshold_percent: f64,
    max_tokens: Option<i64>,
) -> i64 {
    let window = effective_input_window(context_length, max_tokens);
    let pct_value = (window as f64 * threshold_percent) as i64;
    let mut floored = pct_value.max(MINIMUM_CONTEXT_LENGTH);
    let trigger_cap = (window as f64 * MIN_CTX_TRIGGER_RATIO) as i64;
    if window > 0 && floored > pct_value && floored > trigger_cap {
        floored = pct_value.max(trigger_cap);
    }
    if window > 0 && floored >= window {
        return 1_i64.max(trigger_cap.min(window - 1));
    }
    floored
}

/// `_effective_threshold_cap` (`context_compressor.py:2552-2555`).
pub fn effective_threshold_cap(context_length: i64, cap: Option<i64>) -> Option<i64> {
    match cap {
        Some(cap) if cap > 0 => Some(cap.min(context_length)),
        _ => None,
    }
}

/// Pure `_derive_trigger` over injected facts. The auxiliary-summariser ceiling
/// is applied later by the live feasibility probe, so it is not part of this
/// verdict (same boundary as the Python method).
pub fn trigger_verdict(facts: &ThresholdFacts) -> ThresholdVerdict {
    let base_percent = resolve_model_threshold(facts);
    let effective_percent = effective_threshold_percent(facts.context_length, base_percent);
    let mut threshold_tokens =
        compute_threshold_tokens(facts.context_length, effective_percent, facts.max_tokens);
    if let Some(cap) = effective_threshold_cap(facts.context_length, facts.threshold_tokens_cap) {
        threshold_tokens = threshold_tokens.min(cap);
    }
    ThresholdVerdict {
        base_percent,
        effective_percent,
        threshold_tokens,
    }
}

/// Injected provider usage plus the breaker state used by `should_compress_info`.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct UsageFacts {
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    /// `None` models an absent `total_tokens` key (Python sums the other two).
    pub total_tokens: Option<i64>,
    pub threshold_tokens: i64,
    pub last_real_prompt_tokens: i64,
    pub provider_omits_usage: bool,
    pub awaiting_real_usage_after_compression: bool,
    pub verify_compaction_cleared_threshold: bool,
    pub ineffective_count: i64,
    pub rough_tokens: i64,
    pub cooldown_remaining_seconds: f64,
    pub structural_backoff_remaining_seconds: f64,
}

impl UsageFacts {
    pub fn from_value(value: &Value) -> Self {
        Self {
            prompt_tokens: field_i64(value, "prompt_tokens", 0),
            completion_tokens: field_i64(value, "completion_tokens", 0),
            total_tokens: field_opt_i64(value, "total_tokens"),
            threshold_tokens: field_i64(value, "threshold_tokens", 0),
            last_real_prompt_tokens: field_i64(value, "last_real_prompt_tokens", 0),
            provider_omits_usage: field_bool(value, "provider_omits_usage", false),
            awaiting_real_usage_after_compression: field_bool(
                value,
                "awaiting_real_usage_after_compression",
                false,
            ),
            verify_compaction_cleared_threshold: field_bool(
                value,
                "verify_compaction_cleared_threshold",
                false,
            ),
            ineffective_count: field_i64(value, "ineffective_count", 0),
            rough_tokens: field_i64(value, "rough_tokens", 0),
            cooldown_remaining_seconds: field_f64(value, "cooldown_remaining_seconds", 0.0),
            structural_backoff_remaining_seconds: field_f64(
                value,
                "structural_backoff_remaining_seconds",
                0.0,
            ),
        }
    }
}

/// Outcome of `update_from_response` + `_apply_real_prompt_verdict`: the strike
/// count is judged from the provider's REAL prompt count, never from message
/// shrinkage (`context_compressor.py:2795-2827`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct UsageVerdict {
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub total_tokens: i64,
    pub ineffective_count: i64,
}

pub fn usage_verdict(facts: &UsageFacts) -> UsageVerdict {
    let total_tokens = facts
        .total_tokens
        .unwrap_or_else(|| facts.prompt_tokens.saturating_add(facts.completion_tokens));
    let mut ineffective = facts.ineffective_count;
    if facts.prompt_tokens > 0 {
        if facts.prompt_tokens < facts.threshold_tokens {
            ineffective = 0;
        }
        if facts.verify_compaction_cleared_threshold {
            ineffective = if facts.prompt_tokens >= facts.threshold_tokens {
                ineffective.saturating_add(1)
            } else {
                0
            };
        }
    }
    UsageVerdict {
        prompt_tokens: facts.prompt_tokens,
        completion_tokens: facts.completion_tokens,
        total_tokens,
        ineffective_count: ineffective,
    }
}

/// `should_defer_preflight_to_real_usage` (`context_compressor.py:2863-2880`):
/// a whole-context ROUGH estimate waits one request, except when the provider
/// proved it omits usage or a real reading is already over the threshold.
pub fn should_defer_preflight_to_real_usage(facts: &UsageFacts) -> bool {
    if facts.rough_tokens < facts.threshold_tokens {
        return false;
    }
    if facts.awaiting_real_usage_after_compression {
        return true;
    }
    if facts.last_real_prompt_tokens >= facts.threshold_tokens {
        return false;
    }
    !facts.provider_omits_usage
}

/// `ContextCompressor._tripped` (`context_compressor.py:2907-2914`).
pub fn compression_breaker_tripped(ineffective_count: i64) -> bool {
    ineffective_count >= 2
}

/// The combined "does compaction need to run now" verdict.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NeedVerdict {
    /// Injected tokens are below the trigger; no block is consulted.
    BelowThreshold,
    /// A rough estimate must wait for one real provider usage reading.
    DeferredToRealUsage,
    /// Trigger met but a transient/permanent guard refused the pass.
    Blocked {
        label: &'static str,
        remaining: Option<i64>,
    },
    /// Trigger met and no guard blocks: hand off to the preflight core.
    Ready,
}

impl NeedVerdict {
    /// Stable fixture tag (matches the Python branch vocabulary).
    pub fn tag(&self) -> String {
        match self {
            Self::BelowThreshold => "below_threshold".to_string(),
            Self::DeferredToRealUsage => "deferred".to_string(),
            Self::Ready => "ready".to_string(),
            Self::Blocked {
                label,
                remaining: Some(n),
            } => format!("blocked:{label}:{n}"),
            Self::Blocked {
                label,
                remaining: None,
            } => format!("blocked:{label}"),
        }
    }
}

/// `should_compress_info` + `_compression_block_reason` over injected facts.
/// Deferral wins before the threshold read, then cooldown, structural backoff
/// and the ineffective breaker are checked in that exact order.
pub fn need_verdict(facts: &UsageFacts) -> NeedVerdict {
    // No injected trigger means no evidence of pressure: never report Ready on
    // missing/malformed facts (the host must not invent a summary).
    if facts.threshold_tokens <= 0 {
        return NeedVerdict::BelowThreshold;
    }
    if should_defer_preflight_to_real_usage(facts) {
        return NeedVerdict::DeferredToRealUsage;
    }
    if facts.prompt_tokens < facts.threshold_tokens {
        return NeedVerdict::BelowThreshold;
    }
    if facts.cooldown_remaining_seconds > 0.0 {
        return NeedVerdict::Blocked {
            label: "cooldown",
            // Python's f"{remaining:.0f}" is round-half-even, not truncation.
            remaining: Some(facts.cooldown_remaining_seconds.max(0.0).round_ties_even() as i64),
        };
    }
    if facts.structural_backoff_remaining_seconds > 0.0 {
        return NeedVerdict::Blocked {
            label: "structural_backoff",
            remaining: Some(
                facts
                    .structural_backoff_remaining_seconds
                    .max(0.0)
                    .round_ties_even() as i64,
            ),
        };
    }
    if compression_breaker_tripped(facts.ineffective_count) {
        return NeedVerdict::Blocked {
            label: "ineffective",
            remaining: None,
        };
    }
    NeedVerdict::Ready
}

// ---- protected head / compressible window ----------------------------------

/// A role plus the injected "is an in-transcript handoff summary" flag used by
/// the restart decay probe (`context_compressor_window.py:26-48`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct PrefixRoleFact {
    pub role: Role,
    pub is_summary: bool,
}

impl PrefixRoleFact {
    pub fn from_value(value: &Value) -> Self {
        Self {
            role: Role::from_value(value),
            is_summary: field_bool(value, "is_summary", false),
        }
    }
}

/// The head/tail split inputs. `tail_start` is injected from
/// `hermes_core::compression_plan::tail_protection_span` (the token walk is not
/// duplicated here); `roles` are the surviving rows after the prune pass.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PrefixFacts {
    pub roles: Vec<PrefixRoleFact>,
    pub protect_first_n: usize,
    pub pin_task_turn: bool,
    pub compression_count: usize,
    pub has_previous_summary: bool,
    pub tail_start: usize,
}

impl PrefixFacts {
    pub fn from_value(value: &Value) -> Self {
        let roles = value
            .get("roles")
            .and_then(Value::as_array)
            .map(|rows| rows.iter().map(PrefixRoleFact::from_value).collect())
            .unwrap_or_default();
        Self {
            roles,
            protect_first_n: field_usize(value, "protect_first_n", DEFAULT_PROTECT_FIRST_N),
            pin_task_turn: field_bool(value, "pin_task_turn", false),
            compression_count: field_usize(value, "compression_count", 0),
            has_previous_summary: field_bool(value, "has_previous_summary", false),
            tail_start: field_usize(value, "tail_start", 0),
        }
    }
}

/// Protected indices plus the compressible middle. `protected_indices` is
/// emitted in ascending message order (head first, tail second).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PrefixVerdict {
    pub head_size: usize,
    pub head_end: usize,
    pub tail_start: usize,
    pub protected_indices: Vec<usize>,
    pub protected_prefix_len: usize,
    pub compressible: Vec<usize>,
    pub has_compressible_middle: bool,
}

/// `_effective_protect_first_n` (`context_compressor_window.py:33-48`): the
/// count decays to zero after a compaction, on a resumed handoff in the bounded
/// probe region, or for an already summarised session; a delegated child pins 1.
pub fn effective_protect_first_n(facts: &PrefixFacts) -> usize {
    if facts.pin_task_turn {
        return 1;
    }
    if facts.compression_count >= 1 || facts.has_previous_summary {
        return 0;
    }
    let n = facts.roles.len();
    let first_non_system = usize::from(n > 0 && facts.roles[0].role == Role::System);
    let probe_end = n.min(
        first_non_system
            .saturating_add(facts.protect_first_n)
            .saturating_add(RESTART_HANDOFF_PROBE_EXTRA_MESSAGES),
    );
    if facts.roles[first_non_system..probe_end]
        .iter()
        .any(|row| row.is_summary)
    {
        return 0;
    }
    facts.protect_first_n
}

/// `_protect_head_size` + `_align_boundary_forward` on the protected head.
pub fn prefix_verdict(facts: &PrefixFacts) -> PrefixVerdict {
    let n = facts.roles.len();
    let system_head = usize::from(n > 0 && facts.roles[0].role == Role::System);
    let head_size = system_head + effective_protect_first_n(facts);
    let mut head_end = head_size.min(n);
    while head_end < n && facts.roles[head_end].role == Role::Tool {
        head_end += 1;
    }
    let tail_start = facts.tail_start.max(head_end).min(n);
    let mut protected_indices: Vec<usize> = (0..head_end).collect();
    protected_indices.extend(tail_start..n);
    let compressible = (head_end..tail_start).collect();
    PrefixVerdict {
        head_size,
        head_end,
        tail_start,
        protected_indices,
        protected_prefix_len: head_end,
        compressible,
        has_compressible_middle: tail_start > head_end,
    }
}

// ---- checkpoint sidecars / watermark / chain -------------------------------

/// One item of a reasoning/checkpoint sidecar, reduced to its `type`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CheckpointItemFact {
    pub kind: String,
}

impl CheckpointItemFact {
    pub fn from_value(value: &Value) -> Self {
        Self {
            kind: field_str(value, "type"),
        }
    }
}

/// An assistant/tool/user row with its injected sidecar items.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CheckpointMessageFact {
    pub role: Role,
    pub sidecar_items: Vec<CheckpointItemFact>,
}

impl CheckpointMessageFact {
    pub fn from_value(value: &Value) -> Self {
        let sidecar_items = value
            .get(SIDECAR_KEY)
            .and_then(Value::as_array)
            .map(|items| items.iter().map(CheckpointItemFact::from_value).collect())
            .unwrap_or_default();
        Self {
            role: Role::from_value(value),
            sidecar_items,
        }
    }
}

/// `_is_checkpoint_item` (`context_compressor.py:453-455`).
pub fn is_checkpoint_item(kind: &str) -> bool {
    kind == CHECKPOINT_TYPE
}

fn carries_checkpoint(message: &CheckpointMessageFact) -> bool {
    message.role == Role::Assistant
        && message
            .sidecar_items
            .iter()
            .any(|item| is_checkpoint_item(&item.kind))
}

/// `_newest_checkpoint_carrier` (`context_compressor.py:457-469`): newest-run-wins
/// over the whole transcript, scanning backwards; `-1` means no checkpoint.
pub fn newest_checkpoint_carrier(messages: &[CheckpointMessageFact]) -> i64 {
    for (i, message) in messages.iter().enumerate().rev() {
        if carries_checkpoint(message) {
            return i64::try_from(i).unwrap_or(i64::MAX);
        }
    }
    -1
}

/// Pure outcome of `drop_shadowed_checkpoints` (`context_compressor.py:480-500`):
/// the indices rewritten and the surviving item kinds in source order. The
/// caller performs the in-place sidecar rewrite; no message is synthesised.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CheckpointVerdict {
    pub newest_carrier: i64,
    pub rewritten_indices: Vec<usize>,
    pub survivors: Vec<Vec<String>>,
}

pub fn drop_shadowed_checkpoints(
    messages: &[CheckpointMessageFact],
    before: Option<usize>,
) -> CheckpointVerdict {
    let newest = newest_checkpoint_carrier(messages);
    let stop = match before {
        None => newest,
        Some(before) => newest.min(i64::try_from(before).unwrap_or(i64::MAX)),
    };
    let mut rewritten_indices = Vec::new();
    let mut survivors = Vec::new();
    for i in 0..stop.max(0) as usize {
        let Some(message) = messages.get(i) else {
            break;
        };
        if !carries_checkpoint(message) {
            continue;
        }
        rewritten_indices.push(i);
        survivors.push(
            message
                .sidecar_items
                .iter()
                .filter(|item| !is_checkpoint_item(&item.kind))
                .map(|item| item.kind.clone())
                .collect(),
        );
    }
    CheckpointVerdict {
        newest_carrier: newest,
        rewritten_indices,
        survivors,
    }
}

/// Inputs of `held_archive_watermark` (`conversation_compression_watermark.py:14-98`).
/// Each held id is already reduced to "exact" (`_row_id` valid **and** persisted
/// marker, or a trusted `here N` copy); `None` means untrusted/unknown.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct WatermarkFacts {
    pub watermark: Option<i64>,
    pub held_ids: Vec<Option<i64>>,
    pub verbatim_tail_ids: Vec<Option<i64>>,
    pub rewritten_held_ids: Vec<i64>,
    pub stale_raises: bool,
    pub newest_role_active: bool,
}

impl WatermarkFacts {
    pub fn from_value(value: &Value) -> Self {
        let ids = |key: &str| -> Vec<Option<i64>> {
            value
                .get(key)
                .and_then(Value::as_array)
                .map(|rows| rows.iter().map(Value::as_i64).collect())
                .unwrap_or_default()
        };
        Self {
            watermark: field_opt_i64(value, "watermark"),
            held_ids: ids("held_ids"),
            verbatim_tail_ids: ids("verbatim_tail_ids"),
            rewritten_held_ids: value
                .get("rewritten_held_ids")
                .and_then(Value::as_array)
                .map(|rows| rows.iter().filter_map(Value::as_i64).collect())
                .unwrap_or_default(),
            stale_raises: field_bool(value, "stale_raises", false),
            newest_role_active: field_bool(value, "newest_role_active", false),
        }
    }
}

/// The archive cap decision. `StaleHeld` is a fail-closed refusal: the caller
/// must abort instead of publishing a generation built from a replaced row.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WatermarkVerdict {
    NoWatermark,
    /// Cap at the lease watermark (no held row narrows it).
    Lease {
        watermark: i64,
    },
    /// Cap at the newest exact row the compressor actually held.
    Capped {
        watermark: i64,
    },
    /// A held row was rewritten in place or is no longer active.
    StaleHeld {
        row_id: i64,
    },
}

impl WatermarkVerdict {
    pub fn as_parts(&self) -> (&'static str, Option<i64>) {
        match self {
            Self::NoWatermark => ("no_watermark", None),
            Self::Lease { watermark } => ("lease", Some(*watermark)),
            Self::Capped { watermark } => ("capped", Some(*watermark)),
            Self::StaleHeld { row_id } => ("stale_held", Some(*row_id)),
        }
    }
}

pub fn watermark_verdict(facts: &WatermarkFacts) -> WatermarkVerdict {
    let Some(watermark) = facts.watermark else {
        return WatermarkVerdict::NoWatermark;
    };
    let mut ids = facts.held_ids.clone();
    ids.extend_from_slice(&facts.verbatim_tail_ids);
    if facts.stale_raises {
        if let Some(row_id) = facts.rewritten_held_ids.iter().copied().min() {
            return WatermarkVerdict::StaleHeld { row_id };
        }
    }
    if ids.is_empty() || ids.last().copied().flatten().is_none() {
        return WatermarkVerdict::Lease { watermark };
    }
    let newest = ids.iter().flatten().copied().max().unwrap_or(0);
    if newest >= watermark && !facts.stale_raises {
        return WatermarkVerdict::Lease { watermark };
    }
    if !facts.newest_role_active {
        return if facts.stale_raises {
            WatermarkVerdict::StaleHeld { row_id: newest }
        } else {
            WatermarkVerdict::Lease { watermark }
        };
    }
    WatermarkVerdict::Capped {
        watermark: newest.min(watermark),
    }
}

/// One candidate continuation row of `_CHAIN_STEP_SQL`
/// (`persistence/.../_store/compression.py:28-48`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ChainRowFact {
    pub id: String,
    pub parent: String,
    pub end_reason: String,
    pub ended: bool,
    pub last_active: i64,
    pub started_at: i64,
}

impl ChainRowFact {
    pub fn from_value(value: &Value) -> Self {
        Self {
            id: field_str(value, "id"),
            parent: field_str(value, "parent"),
            end_reason: field_str(value, "end_reason"),
            ended: field_bool(value, "ended", false),
            last_active: field_i64(value, "last_active", 0),
            started_at: field_i64(value, "started_at", 0),
        }
    }
}

/// `_walk_compression_chain` inputs: start id, injected step rows and the cap.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ChainFacts {
    pub start: String,
    pub steps: Vec<ChainRowFact>,
    pub cap: usize,
}

impl ChainFacts {
    pub fn from_value(value: &Value) -> Self {
        let steps = value
            .get("steps")
            .and_then(Value::as_array)
            .map(|rows| rows.iter().map(ChainRowFact::from_value).collect())
            .unwrap_or_default();
        Self {
            start: field_str(value, "start"),
            steps,
            cap: field_usize(value, "cap", CHAIN_CAP),
        }
    }
}

/// Root-first chain ids and the reason the walk stopped.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ChainVerdict {
    pub ids: Vec<String>,
    pub stopped: String,
}

fn child_key(row: &ChainRowFact) -> (u8, i64, i64) {
    let rank = if row.end_reason == COMPRESSION_END_REASON {
        0
    } else if !row.ended {
        1
    } else {
        2
    };
    (rank, -row.last_active, -row.started_at)
}

/// The `ORDER BY` of `_CHAIN_STEP_SQL`: compression-ended first, live next, ended
/// last; then `last_active DESC`, `started_at DESC`, `id DESC`.
pub fn preferred_child(rows: &[ChainRowFact]) -> Option<&str> {
    let mut best: Option<&ChainRowFact> = None;
    for row in rows {
        let better = match best {
            None => true,
            Some(current) => {
                let key = child_key(row);
                let best_key = child_key(current);
                key < best_key || (key == best_key && row.id > current.id)
            }
        };
        if better {
            best = Some(row);
        }
    }
    best.map(|row| row.id.as_str())
}

pub fn walk_chain(facts: &ChainFacts) -> ChainVerdict {
    let mut chain = Vec::new();
    if !facts.start.is_empty() {
        chain.push(facts.start.clone());
    }
    let mut seen: std::collections::HashSet<String> = chain.iter().cloned().collect();
    let mut current = facts.start.clone();
    for _ in 0..facts.cap {
        let candidates: Vec<&ChainRowFact> = facts
            .steps
            .iter()
            .filter(|row| row.parent == current)
            .collect();
        let owned: Vec<ChainRowFact> = candidates.into_iter().cloned().collect();
        let Some(child) = preferred_child(&owned) else {
            return ChainVerdict {
                ids: chain,
                stopped: "no_child".to_string(),
            };
        };
        if seen.contains(child) {
            return ChainVerdict {
                ids: chain,
                stopped: "cycle".to_string(),
            };
        }
        let child = child.to_string();
        seen.insert(child.clone());
        current = child.clone();
        chain.push(child);
    }
    ChainVerdict {
        ids: chain,
        stopped: "cap".to_string(),
    }
}

// ---- compression lock verdicts ---------------------------------------------

/// The coordination verb and the two local commit gates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LockOperation {
    Acquire,
    Renew,
    Release,
    /// `publish_compression_child`'s lease requirement.
    Publish,
}

impl LockOperation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Acquire => "acquire",
            Self::Renew => "renew",
            Self::Release => "release",
            Self::Publish => "publish",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "renew" => Self::Renew,
            "release" => Self::Release,
            "publish" => Self::Publish,
            _ => Self::Acquire,
        }
    }
}

/// Injected row/API facts of one compression-lock decision. `now`, `row_expiry`,
/// holder liveness and the API's presence are all supplied by the caller.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct LockFacts {
    pub operation: LockOperation,
    pub session_id: String,
    pub holder: String,
    /// Structural absence of the lock API (`_resolve_lock_api`) is the ONLY
    /// fail-open path; it never yields `Acquired`.
    pub lock_api_available: bool,
    pub lookup_error: bool,
    pub row_holder: Option<String>,
    pub row_expiry: Option<f64>,
    pub now: f64,
    pub ttl_seconds: f64,
    pub row_owner_dead: bool,
    pub messages_empty: bool,
    pub refreshed: bool,
}

impl LockFacts {
    pub fn from_value(value: &Value) -> Self {
        Self {
            operation: LockOperation::parse(
                value
                    .get("operation")
                    .and_then(Value::as_str)
                    .unwrap_or("acquire"),
            ),
            session_id: field_str(value, "session_id"),
            holder: field_str(value, "holder"),
            lock_api_available: field_bool(value, "lock_api_available", false),
            lookup_error: field_bool(value, "lookup_error", false),
            row_holder: field_opt_str(value, "row_holder"),
            row_expiry: value.get("row_expiry").and_then(Value::as_f64),
            now: field_f64(value, "now", 0.0),
            ttl_seconds: field_f64(value, "ttl_seconds", COMPRESSION_LOCK_TTL_SECONDS),
            row_owner_dead: field_bool(value, "row_owner_dead", false),
            messages_empty: field_bool(value, "messages_empty", false),
            refreshed: field_bool(value, "refreshed", false),
        }
    }
}

/// All outcomes of one lock verb. `Reclaimed` / `Acquired` are decisions only:
/// the host still has to execute the DELETE/INSERT/UPDATE; this module never
/// claims a lease is held.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LockVerdict {
    /// `INSERT OR IGNORE` plus the owner read confirmed our holder.
    Acquired,
    /// A stale predecessor row was reclaimed before our insert.
    Reclaimed { previous_holder: String },
    /// Another live holder owns the row (or a renewal was fenced out).
    Conflict,
    /// Holder-qualified UPDATE matched. Ownership ignores expiry, as in Python.
    Renewed,
    /// Holder-qualified DELETE (idempotent, also the empty-session no-op).
    Released,
    /// Lock API absent: version-skew compatibility path, proceed WITHOUT a lock.
    Unavailable,
    /// Empty key/holder, lookup error: never claim ownership.
    FailedClosed,
    /// Publish refused: lease lost/expired or empty handoff.
    PublishDenied,
    /// Publish permitted under the injected lease facts.
    PublishAllowed,
}

impl LockVerdict {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Acquired => "acquired",
            Self::Reclaimed { .. } => "reclaimed",
            Self::Conflict => "conflict",
            Self::Renewed => "renewed",
            Self::Released => "released",
            Self::Unavailable => "unavailable",
            Self::FailedClosed => "failed_closed",
            Self::PublishDenied => "publish_denied",
            Self::PublishAllowed => "publish_allowed",
        }
    }
}

/// `_claim_lease_row`'s stale predicate for compression locks (`e < now or
/// holder_process_is_dead(h)`; note the strict `<`, unlike the turn lease `<=`).
pub fn compression_lock_stale(facts: &LockFacts) -> bool {
    match facts.row_expiry {
        Some(expiry) => expiry < facts.now || facts.row_owner_dead,
        None => false,
    }
}

pub fn lock_verdict(facts: &LockFacts) -> LockVerdict {
    if facts.session_id.is_empty() || facts.holder.is_empty() {
        return if facts.operation == LockOperation::Release {
            LockVerdict::Released
        } else {
            LockVerdict::FailedClosed
        };
    }
    if facts.lookup_error {
        return LockVerdict::FailedClosed;
    }
    match facts.operation {
        LockOperation::Publish => {
            if facts.messages_empty {
                return LockVerdict::PublishDenied;
            }
            let row_ok = facts.row_holder.as_deref() == Some(facts.holder.as_str());
            let expiry = if facts.refreshed && row_ok {
                Some(facts.now + facts.ttl_seconds)
            } else {
                facts.row_expiry
            };
            if !row_ok || expiry.is_none_or(|e| e <= facts.now) {
                LockVerdict::PublishDenied
            } else {
                LockVerdict::PublishAllowed
            }
        }
        LockOperation::Release => LockVerdict::Released,
        LockOperation::Renew => {
            if facts.row_holder.as_deref() == Some(facts.holder.as_str()) {
                LockVerdict::Renewed
            } else {
                LockVerdict::Conflict
            }
        }
        LockOperation::Acquire => {
            if !facts.lock_api_available {
                return LockVerdict::Unavailable;
            }
            match (&facts.row_holder, compression_lock_stale(facts)) {
                (None, _) => LockVerdict::Acquired,
                (Some(previous), true) => LockVerdict::Reclaimed {
                    previous_holder: previous.clone(),
                },
                (Some(row_holder), false) if row_holder == &facts.holder => LockVerdict::Acquired,
                (Some(_), false) => LockVerdict::Conflict,
            }
        }
    }
}

// ---- post-commit prompt-cache boundary -------------------------------------

/// Inputs of `_rebuild_system_prompt_at_boundary` and the boundary bookkeeping
/// in `_finish_compaction_boundary`. Byte equality is injected as a fingerprint
/// pair so no prompt text is read or built here.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CacheBoundaryFacts {
    /// Only an admitted commit may break the prompt cache.
    pub commit_admitted: bool,
    pub retain_seeded_system_prompt: bool,
    pub has_cached_system_prompt: bool,
    pub cached_fingerprint: String,
    pub rebuilt_fingerprint: String,
    pub native_checkpoint: bool,
    pub made_progress: bool,
}

impl CacheBoundaryFacts {
    pub fn from_value(value: &Value) -> Self {
        Self {
            commit_admitted: field_bool(value, "commit_admitted", false),
            retain_seeded_system_prompt: field_bool(value, "retain_seeded_system_prompt", false),
            has_cached_system_prompt: field_bool(value, "has_cached_system_prompt", false),
            cached_fingerprint: field_str(value, "cached_fingerprint"),
            rebuilt_fingerprint: field_str(value, "rebuilt_fingerprint"),
            native_checkpoint: field_bool(value, "native_checkpoint", false),
            made_progress: field_bool(value, "made_progress", false),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheAction {
    /// No admitted commit: nothing at the boundary changes.
    Deferred,
    /// Detached/hygiene agent keeps the seeded prompt bytes verbatim.
    KeepSeeded,
    /// Rebuilt bytes equal cached bytes: keep the old string object (KV survives).
    KeepEqual,
    /// Builder drift adopted: the single sanctioned cache break.
    Rebuilt,
}

impl CacheAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Deferred => "deferred",
            Self::KeepSeeded => "keep_seeded",
            Self::KeepEqual => "keep_equal",
            Self::Rebuilt => "rebuilt",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct BoundaryVerdict {
    pub action: CacheAction,
    /// True only for the compression-sanctioned rebuild at an admitted commit.
    pub cache_break: bool,
    pub identity_preserved: bool,
    pub arm_real_usage_latch: bool,
    pub clear_usage_anchor: bool,
    /// `last_prompt_tokens = -1` sentinel set by the boundary.
    pub usage_sentinel: bool,
    pub clear_rough_baseline: bool,
    pub record_completed: bool,
}

pub fn boundary_verdict(facts: &CacheBoundaryFacts) -> BoundaryVerdict {
    if !facts.commit_admitted {
        return BoundaryVerdict {
            action: CacheAction::Deferred,
            cache_break: false,
            identity_preserved: false,
            arm_real_usage_latch: false,
            clear_usage_anchor: false,
            usage_sentinel: false,
            clear_rough_baseline: false,
            record_completed: false,
        };
    }
    let action = if facts.retain_seeded_system_prompt {
        CacheAction::KeepSeeded
    } else if !facts.has_cached_system_prompt {
        CacheAction::Rebuilt
    } else if facts.cached_fingerprint == facts.rebuilt_fingerprint {
        CacheAction::KeepEqual
    } else {
        CacheAction::Rebuilt
    };
    BoundaryVerdict {
        action,
        cache_break: action == CacheAction::Rebuilt,
        identity_preserved: action == CacheAction::KeepEqual,
        arm_real_usage_latch: true,
        clear_usage_anchor: true,
        usage_sentinel: true,
        clear_rough_baseline: facts.native_checkpoint,
        record_completed: facts.made_progress,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage() -> UsageFacts {
        UsageFacts::from_value(&serde_json::json!({
            "prompt_tokens": 70_000, "threshold_tokens": 64_000
        }))
    }

    #[test]
    fn null_facts_fail_closed() {
        let null = Value::Null;
        assert_eq!(
            trigger_verdict(&ThresholdFacts::from_value(&null)).threshold_tokens,
            MINIMUM_CONTEXT_LENGTH
        );
        assert_eq!(
            need_verdict(&UsageFacts::from_value(&null)),
            NeedVerdict::BelowThreshold
        );
        assert!(!prefix_verdict(&PrefixFacts::from_value(&null)).has_compressible_middle);
        assert_eq!(
            watermark_verdict(&WatermarkFacts::from_value(&null)),
            WatermarkVerdict::NoWatermark
        );
        assert_eq!(
            lock_verdict(&LockFacts::from_value(&null)),
            LockVerdict::FailedClosed
        );
        assert!(!boundary_verdict(&CacheBoundaryFacts::from_value(&null)).cache_break);
    }

    #[test]
    fn breaker_needs_two_provider_confirmed_strikes() {
        assert!(!compression_breaker_tripped(1));
        assert!(compression_breaker_tripped(2));
        let mut facts = UsageFacts {
            ineffective_count: 1,
            verify_compaction_cleared_threshold: true,
            ..usage()
        };
        assert_eq!(usage_verdict(&facts).ineffective_count, 2);
        // `usage_verdict` is pure; the caller advances the persistent counter before re-reading.
        facts.ineffective_count = 2;
        assert_eq!(
            need_verdict(&facts),
            NeedVerdict::Blocked {
                label: "ineffective",
                remaining: None
            }
        );
    }

    #[test]
    fn only_a_drifted_rebuild_breaks_the_cache() {
        let equal = CacheBoundaryFacts {
            commit_admitted: true,
            has_cached_system_prompt: true,
            cached_fingerprint: "v1".into(),
            rebuilt_fingerprint: "v1".into(),
            ..CacheBoundaryFacts::from_value(&Value::Null)
        };
        let broken = CacheBoundaryFacts {
            rebuilt_fingerprint: "v2".into(),
            ..equal.clone()
        };
        assert!(!boundary_verdict(&equal).cache_break);
        assert!(boundary_verdict(&broken).cache_break);
        assert!(
            !boundary_verdict(&CacheBoundaryFacts {
                commit_admitted: false,
                ..broken
            })
            .cache_break
        );
    }

    #[test]
    fn checkpoint_newest_carrier_wins() {
        let msg = |kind: &str| CheckpointMessageFact {
            role: Role::Assistant,
            sidecar_items: vec![CheckpointItemFact {
                kind: kind.to_string(),
            }],
        };
        let messages = vec![msg(CHECKPOINT_TYPE), msg("text"), msg(CHECKPOINT_TYPE)];
        let verdict = drop_shadowed_checkpoints(&messages, None);
        assert_eq!(verdict.newest_carrier, 2);
        assert_eq!(verdict.rewritten_indices, vec![0]);
        assert!(verdict.survivors[0].is_empty());
    }
}
