// Batch B JSON-RPC handlers: the turn / session-control family.
//
// session.activate, session.cancel, session.reset, session.rename,
// message.send/edit/delete, prompt.submit (delegated), wake.start/stop,
// approvals.list/answer.
//
// This module is a pure dispatch layer over injected facts and closures. It
// reads no environment, home, socket, clock, config or store. The owning
// listener binds the profile scope and owns the real session registry, approval
// hub, wake detector and LLM turn; it supplies only the seams declared below.
//
// Invariants enforced here (in gate order, coarsest first):
//   * unknown method -> -32601, never a fabricated result;
//   * unbound / foreign profile -> RPC_B_PROFILE_REFUSED;
//   * no active session for session-scoped methods -> RPC_B_NO_ACTIVE_SESSION;
//   * a supplied generation/revision that disagrees with the injected stamp is
//     stale -> RPC_B_STALE_FENCE (a stale fence is never accepted);
//   * a missing backing closure -> RPC_B_MISSING_BACKING;
//   * approval answers route to the injected hub seam and the result carries
//     only {approval_id, settled} -- never the answer or any secret.
//
// No session, message, admission receipt or wake state is invented here.

use serde_json::{Value, json};

use crate::gateway_transport::{
    GatewayRpcRequest, GatewayRpcResponse, JSONRPC_INVALID_PARAMS, error_envelope,
    method_not_found_envelope, success_envelope,
};

// Typed JSON-RPC server-error codes (the -32000..-32099 application range).
pub const RPC_B_NO_ACTIVE_SESSION: i32 = -32001;
pub const RPC_B_STALE_FENCE: i32 = -32002;
pub const RPC_B_PROFILE_REFUSED: i32 = -32003;
pub const RPC_B_UNKNOWN_APPROVAL: i32 = -32004;
pub const RPC_B_ALREADY_SETTLED: i32 = -32005;
pub const RPC_B_MISSING_BACKING: i32 = -32006;
pub const RPC_B_BACKING_REFUSED: i32 = -32007;

// Method names, spelled exactly as the wire contract uses them.
pub const METHOD_SESSION_ACTIVATE: &str = "session.activate";
pub const METHOD_SESSION_CANCEL: &str = "session.cancel";
pub const METHOD_SESSION_RESET: &str = "session.reset";
pub const METHOD_SESSION_RENAME: &str = "session.rename";
pub const METHOD_MESSAGE_SEND: &str = "message.send";
pub const METHOD_MESSAGE_EDIT: &str = "message.edit";
pub const METHOD_MESSAGE_DELETE: &str = "message.delete";
pub const METHOD_PROMPT_SUBMIT: &str = "prompt.submit";
pub const METHOD_WAKE_START: &str = "wake.start";
pub const METHOD_WAKE_STOP: &str = "wake.stop";
pub const METHOD_APPROVALS_LIST: &str = "approvals.list";
pub const METHOD_APPROVALS_ANSWER: &str = "approvals.answer";

// All twelve owned methods, in table order. A parent gate can use this slice
// to decide which requests to hand to dispatch_b.
pub const METHOD_NAMES_B: &[&str] = &[
    METHOD_SESSION_ACTIVATE,
    METHOD_SESSION_CANCEL,
    METHOD_SESSION_RESET,
    METHOD_SESSION_RENAME,
    METHOD_MESSAGE_SEND,
    METHOD_MESSAGE_EDIT,
    METHOD_MESSAGE_DELETE,
    METHOD_PROMPT_SUBMIT,
    METHOD_WAKE_START,
    METHOD_WAKE_STOP,
    METHOD_APPROVALS_LIST,
    METHOD_APPROVALS_ANSWER,
];

// One table key per method. Keeping the keys typed means dispatch is a single
// match and adding a method requires touching the table, the name list and the
// match together (the table-completeness test enforces that).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MethodKindB {
    SessionActivate,
    SessionCancel,
    SessionReset,
    SessionRename,
    MessageSend,
    MessageEdit,
    MessageDelete,
    PromptSubmit,
    WakeStart,
    WakeStop,
    ApprovalsList,
    ApprovalsAnswer,
}

