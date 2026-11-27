//! Pure decision core for SERVER→CLIENT REQUESTS (`tui_gateway/server_requests.py`,
//! `tui_gateway/contracts/server_requests.py`, `tui_gateway/methods_session.py:2185-2199`,
//! `apps/shared/src/gateway-contract.generated.ts` `ServerRequestMap`,
//! `apps/desktop/src/app/session/hooks/use-message-stream/gateway-event/server-requests.ts`).
//!
//! The backend asks the renderer a question (`srq-<12 hex>` id) and blocks until the response frame
//! carrying the SAME id arrives. This module owns only the decisions: whether a request may be sent
//! (fail closed when the client never advertised `client.capabilities {server_requests:true}`),
//! whether a response frame settles the open request (no cross-answer), what a cancel withdraws and
//! announces, which requests a reconnect may replay (`open_requests`), batch-clarify settlement and
//! the deadline verdict. No socket, clock, env, config or store is read here — every fact (including
//! time) is injected so the Python mirror in `migration/` can replay the same cases byte-for-byte.
//!
//! Wire fact: ids are `srq-` + 12 lowercase hex chars, so they never collide with client-minted
//! integer ids and a compute-host child's requests stay distinct from its parent's.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// Python `f"srq-{uuid.uuid4().hex[:12]}"` (`server_requests.py:75`).
pub const SRQ_PREFIX: &str = "srq-";
pub const SRQ_HEX_LEN: usize = 12;
/// `tui_gateway/contracts/server_requests.py:387` `event("request.cancel", ...)`.
pub const METHOD_REQUEST_CANCEL: &str = "request.cancel";
/// `server_requests.py:131` / `apps/shared/src/json-rpc-channel.ts:100`.
pub const NOT_SHOWN_CODE: i64 = 4404;
/// `server_requests.py:132-133` (the refusal reported once every attached client declined).
pub const NOT_SHOWN_MESSAGE: &str = "No Hermes Desktop window is showing this chat, so its preview, terminal and tour are out \
     of reach. Ask the user to open this chat in the Desktop app, then retry.";
/// `RequestCancelReason` (`contracts/server_requests.py:373-379`).
pub const CANCEL_REASONS: &[&str] = &[
    "timeout",
    "interrupted",
    "shutdown",
    "resolved",
    "session_closed",
];
/// `tools/clarify_batch.py:12`.
pub const BATCH_OUTCOMES: &[&str] = &["submitted", "timed_out", "cancelled"];

// ── value helpers (all inputs are injected; nothing reads process state) ─────────────────────

fn s(raw: &Value, key: &str) -> String {
    raw.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn opt_s(raw: &Value, key: &str) -> Option<String> {
    raw.get(key).and_then(Value::as_str).map(str::to_string)
}

fn b(raw: &Value, key: &str) -> bool {
    raw.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn u64v(raw: &Value, key: &str) -> u64 {
    raw.get(key).and_then(Value::as_u64).unwrap_or(0)
}

fn f64v(raw: &Value, key: &str) -> Option<f64> {
    raw.get(key).and_then(Value::as_f64)
}

fn strings(raw: &Value, key: &str) -> Vec<String> {
    raw.get(key)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn value_or_null(raw: &Value, key: &str) -> Value {
    raw.get(key).cloned().unwrap_or(Value::Null)
}

/// A fresh map with keys in lexicographic order. `preserve_order` makes `Map` an `IndexMap`, so
/// building it sorted is what makes serialized frames/snapshots deterministic across runs.
fn sorted_object(v: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(obj) = v.as_object() else { return out };
    let mut keys: Vec<&String> = obj.keys().collect();
    keys.sort();
    for key in keys {
        let _ = out.insert(key.clone(), obj[key].clone());
    }
    out
}

fn outcome_or(value: Option<&str>, default: &str) -> String {
    match value {
        Some(v) if BATCH_OUTCOMES.contains(&v) => v.to_string(),
        _ => default.to_string(),
    }
}

// ── shared wire facts / statuses ────────────────────────────────────────────────────────────

/// Lifecycle of one request. Settlement always pops the request first, so only `Open` may answer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestStatus {
    #[default]
    Open,
    Answered,
    Cancelled,
    Expired,
}

impl RequestStatus {
    fn parse(raw: &str) -> Self {
        match raw {
            "answered" => Self::Answered,
            "cancelled" => Self::Cancelled,
            "expired" => Self::Expired,
            _ => Self::Open,
        }
    }
}

/// One request as held by the listener. `created_seq` is an injected monotonic stand-in for
/// `time.time()`; `writing` models the publish→write gap where a cancel parks its reason instead of
/// emitting `request.cancel` immediately (`server_requests.py:194-205, 382-390`).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ServerRequestRecord {
    pub id: String,
    pub method: String,
    pub sid: String,
    pub status: RequestStatus,
    /// Params as sent on the frame, including `session_id`.
    pub params: Value,
    /// Empty = unpinned (`send()` without `transport=`); otherwise the sole answering socket.
    pub pinned_transport: String,
    /// Non-empty for batch clarify — the questions still being locked.
    pub qids: Vec<String>,
    /// Answers locked early via `clarify.lock` (`null` = skipped).
    pub locked: Value,
    pub writing: bool,
    pub created_seq: u64,
}

impl ServerRequestRecord {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            id: s(raw, "id"),
            method: s(raw, "method"),
            sid: s(raw, "sid"),
            status: RequestStatus::parse(&s(raw, "status")),
            params: value_or_null(raw, "params"),
            pinned_transport: s(raw, "pinned_transport"),
            qids: strings(raw, "qids"),
            locked: value_or_null(raw, "locked"),
            writing: b(raw, "writing"),
            created_seq: u64v(raw, "created_seq"),
        }
    }
}

