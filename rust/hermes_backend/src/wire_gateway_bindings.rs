#![deny(warnings)]

// Wire-binding helpers for the native gateway host.
//
// The five live shells in this crate are deliberately inert until the host binds
// them: each one takes every authority (store, roster, clock, auth decision,
// write seams, catalog, scope, registry, executor, db path) from its caller and
// reads no environment variable, home path, config or wall clock on its own.
// This module is the thin glue the host calls from `gateway_server.rs` / `main.rs`
// to construct those shells and to drive their one entry point per turn or
// request. It adds no decision logic and opens no socket.
//
// Every refusal here is closed: `WireRefusal` carries only payload-free enums
// from the underlying shells, so a ticket, a secret, a profile name, a skill
// body or an executor error string can never ride along in a refusal, a log
// line or a rejection response. All facts are injected by the caller; this
// module never reaches for process-global state.
//
// INERT until the host adds `pub mod wire_gateway_bindings;` to lib.rs and calls
// these helpers from the upgrade, REST, turn and slash paths.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::sync::Arc;

use serde_json::Value;

use crate::gateway_tickets::TicketScope;
use crate::gateway_transport::{
    GatewayRpcError, GatewayRpcResponse, JSONRPC_INVALID_PARAMS, JSONRPC_VERSION, UpgradeReject,
    success_envelope,
};
use crate::live_control_socket::TicketStore;
use crate::live_dashboard_rest::{AuthDecision, DashboardRest, WriteSeam};
use crate::live_persistence_guards::{PersistenceGuards, PersistenceGuardsError};
use crate::live_skill_injector::{ProfileScope, SkillInjector, TurnFacts};
use crate::live_slash_runtime::{
    CommandSpec, SlashError, SlashFacts, SlashRefusal, SlashResult, SlashRuntime,
    command_dispatch_admission,
};
use crate::live_ticket_gate::{
    TicketAdmission, TicketGate, TicketRefusal, upgrade_reject as ticket_upgrade_reject,
};
use crate::llm::Message;

// --------------------------------------------------------------------------- #
// Closed wire refusal
// --------------------------------------------------------------------------- #

// The closed upgrade classes of `gateway_transport::UpgradeReject`. We keep the
// class, never the payload: `WrongMethod(String)` and `WrongPath(String)` would
// otherwise carry caller-controlled text into a log or a refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireUpgradeRefusal {
    MalformedRequestLine,
    WrongMethod,
    WrongPath,
    MissingHeader,
    InvalidHeader,
    MissingTicket,
}

impl WireUpgradeRefusal {
    // Classify a typed transport rejection without retaining its string payloads.
    fn from_reject(reject: &UpgradeReject) -> Self {
        match reject {
            UpgradeReject::MalformedRequestLine => Self::MalformedRequestLine,
            UpgradeReject::WrongMethod(_) => Self::WrongMethod,
            UpgradeReject::WrongPath(_) => Self::WrongPath,
            UpgradeReject::MissingHeader(_) => Self::MissingHeader,
            UpgradeReject::InvalidHeader(_) => Self::InvalidHeader,
            UpgradeReject::MissingTicket => Self::MissingTicket,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::MalformedRequestLine => "upgrade_malformed_request_line",
            Self::WrongMethod => "upgrade_wrong_method",
            Self::WrongPath => "upgrade_wrong_path",
            Self::MissingHeader => "upgrade_missing_header",
            Self::InvalidHeader => "upgrade_invalid_header",
            Self::MissingTicket => "upgrade_missing_ticket",
        }
    }
}

// The one refusal type every builder in this module can produce. Both payloads
// are payload-free enums, so there is no path from an injected secret to a
// formatted string. `Ticket` also records the closed upgrade class derived
// from `live_ticket_gate::upgrade_reject`, so the host can build a response
// without touching the presented ticket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireRefusal {
    Ticket {
        refusal: TicketRefusal,
        upgrade: WireUpgradeRefusal,
    },
    Persistence(PersistenceGuardsError),
}

