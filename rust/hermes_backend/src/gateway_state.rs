//! Gateway **in-memory session registry** pure decisions (Phase 3).
//!
//! The plan names an in-memory session/message counter + projection core. The real Python
//! fact-derivations live in a handful of `tui_gateway` seams, all mirrored here over
//! *injected* facts:
//!
//! * [`mint_decision`] — `tui_gateway/session_registry.py::_new_session_key` /
//!   `_MINTED_SESSION_KEY_RE` / `_is_server_minted_key` / `_any_live_session_claims_key`
//!   and `methods_session.py::_new_runtime_ids`. The stored id is `<stamp>_<hex6>`, the
//!   runtime id is 8 hex chars; a minted-but-never-persisted target is materialized only
//!   when it is well-formed, not found, not lazy and unclaimed by any live runtime.
//! * [`idem_decision`] — `methods_session.py::_create_session` idempotency gate (TTL and
//!   live-record membership injected).
//! * [`create_decision`] — the same handler's stored/resolved id and revision semantics:
//!   `resolved_id` is the compression tip or the stored id; `revision` bumps on mutation;
//!   seed rows are coerced by `session_history.py::_coerce_seed_history` (only
//!   `user`/`assistant`/`system`, `display_kind="hidden"` never reaches the wire).
//! * [`info_decision`] / [`list_decision`] / [`recent_decision`] —
//!   `methods_session.py::_session_row_summary` and `session.list` / `most_recent`:
//!   most-recent-first ordering with a real source deny-list and hidden/archived filtering.
//! * [`append_decision`] — `prompt_turn.py::_commit_turn_history`: the user row lands at
//!   submit (bumping `history_version`), the assistant row at commit; a mid-turn gateway
//!   pivot marker may be merged, any other desync refuses the commit with a warning.
//!
//! This is a decision core only. It never opens a store, mints real randomness, reads a
//! clock, env var, config or filesystem, binds a profile scope, or writes to `~/.hermes`.
//! Fixtures: `migration/fixtures/gateway_state.json` (generator
//! `migration/gen_gateway_state_fixtures.py`).

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Sources hidden from every human picker (`persistence.conversation.sessions.py`).
pub const DENIED_SOURCES: [&str; 3] = ["kanban", "tool", "oneshot"];

/// `session.most_recent` additionally skips token-accounting guard placeholders.
const AUTO_RESUME_DENIED_EXTRA: &str = "unknown";

/// Server-minted stored key shape: `^\d{8}_\d{6}_[0-9a-f]{6}$` (22 chars).
const MINTED_KEY_LEN: usize = 22;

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

fn opt_s(raw: &Value, key: &str) -> Option<String> {
    raw.get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn opt_nullable_s(raw: &Value, key: &str) -> Option<String> {
    raw.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn opt_i64(raw: &Value, key: &str) -> Option<i64> {
    raw.get(key).and_then(Value::as_i64)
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

fn non_empty(value: &str) -> Option<String> {
    if value.is_empty() {
        None
    } else {
        Some(value.to_owned())
    }
}

/// Python `_is_server_minted_key`: a fail-closed full match, no regex dependency.
fn is_server_minted(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != MINTED_KEY_LEN {
        return false;
    }
    if !bytes[..8].iter().all(|c| c.is_ascii_digit()) || bytes[8] != b'_' {
        return false;
    }
    if !bytes[9..15].iter().all(|c| c.is_ascii_digit()) || bytes[15] != b'_' {
        return false;
    }
    bytes[16..]
        .iter()
        .all(|c| c.is_ascii_digit() || (*c >= b'a' && *c <= b'f'))
}

// --------------------------------------------------------------------------- #
// Typed injected rows
// --------------------------------------------------------------------------- #

/// One injected message row. `content`/`text`/`display_kind` mirror the seed-message
/// wire shape from `tui_gateway/contracts/sessions.py::SeedMessage`; `content` is the
/// Python `item.get("content")` (None when absent) that falls back to `text`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageRow {
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub display_kind: Option<String>,
}

impl MessageRow {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            role: s(raw, "role"),
            content: opt_nullable_s(raw, "content"),
            text: opt_nullable_s(raw, "text"),
            display_kind: opt_nullable_s(raw, "display_kind"),
        }
    }

    /// `session_history._wire_messages`: hidden rows are excluded and the display text
    /// prefers `text` over `content`.
    fn wire_text(&self) -> String {
        self.text
            .clone()
            .or_else(|| self.content.clone())
            .unwrap_or_default()
    }

    fn to_wire(&self) -> Value {
        json!({"role": self.role.clone(), "text": self.wire_text()})
    }
}

