//! Live serverâ†’client REQUEST hub for the Rust gateway.
//!
//! `gateway_server_requests` is the pure decision core (no socket, clock, env, config or store).
//! This module is its live half: it owns the in-flight requests, the one-shot answer channels,
//! the frames the async listener must write, and the blocking wait that a synchronous tool sink
//! needs. Every rule â€” id shape, capability gate, frame bytes, correlation, cancel and deadline â€”
//! is delegated to the pure core; there is no second implementation of those rules here.
//!
//! Wire contract (`apps/shared/src/json-rpc-channel.ts:396-443`,
//! `website/docs/developer-guide/rust-gateway-wiring.md:104`):
//!
//! * outbound `{"jsonrpc":"2.0","id":"srq-<12 hex>","method":...,"params":{session_id first,
//!   rest sorted}}` â€” built by `may_send` â†’ `request_frame`;
//! * inbound `{"jsonrpc":"2.0","id":"srq-<12 hex>","result":...}` or an `error` object;
//! * withdraw event `{"jsonrpc":"2.0","method":"request.cancel","params":{id, method, reason}}`.
//!
//! Fail-closed by construction: an incapable client never gets a frame, a foreign id never
//! settles a waiter, and no answer / a deadline / a cancel always returns `Err`, never a
//! fabricated success. The hub has no transport registry, so `session_answerable` uses the same
//! capability flag and decline quorums are deliberately not modelled (a 4404 is dropped, and
//! the waiter still fails closed on its deadline).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use crate::gateway_server_requests::{
    CancelFacts, FailReason, METHOD_REQUEST_CANCEL, MatchReplyFacts, MaySendFacts, NOT_SHOWN_CODE,
    NOT_SHOWN_MESSAGE, OpenRequestsFacts, ReplyOutcome, RequestIdFacts, RequestStatus, SRQ_PREFIX,
    SendDecision, ServerRequestRecord, TimeoutExit, TimeoutFacts, cancel, match_reply, may_send,
    open_requests, request_cancel_payload, request_id_verdict, timeout_verdict,
};

/// Process-wide counter for `srq-<12 hex>` ids. No clock is read: ids are unique per process and
/// shape-validated by the pure core before a frame is built.
static NEXT_SRQ: AtomicU64 = AtomicU64::new(1);

fn next_request_id() -> String {
    let seq = NEXT_SRQ.fetch_add(1, Ordering::Relaxed) & 0xffff_ffff_ffff;
    format!("{}{:012x}", SRQ_PREFIX, seq)
}

/// Why a serverâ†’client request could not be settled with a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalError {
    /// The generated id failed the pure core's shape check (never expected in practice).
    InvalidId,
    /// The client never advertised `client.capabilities {server_requests:true}`.
    Incapable,
    /// The session has no answering transport attached.
    SessionUnanswerable,
    /// The deadline passed with no accepted answer.
    TimedOut,
    /// The waiter disappeared before it was settled (cancel / dropped channel).
    Withdrawn,
    /// The request was withdrawn with this reason.
    Cancelled { reason: String },
    /// The client answered with an error frame.
    Remote { code: i64, message: String },
    /// A hub lock was poisoned; no decision is fabricated in that state.
    StatePoisoned,
}

impl std::fmt::Display for ApprovalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidId => f.write_str("invalid server request id"),
            Self::Incapable => f.write_str("client is not capable of server requests"),
            Self::SessionUnanswerable => f.write_str("session has no answering transport"),
            Self::TimedOut => f.write_str("server request timed out"),
            Self::Withdrawn => f.write_str("server request was withdrawn before settlement"),
            Self::Cancelled { reason } => write!(f, "server request cancelled: {reason}"),
            Self::Remote { code, message } => {
                write!(f, "server request failed ({code}): {message}")
            }
            Self::StatePoisoned => f.write_str("server request hub lock poisoned"),
        }
    }
}

impl std::error::Error for ApprovalError {}

// One waiter. `answered` is the committed settlement read by `timeout_verdict` after the wait;
// `delivered` keeps the envelope so a response arriving in the deadlineâ†’cleanup gap is returned
// rather than double-settled (the #112548 invariant in the pure core).
#[derive(Debug)]
struct Pending {
    record: ServerRequestRecord,
    sender: mpsc::Sender<Value>,
    answered: bool,
    delivered: Option<Value>,
}

