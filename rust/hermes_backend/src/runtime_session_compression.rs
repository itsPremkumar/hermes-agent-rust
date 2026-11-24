//! F8 runtime session compression — pure worker-compression gating decisions.
//!
//! PARTIAL by design: this module freezes only the pure decision surface of
//! `agent/runtime_session_compression.py`. It never touches a session store, a
//! lease, a turn fence, the filesystem, the environment, a clock, the network
//! or an LLM: every observation is an injected [`SessionCompressionFacts`]
//! value and every message is an opaque JSON value.
//!
//! Honest mapping to the real Python helpers (the Rust names are *not* Python APIs):
//! * [`handoff_rows`] mirrors the module's ONE real pure def `_handoff_rows`:
//!   dict messages are projected onto the owner's closed handoff field set,
//!   non-dict messages pass through unchanged. The field set comes from the
//!   real `persistence.workers.vocabulary::HANDOFF_MESSAGE_FIELDS` and is
//!   injected as `handoff_fields` (nothing is imported from Python here).
//! * [`session_access`] mirrors the permission gate inside `get_session`: a
//!   read is allowed for the scope's own session or any injected readable id,
//!   otherwise Python raises `WorkerPersistenceError('permission_denied')`.
//!   The lineage read that produces `readable_ids` is an injected fact.
//! * [`receipt_journal`] mirrors `_compression_receipt_journal`: no assignment
//!   passes the candidate through; an assignment whose parent is not the
//!   worker's own session raises `outbox_scope_mismatch`; a matching parent
//!   rebuilds the candidate scope with the assigned session id (the verdict is
//!   `Redirected`, and `scope_session_id` is the rebuilt id). An empty Python
//!   assignment dict is modelled as `None` (falsy) at the call site.
//! * [`clamp_nonnegative_int`] mirrors the decision core of
//!   `set_compression_fallback_streak` / `set_compression_ineffective_count`
//!   (`max(0, int(raw))`); a failed `int()` is reported as `None` instead of an
//!   exception, so no caller has to panic on bad injected data.
//! * [`clamp_recovery_deadline`] mirrors `set_compression_recovery_deadline`:
//!   `max(0.0, float(raw or 0.0))` with an invalid float falling back to `0.0`,
//!   then `value or None` (a zero deadline is reported as `None`).
//! * [`carried_rows`], [`dict_rows_or_none`] and [`cas_rows`] mirror the inline
//!   projections of `archive_and_compact`: carried/unresolved rows keep every
//!   dict key; CAS rows keep only handoff fields plus `_db_persisted` (the
//!   marker its compare-and-swap reads). Row annotations, the lease and the
//!   archive write itself stay Python-owned.
//!
//! Fixtures: `migration/gen_runtime_session_compression_fixtures.py`;
//! replay: `rust/hermes_backend/tests/runtime_session_compression_parity.rs`.

#![forbid(unsafe_code)]

use serde_json::{Map, Value};

/// An opaque Python value fed to the numeric normalizers. `int()` / `float()`
/// conversion is reproduced here from this tagged form; no host value is read.
#[derive(Debug, Clone, PartialEq)]
pub enum RawValue {
    Int(i64),
    Float(f64),
    Bool(bool),
    Text(String),
    Null,
}

/// Every fact the compression decisions need, supplied by the embedding host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionCompressionFacts {
    /// `self.scope['session_id']` — the worker's own session.
    pub own_session_id: String,
    /// Session id the caller asks to read (`get_session`).
    pub requested_session_id: String,
    /// Injected `_apply('compression.lineage')['readable_ids']`.
    pub readable_ids: Vec<String>,
    /// The candidate's current scope session id (before a receipt rewrite).
    pub candidate_scope_session_id: String,
    /// `worker_assignment['parent']`; `None` models no/falsy assignment.
    pub assignment_parent: Option<String>,
    /// `worker_assignment['session_id']`; `None` models no/falsy assignment.
    pub assignment_session_id: Option<String>,
}

/// Stable outcome vocabulary for the two gating decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionCompressionVerdict {
    /// `get_session` read is permitted.
    Allowed,
    /// Python raises `WorkerPersistenceError('permission_denied')`.
    PermissionDenied,
    /// No worker assignment: the receipt candidate is returned unchanged.
    PassThrough,
    /// Matching parent: the candidate scope is rebuilt with the assigned id.
    Redirected,
    /// Python raises `WorkerPersistenceError('outbox_scope_mismatch')`.
    OutboxScopeMismatch,
}

impl SessionCompressionVerdict {
    /// Stable wire name used by the parity fixtures.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::PermissionDenied => "permission_denied",
            Self::PassThrough => "pass_through",
            Self::Redirected => "redirected",
            Self::OutboxScopeMismatch => "outbox_scope_mismatch",
        }
    }
}

/// Result of the receipt-journal gate: the verdict plus the scope session id
/// the candidate carries afterwards (unchanged on pass-through/refusal).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiptOutcome {
    pub verdict: SessionCompressionVerdict,
    pub scope_session_id: String,
}

fn projects_to_handoff(key: &str, handoff_fields: &[String]) -> bool {
    handoff_fields.iter().any(|field| field == key)
}