/// One injected session row. The public fields serialize in the exact
/// `_session_row_summary` order; the trailing fields are filtering inputs only and are
/// never put on the wire.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionRow {
    #[serde(default)]
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_id: Option<String>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub preview: String,
    #[serde(default)]
    pub started_at: f64,
    #[serde(default)]
    pub message_count: i64,
    #[serde(default)]
    pub source: String,
    #[serde(default, rename = "_lineage_root_id")]
    pub lineage_root_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_message_count: Option<i64>,
    #[serde(skip)]
    pub last_active: f64,
    #[serde(skip)]
    pub hidden: bool,
    #[serde(skip)]
    pub archived: bool,
    #[serde(skip)]
    pub closed: bool,
    #[serde(skip)]
    pub lineage_ids: Vec<String>,
}

impl SessionRow {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            id: s(raw, "id"),
            resolved_id: opt_s(raw, "resolved_id"),
            title: s(raw, "title"),
            preview: s(raw, "preview"),
            started_at: f64v(raw, "started_at"),
            message_count: i64v(raw, "message_count"),
            source: s(raw, "source"),
            lineage_root_id: opt_nullable_s(raw, "_lineage_root_id"),
            live_message_count: opt_i64(raw, "live_message_count"),
            last_active: f64v(raw, "last_active"),
            hidden: b(raw, "hidden"),
            archived: b(raw, "archived"),
            closed: b(raw, "closed"),
            lineage_ids: strings(raw, "_lineage_ids"),
        }
    }

    /// The recency key of `SessionOrder.LAST_ACTIVE`: `last_active or started_at`.
    fn recency(&self) -> f64 {
        if self.last_active != 0.0 {
            self.last_active
        } else {
            self.started_at
        }
    }
}

/// Project a stored (+ tip) row into the compact listing shape. `resolved_id` and
/// `live_message_count` are omitted when absent, exactly like the Python `**({} if ...)`
/// expansions in `_session_row_summary`.
fn project_row(
    row: &SessionRow,
    tip: &SessionRow,
    resolved_id: Option<String>,
    live_message_count: Option<i64>,
) -> SessionRow {
    SessionRow {
        id: row.id.clone(),
        resolved_id,
        title: row.title.clone(),
        preview: tip.preview.clone(),
        started_at: tip.started_at,
        message_count: tip.message_count,
        source: row.source.clone(),
        lineage_root_id: row.lineage_root_id.clone(),
        live_message_count,
        ..SessionRow::default()
    }
}

// --------------------------------------------------------------------------- #
// Typed injected facts (one bundle; no field is derived from the environment)
// --------------------------------------------------------------------------- #

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionStateFacts {
    // mint / validation
    #[serde(default)]
    pub stamp: String,
    #[serde(default)]
    pub stored_hex: String,
    #[serde(default)]
    pub runtime_hex: String,
    #[serde(default)]
    pub seed_messages: Vec<MessageRow>,
    // idempotency
    #[serde(default)]
    pub idem_key: String,
    #[serde(default)]
    pub idem_sid: String,
    #[serde(default)]
    pub idem_stored_id: String,
    #[serde(default)]
    pub idem_session_live: bool,
    #[serde(default)]
    pub idem_age: f64,
    #[serde(default)]
    pub idem_ttl: f64,
    // resume validation
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub found: bool,
    #[serde(default)]
    pub lazy: bool,
    #[serde(default)]
    pub live_claims_target: bool,
    #[serde(default)]
    pub tip_id: String,
    #[serde(default)]
    pub revision: i64,
    #[serde(default)]
    pub mutated: bool,
    // create / seed
    #[serde(default)]
    pub copy_parent_history: bool,
    #[serde(default)]
    pub parent_session_id: String,
    #[serde(default)]
    pub parent_history: Vec<MessageRow>,
    #[serde(default)]
    pub explicit_cwd: bool,
    #[serde(default)]
    pub remote_cwd: String,
    // info projection
    #[serde(default)]
    pub row: SessionRow,
    #[serde(default)]
    pub tip_row: SessionRow,
    #[serde(default)]
    pub live_message_count: Option<i64>,
    // message append
    #[serde(default)]
    pub before_messages: Vec<MessageRow>,
    #[serde(default)]
    pub history_version: i64,
    #[serde(default)]
    pub current_version: i64,
    #[serde(default)]
    pub user_text: String,
    #[serde(default)]
    pub assistant_text: String,
    #[serde(default)]
    pub user_display_kind: String,
    #[serde(default)]
    pub assistant_display_kind: String,
    #[serde(default)]
    pub seq: i64,
    #[serde(default)]
    pub events_emitted: i64,
    #[serde(default)]
    pub pivot_marker_only: bool,
    // list / recent
    #[serde(default)]
    pub rows: Vec<SessionRow>,
    #[serde(default)]
    pub include_hidden: bool,
    #[serde(default)]
    pub limit: i64,
    #[serde(default)]
    pub order: String,
    #[serde(default)]
    pub include_subagents: bool,
}

