//! Pure auxiliary-accounting decisions (F4).
//!
//! Side-effect-free port of the decision cores in `agent/aux_accounting.py`:
//! the ambient session-accounting context and the best-effort usage recording
//! that aux calls perform at their response-validation chokepoint. Every
//! external read is injected through [`AuxAccountingFacts`]; there is no
//! `ContextVar`, `os.environ`, clock, filesystem, network, pricing table,
//! provider lookup, thread hop or LLM call here.
//!
//! # What is ported (with source citations)
//!
//! * [`set_accounting_decision`] — `set_accounting_context` (`:27-36`): a
//!   missing store or empty session id clears the ambient context; otherwise
//!   the context carries `(store, writer, session_id)`. The writer handle is
//!   the real `writer_interface` rule (a non-`read_only` persistence beside a
//!   store), injected as `persistence_writer`.
//! * [`reset_accounting_decision`] — `reset_accounting_context` (`:39-44`): a
//!   valid token resets to the previous context; any `Exception` clears it.
//! * [`is_excluded_task`] / [`has_token_usage`] / [`model_name`] — the literal
//!   guards of `record_aux_usage` (`:59`, `:72-77`, `:78`): MoA advisor and
//!   aggregator usage is already counted by the main loop; all-zero token
//!   buckets are a no-op; an empty model falls back to `"unknown"`.
//! * [`recording_path`] / [`record_aux_decision`] — `:89-108`: a writer handle
//!   records via `store.usage.record_auxiliary_usage` with a `TokenCounts`
//!   bundle; otherwise the legacy `session_db.record_auxiliary_usage` path
//!   receives the five counters as separate kwargs. Provider and base URL are
//!   the originally-resolved billing route and pass through unchanged.
//!
//! # PARTIAL (documented honestly)
//!
//! All three Python functions are side-effectful: they mutate a `ContextVar`,
//! offload writes through `call_off_event_loop`, import the pricing module and
//! call `estimate_usage_cost`. Only their *decisions* live here. Usage
//! normalisation (`normalize_usage` / `with_served_service_tier`) and cost
//! estimation are injected facts recorded from the pinned Python; the Rust
//! port never computes them. The noop reason labels are the source guards in
//! the same priority order, not an invented taxonomy. Fixture parity lives in
//! `tests/aux_accounting_parity.rs`.

use serde::Serialize;
use serde_json::Value;

/// `agent/aux_accounting.py:24` — MoA advisor/aggregator usage is already
/// folded into the main loop's token/cost delta; recording it here would
/// double-count.
pub const EXCLUDED_TASKS: [&str; 2] = ["moa_reference", "moa_aggregator"];

/// The five token counters injected as one fact (`TokenCounts` in
/// `persistence/conversation/usage.py:48-62`).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct TokenCountsFact {
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub reasoning_tokens: i64,
}

fn i64_field(value: &Value, key: &str) -> i64 {
    value
        .get(key)
        .and_then(Value::as_i64)
        .unwrap_or_else(|| value.get(key).and_then(Value::as_u64).unwrap_or(0) as i64)
}