impl MethodKindB {
    // Wake methods are profile-scoped (a voice detector belongs to the bound
    // profile, not to one chat session). Everything else is session-scoped.
    fn session_scoped(self) -> bool {
        !matches!(self, Self::WakeStart | Self::WakeStop)
    }
}

const METHOD_TABLE_B: &[(&str, MethodKindB)] = &[
    (METHOD_SESSION_ACTIVATE, MethodKindB::SessionActivate),
    (METHOD_SESSION_CANCEL, MethodKindB::SessionCancel),
    (METHOD_SESSION_RESET, MethodKindB::SessionReset),
    (METHOD_SESSION_RENAME, MethodKindB::SessionRename),
    (METHOD_MESSAGE_SEND, MethodKindB::MessageSend),
    (METHOD_MESSAGE_EDIT, MethodKindB::MessageEdit),
    (METHOD_MESSAGE_DELETE, MethodKindB::MessageDelete),
    (METHOD_PROMPT_SUBMIT, MethodKindB::PromptSubmit),
    (METHOD_WAKE_START, MethodKindB::WakeStart),
    (METHOD_WAKE_STOP, MethodKindB::WakeStop),
    (METHOD_APPROVALS_LIST, MethodKindB::ApprovalsList),
    (METHOD_APPROVALS_ANSWER, MethodKindB::ApprovalsAnswer),
];

// Refusals from a backing closure are carried as a closed set, never as a
// free-form string, so a secret held by the backing service cannot be echoed
// into an error message by this layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlRefusal {
    Denied,
    Busy,
    InvalidParams,
}