impl WireRefusal {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Ticket { refusal, .. } => refusal.as_str(),
            Self::Persistence(error) => match error {
                PersistenceGuardsError::CorruptStore => "guards_corrupt_store",
                PersistenceGuardsError::StoreRejected => "guards_store_rejected",
                PersistenceGuardsError::StaleGeneration => "guards_stale_generation",
                PersistenceGuardsError::ForeignProfile => "guards_foreign_profile",
                PersistenceGuardsError::AdmissionConflict => "guards_admission_conflict",
                PersistenceGuardsError::QueueFull => "guards_queue_full",
                PersistenceGuardsError::GateRefused => "guards_gate_refused",
                PersistenceGuardsError::UnknownAdmission => "guards_unknown_admission",
                PersistenceGuardsError::StaleEpoch => "guards_stale_epoch",
                PersistenceGuardsError::StaleCursor => "guards_stale_cursor",
                PersistenceGuardsError::ClockSkew => "guards_clock_skew",
            },
        }
    }

    pub fn message(&self) -> &'static str {
        match self {
            Self::Ticket { refusal, .. } => refusal.message(),
            Self::Persistence(error) => match error {
                PersistenceGuardsError::CorruptStore => "refused: persistence store unreadable",
                PersistenceGuardsError::StoreRejected => {
                    "refused: persistence store rejected the operation"
                }
                PersistenceGuardsError::StaleGeneration => {
                    "refused: generation is stale or claimed elsewhere"
                }
                PersistenceGuardsError::ForeignProfile => {
                    "refused: record belongs to another profile"
                }
                PersistenceGuardsError::AdmissionConflict => {
                    "refused: admission payload digest conflict"
                }
                PersistenceGuardsError::QueueFull => "refused: admission queue is full",
                PersistenceGuardsError::GateRefused => "refused: admission gate refused",
                PersistenceGuardsError::UnknownAdmission => "refused: admission target unknown",
                PersistenceGuardsError::StaleEpoch => "refused: admission epoch is stale",
                PersistenceGuardsError::StaleCursor => "refused: checkpoint cursor moved back",
                PersistenceGuardsError::ClockSkew => "refused: injected clock moved back",
            },
        }
    }

    // The ticket-gate refusal class, when this came from the upgrade path.
    pub fn ticket_refusal(&self) -> Option<TicketRefusal> {
        match self {
            Self::Ticket { refusal, .. } => Some(*refusal),
            Self::Persistence(_) => None,
        }
    }

    // Reconstruct the typed upgrade rejection for the host's `rejection_response`.
    // This re-runs the pure, credential-free mapper; it never sees the ticket.
    pub fn upgrade_reject(&self) -> UpgradeReject {
        match self {
            Self::Ticket { refusal, .. } => ticket_upgrade_reject(*refusal),
            Self::Persistence(_) => UpgradeReject::InvalidHeader("sec-websocket-protocol"),
        }
    }
}

impl fmt::Display for WireRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for WireRefusal {}

impl From<PersistenceGuardsError> for WireRefusal {
    fn from(error: PersistenceGuardsError) -> Self {
        Self::Persistence(error)
    }
}

// --------------------------------------------------------------------------- #
// 1. Ticket gate
// --------------------------------------------------------------------------- #

// Build the gate from the SAME bounded store the control listener mints into,
// the caller's already-bound profile roster, the expected scope/purpose and an
// injected clock reading. No store, roster or clock is derived here.
pub fn build_ticket_gate(
    store: Arc<TicketStore>,
    served_profiles: Vec<String>,
    scope: TicketScope,
    purpose: impl Into<String>,
    now: f64,
) -> TicketGate {
    TicketGate::new(store, served_profiles, scope, purpose, now)
}

// Redeem one offered ticket at the upgrade boundary. `raw_subprotocol` is the
// whole Sec-WebSocket-Protocol value; `query_ticket` is the decoded `?ticket=`
// value; `profile` is the decoded `?profile=`. On success the bound profile is
// returned -- never the ticket. On refusal the closed `WireRefusal` carries the
// ticket-gate class plus the closed class of the `upgrade_reject` answer.
pub fn admit_upgrade(
    gate: &TicketGate,
    raw_subprotocol: Option<&str>,
    query_ticket: Option<&str>,
    profile: Option<&str>,
) -> Result<String, WireRefusal> {
    match gate.admit(raw_subprotocol, query_ticket, profile) {
        TicketAdmission::Admit { profile, .. } => Ok(profile),
        TicketAdmission::Refused(refusal) => {
            let reject = ticket_upgrade_reject(refusal);
            Err(WireRefusal::Ticket {
                refusal,
                upgrade: WireUpgradeRefusal::from_reject(&reject),
            })
        }
    }
}