/// Every external fact the three helpers read, injected as literal values.
/// Missing or wrong-typed fields fall back to Python's falsy/empty defaults;
/// there is no `unwrap`/`expect` on a production path.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AuxAccountingFacts {
    /// `session_db is None` (`:33`) — a missing store clears the context.
    pub session_db_present: bool,
    /// The session id argument of `set_accounting_context` (`:33, :36`).
    pub session_id: String,
    /// `writer_interface(persistence, session_db) is not None` (`:35-36`):
    /// persistence present, not `read_only`, beside a store.
    pub persistence_writer: bool,
    /// Whether `ContextVar.reset(token)` succeeds (`:42`); otherwise `:44`.
    pub reset_token_valid: bool,
    /// The `task` argument of `record_aux_usage` (`:59`).
    pub task: String,
    /// The session id inside the ambient context (`:64`), which records the
    /// usage. Independent of the `set_accounting_context` argument above.
    pub ctx_session_id: String,
    /// `_accounting.get() is not None` (`:62`).
    pub context_present: bool,
    /// `getattr(response, "usage", None) is not None` (`:65-67`).
    pub raw_usage_present: bool,
    /// Normalised canonical token buckets (`:71`), injected from the pinned
    /// Python because `normalize_usage` / `with_served_service_tier` are not
    /// pure here.
    pub tokens: TokenCountsFact,
    /// `str(getattr(response, "model", "") or "")` (`:78`) — the trailing
    /// `or "unknown"` is applied by [`model_name`].
    pub raw_model: String,
    /// `float(cost.amount_usd)` or `None` when estimation is absent/failed
    /// (`:79-85`), injected so no pricing table or provider is consulted.
    pub estimated_cost_usd: Option<f64>,
    /// `store is not None` (`:89`) — selects the writer-handle path.
    pub store_present: bool,
    /// The originally-resolved billing provider (`:48, :93, :104`).
    pub provider: String,
    /// The originally-resolved billing base URL (`:49, :93, :104`).
    pub base_url: String,
}

impl AuxAccountingFacts {
    /// Build the facts from a compact JSON fixture object.
    pub fn from_value(value: &Value) -> Self {
        let bool_field = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
        let str_field = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let tokens = value
            .get("tokens")
            .filter(|entry| entry.is_object())
            .map(|entry| TokenCountsFact {
                input_tokens: i64_field(entry, "input_tokens"),
                output_tokens: i64_field(entry, "output_tokens"),
                cache_read_tokens: i64_field(entry, "cache_read_tokens"),
                cache_write_tokens: i64_field(entry, "cache_write_tokens"),
                reasoning_tokens: i64_field(entry, "reasoning_tokens"),
            })
            .unwrap_or_default();
        Self {
            session_db_present: bool_field("session_db_present"),
            session_id: str_field("session_id"),
            persistence_writer: bool_field("persistence_writer"),
            reset_token_valid: bool_field("reset_token_valid"),
            task: str_field("task"),
            ctx_session_id: str_field("ctx_session_id"),
            context_present: bool_field("context_present"),
            raw_usage_present: bool_field("raw_usage_present"),
            tokens,
            raw_model: str_field("raw_model"),
            estimated_cost_usd: value.get("estimated_cost_usd").and_then(Value::as_f64),
            store_present: bool_field("store_present"),
            provider: str_field("provider"),
            base_url: str_field("base_url"),
        }
    }
}

/// Outcome of `set_accounting_context` (`:33-36`).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ContextDecision {
    /// `session_db is None or not session_id` — `_accounting.set(None)`.
    Cleared,
    /// The context carries the store, its writer handle (if any) and the id.
    Set {
        store_present: bool,
        session_id: String,
    },
}

/// Outcome of `reset_accounting_context` (`:41-44`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResetDecision {
    /// `_accounting.reset(token)` restored the previous context.
    Reset,
    /// The `except` branch cleared the context.
    Clear,
}

/// Which of the two real recording call sites `record_aux_usage` chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordingPath {
    /// `store.usage.record_auxiliary_usage(..., tokens=TokenCounts(...))`.
    Store,
    /// `session_db.record_auxiliary_usage(..., input_tokens=..., ...)`.
    SessionDb,
}

/// Outcome of `record_aux_usage` (`:47-110`).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum RecordOutcome {
    /// One of the five literal guards returned early. `reason` is that guard's
    /// source label (`no_task`, `excluded_task`, `no_context`, `no_usage`,
    /// `no_tokens`).
    Noop { reason: String },
    /// The usage was handed to `call_off_event_loop` with every recorded value.
    Recorded {
        path: RecordingPath,
        session_id: String,
        task: String,
        model: String,
        provider: String,
        base_url: String,
        tokens: TokenCountsFact,
        estimated_cost_usd: Option<f64>,
    },
}

/// Full composed verdict of one injected fact bundle.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AuxAccountingVerdict {
    pub set: ContextDecision,
    pub reset: ResetDecision,
    pub record: RecordOutcome,
}