#[derive(Debug, Default)]
struct HubState {
    seq: u64,
    client_capable: bool,
    by_id: HashMap<String, Pending>,
    by_session: HashMap<String, Vec<String>>,
}

/// Cloneable, `Send + Sync` hub shared by the async frame loop and any synchronous sink.
#[derive(Clone)]
pub struct ApprovalHub {
    state: Arc<Mutex<HubState>>,
    /// Inbound answer handoff: `(frame_transport, client frame)`. The loop may either call
    /// `answer`/`answer_on` directly or `submit_answer` + `take_answer`.
    answers: Arc<Mutex<mpsc::Receiver<(String, Value)>>>,
    answer_tx: mpsc::Sender<(String, Value)>,
    /// Frames the async listener must write on its socket, in insertion order.
    outbox: Arc<Mutex<VecDeque<Value>>>,
    /// Session owning the turn currently executing. A synchronous tool sink has no session id
    /// of its own; the listener binds it before spawning the turn and clears it afterwards.
    current_session: Arc<Mutex<String>>,
}

impl Default for ApprovalHub {
    fn default() -> Self {
        Self::new()
    }
}

impl ApprovalHub {
    pub fn new() -> Self {
        let (answer_tx, answer_rx) = mpsc::channel();
        Self {
            state: Arc::new(Mutex::new(HubState::default())),
            answers: Arc::new(Mutex::new(answer_rx)),
            answer_tx,
            outbox: Arc::new(Mutex::new(VecDeque::new())),
            current_session: Arc::new(Mutex::new(String::new())),
        }
    }

    /// Bind the session whose turn is executing. The tool sink reads this when it needs consent.
    pub fn set_current_session(&self, session_id: &str) {
        if let Ok(mut current) = self.current_session.lock() {
            *current = session_id.to_string();
        }
    }

    pub fn current_session(&self) -> String {
        self.current_session
            .lock()
            .map(|current| current.clone())
            .unwrap_or_default()
    }

    /// The client sent `client.capabilities {server_requests:true}` on this connection. Until
    /// this is called, every `request` fails closed without writing a frame.
    pub fn set_client_capable(&self, capable: bool) {
        if let Ok(mut state) = self.state.lock() {
            state.client_capable = capable;
        }
    }

    pub fn client_capable(&self) -> bool {
        self.state
            .lock()
            .map(|state| state.client_capable)
            .unwrap_or(false)
    }

    /// Number of waiters still held (including settled ones awaiting cleanup). Diagnostics only.
    pub fn pending_count(&self) -> usize {
        self.state
            .lock()
            .map(|state| state.by_id.len())
            .unwrap_or(0)
    }

    /// Queue an answer for the loop to hand off; pair with `take_answer` + `answer_on`.
    pub fn submit_answer(&self, transport: impl Into<String>, frame: &Value) {
        let _ = self.answer_tx.send((transport.into(), frame.clone()));
    }

    /// Pop one queued answer, if any.
    pub fn take_answer(&self) -> Option<(String, Value)> {
        let rx = self.answers.lock().ok()?;
        rx.try_recv().ok()
    }

    /// Deliver a client answer frame with no transport pin. Equivalent to `answer_on("", frame)`.
    pub fn answer(&self, frame: &Value) {
        self.answer_on("", frame);
    }

    /// Correlate and settle one answer frame. Only accepted pure-core outcomes reach a waiter;
    /// `Dropped` and a lone decline leave it open so another client may still answer.
    pub fn answer_on(&self, transport: &str, frame: &Value) {
        let id = frame.get("id").and_then(Value::as_str).map(str::to_string);
        let facts = {
            let Ok(state) = self.state.lock() else { return };
            MatchReplyFacts {
                frame: frame.clone(),
                open_request: id
                    .as_deref()
                    .and_then(|id| state.by_id.get(id))
                    .map(|pending| pending.record.clone()),
                frame_transport: transport.to_string(),
                // No transport registry in the hub: no decline quorum and no pin enforcement.
                answerable_clients: Vec::new(),
                declined_clients: Vec::new(),
            }
        };
        let outcome = match_reply(&facts).outcome;
        let envelope = match outcome {
            ReplyOutcome::Dropped { .. } | ReplyOutcome::DeclineRecorded => return,
            ReplyOutcome::Answered { result } => answered_envelope(&result),
            ReplyOutcome::Errored { code, message } => error_envelope(code, &message),
            ReplyOutcome::AllDeclined { .. } => {
                error_envelope(Some(NOT_SHOWN_CODE), NOT_SHOWN_MESSAGE)
            }
        };
        let Some(id) = id else { return };
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if let Some(pending) = state.by_id.get_mut(&id) {
            // Single winner: settle only while still open, then commit the answer under the lock.
            if pending.record.status == RequestStatus::Open && !pending.answered {
                pending.record.status = RequestStatus::Answered;
                pending.answered = true;
                pending.delivered = Some(envelope.clone());
                let _ = pending.sender.send(envelope);
            }
        }
    }