// --------------------------------------------------------------------------- #
// 2. Dashboard REST
// --------------------------------------------------------------------------- #

// Bind the injected auth decision, the already-bound profile and the four
// optional write seams. A missing seam is left unbound on purpose: the shell's
// fail-closed 501 (or 403 for a secret-shaped body) stays in force, and no
// placeholder or fake write path is ever installed.
pub fn build_dashboard_rest(
    auth: AuthDecision,
    profile: &str,
    config_write_seam: Option<WriteSeam>,
    file_seam: Option<WriteSeam>,
    cron_seam: Option<WriteSeam>,
    mcp_seam: Option<WriteSeam>,
) -> DashboardRest {
    let mut rest = DashboardRest::new(auth, profile);
    if let Some(seam) = config_write_seam {
        rest = rest.with_config_write(seam);
    }
    if let Some(seam) = file_seam {
        rest = rest.with_file_write(seam);
    }
    if let Some(seam) = cron_seam {
        rest = rest.with_cron_add(seam);
    }
    if let Some(seam) = mcp_seam {
        rest = rest.with_mcp_register(seam);
    }
    rest
}

// --------------------------------------------------------------------------- #
// 3. Persistence guards
// --------------------------------------------------------------------------- #

// Open the private guard tables at the host-injected db path. A corrupt or
// unreadable store is a closed refusal; no alternate path or in-memory fallback
// is attempted. The path itself is never echoed in the refusal.
pub fn build_persistence_guards(
    db_path: impl AsRef<Path>,
) -> Result<PersistenceGuards, WireRefusal> {
    PersistenceGuards::open(db_path).map_err(WireRefusal::from)
}

// --------------------------------------------------------------------------- #
// 4. Skill injector
// --------------------------------------------------------------------------- #

// Bind the host-supplied catalog, the bound profile scope and the already
// injected dedupe set. The production trust decision is the parity-verified
// pure core; no filesystem, config or clock read happens here.
pub fn build_skill_injector(
    catalog: Value,
    scope: ProfileScope,
    injected_ids: Vec<String>,
) -> SkillInjector {
    SkillInjector::with_guard(catalog, scope, injected_ids)
}

// The current user turn is the last user row the host already holds. Taking it
// from the injected messages avoids a second text/clock/env read; if there is
// no user row the injector refuses closed with `EmptyUserText`.
fn last_user_text(messages: &[Message]) -> String {
    messages
        .iter()
        .rev()
        .find(|message| message.role.eq_ignore_ascii_case("user"))
        .map(Message::text_content)
        .unwrap_or_default()
        .to_string()
}

// Plan and append the one canonical user row for this turn. The prior messages
// are never rewritten: the cached (system, toolset, earlier turns) prefix stays
// byte-stable, and a repeated turn id is a no-op.
pub fn apply_turn_injection(
    injector: &mut SkillInjector,
    messages: Vec<Message>,
    facts: &TurnFacts,
) -> Vec<Message> {
    let user_text = last_user_text(&messages);
    let plan = injector.plan(&user_text, facts);
    injector.apply(messages, &plan)
}

// --------------------------------------------------------------------------- #
// 5. Slash runtime
// --------------------------------------------------------------------------- #

// Bind the host-owned name -> requirement registry and the host-owned executor.
// The executor is the only source of output; the gate runs before it is called.
pub fn build_slash_runtime<F>(
    profile: impl Into<String>,
    registry: BTreeMap<String, CommandSpec>,
    executor: F,
) -> SlashRuntime
where
    F: Fn(&str, &[String], &str) -> Result<Value, SlashError> + Send + Sync + 'static,
{
    SlashRuntime::new(profile, registry, executor)
}

// Parse the raw turn text with the pure parser and run the one admitted
// execution. The caller decides when a line is a slash line; a refusal or an
// executor failure is closed and never echoes the raw text.
pub fn maybe_execute(runtime: &SlashRuntime, raw_text: &str, facts: &SlashFacts) -> SlashResult {
    let parse = runtime.parse(raw_text);
    runtime.execute(&parse, facts)
}