impl SessionStateFacts {
    pub fn from_value(raw: &Value) -> Self {
        let null = Value::Null;
        fn messages(raw: &Value, key: &str) -> Vec<MessageRow> {
            rows_of(raw, key)
                .iter()
                .map(MessageRow::from_value)
                .collect()
        }
        fn session_rows(raw: &Value, key: &str) -> Vec<SessionRow> {
            rows_of(raw, key)
                .iter()
                .map(SessionRow::from_value)
                .collect()
        }
        Self {
            stamp: s(raw, "stamp"),
            stored_hex: s(raw, "stored_hex"),
            runtime_hex: s(raw, "runtime_hex"),
            seed_messages: messages(raw, "seed_messages"),
            idem_key: s(raw, "idem_key"),
            idem_sid: s(raw, "idem_sid"),
            idem_stored_id: s(raw, "idem_stored_id"),
            idem_session_live: b(raw, "idem_session_live"),
            idem_age: f64v(raw, "idem_age"),
            idem_ttl: f64v(raw, "idem_ttl"),
            target: s(raw, "target"),
            found: b(raw, "found"),
            lazy: b(raw, "lazy"),
            live_claims_target: b(raw, "live_claims_target"),
            tip_id: s(raw, "tip_id"),
            revision: i64v(raw, "revision"),
            mutated: b(raw, "mutated"),
            copy_parent_history: b(raw, "copy_parent_history"),
            parent_session_id: s(raw, "parent_session_id"),
            parent_history: messages(raw, "parent_history"),
            explicit_cwd: b(raw, "explicit_cwd"),
            remote_cwd: s(raw, "remote_cwd"),
            row: SessionRow::from_value(raw.get("row").unwrap_or(&null)),
            tip_row: SessionRow::from_value(raw.get("tip_row").unwrap_or(&null)),
            live_message_count: opt_i64(raw, "live_message_count"),
            before_messages: messages(raw, "before_messages"),
            history_version: i64v(raw, "history_version"),
            current_version: i64v(raw, "current_version"),
            user_text: s(raw, "user_text"),
            assistant_text: s(raw, "assistant_text"),
            user_display_kind: s(raw, "user_display_kind"),
            assistant_display_kind: s(raw, "assistant_display_kind"),
            seq: i64v(raw, "seq"),
            events_emitted: i64v(raw, "events_emitted"),
            pivot_marker_only: b(raw, "pivot_marker_only"),
            rows: session_rows(raw, "rows"),
            include_hidden: b(raw, "include_hidden"),
            limit: i64v(raw, "limit"),
            order: s(raw, "order"),
            include_subagents: b(raw, "include_subagents"),
        }
    }
}