    /// Ask the capable client a question and block for at most `timeout` on its answer.
    ///
    /// The frame is queued only after the waiter is registered, so an immediate answer cannot
    /// race ahead of registration. The decision after the wait comes from `timeout_verdict`,
    /// using the committed settlement rather than the wait's return value (#112548).
    pub fn request(
        &self,
        method: &str,
        sid: &str,
        params: &Value,
        timeout: Duration,
    ) -> Result<Value, ApprovalError> {
        let id = next_request_id();
        if !request_id_verdict(&RequestIdFacts { id: id.clone() }).valid {
            return Err(ApprovalError::InvalidId);
        }
        let limit = timeout.as_secs_f64();

        let (frame, rx) = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| ApprovalError::StatePoisoned)?;
            let created_seq = state.seq;
            // `may_send` builds the wire frame with `request_frame` (session_id first, rest
            // sorted). No per-session registry exists here, so both gates use the same flag.
            let facts = MaySendFacts {
                request_id: id.clone(),
                method: method.to_string(),
                sid: sid.to_string(),
                params: params.clone(),
                client_capable: state.client_capable,
                session_answerable: state.client_capable,
                transport_pinned: false,
                created_seq,
            };
            let frame = match may_send(&facts).decision {
                SendDecision::Send { frame } => frame,
                SendDecision::FailClosed { reason } => {
                    return Err(match reason {
                        FailReason::Incapable => ApprovalError::Incapable,
                        FailReason::SessionUnanswerable => ApprovalError::SessionUnanswerable,
                    });
                }
            };
            let (tx, rx) = mpsc::channel();
            let record = ServerRequestRecord {
                id: id.clone(),
                method: method.to_string(),
                sid: sid.to_string(),
                status: RequestStatus::Open,
                params: frame.get("params").cloned().unwrap_or(Value::Null),
                created_seq,
                ..ServerRequestRecord::default()
            };
            state.seq = created_seq.saturating_add(1);
            state.by_id.insert(
                id.clone(),
                Pending {
                    record,
                    sender: tx,
                    answered: false,
                    delivered: None,
                },
            );
            state
                .by_session
                .entry(sid.to_string())
                .or_default()
                .push(id.clone());
            (frame, rx)
        };
        self.outbox
            .lock()
            .map_err(|_| ApprovalError::StatePoisoned)?
            .push_back(frame);

        // The tool sink is synchronous, but this wait must not stall the async worker that runs
        // the writer task; `block_in_place` hands the worker to other tasks while we wait.
        let received = tokio::task::block_in_place(|| rx.recv_timeout(timeout));
        let settled = {
            let state = self
                .state
                .lock()
                .map_err(|_| ApprovalError::StatePoisoned)?;
            state
                .by_id
                .get(&id)
                .map(|pending| (pending.answered, pending.delivered.clone()))
                .unwrap_or((false, None))
        };
        self.forget(&id, sid);

        let verdict = timeout_verdict(&TimeoutFacts {
            answered: settled.0,
            // Answered short-circuits before the deadline; otherwise the deadline has elapsed.
            // No clock is read: the verdict comes from committed state, not from `recv_timeout`.
            elapsed_seconds: if settled.0 { 0.0 } else { limit },
            timeout_seconds: Some(limit),
        });
        match verdict.exit {
            TimeoutExit::ReturnResult => {
                decode_delivery(settled.1.ok_or(ApprovalError::Withdrawn)?)
            }
            TimeoutExit::EmitCancelAndReturnNone => {
                let _ = received;
                self.outbox
                    .lock()
                    .map_err(|_| ApprovalError::StatePoisoned)?
                    .push_back(cancel_notification(&id, method, "timeout"));
                Err(ApprovalError::TimedOut)
            }
            TimeoutExit::KeepWaiting => match received {
                Ok(envelope) => decode_delivery(envelope),
                Err(_) => Err(ApprovalError::Withdrawn),
            },
        }
    }

    /// Take the frames the async loop must write, in insertion order.
    pub fn drain_outbox(&self) -> Vec<Value> {
        self.outbox
            .lock()
            .map(|mut outbox| outbox.drain(..).collect())
            .unwrap_or_default()
    }

    /// Reconnect replay: replayable, still-open requests for `sid`, oldest first. The selection
    /// and snapshot are the pure core's `open_requests`.
    pub fn open_requests(&self, sid: &str) -> Vec<Value> {
        let Ok(state) = self.state.lock() else {
            return Vec::new();
        };
        let requests: Vec<ServerRequestRecord> = state
            .by_id
            .values()
            .map(|pending| pending.record.clone())
            .collect();
        open_requests(&OpenRequestsFacts {
            requests,
            sid: sid.to_string(),
        })
        .entries
    }

    /// Withdraw every open request for `sid` (optionally narrowed by method) and announce each
    /// with `request.cancel`. Waiters fail closed with `ApprovalError::Cancelled`.
    pub fn cancel(&self, sid: &str, method: Option<&str>, reason: &str) -> usize {
        let (count, deliveries) = {
            let Ok(mut state) = self.state.lock() else {
                return 0;
            };
            let requests: Vec<ServerRequestRecord> = state
                .by_id
                .values()
                .map(|pending| pending.record.clone())
                .collect();
            let facts = CancelFacts {
                requests,
                sid: Some(sid.to_string()),
                method: method.map(str::to_string),
                reason: reason.to_string(),
            };
            let verdict = cancel(&facts);
            let mut deliveries = Vec::new();
            for action in &verdict.withdrawn {
                if let Some(pending) = state.by_id.get_mut(&action.id) {
                    if pending.record.status == RequestStatus::Open && !pending.answered {
                        pending.record.status = RequestStatus::Cancelled;
                        pending.answered = true;
                        pending.delivered = Some(cancelled_envelope(reason));
                        deliveries.push((
                            action.id.clone(),
                            action.method.clone(),
                            pending.sender.clone(),
                        ));
                    }
                }
            }
            (verdict.count, deliveries)
        };
        let mut events = Vec::with_capacity(deliveries.len());
        for (id, request_method, sender) in deliveries {
            let _ = sender.send(cancelled_envelope(reason));
            // The pure `cancel` already calls `request_cancel_payload`; the hub builds the wire
            // frame from the same helper (no request is in the publishâ†’write gap here, so every
            // withdrawn request is announced).
            events.push(cancel_notification(&id, &request_method, reason));
        }
        if !events.is_empty() {
            if let Ok(mut outbox) = self.outbox.lock() {
                outbox.extend(events);
            }
        }
        count
    }

    /// Forget one waiter. Settled entries stay in `by_id` until `request` cleans up so a late
    /// answer sees `AlreadySettled` rather than being mistaken for a fresh request.
    fn forget(&self, id: &str, sid: &str) {
        if let Ok(mut state) = self.state.lock() {
            state.by_id.remove(id);
            if let Some(ids) = state.by_session.get_mut(sid) {
                ids.retain(|other| other != id);
                if ids.is_empty() {
                    state.by_session.remove(sid);
                }
            }
        }
    }
}