// --------------------------------------------------------------------------- #
// `command.dispatch` RPC -> existing slash runtime
// --------------------------------------------------------------------------- #

/// Catalogued `command.dispatch` method name (`hermes_contracts::rpc_methods::METHODS`).
///
/// `command.dispatch` `{name,arg}` is a MUTATING method served by `hermes_backend`
/// against the bound [`SlashRuntime`]; it is intentionally NOT registered in
/// `hermes_contracts::rpc_dispatch` (`write_methods_remain_unimplemented`).
pub const COMMAND_DISPATCH_METHOD: &str = "command.dispatch";

/// Server-error code for a closed slash refusal / executor failure. The class is
/// named by a static string; no input, profile, secret or executor text rides along.
pub const RPC_COMMAND_DISPATCH_REFUSED: i32 = -32000;

/// Build the raw slash line exactly as `command_dispatch_admission` does, so the
/// pure admission and the live execution re-parse the same bytes.
fn raw_command_line(trimmed_name: &str, arg: &str) -> String {
    if arg.is_empty() {
        format!("/{trimmed_name}")
    } else {
        format!("/{trimmed_name} {arg}")
    }
}

/// Static, closed message for a [`SlashError`]; carries no executor text.
fn slash_error_message(error: SlashError) -> &'static str {
    match error {
        SlashError::ExecutorFailed => "slash executor failed",
        SlashError::ExecutorRefused => "slash executor refused",
    }
}

/// JSON-RPC code for a [`SlashRefusal`]. `invalid_params` uses `-32602`; every
/// other closed refusal uses the server-error code. No numeric maps to a fake success.
fn refusal_code(refusal: SlashRefusal) -> i32 {
    match refusal {
        SlashRefusal::EmptyCommand | SlashRefusal::Malformed => JSONRPC_INVALID_PARAMS,
        _ => RPC_COMMAND_DISPATCH_REFUSED,
    }
}

fn command_dispatch_error(
    id: &Value,
    code: i32,
    message: &'static str,
    data: Value,
) -> GatewayRpcResponse {
    GatewayRpcResponse {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: id.clone(),
        result: None,
        error: Some(GatewayRpcError {
            code,
            message: message.to_string(),
            data: Some(data),
        }),
    }
}

fn command_dispatch_refused(id: &Value, refusal: SlashRefusal) -> GatewayRpcResponse {
    let class = refusal.as_str();
    command_dispatch_error(
        id,
        refusal_code(refusal),
        class,
        serde_json::json!({ "dispatched": false, "executed": false, "refused": class }),
    )
}

/// `command.dispatch` `{name,arg}` -> [`SlashRuntime`], honestly.
///
/// Two layers, both reusing the SAME pure gate (no reimplemented executor, no
/// second admission):
///   1. [`command_dispatch_admission`] (Part A): pure, no I/O, no executor, no
///      secret echo; yields the `CommandDispatchTarget { canonical, args }`. A
///      refusal short-circuits; the executor is NOT called.
///   2. [`maybe_execute`]: the real `SlashRuntime::execute`, called exactly once
///      after admission; its `SlashResult` is mapped verbatim.
///
/// `SlashResult` mapping (no fabricated success, `executed:true` ONLY when a real
/// `SlashRuntime::execute` returned `Ok`):
///   * `SlashResult::Executed { output }` -> `success_envelope`, `dispatched:true`,
///     `executed:true`, verbatim `output`, `canonical`, `args`.
///   * `SlashResult::Refused(SlashRefusal)` -> typed error, message = `as_str()`
///     (`unsupported_command` / `invalid_params` / `profile_mismatch` /
///     `permission_denied`), `dispatched:false`, `executed:false`.
///   * `SlashResult::Failed(SlashError)` -> typed error, static message,
///     `dispatched:true`, `executed:false`.
///
/// `facts` are the caller's (`SlashFacts` from the bound profile); `name`/`arg`
/// are never echoed in an error; `id` is echoed verbatim.
pub fn command_dispatch(
    runtime: &SlashRuntime,
    id: &Value,
    name: &str,
    arg: &str,
    facts: &SlashFacts,
) -> GatewayRpcResponse {
    let trimmed_name = name.trim();
    // (1) Part A pure admission on this runtime's own profile + registry.
    let admission = command_dispatch_admission(
        trimmed_name,
        arg,
        facts,
        runtime.profile(),
        runtime.registry(),
    );
    let target = match admission {
        Ok(target) => target,
        Err(refusal) => return command_dispatch_refused(id, refusal),
    };
    // (2) Real execution through the existing slash runtime.
    let raw = raw_command_line(trimmed_name, arg);
    match maybe_execute(runtime, &raw, facts) {
        SlashResult::Executed { output } => success_envelope(
            id,
            serde_json::json!({
                "method": COMMAND_DISPATCH_METHOD,
                "canonical": target.canonical,
                "args": target.args,
                "dispatched": true,
                "executed": true,
                "output": output,
            }),
        ),
        SlashResult::Refused(refusal) => command_dispatch_refused(id, refusal),
        SlashResult::Failed(error) => command_dispatch_error(
            id,
            RPC_COMMAND_DISPATCH_REFUSED,
            slash_error_message(error),
            serde_json::json!({ "dispatched": true, "executed": false, "failed": slash_error_message(error) }),
        ),
    }
}