// --------------------------------------------------------------------------- #
// Typed verdicts (`kind` is the serde internal tag, field order == Python dict order)
// --------------------------------------------------------------------------- #

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionMintVerdict {
    pub session_id: String,
    pub stored_session_id: String,
    pub minted_key_valid: bool,
    pub is_server_minted: bool,
    pub materialize: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionIdemVerdict {
    pub reuse: bool,
    pub expired: bool,
    pub session_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionCreateVerdict {
    pub session_id: String,
    pub stored_session_id: String,
    pub resolved_id: String,
    pub revision: i64,
    pub message_count: usize,
    pub messages: Vec<Value>,
    pub idempotent_reuse: bool,
    pub persist_row: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TurnAppendVerdict {
    pub appended: Vec<MessageRow>,
    pub history_version_after: i64,
    pub message_count_after: i64,
    pub seq_after: i64,
    pub committed: bool,
    pub warning: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SessionStateVerdict {
    Mint(SessionMintVerdict),
    Idem(SessionIdemVerdict),
    Create(SessionCreateVerdict),
    Info(SessionRow),
    Append(TurnAppendVerdict),
    List { sessions: Vec<SessionRow> },
    Recent { session: Option<SessionRow> },
}

// --------------------------------------------------------------------------- #
// Pure decisions
// --------------------------------------------------------------------------- #

/// Stored/runtime id minting and the fail-closed minted-key materialization gate.
pub fn mint_decision(facts: &SessionStateFacts) -> SessionMintVerdict {
    let stored = format!("{}_{}", facts.stamp, facts.stored_hex);
    SessionMintVerdict {
        session_id: facts.runtime_hex.clone(),
        minted_key_valid: is_server_minted(&stored),
        is_server_minted: is_server_minted(&facts.target),
        materialize: !facts.found
            && !facts.lazy
            && is_server_minted(&facts.target)
            && !facts.live_claims_target,
        stored_session_id: stored,
    }
}

/// `session.create` idempotency: a fresh-enough key with a live session reuses it.
pub fn idem_decision(facts: &SessionStateFacts) -> SessionIdemVerdict {
    let expired = facts.idem_age > facts.idem_ttl;
    let reuse = !facts.idem_key.is_empty()
        && !expired
        && !facts.idem_sid.is_empty()
        && facts.idem_session_live;
    SessionIdemVerdict {
        reuse,
        expired,
        session_id: if reuse {
            facts.idem_sid.clone()
        } else {
            String::new()
        },
    }
}

/// `_coerce_seed_history`: only the three seed roles, `display_kind="hidden"` retained
/// on the stored row but stripped from the wire projection below.
fn coerce_seed(rows: &[MessageRow]) -> Vec<MessageRow> {
    let mut out = Vec::new();
    for item in rows {
        if !matches!(item.role.as_str(), "user" | "assistant" | "system") {
            continue;
        }
        let content = match &item.content {
            Some(text) => text.clone(),
            None => item.text.clone().unwrap_or_default(),
        };
        if content.trim().is_empty() {
            continue;
        }
        out.push(MessageRow {
            role: item.role.clone(),
            content: Some(content),
            text: None,
            display_kind: if item.display_kind.as_deref() == Some("hidden") {
                Some("hidden".to_owned())
            } else {
                None
            },
        });
    }
    out
}

fn wire_messages(rows: &[MessageRow]) -> Vec<Value> {
    rows.iter()
        .filter(|row| row.display_kind.as_deref() != Some("hidden"))
        .map(MessageRow::to_wire)
        .collect()
}

/// `session.create` stored/resolved id, revision and seed projection.
pub fn create_decision(facts: &SessionStateFacts) -> SessionCreateVerdict {
    let idem = idem_decision(facts);
    let minted = mint_decision(facts);
    let (session_id, stored_session_id, seeds) = if idem.reuse {
        (
            idem.session_id.clone(),
            facts.idem_stored_id.clone(),
            coerce_seed(&facts.seed_messages),
        )
    } else {
        let source = if facts.copy_parent_history {
            &facts.parent_history
        } else {
            &facts.seed_messages
        };
        (
            minted.session_id.clone(),
            minted.stored_session_id.clone(),
            coerce_seed(source),
        )
    };
    let messages = wire_messages(&seeds);
    SessionCreateVerdict {
        session_id,
        stored_session_id: stored_session_id.clone(),
        resolved_id: if facts.tip_id.is_empty() {
            stored_session_id
        } else {
            facts.tip_id.clone()
        },
        revision: if facts.mutated {
            facts.revision + 1
        } else {
            facts.revision
        },
        message_count: messages.len(),
        messages,
        idempotent_reuse: idem.reuse,
        persist_row: !seeds.is_empty() || (facts.explicit_cwd && !facts.remote_cwd.is_empty()),
        error: if facts.copy_parent_history && facts.parent_session_id.is_empty() {
            Some("4008: parent_session_id is required when copying parent history".to_owned())
        } else {
            None
        },
    }
}

/// `session.info` projection of an injected stored + tip row.
pub fn info_decision(facts: &SessionStateFacts) -> SessionStateVerdict {
    SessionStateVerdict::Info(project_row(
        &facts.row,
        &facts.tip_row,
        non_empty(&facts.tip_id),
        facts.live_message_count,
    ))
}

/// One turn's appends and counters: user row at submit, assistant row at commit.
pub fn append_decision(facts: &SessionStateFacts) -> TurnAppendVerdict {
    let mut appended = vec![MessageRow {
        role: "user".to_owned(),
        content: Some(facts.user_text.clone()),
        text: None,
        display_kind: non_empty(&facts.user_display_kind),
    }];
    let expected = facts.history_version + 1; // the user row bumps history_version at submit
    let committed = facts.current_version == expected || facts.pivot_marker_only;
    let (history_version_after, warning) = if committed {
        if !facts.assistant_text.is_empty() {
            appended.push(MessageRow {
                role: "assistant".to_owned(),
                content: Some(facts.assistant_text.clone()),
                text: None,
                display_kind: non_empty(&facts.assistant_display_kind),
            });
        }
        (facts.current_version + 1, None)
    } else {
        (
            facts.current_version,
            Some(
                "History changed during this turn — the response above is visible but not written to session history"
                    .to_owned(),
            ),
        )
    };
    TurnAppendVerdict {
        message_count_after: facts.before_messages.len() as i64 + appended.len() as i64,
        appended,
        seq_after: facts.seq + facts.events_emitted,
        history_version_after,
        committed,
        warning,
    }
}

/// The shared deterministic ordering + filtering of `_listing_rows` / `session.list`.
fn ordered_rows(facts: &SessionStateFacts) -> Vec<SessionRow> {
    let mut kept: Vec<SessionRow> = facts
        .rows
        .iter()
        .filter(|row| {
            let source = row.source.trim().to_lowercase();
            if DENIED_SOURCES.contains(&source.as_str()) && !facts.include_subagents {
                return false;
            }
            if !facts.include_hidden && (row.hidden || row.archived) {
                return false;
            }
            !row.closed
        })
        .cloned()
        .collect();
    let by_started = facts.order == "started_at";
    kept.sort_by(|a, b| {
        let ka = if by_started {
            a.started_at
        } else {
            a.recency()
        };
        let kb = if by_started {
            b.started_at
        } else {
            b.recency()
        };
        kb.partial_cmp(&ka).unwrap_or(Ordering::Equal)
    }); // stable: equal keys keep the injected order, like Python's list.sort
    kept.truncate(facts.limit.max(0) as usize);
    kept
}

pub fn list_decision(facts: &SessionStateFacts) -> SessionStateVerdict {
    let sessions = ordered_rows(facts)
        .iter()
        .map(|row| project_row(row, row, row.resolved_id.clone(), row.live_message_count))
        .collect();
    SessionStateVerdict::List { sessions }
}

/// `session.most_recent`: human-facing feed plus the `source='unknown'` guard.
pub fn recent_decision(facts: &SessionStateFacts) -> SessionStateVerdict {
    let picked = ordered_rows(facts)
        .into_iter()
        .find(|row| row.source.trim().to_lowercase() != AUTO_RESUME_DENIED_EXTRA);
    let session = picked
        .as_ref()
        .map(|row| project_row(row, row, row.resolved_id.clone(), row.live_message_count));
    SessionStateVerdict::Recent { session }
}

/// One kind → one verdict. `None` for an unknown kind (the caller rejects it).
pub fn decide(facts: &SessionStateFacts, kind: &str) -> Option<SessionStateVerdict> {
    match kind {
        "mint" => Some(SessionStateVerdict::Mint(mint_decision(facts))),
        "idem" => Some(SessionStateVerdict::Idem(idem_decision(facts))),
        "create" => Some(SessionStateVerdict::Create(create_decision(facts))),
        "info" => Some(info_decision(facts)),
        "append" => Some(SessionStateVerdict::Append(append_decision(facts))),
        "list" => Some(list_decision(facts)),
        "recent" => Some(recent_decision(facts)),
        _ => None,
    }
}
