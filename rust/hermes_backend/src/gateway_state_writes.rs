//! Pure decision core for **state-DB write semantics** the Rust gateway must preserve.
//!
//! This is a decision core, *not* the SQL and *not* a duplicate of
//! `hermes_persistence::store` / `readers` (that live write layer is read-only here). Every
//! verdict below is a verbatim mirror of real Python fact-derivations over *injected* facts:
//!
//! * [`session_upsert_decision`] — `conversation/_store/sessions.py::_insert_session_row` +
//!   `worker_lifecycle.insert_session_row_in_transaction`: a keep-existing upsert (COALESCE on
//!   every column) where only a placeholder `source='unknown'` is replaced by a real surface; a
//!   `retired:<id>` tombstone refuses recreation; `system_prompt` is always NULL and the prompt is
//!   content-addressed through `system_prompt_hash`.
//! * [`session_end_decision`] — `sessions.py::end_session` / `_end_and_bump`: first end stamp wins
//!   (`WHERE ended_at IS NULL`) and only a boundary this call actually wrote rotates the peer's
//!   `conversation_generations` row (reset reasons only, source+session_key required).
//! * [`message_append_decision`] — `messages.py::_check_transcript_write_guards` +
//!   `_encode_content` + `_bump_session_counters`: compression-lock / turn-lease / ended-parent
//!   fences, the `\x00json:` sentinel (with literal-sentinel double-encode), and deterministic
//!   counter updates.
//! * [`epoch_decision`], [`admit_decision`], [`claim_decision`], [`settle_decision`],
//!   [`cancel_decision`] — `authority/_runtime_ends.py::begin_runtime_epoch`, `_runtime.py::_epoch`
//!   and `authority/_admission_store.py`: single-writer ownership fence, idempotent
//!   admission by identity+digest, FIFO claim with monotonic `generation`, and generation/replay
//!   fences on settlement/cancellation. Conflicting writer/generation always fails closed.
//! * [`lease_acquire_decision`], [`lease_refresh_decision`], [`lease_release_decision`],
//!   [`compress_publish_decision`] — `authority/coordination.py::_claim_lease_row` /
//!   `try_acquire_compression_lock` / `refresh_compression_lock` / `release_compression_lock` and
//!   `compression.py::_publish_compression_child_on_conn`: stale-holder reclaim, holder-only
//!   refresh, holder-qualified release, and the publish preconditions + `runtime_generation`
//!   bump.
//! * [`refresh_request_decision`], [`refresh_invalidate_decision`] —
//!   `conversation/_store/prompt_refresh.py` + `agent/prompt_refresh.py`: monotonic refresh epochs
//!   and the cache-boundary invalidation (the stored-prompt rows that must be rewritten once).
//!
//! Nothing here opens a store, mints randomness, reads a clock/env var/config/filesystem, binds
//! a profile scope, or writes to `~/.hermes`. All randomness (uids, hashes, epochs, lease
//! timestamps) arrives as injected facts. Constants are pinned by the fixture schema.
//!
//! Fixtures: `migration/fixtures/gateway_state_writes.json` (generator
//! `migration/gen_gateway_state_writes_fixtures.py`, freshness guard
//! `migration/test_gateway_state_writes_parity.py`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Reset end reasons that rotate the conversation generation (`_schema_ddl.py`).
pub const RESET_END_REASONS: [&str; 6] = [
    "session_reset",
    "session_switch",
    "idle",
    "daily",
    "suspended",
    "resume_pending_expired",
];
/// Automatic-cleanup end reasons a live compressor may clear (`_state/common.py`).
pub const AUTOMATIC_END_REASONS: [&str; 8] = [
    "agent_close",
    "ws_orphan_reap",
    "superseded_by_resume",
    "startup_orphan_reap",
    "tui_shutdown",
    "ws_disconnect",
    "idle_timeout",
    "lru_evict",
];
pub const ADMISSION_QUEUE_MAX: i64 = 32;
/// The message insert column order pinned by `_INSERT_MESSAGE_SQL` (27 columns).
pub const MESSAGE_WRITE_COLUMNS: [&str; 27] = [
    "session_id",
    "role",
    "content",
    "tool_call_id",
    "tool_calls",
    "tool_name",
    "effect_disposition",
    "timestamp",
    "token_count",
    "finish_reason",
    "reasoning",
    "reasoning_content",
    "reasoning_details",
    "codex_reasoning_items",
    "codex_message_items",
    "platform_message_id",
    "observed",
    "_compressed_summary",
    "active",
    "api_content",
    "display_kind",
    "display_metadata",
    "display_identity",
    "message_uid",
    "absorbed_message_uids",
    "tool_call_uids",
    "tool_call_uid",
];
pub const PROFILE_KEY: &str = "prompt_refresh.epoch";
pub const SESSION_KEY_PREFIX: &str = "prompt_refresh.epoch:";
pub const SESSION_EPOCH_KEY: &str = "prompt_refresh_epoch";
/// JSON sentinel marking list/dict message content (`messages.py:54`).
pub const JSON_SENTINEL: &str = "\u{0}json:";

// --------------------------------------------------------------------------- #
// Small, Python-defaulted value helpers (no panicking parse on a live path)
// --------------------------------------------------------------------------- #