fn records(raw: &Value, key: &str) -> Vec<ServerRequestRecord> {
    raw.get(key)
        .and_then(Value::as_array)
        .map(|a| a.iter().map(ServerRequestRecord::from_value).collect())
        .unwrap_or_default()
}

/// Deterministic order: creation sequence, then id (ids are unique random hex, but a tie is
/// impossible in production and harmless here). Matches `sorted(..., key=created_at)` in Python.
fn ordered(mut items: Vec<&ServerRequestRecord>) -> Vec<&ServerRequestRecord> {
    items.sort_by(|a, b| {
        a.created_seq
            .cmp(&b.created_seq)
            .then_with(|| a.id.cmp(&b.id))
    });
    items
}

// ── request id ──────────────────────────────────────────────────────────────────────────────

/// True for `srq-` followed by exactly 12 lowercase hex characters (`uuid4().hex[:12]`).
pub fn is_request_id(id: &str) -> bool {
    let Some(rest) = id.strip_prefix(SRQ_PREFIX) else {
        return false;
    };
    rest.len() == SRQ_HEX_LEN
        && rest
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct RequestIdFacts {
    #[serde(default)]
    pub id: String,
}

impl RequestIdFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self { id: s(raw, "id") }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct RequestIdVerdict {
    pub valid: bool,
}

pub fn request_id_verdict(facts: &RequestIdFacts) -> RequestIdVerdict {
    RequestIdVerdict {
        valid: is_request_id(&facts.id),
    }
}

// ── may_send (capability gate, fail closed) ─────────────────────────────────────────────────

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct MaySendFacts {
    #[serde(default)]
    pub request_id: String,
    #[serde(default)]
    pub method: String,
    #[serde(default)]
    pub sid: String,
    #[serde(default)]
    pub params: Value,
    /// Client sent `client.capabilities {server_requests: true}` on this connection.
    #[serde(default)]
    pub client_capable: bool,
    /// `session_transports::_session_client_answers_requests(sid)` from `bind_sinks`.
    #[serde(default)]
    pub session_answerable: bool,
    /// `send(transport=...)`: an RPC handler calling back into its own caller's window. This
    /// bypasses both gates in Python (`if transport is None and _unanswerable(...)`).
    #[serde(default)]
    pub transport_pinned: bool,
    #[serde(default)]
    pub created_seq: u64,
}

impl MaySendFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            request_id: s(raw, "request_id"),
            method: s(raw, "method"),
            sid: s(raw, "sid"),
            params: value_or_null(raw, "params"),
            client_capable: b(raw, "client_capable"),
            session_answerable: b(raw, "session_answerable"),
            transport_pinned: b(raw, "transport_pinned"),
            created_seq: u64v(raw, "created_seq"),
        }
    }
}