/// Literal port of `not task or task in _EXCLUDED_TASKS` (`:59`) using the real
/// `EXCLUDED_TASKS` table (`:24`).
pub fn is_excluded_task(task: &str) -> bool {
    task.is_empty() || EXCLUDED_TASKS.contains(&task)
}

/// Decision core of `set_accounting_context` (`:33-36`). The writer handle is
/// the real `writer_interface` rule, injected as `persistence_writer`.
pub fn set_accounting_decision(facts: &AuxAccountingFacts) -> ContextDecision {
    if !facts.session_db_present || facts.session_id.is_empty() {
        ContextDecision::Cleared
    } else {
        ContextDecision::Set {
            store_present: facts.persistence_writer,
            session_id: facts.session_id.clone(),
        }
    }
}

/// Decision core of `reset_accounting_context` (`:41-44`).
pub fn reset_accounting_decision(facts: &AuxAccountingFacts) -> ResetDecision {
    if facts.reset_token_valid {
        ResetDecision::Reset
    } else {
        ResetDecision::Clear
    }
}

/// Port of `str(getattr(response, "model", "") or "") or "unknown"` (`:78`).
/// The stringification of non-string models happens in the fixture generator;
/// this helper applies the real empty-string fallback. Whitespace is kept
/// (a non-empty string is truthy in Python).
pub fn model_name(raw: &str) -> String {
    if raw.is_empty() {
        "unknown".to_string()
    } else {
        raw.to_string()
    }
}

/// Literal port of the non-zero guard (`:72-77`): any one non-zero bucket
/// means the usage is worth recording.
pub fn has_token_usage(tokens: &TokenCountsFact) -> bool {
    tokens.input_tokens != 0
        || tokens.output_tokens != 0
        || tokens.cache_read_tokens != 0
        || tokens.cache_write_tokens != 0
        || tokens.reasoning_tokens != 0
}

/// `:89-108` — a writer handle records on `store.usage`, otherwise on the
/// legacy `session_db`.
pub fn recording_path(store_present: bool) -> RecordingPath {
    if store_present {
        RecordingPath::Store
    } else {
        RecordingPath::SessionDb
    }
}

/// The five guards of `record_aux_usage` in their exact source priority
/// order, as `""` when the call records.
pub fn noop_reason(facts: &AuxAccountingFacts) -> &'static str {
    if facts.task.is_empty() {
        "no_task"
    } else if is_excluded_task(&facts.task) {
        "excluded_task"
    } else if !facts.context_present {
        "no_context"
    } else if !facts.raw_usage_present {
        "no_usage"
    } else if !has_token_usage(&facts.tokens) {
        "no_tokens"
    } else {
        ""
    }
}

/// Decision core of `record_aux_usage` (`:47-110`). Only the guards and the
/// call-site/tool-shape choice are reproduced; normalisation, cost estimation
/// and the off-thread write are injected facts/behind the caller seam.
pub fn record_aux_decision(facts: &AuxAccountingFacts) -> RecordOutcome {
    let reason = noop_reason(facts);
    if !reason.is_empty() {
        return RecordOutcome::Noop {
            reason: reason.to_string(),
        };
    }
    RecordOutcome::Recorded {
        path: recording_path(facts.store_present),
        session_id: facts.ctx_session_id.clone(),
        task: facts.task.clone(),
        model: model_name(&facts.raw_model),
        provider: facts.provider.clone(),
        base_url: facts.base_url.clone(),
        tokens: facts.tokens.clone(),
        estimated_cost_usd: facts.estimated_cost_usd,
    }
}

/// Compose the three real decision cores into one crate-facing verdict.
pub fn aux_accounting_verdict(facts: &AuxAccountingFacts) -> AuxAccountingVerdict {
    AuxAccountingVerdict {
        set: set_accounting_decision(facts),
        reset: reset_accounting_decision(facts),
        record: record_aux_decision(facts),
    }
}