fn s(raw: &Value, key: &str) -> String {
    raw.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn b(raw: &Value, key: &str) -> bool {
    raw.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn i64v(raw: &Value, key: &str) -> i64 {
    raw.get(key)
        .and_then(Value::as_i64)
        .or_else(|| raw.get(key).and_then(Value::as_u64).map(|n| n as i64))
        .unwrap_or(0)
}

fn f64v(raw: &Value, key: &str) -> f64 {
    raw.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

fn opt_nullable_s(raw: &Value, key: &str) -> Option<String> {
    raw.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn opt_i64(raw: &Value, key: &str) -> Option<i64> {
    raw.get(key).and_then(Value::as_i64)
}

fn opt_f64(raw: &Value, key: &str) -> Option<f64> {
    raw.get(key).and_then(Value::as_f64)
}

fn value_of(raw: &Value, key: &str) -> Value {
    raw.get(key).cloned().unwrap_or(Value::Null)
}

fn strings(raw: &Value, key: &str) -> Vec<String> {
    raw.get(key)
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn rows_of(raw: &Value, key: &str) -> Vec<Value> {
    raw.get(key)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn nested<T: for<'de> Deserialize<'de>>(raw: &Value, key: &str) -> Option<T> {
    raw.get(key)
        .filter(|v| !v.is_null())
        .and_then(|v| serde_json::from_value(v.clone()).ok())
}

/// A stale row is one past its expiry or held by a provably dead process. `strict` selects the
/// `<` comparison used by lease acquisition vs the `<=` comparison used by the write guards.
fn stale(expires: Option<f64>, now: f64, holder_dead: bool, strict: bool) -> bool {
    let expired = match expires {
        Some(e) if strict => e < now,
        Some(e) => e <= now,
        None => false,
    };
    expired || holder_dead
}

// --------------------------------------------------------------------------- #
// Typed injected rows
// --------------------------------------------------------------------------- #

/// One session bind (the fields of the keep-existing upsert). Python defaults fill the rest.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionBind {
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub model_config: Option<String>,
    #[serde(default)]
    pub system_prompt_hash: Option<String>,
    #[serde(default)]
    pub started_at: Option<f64>,
    #[serde(default)]
    pub parent_session_id: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub profile_name: Option<String>,
}

/// `session_admissions` row subset used by the admission decisions.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AdmissionRow {
    #[serde(default)]
    pub payload_digest: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub owner_epoch: i64,
    #[serde(default)]
    pub generation: Option<i64>,
}

/// A compression lock row subset (holder / expiry / liveness).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LeaseRow {
    #[serde(default)]
    pub holder: String,
    #[serde(default)]
    pub expires_at: f64,
    #[serde(default)]
    pub holder_dead: bool,
}

/// The resolved session row after a keep-existing upsert; field order == Python dict order.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ResolvedRow {
    pub source: String,
    pub model: Option<String>,
    pub model_config: Option<String>,
    pub system_prompt_hash: Option<String>,
    pub started_at: Option<f64>,
    pub parent_session_id: Option<String>,
    pub cwd: Option<String>,
    pub profile_name: Option<String>,
}

// --------------------------------------------------------------------------- #
// Typed injected facts (one bundle; no field is derived from the environment)
// --------------------------------------------------------------------------- #

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StateWriteFacts {
    #[serde(default)]
    pub now: f64,

    #[serde(default)]
    pub su_old: Option<SessionBind>,
    #[serde(default)]
    pub su_new: SessionBind,
    #[serde(default)]
    pub su_retired: bool,

    #[serde(default)]
    pub se_ended_at: Option<f64>,
    #[serde(default)]
    pub se_end_reason: String,
    #[serde(default)]
    pub se_existing_reason: Option<String>,
    #[serde(default)]
    pub se_source: String,
    #[serde(default)]
    pub se_session_key: String,
    #[serde(default)]
    pub se_generation: i64,

    #[serde(default)]
    pub ma_reject_compression_lock: bool,
    #[serde(default)]
    pub ma_lock_holder: Option<String>,
    #[serde(default)]
    pub ma_lock_expires_at: Option<f64>,
    #[serde(default)]
    pub ma_lock_holder_dead: bool,
    #[serde(default)]
    pub ma_compression_lock_holder: Option<String>,
    #[serde(default)]
    pub ma_reject_active_turn_lease: bool,
    #[serde(default)]
    pub ma_turn_lease_holder: Option<String>,
    #[serde(default)]
    pub ma_lease_holder: Option<String>,
    #[serde(default)]
    pub ma_lease_expires_at: Option<f64>,
    #[serde(default)]
    pub ma_lease_holder_dead: bool,
    #[serde(default)]
    pub ma_turn_lease_ttl: f64,
    #[serde(default)]
    pub ma_ended_by_compression: bool,
    #[serde(default)]
    pub ma_allow_closed_compression_parent: bool,
    #[serde(default)]
    pub ma_role: String,
    #[serde(default)]
    pub ma_content: Value,
    #[serde(default)]
    pub ma_tool_calls: Value,
    #[serde(default)]
    pub ma_message_uid: String,
    #[serde(default)]
    pub ma_message_count_before: i64,
    #[serde(default)]
    pub ma_tool_call_count_before: i64,

    #[serde(default)]
    pub ep_before: Option<i64>,
    #[serde(default)]
    pub ep_instance_id: String,
    #[serde(default)]
    pub ep_profile_unowned: bool,

    #[serde(default)]
    pub ad_epoch: i64,
    #[serde(default)]
    pub ad_runtime_epoch: i64,
    #[serde(default)]
    pub ad_session_exists: bool,
    #[serde(default)]
    pub ad_existing: Option<AdmissionRow>,
    #[serde(default)]
    pub ad_digest: String,
    #[serde(default)]
    pub ad_queued_count: i64,
    #[serde(default)]
    pub ad_gate_refusal: String,
    #[serde(default)]
    pub ad_new_admission_id: String,

    #[serde(default)]
    pub cl_epoch: i64,
    #[serde(default)]
    pub cl_runtime_epoch: i64,
    #[serde(default)]
    pub cl_session_exists: bool,
    #[serde(default)]
    pub cl_blocked_statuses: Vec<String>,
    #[serde(default)]
    pub cl_workers: Vec<String>,
    #[serde(default)]
    pub cl_head_any: bool,
    #[serde(default)]
    pub cl_head: Option<String>,
    #[serde(default)]
    pub cl_queued_head: Option<String>,
    #[serde(default)]
    pub cl_runtime_generation: i64,
    #[serde(default)]
    pub cl_queued_owner_epoch: i64,
    #[serde(default)]
    pub cl_transcript_mark: i64,

    #[serde(default)]
    pub st_epoch: i64,
    #[serde(default)]
    pub st_runtime_epoch: i64,
    #[serde(default)]
    pub st_row_found: bool,
    #[serde(default)]
    pub st_row_status: String,
    #[serde(default)]
    pub st_row_owner_epoch: i64,
    #[serde(default)]
    pub st_row_generation: i64,
    #[serde(default)]
    pub st_runtime_generation: i64,
    #[serde(default)]
    pub st_runtime_revision: i64,
    #[serde(default)]
    pub st_outcome: String,

    #[serde(default)]
    pub ca_epoch: i64,
    #[serde(default)]
    pub ca_runtime_epoch: i64,
    #[serde(default)]
    pub ca_row_found: bool,
    #[serde(default)]
    pub ca_row_status: String,
    #[serde(default)]
    pub ca_row_outcome: String,

    #[serde(default)]
    pub la_holder: String,
    #[serde(default)]
    pub la_existing: Option<LeaseRow>,
    #[serde(default)]
    pub la_now: f64,
    #[serde(default)]
    pub la_ttl: f64,

    #[serde(default)]
    pub lr_holder: String,
    #[serde(default)]
    pub lr_row_holder: Option<String>,
    #[serde(default)]
    pub lr_row_exists: bool,
    #[serde(default)]
    pub lr_now: f64,
    #[serde(default)]
    pub lr_ttl: f64,

    #[serde(default)]
    pub ls_holder: String,
    #[serde(default)]
    pub ls_row_holder: Option<String>,
    #[serde(default)]
    pub ls_row_exists: bool,

    #[serde(default)]
    pub cp_require_lease: bool,
    #[serde(default)]
    pub cp_lock_holder: String,
    #[serde(default)]
    pub cp_lock_row_holder: Option<String>,
    #[serde(default)]
    pub cp_lock_expires_at: Option<f64>,
    #[serde(default)]
    pub cp_require_refresh: bool,
    #[serde(default)]
    pub cp_lease_ttl: f64,
    #[serde(default)]
    pub cp_parent_ended: bool,
    #[serde(default)]
    pub cp_parent_end_reason: Option<String>,
    #[serde(default)]
    pub cp_messages: Vec<Value>,
    #[serde(default)]
    pub cp_generation_before: i64,
    #[serde(default)]
    pub cp_child_id: String,

    #[serde(default)]
    pub rr_profile_epoch: i64,
    #[serde(default)]
    pub rr_session_epoch: i64,
    #[serde(default)]
    pub rr_session_id: String,

    #[serde(default)]
    pub ri_requested: i64,
    #[serde(default)]
    pub ri_applied: i64,
    #[serde(default)]
    pub ri_session_ids: Vec<String>,
}

impl StateWriteFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            now: f64v(raw, "now"),

            su_old: nested(raw, "su_old"),
            su_new: nested(raw, "su_new").unwrap_or_default(),
            su_retired: b(raw, "su_retired"),

            se_ended_at: opt_f64(raw, "se_ended_at"),
            se_end_reason: s(raw, "se_end_reason"),
            se_existing_reason: opt_nullable_s(raw, "se_existing_reason"),
            se_source: s(raw, "se_source"),
            se_session_key: s(raw, "se_session_key"),
            se_generation: i64v(raw, "se_generation"),

            ma_reject_compression_lock: b(raw, "ma_reject_compression_lock"),
            ma_lock_holder: opt_nullable_s(raw, "ma_lock_holder"),
            ma_lock_expires_at: opt_f64(raw, "ma_lock_expires_at"),
            ma_lock_holder_dead: b(raw, "ma_lock_holder_dead"),
            ma_compression_lock_holder: opt_nullable_s(raw, "ma_compression_lock_holder"),
            ma_reject_active_turn_lease: b(raw, "ma_reject_active_turn_lease"),
            ma_turn_lease_holder: opt_nullable_s(raw, "ma_turn_lease_holder"),
            ma_lease_holder: opt_nullable_s(raw, "ma_lease_holder"),
            ma_lease_expires_at: opt_f64(raw, "ma_lease_expires_at"),
            ma_lease_holder_dead: b(raw, "ma_lease_holder_dead"),
            ma_turn_lease_ttl: f64v(raw, "ma_turn_lease_ttl"),
            ma_ended_by_compression: b(raw, "ma_ended_by_compression"),
            ma_allow_closed_compression_parent: b(raw, "ma_allow_closed_compression_parent"),
            ma_role: s(raw, "ma_role"),
            ma_content: value_of(raw, "ma_content"),
            ma_tool_calls: value_of(raw, "ma_tool_calls"),
            ma_message_uid: s(raw, "ma_message_uid"),
            ma_message_count_before: i64v(raw, "ma_message_count_before"),
            ma_tool_call_count_before: i64v(raw, "ma_tool_call_count_before"),

            ep_before: opt_i64(raw, "ep_before"),
            ep_instance_id: s(raw, "ep_instance_id"),
            ep_profile_unowned: b(raw, "ep_profile_unowned"),

            ad_epoch: i64v(raw, "ad_epoch"),
            ad_runtime_epoch: i64v(raw, "ad_runtime_epoch"),
            ad_session_exists: b(raw, "ad_session_exists"),
            ad_existing: nested(raw, "ad_existing"),
            ad_digest: s(raw, "ad_digest"),
            ad_queued_count: i64v(raw, "ad_queued_count"),
            ad_gate_refusal: s(raw, "ad_gate_refusal"),
            ad_new_admission_id: s(raw, "ad_new_admission_id"),

            cl_epoch: i64v(raw, "cl_epoch"),
            cl_runtime_epoch: i64v(raw, "cl_runtime_epoch"),
            cl_session_exists: b(raw, "cl_session_exists"),
            cl_blocked_statuses: strings(raw, "cl_blocked_statuses"),
            cl_workers: strings(raw, "cl_workers"),
            cl_head_any: b(raw, "cl_head_any"),
            cl_head: opt_nullable_s(raw, "cl_head"),
            cl_queued_head: opt_nullable_s(raw, "cl_queued_head"),
            cl_runtime_generation: i64v(raw, "cl_runtime_generation"),
            cl_queued_owner_epoch: i64v(raw, "cl_queued_owner_epoch"),
            cl_transcript_mark: i64v(raw, "cl_transcript_mark"),

            st_epoch: i64v(raw, "st_epoch"),
            st_runtime_epoch: i64v(raw, "st_runtime_epoch"),
            st_row_found: b(raw, "st_row_found"),
            st_row_status: s(raw, "st_row_status"),
            st_row_owner_epoch: i64v(raw, "st_row_owner_epoch"),
            st_row_generation: i64v(raw, "st_row_generation"),
            st_runtime_generation: i64v(raw, "st_runtime_generation"),
            st_runtime_revision: i64v(raw, "st_runtime_revision"),
            st_outcome: s(raw, "st_outcome"),

            ca_epoch: i64v(raw, "ca_epoch"),
            ca_runtime_epoch: i64v(raw, "ca_runtime_epoch"),
            ca_row_found: b(raw, "ca_row_found"),
            ca_row_status: s(raw, "ca_row_status"),
            ca_row_outcome: s(raw, "ca_row_outcome"),

            la_holder: s(raw, "la_holder"),
            la_existing: nested(raw, "la_existing"),
            la_now: f64v(raw, "la_now"),
            la_ttl: f64v(raw, "la_ttl"),

            lr_holder: s(raw, "lr_holder"),
            lr_row_holder: opt_nullable_s(raw, "lr_row_holder"),
            lr_row_exists: b(raw, "lr_row_exists"),
            lr_now: f64v(raw, "lr_now"),
            lr_ttl: f64v(raw, "lr_ttl"),

            ls_holder: s(raw, "ls_holder"),
            ls_row_holder: opt_nullable_s(raw, "ls_row_holder"),
            ls_row_exists: b(raw, "ls_row_exists"),

            cp_require_lease: b(raw, "cp_require_lease"),
            cp_lock_holder: s(raw, "cp_lock_holder"),
            cp_lock_row_holder: opt_nullable_s(raw, "cp_lock_row_holder"),
            cp_lock_expires_at: opt_f64(raw, "cp_lock_expires_at"),
            cp_require_refresh: b(raw, "cp_require_refresh"),
            cp_lease_ttl: f64v(raw, "cp_lease_ttl"),
            cp_parent_ended: b(raw, "cp_parent_ended"),
            cp_parent_end_reason: opt_nullable_s(raw, "cp_parent_end_reason"),
            cp_messages: rows_of(raw, "cp_messages"),
            cp_generation_before: i64v(raw, "cp_generation_before"),
            cp_child_id: s(raw, "cp_child_id"),

            rr_profile_epoch: i64v(raw, "rr_profile_epoch"),
            rr_session_epoch: i64v(raw, "rr_session_epoch"),
            rr_session_id: s(raw, "rr_session_id"),

            ri_requested: i64v(raw, "ri_requested"),
            ri_applied: i64v(raw, "ri_applied"),
            ri_session_ids: strings(raw, "ri_session_ids"),
        }
    }
}