// --------------------------------------------------------------------------- #
// Unit tests (all inputs injected; no env/home/clock read in the code above)
// --------------------------------------------------------------------------- #

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::json;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    use crate::gateway_control::ControlFacts;
    use crate::gateway_transport::rejection_response;
    use crate::live_dashboard_rest::SeamError;
    use crate::live_slash_runtime::SlashRefusal;
    use crate::live_ticket_gate::mint_request;

    const TICKET: &str = "hgt-wire-binding-test-ticket";

    // --- 1. ticket gate -----------------------------------------------------

    fn ticket_facts() -> ControlFacts {
        ControlFacts {
            ticket_served_profiles: vec!["default".to_string()],
            ticket_profile_id: "default".to_string(),
            ticket_purpose: "interactive".to_string(),
            ticket_subject: "uid:501".to_string(),
            ticket_scope: "host".to_string(),
            ticket_scope_present: true,
            ticket_capacity_available: true,
            ..ControlFacts::default()
        }
    }

    fn ticket_gate(store: &Arc<TicketStore>) -> TicketGate {
        build_ticket_gate(
            Arc::clone(store),
            vec!["default".to_string()],
            TicketScope::Host,
            "interactive",
            1001.0,
        )
    }

    #[test]
    fn ticket_gate_admits_once_and_refuses_replay() {
        let store = Arc::new(TicketStore::new(8));
        mint_request(&store, TICKET, &ticket_facts(), 1000.0).expect("mint");
        let gate = ticket_gate(&store);
        let protocol = format!("hermes-gateway-v1, hermes-gateway-ticket.{TICKET}");

        assert_eq!(
            admit_upgrade(&gate, Some(&protocol), None, None).expect("admitted"),
            "default"
        );
        assert_eq!(
            admit_upgrade(&gate, Some(&protocol), None, None).unwrap_err(),
            WireRefusal::Ticket {
                refusal: TicketRefusal::Consumed,
                upgrade: WireUpgradeRefusal::InvalidHeader,
            }
        );
    }

    #[test]
    fn ticket_refusal_never_echoes_the_presented_value() {
        let secret = "sk-LIVE-WIRE-TICKET-SECRET";
        let store = Arc::new(TicketStore::new(8));
        mint_request(&store, TICKET, &ticket_facts(), 1000.0).expect("mint");
        let gate = ticket_gate(&store);

        let refusal = admit_upgrade(&gate, None, Some(secret), None).unwrap_err();
        assert_eq!(refusal.ticket_refusal(), Some(TicketRefusal::Unknown));
        let rendered = format!(
            "{:?} {} {} {}",
            refusal,
            refusal,
            refusal.as_str(),
            refusal.message()
        );
        assert!(!rendered.contains(secret));
        let reject = refusal.upgrade_reject();
        assert!(!reject.message().contains(secret));
        assert!(!rejection_response(&reject).contains(secret));
    }

    // --- 2. dashboard REST --------------------------------------------------

    fn allow(_tier: &str) -> bool {
        true
    }

    fn deny(_tier: &str) -> bool {
        false
    }

    #[test]
    fn dashboard_builder_installs_only_injected_seams() {
        let auth: AuthDecision = Box::new(allow);
        let rest = build_dashboard_rest(auth, "default", None, None, None, None);
        let body = json!({"config": {"model": "gpt"}});
        let outcome = rest.dispatch("PUT", "/api/config", &body, &json!({}));
        assert_eq!(outcome.status, 501);

        let seam: WriteSeam = Box::new(|body: &Value, profile: &str| {
            Ok(json!({"profile": profile, "model": body["config"]["model"]}))
        });
        let auth: AuthDecision = Box::new(allow);
        let rest = build_dashboard_rest(auth, "default", Some(seam), None, None, None);
        let outcome = rest.dispatch("PUT", "/api/config", &body, &json!({}));
        assert!(outcome.is_success());
        assert_eq!(outcome.body["profile"], json!("default"));
        assert_eq!(outcome.body["model"], json!("gpt"));
    }

    #[test]
    fn dashboard_builder_fails_closed_without_echoing_a_secret() {
        let secret = "sk-LIVE-WIRE-DASH-SECRET";
        let auth: AuthDecision = Box::new(allow);
        let rest = build_dashboard_rest(auth, "default", None, None, None, None);
        let outcome = rest.dispatch(
            "PUT",
            "/api/config",
            &json!({"config": {"api_key": secret}}),
            &json!({}),
        );
        assert_eq!(outcome.status, 403);
        let encoded = serde_json::to_string(&outcome.body).unwrap_or_default();
        assert!(!encoded.contains(secret));

        let auth: AuthDecision = Box::new(deny);
        let rest = build_dashboard_rest(auth, "default", None, None, None, None);
        let outcome = rest.dispatch("PUT", "/api/config", &json!({"config": {}}), &json!({}));
        assert_eq!(outcome.status, 401);

        let seam: WriteSeam = Box::new(|_body: &Value, _profile: &str| Err(SeamError::Rejected));
        let auth: AuthDecision = Box::new(allow);
        let rest = build_dashboard_rest(auth, "", Some(seam), None, None, None);
        let outcome = rest.dispatch("PUT", "/api/config", &json!({"config": {}}), &json!({}));
        assert_eq!(outcome.status, 403);
    }

    // --- 3. persistence guards ---------------------------------------------

    static NEXT_DB: AtomicU64 = AtomicU64::new(0);

    fn temp_db(tag: &str) -> PathBuf {
        let n = NEXT_DB.fetch_add(1, Ordering::Relaxed);
        PathBuf::from(format!(
            "hermes-wire-bindings-{tag}-{}-{n}.db",
            std::process::id()
        ))
    }

    fn cleanup(path: &Path) {
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn persistence_builder_opens_injected_path_and_refuses_corruption() {
        let db = temp_db("open");
        let guards = build_persistence_guards(&db).expect("open");
        assert_eq!(guards.path(), db.as_path());
        drop(guards);
        cleanup(&db);

        let secret = "sk-LIVE-WIRE-GUARDS-SECRET";
        let bad = temp_db("corrupt");
        std::fs::write(&bad, secret.as_bytes()).expect("garbage store");
        let refusal = build_persistence_guards(&bad).unwrap_err();
        assert_eq!(
            refusal,
            WireRefusal::Persistence(PersistenceGuardsError::CorruptStore)
        );
        let rendered = format!(
            "{:?} {} {} {}",
            refusal,
            refusal,
            refusal.as_str(),
            refusal.message()
        );
        assert!(!rendered.contains(secret));
        assert!(refusal.ticket_refusal().is_none());
        cleanup(&bad);
    }

    // --- 4. skill injector --------------------------------------------------

    fn skill_scope() -> ProfileScope {
        ProfileScope {
            profile: "default".to_string(),
            home: "/homes/wire".to_string(),
            project: String::new(),
        }
    }

    fn skill(name: &str, body: &str, keyword: &str) -> Value {
        json!({
            "name": name,
            "source": "official",
            "body": body,
            "home": "/homes/wire",
            "keywords": [keyword],
            "frontmatter": {
                "has_fence": true,
                "name": name,
                "dir_name": name,
                "description": "Do one useful thing.",
                "required_fields_present": true,
                "has_tags": true
            },
            "path": {
                "skill_root": format!("/homes/wire/skills/{name}"),
                "relative_path": "SKILL.md"
            },
            "activation": { "platform": "win32" }
        })
    }

    fn turn_messages() -> Vec<Message> {
        vec![
            Message::text("system", "SYS byte-stable"),
            Message::text("user", "please deploy now"),
        ]
    }

    fn turn_facts(turn_id: &str) -> TurnFacts {
        TurnFacts {
            turn_id: turn_id.to_string(),
            now_ms: 100,
        }
    }

    #[test]
    fn skill_builder_appends_one_user_row_without_touching_prior_rows() {
        let catalog = json!([skill("deploy", "DEPLOY BODY", "deploy")]);
        let mut injector = build_skill_injector(catalog, skill_scope(), Vec::new());
        let original = turn_messages();
        let out = apply_turn_injection(&mut injector, original.clone(), &turn_facts("turn-1"));

        assert_eq!(out.len(), original.len() + 1);
        assert_eq!(out[0].role, original[0].role);
        assert_eq!(out[0].text_content(), original[0].text_content());
        assert_eq!(out[1].text_content(), original[1].text_content());
        assert_eq!(out[2].role, "user");
        assert!(out[2].text_content().contains("DEPLOY BODY"));

        let replay = apply_turn_injection(&mut injector, out.clone(), &turn_facts("turn-1"));
        assert_eq!(replay.len(), out.len());
    }

    #[test]
    fn skill_refusal_is_inert_and_never_echoes_skill_content() {
        let secret = "SUPER_SECRET_SKILL_BODY_9F3A";
        let mut entry = skill("deploy", secret, "deploy");
        entry["source"] = json!("someone/random");
        entry["findings"] = json!([{
            "pattern_id": "prompt_injection_ignore",
            "severity": "critical",
            "category": "injection",
            "file": "SKILL.md"
        }]);
        let mut injector = build_skill_injector(json!([entry]), skill_scope(), Vec::new());
        let original = turn_messages();
        let out = apply_turn_injection(&mut injector, original.clone(), &turn_facts("turn-2"));
        assert_eq!(out.len(), original.len());
        for message in &out {
            assert!(!message.text_content().contains(secret));
        }
    }

    // --- 5. slash runtime ---------------------------------------------------

    fn slash_registry() -> BTreeMap<String, CommandSpec> {
        let mut registry = BTreeMap::new();
        registry.insert("echo".to_string(), CommandSpec::any());
        registry.insert(
            "whoami".to_string(),
            CommandSpec::for_capability("session:read"),
        );
        registry
    }

    #[test]
    fn slash_builder_executes_admitted_command_verbatim() {
        let counter = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&counter);
        let runtime =
            build_slash_runtime("default", slash_registry(), move |name, args, profile| {
                observed.fetch_add(1, Ordering::SeqCst);
                assert_eq!(name, "echo");
                assert_eq!(args, &["payload".to_string()][..]);
                assert_eq!(profile, "default");
                Ok(json!({"ok": true, "echo": args[0]}))
            });
        let result = maybe_execute(&runtime, "/echo payload", &SlashFacts::default());
        assert_eq!(counter.load(Ordering::SeqCst), 1);
        assert_eq!(
            result,
            SlashResult::Executed {
                output: json!({"ok": true, "echo": "payload"})
            }
        );
    }

    #[test]
    fn slash_refusals_are_closed_and_never_echo_the_raw_line() {
        let secret = "sk-LIVE-WIRE-SLASH-SECRET";
        let runtime = build_slash_runtime("default", slash_registry(), |_name, _args, _profile| {
            Ok(Value::Null)
        });

        let unknown = maybe_execute(
            &runtime,
            &format!("/not-a-command {secret}"),
            &SlashFacts::default(),
        );
        assert_eq!(unknown, SlashResult::Refused(SlashRefusal::UnknownCommand));
        assert!(!format!("{unknown:?}").contains(secret));

        let gated = maybe_execute(&runtime, "/whoami", &SlashFacts::default());
        assert_eq!(gated, SlashResult::Refused(SlashRefusal::MissingCapability));
        assert!(!format!("{gated:?}").contains(secret));

        let foreign = SlashFacts {
            actor_profile: Some("other".to_string()),
            ..SlashFacts::default()
        };
        let refused = maybe_execute(&runtime, "/echo payload", &foreign);
        assert_eq!(refused, SlashResult::Refused(SlashRefusal::WrongProfile));
    }
}