/// `request.cancel` notification frame with a payload from the pure core's helper.
pub fn cancel_notification(id: &str, method: &str, reason: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": METHOD_REQUEST_CANCEL,
        "params": request_cancel_payload(id, method, reason),
    })
}

fn answered_envelope(result: &Value) -> Value {
    json!({ "ok": result })
}

fn error_envelope(code: Option<i64>, message: &str) -> Value {
    json!({ "err": { "code": code, "message": message } })
}

fn cancelled_envelope(reason: &str) -> Value {
    json!({ "cancelled": reason })
}

/// One internal delivery shape: `ok`, `err`, or `cancelled`. Anything else is a withdrawal,
/// never a fabricated success.
fn decode_delivery(envelope: Value) -> Result<Value, ApprovalError> {
    if let Some(error) = envelope.get("err") {
        return Err(ApprovalError::Remote {
            code: error.get("code").and_then(Value::as_i64).unwrap_or(0),
            message: error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        });
    }
    if let Some(reason) = envelope.get("cancelled").and_then(Value::as_str) {
        return Err(ApprovalError::Cancelled {
            reason: reason.to_string(),
        });
    }
    envelope.get("ok").cloned().ok_or(ApprovalError::Withdrawn)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway_server_requests::is_request_id;

    fn wait_for_frame(hub: &ApprovalHub) -> Value {
        for _ in 0..100_000 {
            if let Some(frame) = hub.drain_outbox().into_iter().next() {
                return frame;
            }
            std::thread::yield_now();
        }
        panic!("request never queued a frame");
    }

    #[test]
    fn incapable_client_fails_closed_without_a_frame() {
        let hub = ApprovalHub::new();
        let result = hub.request(
            "clarify",
            "s1",
            &json!({"question": "?"}),
            Duration::from_millis(30),
        );
        assert_eq!(result, Err(ApprovalError::Incapable));
        assert!(hub.drain_outbox().is_empty());
        assert_eq!(hub.pending_count(), 0);
    }

    #[test]
    fn frame_shape_comes_from_the_pure_core() {
        let hub = ApprovalHub::new();
        hub.set_client_capable(true);
        let thread = std::thread::spawn({
            let hub = hub.clone();
            move || {
                hub.request(
                    "secret",
                    "s1",
                    &json!({"prompt": "key", "env_var": "API_KEY"}),
                    Duration::from_secs(2),
                )
            }
        });
        let frame = wait_for_frame(&hub);
        let id = frame["id"].as_str().expect("string id");
        assert!(is_request_id(id), "{id}");
        assert_eq!(frame["method"], "secret");
        assert_eq!(frame["params"]["session_id"], "s1");
        let keys: Vec<&str> = frame["params"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        // `session_id` is inserted first, then the remaining params in sorted order.
        assert_eq!(keys, vec!["session_id", "env_var", "prompt"]);
        hub.answer(&json!({"jsonrpc": "2.0", "id": id, "result": {"value": "pw"}}));
        assert_eq!(thread.join().unwrap(), Ok(json!({"value": "pw"})));
        assert_eq!(hub.pending_count(), 0);
    }

    #[test]
    fn request_blocks_until_answer_delivers() {
        let hub = ApprovalHub::new();
        hub.set_client_capable(true);
        let worker = std::thread::spawn({
            let hub = hub.clone();
            move || hub.request("approval", "s1", &json!({}), Duration::from_secs(2))
        });
        let frame = wait_for_frame(&hub);
        let id = frame["id"].as_str().unwrap().to_string();
        // A foreign id is dropped and must not settle the waiter.
        hub.answer(&json!({
            "jsonrpc": "2.0",
            "id": "srq-ffffffffffff",
            "result": {"choice": "wrong"}
        }));
        assert_eq!(hub.pending_count(), 1);
        hub.answer(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {"choice": "once"}
        }));
        assert_eq!(worker.join().unwrap(), Ok(json!({"choice": "once"})));
    }

    #[test]
    fn timeout_and_error_answer_fail_closed() {
        let hub = ApprovalHub::new();
        hub.set_client_capable(true);
        let timed = hub.request("clarify", "s1", &json!({}), Duration::from_millis(20));
        assert_eq!(timed, Err(ApprovalError::TimedOut));
        assert_eq!(hub.pending_count(), 0);
        let frames = hub.drain_outbox();
        let cancel_frame = frames
            .iter()
            .find(|frame| frame["method"] == METHOD_REQUEST_CANCEL)
            .expect("timeout announces request.cancel");
        assert_eq!(cancel_frame["params"]["reason"], "timeout");

        let worker = std::thread::spawn({
            let hub = hub.clone();
            move || hub.request("sudo", "s2", &json!({}), Duration::from_secs(2))
        });
        let frame = wait_for_frame(&hub);
        hub.answer(&json!({
            "jsonrpc": "2.0",
            "id": frame["id"],
            "error": {"code": -32601, "message": "no handler"}
        }));
        assert_eq!(
            worker.join().unwrap(),
            Err(ApprovalError::Remote {
                code: -32601,
                message: "no handler".to_string()
            })
        );
    }

    #[test]
    fn cancel_withdraws_and_announces_request_cancel() {
        let hub = ApprovalHub::new();
        hub.set_client_capable(true);
        let worker = std::thread::spawn({
            let hub = hub.clone();
            move || hub.request("approval", "s1", &json!({}), Duration::from_secs(2))
        });
        let frame = wait_for_frame(&hub);
        let id = frame["id"].as_str().unwrap().to_string();
        assert_eq!(hub.cancel("s1", Some("approval"), "interrupted"), 1);
        // The waiter may already have consumed the cancellation and removed its entry; only the
        // withdrawal count and the waiter's verdict are stable, not the diagnostics race.
        assert_eq!(
            worker.join().unwrap(),
            Err(ApprovalError::Cancelled {
                reason: "interrupted".to_string()
            })
        );
        assert_eq!(hub.pending_count(), 0);
        let events: Vec<Value> = hub
            .drain_outbox()
            .into_iter()
            .filter(|frame| frame["method"] == METHOD_REQUEST_CANCEL)
            .collect();
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0]["params"],
            request_cancel_payload(&id, "approval", "interrupted")
        );

        // Parity: the pure `cancel` emits the same payload for a non-writing request.
        let record = ServerRequestRecord {
            id,
            method: "approval".to_string(),
            sid: "s1".to_string(),
            params: json!({"session_id": "s1"}),
            ..ServerRequestRecord::default()
        };
        let verdict = cancel(&CancelFacts {
            requests: vec![record],
            sid: Some("s1".to_string()),
            method: Some("approval".to_string()),
            reason: "interrupted".to_string(),
        });
        assert_eq!(verdict.events, vec![events[0]["params"].clone()]);
    }

    #[test]
    fn open_requests_uses_the_pure_replay_decision() {
        let hub = ApprovalHub::new();
        hub.set_client_capable(true);
        let worker = std::thread::spawn({
            let hub = hub.clone();
            move || hub.request("clarify", "s1", &json!({"q": "?"}), Duration::from_secs(2))
        });
        let frame = wait_for_frame(&hub);
        let id = frame["id"].as_str().unwrap().to_string();
        let open = hub.open_requests("s1");
        assert_eq!(open.len(), 1);
        assert_eq!(open[0]["id"], id);
        assert_eq!(open[0]["params"]["session_id"], "s1");
        assert!(hub.open_requests("other").is_empty());

        hub.cancel("s1", None, "session_closed");
        let _ = worker.join().unwrap();
        assert!(hub.open_requests("s1").is_empty());

        // A live vault script is never replayable. Drop the earlier cancel event first so the
        // next drained frame is definitely the vault request's.
        let _ = hub.drain_outbox();
        let vault = std::thread::spawn({
            let hub = hub.clone();
            move || {
                hub.request(
                    "preview.act",
                    "s1",
                    &json!({"action": "vault"}),
                    Duration::from_secs(2),
                )
            }
        });
        let _frame = wait_for_frame(&hub);
        assert!(hub.open_requests("s1").is_empty());
        hub.cancel("s1", None, "shutdown");
        let _ = vault.join().unwrap();
    }

    #[test]
    fn queued_answer_handoff_uses_the_same_correlation() {
        let hub = ApprovalHub::new();
        hub.set_client_capable(true);
        let worker = std::thread::spawn({
            let hub = hub.clone();
            move || hub.request("approval", "s1", &json!({}), Duration::from_secs(2))
        });
        let frame = wait_for_frame(&hub);
        let id = frame["id"].as_str().unwrap().to_string();
        hub.submit_answer(
            "window-1",
            &json!({"jsonrpc": "2.0", "id": id, "result": {"approved": true}}),
        );
        let (transport, answer) = hub.take_answer().expect("queued answer");
        assert_eq!(transport, "window-1");
        hub.answer_on(&transport, &answer);
        assert_eq!(worker.join().unwrap(), Ok(json!({"approved": true})));
    }
}