/// Pure port of `_handoff_rows`: keep only owner-recognized keys on dict rows;
/// pass non-dict rows through. Key order is preserved, as in Python 3.7+ dicts.
pub fn handoff_rows(messages: &[Value], handoff_fields: &[String]) -> Vec<Value> {
    messages
        .iter()
        .map(|message| match message {
            Value::Object(map) => {
                let mut projected = Map::new();
                for (key, value) in map {
                    if projects_to_handoff(key, handoff_fields) {
                        projected.insert(key.clone(), value.clone());
                    }
                }
                Value::Object(projected)
            }
            other => other.clone(),
        })
        .collect()
}

/// Pure decision core of `get_session`: the scope owns its own session, or the
/// lineage read named the requested id as readable; otherwise permission denied.
pub fn session_access(facts: &SessionCompressionFacts) -> SessionCompressionVerdict {
    if facts.requested_session_id == facts.own_session_id
        || facts
            .readable_ids
            .iter()
            .any(|id| id == &facts.requested_session_id)
    {
        SessionCompressionVerdict::Allowed
    } else {
        SessionCompressionVerdict::PermissionDenied
    }
}

/// Pure decision core of `_compression_receipt_journal`.
pub fn receipt_journal(facts: &SessionCompressionFacts) -> ReceiptOutcome {
    match (&facts.assignment_parent, &facts.assignment_session_id) {
        (Some(parent), Some(assigned)) if parent == &facts.own_session_id => ReceiptOutcome {
            verdict: SessionCompressionVerdict::Redirected,
            scope_session_id: assigned.clone(),
        },
        (Some(_), _) => ReceiptOutcome {
            verdict: SessionCompressionVerdict::OutboxScopeMismatch,
            scope_session_id: facts.candidate_scope_session_id.clone(),
        },
        _ => ReceiptOutcome {
            verdict: SessionCompressionVerdict::PassThrough,
            scope_session_id: facts.candidate_scope_session_id.clone(),
        },
    }
}

// Python's `or` uses exact float-zero falsiness; this is a semantic comparison,
// not an approximate-equality check.
#[allow(clippy::float_cmp)]
fn py_truthy(raw: &RawValue) -> bool {
    match raw {
        RawValue::Int(n) => *n != 0,
        RawValue::Float(f) => *f != 0.0,
        RawValue::Bool(b) => *b,
        RawValue::Text(s) => !s.is_empty(),
        RawValue::Null => false,
    }
}

fn py_int(raw: &RawValue) -> Option<i64> {
    match raw {
        RawValue::Int(n) => Some(*n),
        RawValue::Float(f) => Some(f.trunc() as i64),
        RawValue::Bool(b) => Some(i64::from(*b)),
        RawValue::Text(s) => s.trim().parse::<i64>().ok(),
        RawValue::Null => None,
    }
}

/// `max(0, int(raw))` from the fallback-streak / ineffective-count setters.
/// A Python `ValueError` / `TypeError` from `int()` is reported as `None`.
pub fn clamp_nonnegative_int(raw: &RawValue) -> Option<i64> {
    py_int(raw).map(|n| n.max(0))
}

/// `max(0.0, float(raw or 0.0)) or None` from the recovery-deadline setter.
/// An invalid float falls back to `0.0`; a zero result becomes `None`.
#[allow(clippy::float_cmp)] // mirrors Python's `value or None` exact-zero branch
pub fn clamp_recovery_deadline(raw: &RawValue) -> Option<f64> {
    let base = if py_truthy(raw) {
        raw.clone()
    } else {
        RawValue::Float(0.0)
    };
    let parsed = match base {
        RawValue::Float(f) => Some(f),
        RawValue::Int(n) => Some(n as f64),
        RawValue::Bool(b) => Some(if b { 1.0 } else { 0.0 }),
        RawValue::Text(s) => s.trim().parse::<f64>().ok(),
        RawValue::Null => Some(0.0),
    };
    let value = parsed.unwrap_or(0.0).max(0.0);
    (value != 0.0).then_some(value)
}

fn is_dict(value: &Value) -> bool {
    matches!(value, Value::Object(_))
}

/// `carried = [dict(m) for m in carried_messages or [] if isinstance(m, dict)]`.
/// All keys survive on carried rows; only non-dicts are dropped.
pub fn carried_rows(messages: &[Value]) -> Vec<Value> {
    messages.iter().filter(|m| is_dict(m)).cloned().collect()
}

/// `unresolved = None if unresolved_held is None else [dict(m) ...]`.
pub fn dict_rows_or_none(messages: Option<&[Value]>) -> Option<Vec<Value>> {
    messages.map(carried_rows)
}

/// `held_for_cas` projection: dict rows keep handoff fields plus the
/// `_db_persisted` marker the compare-and-swap reads; `None` stays `None`.
pub fn cas_rows(messages: Option<&[Value]>, handoff_fields: &[String]) -> Option<Vec<Value>> {
    messages.map(|rows| {
        rows.iter()
            .filter_map(|message| match message {
                Value::Object(map) => {
                    let mut projected = Map::new();
                    for (key, value) in map {
                        if key == "_db_persisted" || projects_to_handoff(key, handoff_fields) {
                            projected.insert(key.clone(), value.clone());
                        }
                    }
                    Some(Value::Object(projected))
                }
                _ => None,
            })
            .collect()
    })
}