impl ControlRefusal {
    fn message(self) -> &'static str {
        match self {
            Self::Denied => "operation denied by the session owner",
            Self::Busy => "session owner is busy",
            Self::InvalidParams => "invalid params for the backing operation",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ControlOutcome {
    Applied { result: Value },
    Refused { reason: ControlRefusal },
}

// Safe, secret-free projection of one pending approval. The hub may hold a
// secret payload; only these three summary fields ever reach the wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalView {
    pub id: String,
    pub method: String,
    pub status: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalRefusal {
    InvalidParams,
    Unavailable,
}

impl ApprovalRefusal {
    fn message(self) -> &'static str {
        match self {
            Self::InvalidParams => "approval params were refused by the hub",
            Self::Unavailable => "approval hub is unavailable",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalAnswerStatus {
    Settled,
    Unknown,
    AlreadySettled,
    Refused(ApprovalRefusal),
}

// Injected seams. Every callback receives the bound scope explicitly: the
// session id for session-scoped work and the profile id for wake work.
// `None` means the listener has not bound that backing service, and every
// method that needs it fails closed with RPC_B_MISSING_BACKING.
pub type ControlFn = dyn Fn(&str, &str, &Value) -> ControlOutcome + Send + Sync;
pub type PromptFn = dyn Fn(&str, &Value) -> ControlOutcome + Send + Sync;
pub type WakeFn = dyn Fn(&str, &str) -> Value + Send + Sync;
pub type ApprovalAnswerFn = dyn Fn(&str, &str, &Value) -> ApprovalAnswerStatus + Send + Sync;
pub type ApprovalListFn = dyn Fn(&str) -> Vec<ApprovalView> + Send + Sync;

// All facts the twelve handlers read. Nothing here is derived at call time.
pub struct RpcFactsB {
    pub current_session_id: String,
    pub current_generation: u64,
    pub current_revision: u64,
    pub bound_profile_id: String,
    pub control: Option<Box<ControlFn>>,
    pub prompt_submit: Option<Box<PromptFn>>,
    pub wake: Option<Box<WakeFn>>,
    pub approval_answer: Option<Box<ApprovalAnswerFn>>,
    pub approval_list: Option<Box<ApprovalListFn>>,
}

// --------------------------------------------------------------------------- #
// Gates
// --------------------------------------------------------------------------- #

fn profile_gate(facts: &RpcFactsB, req: &GatewayRpcRequest) -> Option<GatewayRpcResponse> {
    let bound = facts.bound_profile_id.trim();
    if bound.is_empty() {
        return Some(error_envelope(
            &req.id,
            RPC_B_PROFILE_REFUSED,
            "profile is not bound to a handler scope",
        ));
    }
    let requested = req
        .params
        .get("profile_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if !requested.is_empty() && requested != bound {
        return Some(error_envelope(
            &req.id,
            RPC_B_PROFILE_REFUSED,
            "profile mismatch: this handler serves one bound profile",
        ));
    }
    None
}

fn session_gate(facts: &RpcFactsB, req: &GatewayRpcRequest) -> Option<GatewayRpcResponse> {
    if facts.current_session_id.trim().is_empty() {
        return Some(error_envelope(
            &req.id,
            RPC_B_NO_ACTIVE_SESSION,
            "no active session",
        ));
    }
    None
}

// A fence is only checked when the caller supplies one. A present key whose
// value disagrees with the injected stamp (or is not an unsigned integer) is
// stale and is refused before any backing closure is called.
fn fence_gate(facts: &RpcFactsB, req: &GatewayRpcRequest) -> Option<GatewayRpcResponse> {
    let generation_stale = req
        .params
        .get("generation")
        .is_some_and(|value| value.as_u64() != Some(facts.current_generation));
    let revision_stale = req
        .params
        .get("revision")
        .is_some_and(|value| value.as_u64() != Some(facts.current_revision));
    if generation_stale || revision_stale {
        return Some(error_envelope(
            &req.id,
            RPC_B_STALE_FENCE,
            "generation/revision fence mismatch",
        ));
    }
    None
}

fn missing_backing(req: &GatewayRpcRequest, seam: &str) -> GatewayRpcResponse {
    error_envelope(
        &req.id,
        RPC_B_MISSING_BACKING,
        &format!("missing backing closure: {seam}"),
    )
}

fn backing_refusal(req: &GatewayRpcRequest, reason: ControlRefusal) -> GatewayRpcResponse {
    error_envelope(&req.id, RPC_B_BACKING_REFUSED, reason.message())
}

// --------------------------------------------------------------------------- #
// Per-kind handlers
// --------------------------------------------------------------------------- #

// session.activate/cancel/reset/rename and message.send/edit/delete all go
// through the one injected session-control seam, keyed by method name.
fn run_control(
    facts: &RpcFactsB,
    req: &GatewayRpcRequest,
    method: &'static str,
) -> GatewayRpcResponse {
    let Some(control) = facts.control.as_ref() else {
        return missing_backing(req, "session control");
    };
    match control.as_ref()(method, facts.current_session_id.as_str(), &req.params) {
        ControlOutcome::Applied { result } => success_envelope(&req.id, result),
        ControlOutcome::Refused { reason } => backing_refusal(req, reason),
    }
}

// prompt.submit is delegated wholesale: the real turn/admission logic lives in
// the parent. Params are forwarded untouched (canonical rewriting is the
// parent's job), so this layer can never fabricate a receipt.
fn run_prompt(facts: &RpcFactsB, req: &GatewayRpcRequest) -> GatewayRpcResponse {
    let Some(submit) = facts.prompt_submit.as_ref() else {
        return missing_backing(req, "prompt submit");
    };
    match submit.as_ref()(facts.current_session_id.as_str(), &req.params) {
        ControlOutcome::Applied { result } => success_envelope(&req.id, result),
        ControlOutcome::Refused { reason } => backing_refusal(req, reason),
    }
}

// The wake closure owns the real detector state and the result shape (for
// example {"started": true, "phrase": ...} or {"stopped": true}); dispatch only
// binds the profile and decides whether the seam exists.
fn run_wake(facts: &RpcFactsB, req: &GatewayRpcRequest, method: &'static str) -> GatewayRpcResponse {
    let Some(wake) = facts.wake.as_ref() else {
        return missing_backing(req, "wake state");
    };
    success_envelope(&req.id, wake.as_ref()(method, facts.bound_profile_id.trim()))
}

fn run_approvals_list(facts: &RpcFactsB, req: &GatewayRpcRequest) -> GatewayRpcResponse {
    let Some(list) = facts.approval_list.as_ref() else {
        return missing_backing(req, "approval list");
    };
    let rows: Vec<Value> = list
        .as_ref()(facts.current_session_id.as_str())
        .into_iter()
        .map(|view| {
            json!({
                "id": view.id,
                "method": view.method,
                "status": view.status,
            })
        })
        .collect();
    success_envelope(
        &req.id,
        json!({
            "approvals": rows,
            "session_id": facts.current_session_id,
        }),
    )
}

// The answer is handed to the injected hub seam for correlation and settlement.
// The success result deliberately carries only the approval id and a boolean:
// no answer value, secret or hub payload is echoed back to the caller.
fn run_approvals_answer(facts: &RpcFactsB, req: &GatewayRpcRequest) -> GatewayRpcResponse {
    let Some(id) = req
        .params
        .get("approval_id")
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
    else {
        return error_envelope(
            &req.id,
            JSONRPC_INVALID_PARAMS,
            "approval_id is required",
        );
    };
    let Some(answer) = facts.approval_answer.as_ref() else {
        return missing_backing(req, "approval answer");
    };
    let answer_value = req.params.get("answer").cloned().unwrap_or(Value::Null);
    match answer.as_ref()(facts.current_session_id.as_str(), id, &answer_value) {
        ApprovalAnswerStatus::Settled => success_envelope(
            &req.id,
            json!({ "approval_id": id, "settled": true }),
        ),
        ApprovalAnswerStatus::Unknown => error_envelope(
            &req.id,
            RPC_B_UNKNOWN_APPROVAL,
            "unknown approval id",
        ),
        ApprovalAnswerStatus::AlreadySettled => error_envelope(
            &req.id,
            RPC_B_ALREADY_SETTLED,
            "approval already settled",
        ),
        ApprovalAnswerStatus::Refused(reason) => error_envelope(
            &req.id,
            RPC_B_BACKING_REFUSED,
            reason.message(),
        ),
    }
}

// --------------------------------------------------------------------------- #
// Table-driven entry point
// --------------------------------------------------------------------------- #

// Dispatch one validated request. Unknown methods are a typed -32601. Every
// owned method passes the profile / session / fence gates before its seam is
// touched, so a stale or foreign request can never reach a live backing store.
pub fn dispatch_b(facts: &RpcFactsB, req: &GatewayRpcRequest) -> GatewayRpcResponse {
    let Some((_, kind)) = METHOD_TABLE_B
        .iter()
        .find(|entry| entry.0 == req.method.as_str())
    else {
        return method_not_found_envelope(&req.id, &req.method);
    };
    if let Some(refusal) = profile_gate(facts, req) {
        return refusal;
    }
    if kind.session_scoped() {
        if let Some(refusal) = session_gate(facts, req) {
            return refusal;
        }
        if let Some(refusal) = fence_gate(facts, req) {
            return refusal;
        }
    }
    match *kind {
        MethodKindB::SessionActivate => run_control(facts, req, METHOD_SESSION_ACTIVATE),
        MethodKindB::SessionCancel => run_control(facts, req, METHOD_SESSION_CANCEL),
        MethodKindB::SessionReset => run_control(facts, req, METHOD_SESSION_RESET),
        MethodKindB::SessionRename => run_control(facts, req, METHOD_SESSION_RENAME),
        MethodKindB::MessageSend => run_control(facts, req, METHOD_MESSAGE_SEND),
        MethodKindB::MessageEdit => run_control(facts, req, METHOD_MESSAGE_EDIT),
        MethodKindB::MessageDelete => run_control(facts, req, METHOD_MESSAGE_DELETE),
        MethodKindB::PromptSubmit => run_prompt(facts, req),
        MethodKindB::WakeStart => run_wake(facts, req, METHOD_WAKE_START),
        MethodKindB::WakeStop => run_wake(facts, req, METHOD_WAKE_STOP),
        MethodKindB::ApprovalsList => run_approvals_list(facts, req),
        MethodKindB::ApprovalsAnswer => run_approvals_answer(facts, req),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway_transport::JSONRPC_METHOD_NOT_FOUND;
    use std::sync::{Arc, Mutex};

    fn request(method: &str, params: Value) -> GatewayRpcRequest {
        GatewayRpcRequest {
            jsonrpc: "2.0".to_string(),
            id: json!(1),
            method: method.to_string(),
            params,
        }
    }

    fn base() -> RpcFactsB {
        RpcFactsB {
            current_session_id: "s-1".to_string(),
            current_generation: 3,
            current_revision: 5,
            bound_profile_id: "alice".to_string(),
            control: None,
            prompt_submit: None,
            wake: None,
            approval_answer: None,
            approval_list: None,
        }
    }

    fn with_control() -> (RpcFactsB, Arc<Mutex<Vec<String>>>) {
        let mut facts = base();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&calls);
        facts.control = Some(Box::new(move |method, sid, _params| {
            assert_eq!(sid, "s-1");
            seen.lock().expect("lock").push(method.to_string());
            ControlOutcome::Applied {
                result: json!({ "ok": method }),
            }
        }));
        (facts, calls)
    }

    #[test]
    fn method_table_is_complete_and_deduplicated() {
        assert_eq!(METHOD_TABLE_B.len(), METHOD_NAMES_B.len());
        assert_eq!(METHOD_NAMES_B.len(), 12);
        let mut names = Vec::new();
        for (name, _) in METHOD_TABLE_B {
            assert!(METHOD_NAMES_B.contains(name), "{name} absent from names");
            assert!(!names.contains(name), "{name} duplicated in table");
            names.push(*name);
        }
        for name in METHOD_NAMES_B {
            assert!(names.contains(name), "{name} absent from table");
        }
    }

    #[test]
    fn unowned_method_is_method_not_found() {
        let response = dispatch_b(&base(), &request("session.nope", json!({})));
        assert!(response.result.is_none());
        assert_eq!(response.error.expect("error").code, JSONRPC_METHOD_NOT_FOUND);
    }

    #[test]
    fn every_control_method_has_a_happy_path() {
        let (facts, calls) = with_control();
        let methods = [
            METHOD_SESSION_ACTIVATE,
            METHOD_SESSION_CANCEL,
            METHOD_SESSION_RESET,
            METHOD_SESSION_RENAME,
            METHOD_MESSAGE_SEND,
            METHOD_MESSAGE_EDIT,
            METHOD_MESSAGE_DELETE,
        ];
        for method in methods {
            let response = dispatch_b(&facts, &request(method, json!({})));
            assert!(response.error.is_none(), "{method} refused");
            assert_eq!(response.result, Some(json!({ "ok": method })), "{method} drifted");
        }
        let seen = calls.lock().expect("lock");
        assert_eq!(seen.len(), 7);
        assert_eq!(seen[0], METHOD_SESSION_ACTIVATE);
        assert_eq!(seen[6], METHOD_MESSAGE_DELETE);
    }

    #[test]
    fn missing_session_refuses_every_session_scoped_method() {
        let (mut facts, calls) = with_control();
        facts.current_session_id = String::new();
        for method in [
            METHOD_SESSION_ACTIVATE,
            METHOD_PROMPT_SUBMIT,
            METHOD_APPROVALS_LIST,
            METHOD_APPROVALS_ANSWER,
        ] {
            let response = dispatch_b(
                &facts,
                &request(method, json!({ "approval_id": "apr-1" })),
            );
            assert_eq!(
                response.error.expect("error").code,
                RPC_B_NO_ACTIVE_SESSION,
                "{method}"
            );
        }
        assert_eq!(calls.lock().expect("lock").len(), 0);
    }

    #[test]
    fn stale_generation_and_revision_are_refused_before_backing() {
        let (facts, calls) = with_control();
        let stale_generation = dispatch_b(
            &facts,
            &request(METHOD_SESSION_CANCEL, json!({ "generation": 2 })),
        );
        assert_eq!(
            stale_generation.error.expect("error").code,
            RPC_B_STALE_FENCE
        );
        let stale_revision = dispatch_b(
            &facts,
            &request(METHOD_SESSION_RESET, json!({ "revision": 6 })),
        );
        assert_eq!(
            stale_revision.error.expect("error").code,
            RPC_B_STALE_FENCE
        );
        let wrong_type = dispatch_b(
            &facts,
            &request(METHOD_SESSION_RESET, json!({ "generation": "3" })),
        );
        assert_eq!(wrong_type.error.expect("error").code, RPC_B_STALE_FENCE);
        let fresh = dispatch_b(
            &facts,
            &request(
                METHOD_SESSION_CANCEL,
                json!({ "generation": 3, "revision": 5 }),
            ),
        );
        assert!(fresh.result.is_some());
        assert_eq!(calls.lock().expect("lock").len(), 1);
    }

    #[test]
    fn foreign_and_unbound_profiles_are_refused_before_backing() {
        let (facts, calls) = with_control();
        let foreign = dispatch_b(
            &facts,
            &request(METHOD_SESSION_ACTIVATE, json!({ "profile_id": "bob" })),
        );
        assert_eq!(
            foreign.error.expect("error").code,
            RPC_B_PROFILE_REFUSED
        );
        let mut unbound = facts;
        unbound.bound_profile_id = String::new();
        let response = dispatch_b(&unbound, &request(METHOD_SESSION_ACTIVATE, json!({})));
        assert_eq!(response.error.expect("error").code, RPC_B_PROFILE_REFUSED);
        assert_eq!(calls.lock().expect("lock").len(), 0);
    }

    #[test]
    fn missing_backing_closure_is_a_typed_refusal() {
        let facts = base();
        for method in [
            METHOD_SESSION_ACTIVATE,
            METHOD_PROMPT_SUBMIT,
            METHOD_APPROVALS_LIST,
            METHOD_APPROVALS_ANSWER,
            METHOD_WAKE_START,
        ] {
            let params = if method == METHOD_APPROVALS_ANSWER {
                json!({ "approval_id": "apr-1" })
            } else {
                json!({})
            };
            let response = dispatch_b(&facts, &request(method, params));
            assert_eq!(
                response.error.expect("error").code,
                RPC_B_MISSING_BACKING,
                "{method}"
            );
        }
    }

    #[test]
    fn prompt_submit_delegates_raw_params_and_never_fabricates() {
        let mut facts = base();
        let seen = Arc::new(Mutex::new(Value::Null));
        let params_sink = Arc::clone(&seen);
        facts.prompt_submit = Some(Box::new(move |sid, params| {
            assert_eq!(sid, "s-1");
            *params_sink.lock().expect("lock") = params.clone();
            ControlOutcome::Applied {
                result: json!({ "admission_id": "a-1", "status": "queued" }),
            }
        }));
        let response = dispatch_b(
            &facts,
            &request(
                METHOD_PROMPT_SUBMIT,
                json!({ "submission_id": "prep-1", "text": "hi" }),
            ),
        );
        assert_eq!(
            response.result,
            Some(json!({ "admission_id": "a-1", "status": "queued" }))
        );
        assert_eq!(seen.lock().expect("lock")["submission_id"], "prep-1");

        facts.prompt_submit = Some(Box::new(|_, _| ControlOutcome::Refused {
            reason: ControlRefusal::Busy,
        }));
        let refused = dispatch_b(&facts, &request(METHOD_PROMPT_SUBMIT, json!({})));
        assert_eq!(
            refused.error.expect("error").code,
            RPC_B_BACKING_REFUSED
        );
    }

    #[test]
    fn wake_methods_delegate_to_the_state_closure_without_a_session() {
        let mut facts = base();
        facts.current_session_id = String::new();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let calls = Arc::clone(&seen);
        facts.wake = Some(Box::new(move |method, profile| {
            assert_eq!(profile, "alice");
            calls.lock().expect("lock").push(method.to_string());
            if method == METHOD_WAKE_START {
                json!({ "started": true, "phrase": "hey hermes" })
            } else {
                json!({ "stopped": true })
            }
        }));
        let started = dispatch_b(&facts, &request(METHOD_WAKE_START, json!({})));
        assert_eq!(
            started.result,
            Some(json!({ "started": true, "phrase": "hey hermes" }))
        );
        let stopped = dispatch_b(&facts, &request(METHOD_WAKE_STOP, json!({})));
        assert_eq!(stopped.result, Some(json!({ "stopped": true })));
        let seen = seen.lock().expect("lock");
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0], METHOD_WAKE_START);
        assert_eq!(seen[1], METHOD_WAKE_STOP);
    }

    #[test]
    fn approvals_list_projects_only_safe_summary_fields() {
        let mut facts = base();
        facts.approval_list = Some(Box::new(|sid| {
            assert_eq!(sid, "s-1");
            vec![ApprovalView {
                id: "apr-1".to_string(),
                method: "secret".to_string(),
                status: "open".to_string(),
            }]
        }));
        let response = dispatch_b(&facts, &request(METHOD_APPROVALS_LIST, json!({})));
        assert_eq!(
            response.result,
            Some(json!({
                "approvals": [{ "id": "apr-1", "method": "secret", "status": "open" }],
                "session_id": "s-1",
            }))
        );
    }

    #[test]
    fn approval_answer_routes_to_the_hub_and_never_echoes_the_secret() {
        let secret = "super-secret-answer-value";
        let mut facts = base();
        let captured = Arc::new(Mutex::new((String::new(), Value::Null)));
        let sink = Arc::clone(&captured);
        facts.approval_answer = Some(Box::new(move |sid, id, answer| {
            assert_eq!(sid, "s-1");
            *sink.lock().expect("lock") = (id.to_string(), answer.clone());
            ApprovalAnswerStatus::Settled
        }));
        let req = request(
            METHOD_APPROVALS_ANSWER,
            json!({ "approval_id": "apr-1", "answer": secret }),
        );
        let response = dispatch_b(&facts, &req);
        assert_eq!(
            response.result,
            Some(json!({ "approval_id": "apr-1", "settled": true }))
        );
        let wire = serde_json::to_string(&response).expect("serializable");
        assert!(!wire.contains(secret), "answer was echoed on the wire");
        let (id, answer) = captured.lock().expect("lock").clone();
        assert_eq!(id, "apr-1");
        assert_eq!(answer, json!(secret));
    }

    #[test]
    fn unknown_settled_and_refused_answers_are_typed() {
        let mut facts = base();
        let req = || {
            request(
                METHOD_APPROVALS_ANSWER,
                json!({ "approval_id": "apr-1", "answer": "yes" }),
            )
        };
        facts.approval_answer = Some(Box::new(|_, _, _| ApprovalAnswerStatus::Unknown));
        assert_eq!(
            dispatch_b(&facts, &req()).error.expect("error").code,
            RPC_B_UNKNOWN_APPROVAL
        );
        facts.approval_answer = Some(Box::new(|_, _, _| ApprovalAnswerStatus::AlreadySettled));
        assert_eq!(
            dispatch_b(&facts, &req()).error.expect("error").code,
            RPC_B_ALREADY_SETTLED
        );
        facts.approval_answer = Some(Box::new(|_, _, _| {
            ApprovalAnswerStatus::Refused(ApprovalRefusal::Unavailable)
        }));
        assert_eq!(
            dispatch_b(&facts, &req()).error.expect("error").code,
            RPC_B_BACKING_REFUSED
        );
    }

    #[test]
    fn approval_answer_requires_an_id_and_backing_refusals_stay_opaque() {
        let mut facts = base();
        facts.approval_answer = Some(Box::new(|_, _, _| ApprovalAnswerStatus::Settled));
        let missing_id = dispatch_b(
            &facts,
            &request(METHOD_APPROVALS_ANSWER, json!({ "answer": "yes" })),
        );
        assert_eq!(
            missing_id.error.expect("error").code,
            JSONRPC_INVALID_PARAMS
        );

        facts.control = Some(Box::new(|_, _, _| ControlOutcome::Refused {
            reason: ControlRefusal::Denied,
        }));
        let refused = dispatch_b(
            &facts,
            &request(METHOD_SESSION_RENAME, json!({ "title": "s3cr3t" })),
        );
        let error = refused.error.expect("error");
        assert_eq!(error.code, RPC_B_BACKING_REFUSED);
        assert!(!error.message.contains("s3cr3t"));
    }
}