// --------------------------------------------------------------------------- #
// Typed verdicts (`kind` is the serde internal tag, field order == Python dict order)
// --------------------------------------------------------------------------- #

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionUpsertVerdict {
    pub refused: bool,
    pub refusal: String,
    pub row: ResolvedRow,
    pub content_addressed: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionEndVerdict {
    pub changed: bool,
    pub end_reason_after: Option<String>,
    pub reset_reason: bool,
    pub generation_after: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MessageAppendVerdict {
    pub refusal: String,
    pub renew_lease: bool,
    pub reclaim_lock: bool,
    pub reclaim_lease: bool,
    pub encoded_content: Option<String>,
    pub tool_count: i64,
    pub message_count_after: i64,
    pub tool_call_count_after: i64,
    pub message_uid: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EpochVerdict {
    pub epoch_after: i64,
    pub refused: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AdmitVerdict {
    pub created: bool,
    pub refusal: String,
    pub admission_id: String,
    pub status: String,
    pub owner_epoch: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ClaimVerdict {
    pub outcome: String,
    pub refusal: String,
    pub generation: i64,
    pub owner_epoch: i64,
    pub transcript_mark: i64,
    pub queued_owner_epoch: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SettleVerdict {
    pub refusal: String,
    pub status_after: String,
    pub runtime_revision_after: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CancelVerdict {
    pub refusal: String,
    pub status_after: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LeaseAcquireVerdict {
    pub acquired: bool,
    pub reclaimed_holder: String,
    pub expires_at: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LeaseRefreshVerdict {
    pub refreshed: bool,
    pub expires_at: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LeaseReleaseVerdict {
    pub deleted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CompressPublishVerdict {
    pub refusal: String,
    pub clear_auto_end: bool,
    pub generation_after: i64,
    pub message_count: i64,
    pub target_session_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RefreshRequestVerdict {
    pub epoch: i64,
    pub key: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RefreshInvalidateVerdict {
    pub rebuild: bool,
    pub epoch_after: i64,
    pub rewrite_sessions: Vec<String>,
    pub rewrite_columns: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StateWriteVerdict {
    SessionUpsert(SessionUpsertVerdict),
    SessionEnd(SessionEndVerdict),
    MessageAppend(MessageAppendVerdict),
    Epoch(EpochVerdict),
    Admit(AdmitVerdict),
    Claim(ClaimVerdict),
    Settle(SettleVerdict),
    Cancel(CancelVerdict),
    LeaseAcquire(LeaseAcquireVerdict),
    LeaseRefresh(LeaseRefreshVerdict),
    LeaseRelease(LeaseReleaseVerdict),
    CompressPublish(CompressPublishVerdict),
    RefreshRequest(RefreshRequestVerdict),
    RefreshInvalidate(RefreshInvalidateVerdict),
}

// --------------------------------------------------------------------------- #
// Pure decisions
// --------------------------------------------------------------------------- #

/// Keep-existing upsert: every column keeps the earlier value; only `source='unknown'` is
/// replaced. A retired tombstone fails closed.
pub fn session_upsert_decision(facts: &StateWriteFacts) -> SessionUpsertVerdict {
    let old = facts.su_old.as_ref();
    let new = &facts.su_new;
    let pick = |key: &str| -> Option<String> {
        match old {
            None => match key {
                "source" => Some(new.source.clone()),
                "model" => new.model.clone(),
                "model_config" => new.model_config.clone(),
                "system_prompt_hash" => new.system_prompt_hash.clone(),
                "parent_session_id" => new.parent_session_id.clone(),
                "cwd" => new.cwd.clone(),
                "profile_name" => new.profile_name.clone(),
                _ => None,
            },
            Some(row) if key == "source" => {
                if row.source == "unknown" {
                    Some(new.source.clone())
                } else {
                    Some(row.source.clone())
                }
            }
            Some(row) => {
                let existing = match key {
                    "model" => row.model.clone(),
                    "model_config" => row.model_config.clone(),
                    "system_prompt_hash" => row.system_prompt_hash.clone(),
                    "parent_session_id" => row.parent_session_id.clone(),
                    "cwd" => row.cwd.clone(),
                    "profile_name" => row.profile_name.clone(),
                    _ => None,
                };
                existing.or_else(|| match key {
                    "model" => new.model.clone(),
                    "model_config" => new.model_config.clone(),
                    "system_prompt_hash" => new.system_prompt_hash.clone(),
                    "parent_session_id" => new.parent_session_id.clone(),
                    "cwd" => new.cwd.clone(),
                    "profile_name" => new.profile_name.clone(),
                    _ => None,
                })
            }
        }
    };
    let started_at = match old {
        None => new.started_at,
        Some(row) => row.started_at.or(new.started_at),
    };
    let row = ResolvedRow {
        source: pick("source").unwrap_or_default(),
        model: pick("model"),
        model_config: pick("model_config"),
        system_prompt_hash: pick("system_prompt_hash"),
        started_at,
        parent_session_id: pick("parent_session_id"),
        cwd: pick("cwd"),
        profile_name: pick("profile_name"),
    };
    SessionUpsertVerdict {
        refused: facts.su_retired,
        refusal: if facts.su_retired { "retired" } else { "" }.to_owned(),
        row,
        content_addressed: new.system_prompt_hash.is_some(),
    }
}

/// First end stamp wins; a written boundary with a route rotates the peer's generation.
pub fn session_end_decision(facts: &StateWriteFacts) -> SessionEndVerdict {
    let changed = facts.se_ended_at.is_none();
    let reason = if changed {
        Some(facts.se_end_reason.clone())
    } else {
        facts.se_existing_reason.clone()
    };
    let reset = RESET_END_REASONS.contains(&facts.se_end_reason.as_str());
    let bump = changed && reset && !facts.se_source.is_empty() && !facts.se_session_key.is_empty();
    SessionEndVerdict {
        changed,
        end_reason_after: reason,
        reset_reason: reset,
        generation_after: facts.se_generation + if bump { 1 } else { 0 },
    }
}

/// Python `json.dumps(obj)`-compatible rendering (default separators `", "` / `": "`, and
/// `ensure_ascii=True` — control chars and non-ASCII become `\uXXXX`). This mirrors
/// `messages.py::_encode_content`, deliberately *not* the `ensure_ascii=False` helper in
/// `hermes_persistence::store` (a different stored-payload boundary).
fn python_json_dumps(value: &Value) -> String {
    let mut out = String::new();
    render_json(value, &mut out);
    out
}

fn render_json(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => render_json_string(s, out),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                render_json(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (i, (k, v)) in map.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                render_json_string(k, out);
                out.push_str(": ");
                render_json(v, out);
            }
            out.push('}');
        }
    }
}

/// `json.dumps` string escaping (control chars + non-ASCII `\uXXXX`, surrogate pairs).
fn render_json_string(s: &str, out: &mut String) {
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
            c if (c as u32) <= 0x7f => out.push(c),
            c => {
                let cp = c as u32;
                if cp <= 0xffff {
                    out.push_str(&format!("\\u{:04x}", cp));
                } else {
                    let v = cp - 0x10000;
                    out.push_str(&format!(
                        "\\u{:04x}\\u{:04x}",
                        0xd800 + (v >> 10),
                        0xdc00 + (v & 0x3ff)
                    ));
                }
            }
        }
    }
    out.push('"');
}

/// `_encode_content`: list/dict content gets the sentinel; a literal sentinel string is
/// double-encoded so an import cannot smuggle the marker. Scalars round-trip unchanged.
fn encode_content(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) => {
            if text.starts_with(JSON_SENTINEL) {
                Some(format!(
                    "{JSON_SENTINEL}{}",
                    python_json_dumps(&Value::String(text.clone()))
                ))
            } else {
                Some(text.clone())
            }
        }
        Value::Array(_) | Value::Object(_) => {
            Some(format!("{JSON_SENTINEL}{}", python_json_dumps(value)))
        }
        other => Some(python_json_dumps(other)),
    }
}

fn tool_calls_count(value: &Value) -> i64 {
    match value {
        Value::Null => 0,
        Value::Array(items) => items.len() as i64,
        _ => 1,
    }
}

/// Transcript-write guards + content encoding + deterministic counter updates.
pub fn message_append_decision(facts: &StateWriteFacts) -> MessageAppendVerdict {
    let mut renew_lease = false;
    let mut reclaim_lock = false;
    let mut reclaim_lease = false;
    let mut refusal = "";

    // (1) Compression lock, only for destructive mutations that opt in.
    if facts.ma_reject_compression_lock {
        if let Some(holder) = &facts.ma_lock_holder {
            if stale(
                facts.ma_lock_expires_at,
                facts.now,
                facts.ma_lock_holder_dead,
                false,
            ) {
                reclaim_lock = true;
            } else if facts.ma_compression_lock_holder.as_deref() != Some(holder.as_str()) {
                refusal = "compression_in_progress";
            }
        }
    }

    // (2) Turn lease: a matching owner renews an expired row; a rejected mutation reclaims stale.
    if refusal.is_empty()
        && (facts.ma_turn_lease_holder.is_some() || facts.ma_reject_active_turn_lease)
    {
        if let Some(our_holder) = &facts.ma_turn_lease_holder {
            match &facts.ma_lease_holder {
                Some(holder) if holder == our_holder => {
                    if facts.ma_lease_expires_at.is_some_and(|e| e <= facts.now) {
                        renew_lease = true;
                    }
                }
                _ => refusal = "turn_lease_lost",
            }
        } else if facts.ma_lease_holder.is_some() {
            if stale(
                facts.ma_lease_expires_at,
                facts.now,
                facts.ma_lease_holder_dead,
                false,
            ) {
                reclaim_lease = true;
            } else {
                refusal = "turn_lease_active";
            }
        }
    }

    // (3) Ended compression parent (destructive writers only).
    if refusal.is_empty()
        && facts.ma_ended_by_compression
        && !facts.ma_allow_closed_compression_parent
    {
        refusal = "compression_parent_closed";
    }

    let tool_count = tool_calls_count(&facts.ma_tool_calls);
    MessageAppendVerdict {
        refusal: refusal.to_owned(),
        renew_lease,
        reclaim_lock,
        reclaim_lease,
        encoded_content: encode_content(&facts.ma_content),
        tool_count,
        message_count_after: facts.ma_message_count_before + 1,
        tool_call_count_after: facts.ma_tool_call_count_before + tool_count,
        message_uid: facts.ma_message_uid.clone(),
    }
}

/// `begin_runtime_epoch`: the ownership fence then a monotonic bump.
pub fn epoch_decision(facts: &StateWriteFacts) -> EpochVerdict {
    let before = facts.ep_before.unwrap_or(0);
    EpochVerdict {
        epoch_after: if facts.ep_profile_unowned {
            before
        } else {
            before + 1
        },
        refused: facts.ep_profile_unowned,
    }
}

/// `admit_session_input`: epoch gate, identity+digest idempotency, queue cap, then gate.
pub fn admit_decision(facts: &StateWriteFacts) -> AdmitVerdict {
    let refused = |reason: &str| AdmitVerdict {
        created: false,
        refusal: reason.to_owned(),
        admission_id: String::new(),
        status: String::new(),
        owner_epoch: 0,
    };
    if facts.ad_epoch != facts.ad_runtime_epoch {
        return refused("stale_epoch");
    }
    if !facts.ad_session_exists {
        return refused("not_found");
    }
    if let Some(old) = &facts.ad_existing {
        if old.payload_digest != facts.ad_digest {
            return refused("admission_conflict");
        }
        return AdmitVerdict {
            created: false,
            refusal: String::new(),
            admission_id: String::new(),
            status: old.status.clone(),
            owner_epoch: old.owner_epoch,
        };
    }
    if facts.ad_queued_count >= ADMISSION_QUEUE_MAX {
        return refused("queue_full");
    }
    if !facts.ad_gate_refusal.is_empty() {
        return refused(&facts.ad_gate_refusal);
    }
    AdmitVerdict {
        created: true,
        refusal: String::new(),
        admission_id: facts.ad_new_admission_id.clone(),
        status: "queued".to_owned(),
        owner_epoch: facts.ad_epoch,
    }
}

/// `claim_session_input`: FIFO head + single-writer + generation bump.
pub fn claim_decision(facts: &StateWriteFacts) -> ClaimVerdict {
    let out = |outcome: &str,
               refusal: &str,
               generation: i64,
               owner_epoch: i64,
               transcript_mark: i64,
               queued_owner_epoch: i64| ClaimVerdict {
        outcome: outcome.to_owned(),
        refusal: refusal.to_owned(),
        generation,
        owner_epoch,
        transcript_mark,
        queued_owner_epoch,
    };
    if facts.cl_epoch != facts.cl_runtime_epoch {
        return out("none", "stale_epoch", 0, 0, 0, 0);
    }
    if facts.cl_blocked_statuses.iter().any(|x| x == "unknown")
        || facts.cl_workers.iter().any(|x| x == "unknown")
    {
        return out("none", "unknown_execution", 0, 0, 0, 0);
    }
    if !facts.cl_session_exists {
        return out("none", "not_found", 0, 0, 0, 0);
    }
    if !facts.cl_blocked_statuses.is_empty() || !facts.cl_workers.is_empty() {
        return out("none", "", 0, 0, 0, 0);
    }
    let Some(head) = &facts.cl_queued_head else {
        return out("none", "", 0, 0, 0, 0);
    };
    if !facts.cl_head_any && facts.cl_head.as_deref() != Some(head.as_str()) {
        return out("head_mismatch", "", 0, 0, 0, 0);
    }
    out(
        "claimed",
        "",
        facts.cl_runtime_generation + 1,
        facts.cl_epoch,
        facts.cl_transcript_mark,
        facts.cl_queued_owner_epoch,
    )
}

/// `settle_session_input`: started-owner-generation fence then terminal + revision bump.
pub fn settle_decision(facts: &StateWriteFacts) -> SettleVerdict {
    let out = |refusal: &str, status: &str, revision: i64| SettleVerdict {
        refusal: refusal.to_owned(),
        status_after: status.to_owned(),
        runtime_revision_after: revision,
    };
    if !matches!(
        facts.st_outcome.as_str(),
        "completed" | "interrupted" | "rejected" | "failed"
    ) {
        return out("invalid_params", "", 0);
    }
    if facts.st_epoch != facts.st_runtime_epoch {
        return out("stale_epoch", "", 0);
    }
    if !facts.st_row_found {
        return out("not_found", "", 0);
    }
    if facts.st_row_status != "started"
        || facts.st_row_owner_epoch != facts.st_epoch
        || facts.st_row_generation != facts.st_runtime_generation
    {
        return out("stale_generation", "", 0);
    }
    out("", "terminal", facts.st_runtime_revision + 1)
}

/// `cancel_session_input`: only a queued row is cancellable.
pub fn cancel_decision(facts: &StateWriteFacts) -> CancelVerdict {
    let out = |refusal: &str, status: &str| CancelVerdict {
        refusal: refusal.to_owned(),
        status_after: status.to_owned(),
    };
    if facts.ca_epoch != facts.ca_runtime_epoch {
        return out("stale_epoch", "");
    }
    if !facts.ca_row_found {
        return out("not_found", "");
    }
    if facts.ca_row_status == "unknown" {
        return out("unknown_execution", "");
    }
    if facts.ca_row_status == "started" || facts.ca_row_outcome == "steer" {
        return out("stale_generation", "");
    }
    if facts.ca_row_status == "queued" {
        return out("", "cancelled");
    }
    out("", &facts.ca_row_status)
}

/// `_claim_lease_row`: DELETE a stale holder, INSERT OR IGNORE ours, confirm ownership.
pub fn lease_acquire_decision(facts: &StateWriteFacts) -> LeaseAcquireVerdict {
    let expires_at = facts.la_now + facts.la_ttl;
    match &facts.la_existing {
        None => LeaseAcquireVerdict {
            acquired: true,
            reclaimed_holder: String::new(),
            expires_at,
        },
        Some(row) => {
            if stale(Some(row.expires_at), facts.la_now, row.holder_dead, true) {
                LeaseAcquireVerdict {
                    acquired: true,
                    reclaimed_holder: row.holder.clone(),
                    expires_at,
                }
            } else {
                LeaseAcquireVerdict {
                    acquired: row.holder == facts.la_holder,
                    reclaimed_holder: String::new(),
                    expires_at,
                }
            }
        }
    }
}

/// `refresh_compression_lock`: ownership decided by holder alone (a live owner revives its row).
pub fn lease_refresh_decision(facts: &StateWriteFacts) -> LeaseRefreshVerdict {
    LeaseRefreshVerdict {
        refreshed: facts.lr_row_exists
            && facts.lr_row_holder.as_deref() == Some(facts.lr_holder.as_str()),
        expires_at: facts.lr_now + facts.lr_ttl,
    }
}

/// `release_compression_lock`: holder-qualified DELETE.
pub fn lease_release_decision(facts: &StateWriteFacts) -> LeaseReleaseVerdict {
    LeaseReleaseVerdict {
        deleted: facts.ls_row_exists
            && facts.ls_row_holder.as_deref() == Some(facts.ls_holder.as_str()),
    }
}

/// `_publish_compression_child_on_conn`: lease/end/handoff preconditions + generation bump.
pub fn compress_publish_decision(facts: &StateWriteFacts) -> CompressPublishVerdict {
    // `require_lease_refresh` refreshes the lease on the same connection before the check; that
    // refresh is a write side effect, not a decision change, so it carries no verdict field.
    let out = |refusal: &str, clear: bool, generation: i64, count: i64, target: &str| {
        CompressPublishVerdict {
            refusal: refusal.to_owned(),
            clear_auto_end: clear,
            generation_after: generation,
            message_count: count,
            target_session_id: target.to_owned(),
        }
    };
    if facts.cp_require_lease {
        let holder_ok = facts.cp_lock_row_holder.as_deref() == Some(facts.cp_lock_holder.as_str())
            && facts.cp_lock_expires_at.is_some_and(|e| e > facts.now);
        if !holder_ok {
            return out("lease_lost", false, 0, 0, "");
        }
    }
    let mut clear = false;
    if facts.cp_parent_ended {
        match &facts.cp_parent_end_reason {
            Some(reason) if AUTOMATIC_END_REASONS.contains(&reason.as_str()) => clear = true,
            _ => return out("parent_ended", false, 0, 0, ""),
        }
    }
    if facts.cp_messages.is_empty() {
        return out("empty_handoff", false, 0, 0, "");
    }
    out(
        "",
        clear,
        facts.cp_generation_before + 1,
        facts.cp_messages.len() as i64,
        &facts.cp_child_id,
    )
}

/// `request_prompt_refresh`: max(profile epoch, session epoch) + 1 under one state_meta key.
pub fn refresh_request_decision(facts: &StateWriteFacts) -> RefreshRequestVerdict {
    let key = if facts.rr_session_id.is_empty() {
        PROFILE_KEY.to_owned()
    } else {
        format!("{SESSION_KEY_PREFIX}{}", facts.rr_session_id)
    };
    RefreshRequestVerdict {
        epoch: facts.rr_profile_epoch.max(facts.rr_session_epoch) + 1,
        key,
    }
}

/// Cache-boundary invalidation: only sessions replaying a stored prompt are rebuilt once.
pub fn refresh_invalidate_decision(facts: &StateWriteFacts) -> RefreshInvalidateVerdict {
    let rebuild = facts.ri_requested != 0 && facts.ri_applied < facts.ri_requested;
    RefreshInvalidateVerdict {
        rebuild,
        epoch_after: if rebuild {
            facts.ri_requested
        } else {
            facts.ri_applied
        },
        rewrite_sessions: if rebuild {
            facts.ri_session_ids.clone()
        } else {
            Vec::new()
        },
        rewrite_columns: vec![
            "system_prompt".to_owned(),
            "system_prompt_hash".to_owned(),
            format!("model_config.{SESSION_EPOCH_KEY}"),
        ],
    }
}

/// One kind → one verdict. `None` for an unknown kind (the caller rejects it).
pub fn decide(facts: &StateWriteFacts, kind: &str) -> Option<StateWriteVerdict> {
    match kind {
        "session_upsert" => Some(StateWriteVerdict::SessionUpsert(session_upsert_decision(
            facts,
        ))),
        "session_end" => Some(StateWriteVerdict::SessionEnd(session_end_decision(facts))),
        "message_append" => Some(StateWriteVerdict::MessageAppend(message_append_decision(
            facts,
        ))),
        "epoch" => Some(StateWriteVerdict::Epoch(epoch_decision(facts))),
        "admit" => Some(StateWriteVerdict::Admit(admit_decision(facts))),
        "claim" => Some(StateWriteVerdict::Claim(claim_decision(facts))),
        "settle" => Some(StateWriteVerdict::Settle(settle_decision(facts))),
        "cancel" => Some(StateWriteVerdict::Cancel(cancel_decision(facts))),
        "lease_acquire" => Some(StateWriteVerdict::LeaseAcquire(lease_acquire_decision(
            facts,
        ))),
        "lease_refresh" => Some(StateWriteVerdict::LeaseRefresh(lease_refresh_decision(
            facts,
        ))),
        "lease_release" => Some(StateWriteVerdict::LeaseRelease(lease_release_decision(
            facts,
        ))),
        "compress_publish" => Some(StateWriteVerdict::CompressPublish(
            compress_publish_decision(facts),
        )),
        "refresh_request" => Some(StateWriteVerdict::RefreshRequest(refresh_request_decision(
            facts,
        ))),
        "refresh_invalidate" => Some(StateWriteVerdict::RefreshInvalidate(
            refresh_invalidate_decision(facts),
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keep_existing_upsert_only_replaces_unknown_source() {
        let facts = StateWriteFacts::from_value(&json!({
            "su_old": {"source": "unknown", "model": "old", "cwd": "/old"},
            "su_new": {"source": "tui", "model": "new", "cwd": "/new"},
        }));
        let verdict = session_upsert_decision(&facts);
        assert_eq!(verdict.row.source, "tui");
        assert_eq!(verdict.row.model.as_deref(), Some("old"));
        assert_eq!(verdict.row.cwd.as_deref(), Some("/old"));

        let kept = StateWriteFacts::from_value(&json!({
            "su_old": {"source": "telegram", "model": "old"},
            "su_new": {"source": "tui", "model": "new"},
        }));
        assert_eq!(session_upsert_decision(&kept).row.source, "telegram");
    }

    #[test]
    fn conflicting_writer_and_generation_fail_closed() {
        let stale_epoch =
            StateWriteFacts::from_value(&json!({"ad_epoch": 2, "ad_runtime_epoch": 9}));
        assert_eq!(admit_decision(&stale_epoch).refusal, "stale_epoch");
        let stale_gen = StateWriteFacts::from_value(&json!({
            "st_row_found": true, "st_row_status": "started", "st_row_owner_epoch": 3,
            "st_epoch": 3, "st_runtime_epoch": 3, "st_row_generation": 8, "st_runtime_generation": 9,
            "st_outcome": "completed",
        }));
        assert_eq!(settle_decision(&stale_gen).refusal, "stale_generation");
        let lease = StateWriteFacts::from_value(&json!({
            "cp_require_lease": true, "cp_lock_holder": "me", "cp_lock_row_holder": "other",
            "cp_lock_expires_at": 1_700_000_400.0, "now": 1_700_000_100.0,
            "cp_messages": [{"role": "user"}],
        }));
        assert_eq!(compress_publish_decision(&lease).refusal, "lease_lost");
    }

    #[test]
    fn sentinel_encoding_roundtrip_and_double_encode() {
        let list = json!([{"type": "text", "text": "hi"}]);
        let facts = StateWriteFacts::from_value(&json!({"ma_content": list}));
        assert_eq!(
            message_append_decision(&facts).encoded_content.as_deref(),
            Some("\u{0}json:[{\"type\": \"text\", \"text\": \"hi\"}]")
        );
        let sneaky = StateWriteFacts::from_value(&json!({"ma_content": "\u{0}json:smuggle"}));
        let encoded = message_append_decision(&sneaky).encoded_content.unwrap();
        assert_ne!(encoded, "\u{0}json:smuggle");
        assert!(encoded.starts_with("\u{0}json:\"\\u0000json:"));
    }

    #[test]
    fn prompt_refresh_invalidation_targets_only_stored_prompts() {
        let facts = StateWriteFacts::from_value(&json!({
            "ri_requested": 4, "ri_applied": 2, "ri_session_ids": ["a", "b"],
        }));
        let verdict = refresh_invalidate_decision(&facts);
        assert!(verdict.rebuild);
        assert_eq!(verdict.rewrite_sessions, vec!["a", "b"]);
        assert_eq!(
            verdict.rewrite_columns,
            vec![
                "system_prompt",
                "system_prompt_hash",
                "model_config.prompt_refresh_epoch"
            ]
        );
    }
}