/// Why a frame was NOT written. `incapable` is the older-build case: writing it would stall the
/// agent for the full deadline (clarify is 300 s) because the client drops the frame silently.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailReason {
    Incapable,
    SessionUnanswerable,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SendDecision {
    Send { frame: Value },
    FailClosed { reason: FailReason },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MaySendVerdict {
    pub decision: SendDecision,
}

/// `ServerRequest.frame()` (`server_requests.py:96-98`). `session_id` is first, the rest sorted, so
/// the wire bytes are reproducible from injected facts alone.
pub fn request_frame(request_id: &str, method: &str, sid: &str, params: &Value) -> Value {
    let mut wire_params = Map::new();
    let _ = wire_params.insert("session_id".to_string(), Value::String(sid.to_string()));
    for (key, value) in sorted_object(params) {
        let _ = wire_params.insert(key, value);
    }
    json!({
        "jsonrpc": "2.0",
        "id": request_id,
        "method": method,
        "params": Value::Object(wire_params),
    })
}

/// Fail-closed gate. Pinned requests bypass the capability check; every unpinned request needs
/// BOTH the connection advertisement and the session's answerability.
pub fn may_send(facts: &MaySendFacts) -> MaySendVerdict {
    let decision = if facts.transport_pinned {
        SendDecision::Send {
            frame: request_frame(&facts.request_id, &facts.method, &facts.sid, &facts.params),
        }
    } else if !facts.client_capable {
        SendDecision::FailClosed {
            reason: FailReason::Incapable,
        }
    } else if !facts.session_answerable {
        SendDecision::FailClosed {
            reason: FailReason::SessionUnanswerable,
        }
    } else {
        SendDecision::Send {
            frame: request_frame(&facts.request_id, &facts.method, &facts.sid, &facts.params),
        }
    };
    MaySendVerdict { decision }
}

// ── replay eligibility & snapshot ───────────────────────────────────────────────────────────

/// `can_replay_request` (`server_requests.py:113-115`): a live vault script is discarded after
/// dispatch and never lands in a reconnect snapshot.
pub fn can_replay(method: &str, params: &Value) -> bool {
    !(method == "preview.act" && params.get("action").and_then(Value::as_str) == Some("vault"))
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ReplayableFacts {
    #[serde(default)]
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

impl ReplayableFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            method: s(raw, "method"),
            params: value_or_null(raw, "params"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ReplayableVerdict {
    pub replayable: bool,
}

pub fn replayable_verdict(facts: &ReplayableFacts) -> ReplayableVerdict {
    ReplayableVerdict {
        replayable: can_replay(&facts.method, &facts.params),
    }
}

/// `ServerRequest.snapshot()` (`server_requests.py:100-106`): the frame params plus locked batch
/// answers so a reconnecting client restores its ✓ state. No secret-bearing vault expression.
pub fn request_snapshot(req: &ServerRequestRecord) -> Value {
    let mut params = Map::new();
    let _ = params.insert("session_id".to_string(), Value::String(req.sid.clone()));
    for (key, value) in sorted_object(&req.params) {
        let _ = params.insert(key, value);
    }
    if req.locked.as_object().is_some_and(|o| !o.is_empty()) {
        let _ = params.insert(
            "answers".to_string(),
            Value::Object(sorted_object(&req.locked)),
        );
    }
    json!({"id": req.id, "method": req.method, "params": Value::Object(params)})
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct OpenRequestsFacts {
    #[serde(default)]
    pub requests: Vec<ServerRequestRecord>,
    #[serde(default)]
    pub sid: String,
}

impl OpenRequestsFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            requests: records(raw, "requests"),
            sid: s(raw, "sid"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OpenRequestsVerdict {
    pub entries: Vec<Value>,
}

/// `open_requests(sid)` (`server_requests.py:394-399`): replayable, unanswered, oldest first.
pub fn open_requests(facts: &OpenRequestsFacts) -> OpenRequestsVerdict {
    let selected = ordered(
        facts
            .requests
            .iter()
            .filter(|r| {
                r.status == RequestStatus::Open
                    && r.sid == facts.sid
                    && can_replay(&r.method, &r.params)
            })
            .collect(),
    );
    OpenRequestsVerdict {
        entries: selected.into_iter().map(request_snapshot).collect(),
    }
}

// ── batch clarify settlement ────────────────────────────────────────────────────────────────

/// `tools/clarify_batch.py::settle_batch` — one rule shared by the sidecar and the session owner.
/// `ended` is `submitted`/`timed_out`/`cancelled`; otherwise the closing frame's `answers` overlay
/// the locks (frame wins per question) and its known `outcome` is kept (else `submitted`). A frame
/// without an `answers` dict (Ink Esc / Desktop Skip / error) is a cancel-all with locks intact.
pub fn settle_batch(locked: &Value, frame_result: &Value, ended: Option<&str>) -> Value {
    if let Some(ended) = ended {
        return json!({
            "answers": Value::Object(sorted_object(locked)),
            "outcome": outcome_or(Some(ended), "cancelled"),
        });
    }
    if let Some(answers) = frame_result.get("answers").and_then(Value::as_object) {
        let mut out = sorted_object(frame_result);
        let mut merged = sorted_object(locked);
        for (key, value) in answers {
            let _ = merged.insert(key.clone(), value.clone());
        }
        let _ = out.insert("answers".to_string(), Value::Object(merged));
        let _ = out.insert(
            "outcome".to_string(),
            Value::String(outcome_or(
                frame_result.get("outcome").and_then(Value::as_str),
                "submitted",
            )),
        );
        return Value::Object(out);
    }
    json!({
        "answers": Value::Object(sorted_object(locked)),
        "outcome": "cancelled",
    })
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SettleBatchFacts {
    #[serde(default)]
    pub locked: Value,
    #[serde(default)]
    pub frame_result: Value,
    #[serde(default)]
    pub ended: Option<String>,
}

impl SettleBatchFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            locked: value_or_null(raw, "locked"),
            frame_result: value_or_null(raw, "frame_result"),
            ended: opt_s(raw, "ended"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BatchVerdict {
    pub result: Value,
}

pub fn settle_batch_verdict(facts: &SettleBatchFacts) -> BatchVerdict {
    BatchVerdict {
        result: settle_batch(&facts.locked, &facts.frame_result, facts.ended.as_deref()),
    }
}

// ── match_reply (id correlation, no cross-answer) ───────────────────────────────────────────

/// `is_response_frame` (`server_requests.py:428-430`): an `id` and a `result`/`error` member, no
/// `method`. Notification frames carrying an id are never answers.
pub fn is_response_frame(frame: &Value) -> bool {
    frame.is_object()
        && frame.get("method").is_none()
        && frame.get("id").is_some()
        && (frame.get("result").is_some() || frame.get("error").is_some())
}

fn not_shown(frame: &Value) -> bool {
    frame
        .get("error")
        .and_then(Value::as_object)
        .and_then(|e| e.get("code"))
        .and_then(Value::as_i64)
        == Some(NOT_SHOWN_CODE)
}

/// The one-shot refusal after every answering client declined (`server_requests.py:294`):
/// `{"value": json.dumps({"success": False, "error": NOT_SHOWN_MESSAGE})}`.
fn all_declined_result() -> Value {
    json!({"value": format!("{{\"success\": false, \"error\": \"{}\"}}", NOT_SHOWN_MESSAGE)})
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct MatchReplyFacts {
    /// The client's raw JSON-RPC response frame.
    #[serde(default)]
    pub frame: Value,
    /// The record currently held under the frame's id, or `None` when nothing is waiting.
    #[serde(default)]
    pub open_request: Option<ServerRequestRecord>,
    /// Socket the frame arrived on (`""` = no transport).
    #[serde(default)]
    pub frame_transport: String,
    /// `_clients(sid)`: attached transports that answer server→client requests.
    #[serde(default)]
    pub answerable_clients: Vec<String>,
    /// Those that already answered `NOT_SHOWN_CODE` for this request.
    #[serde(default)]
    pub declined_clients: Vec<String>,
}

impl MatchReplyFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            frame: value_or_null(raw, "frame"),
            open_request: raw
                .get("open_request")
                .filter(|v| v.is_object())
                .map(ServerRequestRecord::from_value),
            frame_transport: s(raw, "frame_transport"),
            answerable_clients: strings(raw, "answerable_clients"),
            declined_clients: strings(raw, "declined_clients"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DropReason {
    NotAResponse,
    NoOpenRequest,
    IdMismatch,
    ForeignTransport,
    AlreadySettled,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReplyOutcome {
    /// Dropped: the wait is untouched (another answer may still settle it).
    Dropped { reason: DropReason },
    /// Settled with a result dict (batch answers merged when `qids` is present).
    Answered { result: Value },
    /// Error frame settles as UNANSWERED: `on_result(None)`, the caller returns `None`.
    Errored { code: Option<i64>, message: String },
    /// One client declined; bystanders must not beat the owner, so the request stays open.
    DeclineRecorded,
    /// Every answering client declined: settle now with the NOT_SHOWN refusal (no deadline wait).
    AllDeclined { result: Value },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MatchReplyVerdict {
    pub outcome: ReplyOutcome,
}

/// `resolve_response` (`server_requests.py:302-345`) as a pure decision. Order of checks mirrors
/// the source so a drop never consumes the request and a settlement is single-winner.
pub fn match_reply(facts: &MatchReplyFacts) -> MatchReplyVerdict {
    let drop = |reason| MatchReplyVerdict {
        outcome: ReplyOutcome::Dropped { reason },
    };

    if !is_response_frame(&facts.frame) {
        return drop(DropReason::NotAResponse);
    }
    let Some(req) = facts.open_request.as_ref() else {
        return drop(DropReason::NoOpenRequest);
    };
    if facts.frame.get("id").and_then(Value::as_str) != Some(req.id.as_str()) {
        return drop(DropReason::IdMismatch);
    }
    if req.status != RequestStatus::Open {
        return drop(DropReason::AlreadySettled);
    }
    if !req.pinned_transport.is_empty() && req.pinned_transport != facts.frame_transport {
        return drop(DropReason::ForeignTransport);
    }

    // A decline is NOT_SHOWN_CODE on an unpinned request. It settles only when EVERY answering
    // client attached to the session has declined (a bystander window must not beat the owner).
    if not_shown(&facts.frame) && req.pinned_transport.is_empty() {
        let mut declined: BTreeSet<String> = facts.declined_clients.iter().cloned().collect();
        if !facts.frame_transport.is_empty() {
            let _ = declined.insert(facts.frame_transport.clone());
        }
        let clients: BTreeSet<String> = facts.answerable_clients.iter().cloned().collect();
        if !clients.is_empty() && clients.is_subset(&declined) {
            return MatchReplyVerdict {
                outcome: ReplyOutcome::AllDeclined {
                    result: all_declined_result(),
                },
            };
        }
        return MatchReplyVerdict {
            outcome: ReplyOutcome::DeclineRecorded,
        };
    }

    if let Some(error) = facts.frame.get("error").filter(|value| value.is_object()) {
        return MatchReplyVerdict {
            outcome: ReplyOutcome::Errored {
                code: error.get("code").and_then(Value::as_i64),
                message: s(error, "message"),
            },
        };
    }

    let mut result = match facts.frame.get("result") {
        Some(Value::Object(obj)) => obj.clone(),
        _ => Map::new(),
    };
    if !req.qids.is_empty() {
        // Early `clarify.lock` answers survive a closing frame that only carries the tail.
        result = sorted_object(&settle_batch(
            &req.locked,
            &Value::Object(result.clone()),
            None,
        ));
    }
    MatchReplyVerdict {
        outcome: ReplyOutcome::Answered {
            result: Value::Object(result),
        },
    }
}

// ── cancel verdict ──────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct CancelFacts {
    #[serde(default)]
    pub requests: Vec<ServerRequestRecord>,
    /// `None` = every request (shutdown); `Some(sid)` narrows to one session.
    #[serde(default)]
    pub sid: Option<String>,
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default)]
    pub reason: String,
}

impl CancelFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            requests: records(raw, "requests"),
            sid: opt_s(raw, "sid"),
            method: opt_s(raw, "method"),
            reason: s(raw, "reason"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CancelAction {
    pub id: String,
    pub method: String,
    /// `null` for a single prompt; `{answers, outcome: cancelled}` for a batch.
    pub result: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CancelVerdict {
    /// Withdrawn requests in deterministic order.
    pub withdrawn: Vec<CancelAction>,
    /// `request.cancel` payloads. A request cancelled in the publish→write gap parks its reason
    /// instead: its notification must follow the frame, not precede it.
    pub events: Vec<Value>,
    pub count: usize,
}

pub fn request_cancel_payload(id: &str, method: &str, reason: &str) -> Value {
    json!({"id": id, "method": method, "reason": reason})
}

/// `cancel(sid, reason, method)` (`server_requests.py:368-391`) as a pure decision.
pub fn cancel(facts: &CancelFacts) -> CancelVerdict {
    let targets = ordered(
        facts
            .requests
            .iter()
            .filter(|r| {
                r.status == RequestStatus::Open
                    && facts.sid.as_deref().is_none_or(|sid| sid == r.sid)
                    && facts.method.as_deref().is_none_or(|m| m == r.method)
            })
            .collect(),
    );
    let mut withdrawn = Vec::with_capacity(targets.len());
    let mut events = Vec::new();
    for req in targets {
        let result = if req.qids.is_empty() {
            Value::Null
        } else {
            settle_batch(&req.locked, &Value::Null, Some("cancelled"))
        };
        withdrawn.push(CancelAction {
            id: req.id.clone(),
            method: req.method.clone(),
            result,
        });
        if !req.writing {
            events.push(request_cancel_payload(&req.id, &req.method, &facts.reason));
        }
    }
    CancelVerdict {
        count: withdrawn.len(),
        withdrawn,
        events,
    }
}

// ── deadline verdict ────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct TimeoutFacts {
    /// The committed settlement under the lock, not `Event.wait()`'s return value (#112548).
    #[serde(default)]
    pub answered: bool,
    /// Injected elapsed time — no clock is read here.
    #[serde(default)]
    pub elapsed_seconds: f64,
    /// `None` = wait until answered/cancelled; `Some(0)` = return immediately.
    #[serde(default)]
    pub timeout_seconds: Option<f64>,
}

impl TimeoutFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            answered: b(raw, "answered"),
            elapsed_seconds: f64v(raw, "elapsed_seconds").unwrap_or(0.0),
            timeout_seconds: f64v(raw, "timeout_seconds"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeoutExit {
    ReturnResult,
    EmitCancelAndReturnNone,
    KeepWaiting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct TimeoutVerdict {
    pub status: RequestStatus,
    pub exit: TimeoutExit,
}

/// `send()`'s post-wait decision (`server_requests.py:236-248`): the verdict is the state committed
/// under the lock, so a response landing in the deadline→removal gap cannot double-settle.
pub fn timeout_verdict(facts: &TimeoutFacts) -> TimeoutVerdict {
    if facts.answered {
        return TimeoutVerdict {
            status: RequestStatus::Answered,
            exit: TimeoutExit::ReturnResult,
        };
    }
    if facts
        .timeout_seconds
        .is_some_and(|limit| facts.elapsed_seconds >= limit)
    {
        return TimeoutVerdict {
            status: RequestStatus::Expired,
            exit: TimeoutExit::EmitCancelAndReturnNone,
        };
    }
    TimeoutVerdict {
        status: RequestStatus::Open,
        exit: TimeoutExit::KeepWaiting,
    }
}

// ── unit tests ───────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn req(id: &str, method: &str, sid: &str, seq: u64) -> ServerRequestRecord {
        ServerRequestRecord {
            id: id.to_string(),
            method: method.to_string(),
            sid: sid.to_string(),
            params: json!({"session_id": sid}),
            created_seq: seq,
            ..ServerRequestRecord::default()
        }
    }

    #[test]
    fn request_id_shape() {
        assert!(is_request_id("srq-0123456789ab"));
        assert!(!is_request_id("srq-0123456789AB"));
        assert!(!is_request_id("srq-short"));
        assert!(!is_request_id("0123456789ab"));
    }

    #[test]
    fn incapable_client_fails_closed_without_a_frame() {
        let facts = MaySendFacts {
            request_id: "srq-000000000001".into(),
            method: "clarify".into(),
            sid: "s1".into(),
            client_capable: false,
            session_answerable: true,
            ..MaySendFacts::default()
        };
        assert_eq!(
            may_send(&facts).decision,
            SendDecision::FailClosed {
                reason: FailReason::Incapable
            }
        );
    }

    #[test]
    fn capable_session_sends_a_deterministic_frame() {
        let facts = MaySendFacts {
            request_id: "srq-000000000001".into(),
            method: "secret".into(),
            sid: "s1".into(),
            params: json!({"prompt": "key", "env_var": "API_KEY"}),
            client_capable: true,
            session_answerable: true,
            ..MaySendFacts::default()
        };
        let verdict = may_send(&facts);
        let frame = match verdict.decision {
            SendDecision::Send { frame } => frame,
            _ => panic!("expected send"),
        };
        assert_eq!(frame["params"]["session_id"], "s1");
        assert_eq!(frame["params"]["env_var"], "API_KEY");
        let keys: Vec<&str> = frame["params"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, vec!["session_id", "env_var", "prompt"]);
    }

    #[test]
    fn pinned_request_bypasses_capability_gate() {
        let facts = MaySendFacts {
            client_capable: false,
            session_answerable: false,
            transport_pinned: true,
            ..MaySendFacts::default()
        };
        assert!(matches!(
            may_send(&facts).decision,
            SendDecision::Send { .. }
        ));
    }

    #[test]
    fn a_foreign_id_never_answers_an_open_request() {
        let facts = MatchReplyFacts {
            frame: json!({
                "jsonrpc": "2.0",
                "id": "srq-ffffffffffff",
                "result": {"choice": "once"}
            }),
            open_request: Some(req("srq-000000000001", "approval", "s1", 1)),
            ..MatchReplyFacts::default()
        };
        assert_eq!(
            match_reply(&facts).outcome,
            ReplyOutcome::Dropped {
                reason: DropReason::IdMismatch
            }
        );
    }

    #[test]
    fn declining_clients_do_not_beat_the_owner() {
        let mut open = req("srq-000000000001", "preview.read", "s1", 1);
        open.pinned_transport = "".into();
        let facts = MatchReplyFacts {
            frame: json!({"id": "srq-000000000001", "error": {"code": 4404}}),
            open_request: Some(open),
            answerable_clients: vec!["w1".into(), "w2".into()],
            declined_clients: vec!["w1".into()],
            frame_transport: "w1".into(),
        };
        assert_eq!(match_reply(&facts).outcome, ReplyOutcome::DeclineRecorded);
    }

    #[test]
    fn open_requests_filters_vault_and_orders_by_creation() {
        let mut vault = req("srq-000000000003", "preview.act", "s1", 3);
        vault.params = json!({"session_id": "s1", "action": "vault"});
        let mut answered = req("srq-000000000002", "clarify", "s1", 2);
        answered.status = RequestStatus::Answered;
        let mut locked = req("srq-000000000001", "clarify", "s1", 1);
        locked.locked = json!({"q1": "yes"});
        let facts = OpenRequestsFacts {
            requests: vec![vault, answered, locked],
            sid: "s1".into(),
        };
        let entries = open_requests(&facts).entries;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["id"], "srq-000000000001");
        assert_eq!(entries[0]["params"]["answers"]["q1"], "yes");
    }

    #[test]
    fn cancel_narrows_by_sid_and_method() {
        let facts = CancelFacts {
            requests: vec![
                req("srq-000000000001", "clarify", "s1", 1),
                req("srq-000000000002", "sudo", "s2", 2),
            ],
            sid: Some("s1".into()),
            method: None,
            reason: "interrupted".into(),
        };
        let verdict = cancel(&facts);
        assert_eq!(verdict.count, 1);
        assert_eq!(verdict.withdrawn[0].id, "srq-000000000001");
        assert_eq!(verdict.events[0]["reason"], "interrupted");
    }

    #[test]
    fn deadline_is_committed_state_not_wait_return() {
        let facts = TimeoutFacts {
            answered: false,
            elapsed_seconds: 300.0,
            timeout_seconds: Some(300.0),
        };
        assert_eq!(
            timeout_verdict(&facts),
            TimeoutVerdict {
                status: RequestStatus::Expired,
                exit: TimeoutExit::EmitCancelAndReturnNone,
            }
        );
    }
}
