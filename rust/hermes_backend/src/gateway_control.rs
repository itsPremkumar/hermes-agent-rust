//! Pure decision core for the **gateway control socket** verbs Electron/dashboard use to discover a
//! gateway and mint one-use tickets.
//!
//! Rust port of the *decision layer* in:
//!
//! * `gateway/control_socket.py:333-380` (`GatewayControlServer.handle_request_line`) — the
//!   `{protocol, id, verb, params}` envelope, one-line/one-reply routing, the unknown-verb answer
//!   and the typed request validation shared by the two privileged verbs; and `:382-410`
//!   (`_session_ticket`) — the fail-closed bootstrap envelope/parameter/subject checks.
//! * `gateway/control_resolve.py:18-37,106-136` — the strict `resolve-profile` envelope and the
//!   credential-free resolve result shape (including sorted endpoint capabilities and the WS
//!   dial fields).
//! * `gateway/control_dispatch.py:17-28` — verb-based scheduling is NOT authorization; the peer
//!   gate stays a listener concern and the core refuses every privileged verb without an injected
//!   authenticated peer.
//! * `gateway/status.py:179-201` and `gateway/runtime_bootstrap.py:9-56` — the identify/status/
//!   ticket reply shapes; TTL and the store's accept/reject rules are **reused**, not reimplemented,
//!   from [`crate::gateway_tickets`].
//! * `apps/desktop/electron/local-gateway.ts:618-683` — the desktop request
//!   `{profile_id, instance_id, purpose, ...ticketScope(purpose)}`, the worker id + window binding
//!   of the reply (`instance_id`, `profile_id`, `ticket`), and `ticketScope`: interactive → `host`,
//!   every other purpose → the one named profile.
//!
//! This module is deliberately a **pure decision layer**: every socket, clock, environment,
//! filesystem, process identity, ticket store and peer check is an injected fact. No verb here
//! mints, reads or writes a ticket: a ticket string is only ever echoed from the injected mint
//! result, and a missing one is an error. In particular it never infers process identity from
//! argv or from an ambient environment variable — a real caller binds the owning profile scope
//! before collecting these facts (see `gateway/AGENTS.md` § Profile scope).
//!
//! Fixtures: `migration/fixtures/gateway_control.json` (generator
//! `migration/gen_gateway_control_fixtures.py`, Python freshness guard
//! `migration/test_gateway_control_parity.py`).

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::gateway_attach::{GATEWAY_WS_PROTOCOL, GATEWAY_WS_TICKET_PREFIX};
use crate::gateway_tickets::{
    TICKET_TTL_SECONDS, TicketFacts, TicketMatchKind, TicketVerdict, ticket_matches,
};

/// `gateway.control_socket.CONTROL_PROTOCOL_VERSION`.
pub const CONTROL_PROTOCOL_VERSION: u32 = 1;
/// `gateway.control_resolve.RESOLVE_PROTOCOL`.
pub const RESOLVE_PROTOCOL: u32 = 1;
/// `control_resolve._MAX_ID_CHARS`.
pub const MAX_ID_CHARS: usize = 128;
/// `control_resolve._MAX_HOME_CHARS`.
pub const MAX_HOME_CHARS: usize = 4096;
/// `GatewayControlServer._session_ticket`'s inline subject length cap.
pub const MAX_SUBJECT_CHARS: usize = 256;
/// `GatewayControlServer._handlers` with no injected `verb_handlers`, sorted as Python sorts them.
/// `resolve-profile` and `session-ticket` are separate branches in the real server and are
/// deliberately NOT listed there; they are still routable through [`CONTROL_VERBS`].
pub const DEFAULT_SUPPORTED_VERBS: [&str; 2] = ["identify", "status"];

// --------------------------------------------------------------------------- #
// Typed request facts (everything caller-injected, Python-equivalent defaults)
// --------------------------------------------------------------------------- #

/// How the one JSON request line entered `handle_request_line`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestShape {
    /// Valid JSON object; the remaining request facts apply.
    #[default]
    Object,
    /// Valid JSON but not a dict (`request must be a JSON object`).
    NotObject,
    /// `json.loads` raised (normalized; the real error text is unstable).
    NotJson,
}

/// The `id` as the real server sees it. An invalid id is still echoed back verbatim: Python adds
/// `response["id"] = request_id` whenever it is not `None`, whatever its type.
// `Invalid` carries a JSON `Value` (which is `PartialEq`, not `Eq`), so no `Eq` derive here.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RequestId {
    #[default]
    Absent,
    Invalid {
        #[serde(default)]
        echo: Value,
    },
    Int {
        value: i64,
    },
    Text {
        value: String,
    },
}

impl RequestId {
    /// The value Python would copy onto the reply (`None` means omit the key).
    pub fn echo(&self) -> Option<Value> {
        match self {
            Self::Absent => None,
            Self::Invalid { echo } => Some(Value::clone(echo)),
            Self::Int { value } => Some(json!(*value)),
            Self::Text { value } => Some(json!(value)),
        }
    }

    /// `control_resolve._requested_home`'s `id` rule (bool and other types are rejected).
    pub fn acceptable(&self) -> bool {
        match self {
            Self::Int { .. } => true,
            Self::Text { value } => value.chars().count() <= MAX_ID_CHARS,
            Self::Absent | Self::Invalid { .. } => false,
        }
    }
}

/// Every external fact the control decisions read. Fields are flat so a fixture (or a live caller)
/// can inject them without constructing nested objects, and every field has the Python default.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ControlFacts {
    // --- request envelope / routing (control_socket.handle_request_line) -----------------------
    pub request_shape: RequestShape,
    pub request_id: RequestId,
    pub verb: String,
    /// `repr()` of the raw verb, used by `unknown verb: ...` (e.g. `'bogus'`, `None`, `7`).
    pub verb_repr: String,
    /// `request.get("protocol") == 1` as Python evaluates it (`True == 1` is true there).
    pub protocol_is_one: bool,
    /// `type(request.get("protocol")) is int` — `control_resolve` is stricter than the others.
    pub protocol_is_strict_int: bool,
    /// The actual top-level keys of the request object.
    pub envelope_keys: Vec<String>,
    /// The actual keys of the `params` object (empty when absent/not a dict).
    pub params_keys: Vec<String>,
    /// Injected handler names; empty means the default `identify`/`status` pair.
    pub supported_verbs: Vec<String>,

    // --- peer / authority (the trust boundary is injected, never inferred) ----------------------
    pub peer_subject: Option<String>,
    /// Whether a real `TicketStore` is attached to this listener.
    pub authority_available: bool,

    // --- identify (build_identify_payload) ------------------------------------------------------
    pub kind: String,
    pub pid: i64,
    pub start_time: f64,
    pub hermes_home: String,
    /// `_profile_label_for_home(hermes_home)` — JSON null when unlabeled.
    pub profile_label: Option<String>,
    pub supervisor: String,
    pub launch_supervisor: String,
    pub code_sha: Option<String>,
    pub code_version: Option<String>,
    pub served_profiles: Vec<String>,

    // --- status (build_status_payload over a runtime snapshot) ----------------------------------
    pub gateway_running: bool,
    pub gateway_state: String,
    pub status_profile_id: String,
    pub status_instance_id: String,
    pub status_capabilities: Vec<String>,
    /// Injected `time.time()` — the core never reads a clock.
    pub answered_at: f64,
    /// Injected `os.getpid()`.
    pub answering_pid: i64,
    pub status_served_profiles: Vec<String>,

    // --- resolve-profile (control_resolve.resolve_profile) --------------------------------------
    pub requested_home: String,
    pub resolve_state: String,
    pub resolve_reason_code: Option<String>,
    pub resolve_detail: Option<String>,
    pub resolve_attachable: bool,
    pub resolve_update_fenced: bool,
    /// `None`, `"self"` or `"host"` — JSON null when this socket is not the owner.
    pub resolve_control: Option<String>,
    pub resolve_message: Option<String>,
    pub install_code_sha: Option<String>,
    pub endpoint_present: bool,
    pub endpoint_profile_id: String,
    pub endpoint_instance_id: String,
    pub endpoint_authority_epoch: u64,
    pub endpoint_runtime_protocol: u32,
    pub endpoint_api_origin: String,
    pub endpoint_supervisor: String,
    pub endpoint_capabilities: Vec<String>,
    pub endpoint_control_home: Option<String>,
    pub endpoint_code_sha: Option<String>,
    pub endpoint_ws_url: String,

    // --- session-ticket (control_socket._session_ticket + desktop ticketScope) ------------------
    pub ticket_profile_id: String,
    pub ticket_instance_id: String,
    pub ticket_purpose: String,
    /// Effective scope: `"profile"` when the client omitted `scope`, else the requested value.
    pub ticket_scope: String,
    pub ticket_scope_present: bool,
    /// Effective subject: `peer_subject` unless the client forwarded one.
    pub ticket_subject: String,
    /// `_structured_login_subject(subject)` — `auth:v1:[provider, issuer, user]`.
    pub ticket_subject_is_structured: bool,
    /// Effective `params.get("restart_wait", "refuse")`.
    pub ticket_restart_wait: String,
    pub store_instance_id: String,
    /// The served set that `TicketStore.mint` checks against.
    pub ticket_served_profiles: Vec<String>,
    pub ticket_capacity_available: bool,
    /// The mint callable's return value. `None` is a refusal, never a fabricated grant.
    pub minted_ticket: Option<String>,
}

impl ControlFacts {
    pub fn from_value(raw: &Value) -> Self {
        serde_json::from_value(Value::clone(raw)).unwrap_or_default()
    }
}

// --------------------------------------------------------------------------- #
// Typed results (Serialize; declaration order == the real result key order)
// --------------------------------------------------------------------------- #

/// `build_identify_payload()`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct IdentifyResult {
    pub protocol: u32,
    pub kind: String,
    pub pid: i64,
    pub start_time: f64,
    pub hermes_home: String,
    pub profile: Option<String>,
    pub supervisor: String,
    pub launch_supervisor: String,
    pub code_sha: Option<String>,
    pub code_version: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub served_profiles: Vec<String>,
}

/// `build_status_payload()` over an injected runtime snapshot.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StatusResult {
    pub gateway_running: bool,
    pub gateway_state: String,
    pub profile_id: String,
    pub instance_id: String,
    pub capabilities: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub served_profiles: Vec<String>,
    pub protocol: u32,
    pub answered_at: f64,
    pub answering_pid: i64,
}

/// `asdict(GatewayEndpoint)` plus the three dial fields `control_resolve` appends.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ResolveEndpointResult {
    pub profile_id: String,
    pub instance_id: String,
    pub authority_epoch: u64,
    pub runtime_protocol: u32,
    pub api_origin: String,
    pub supervisor: String,
    /// `sorted(endpoint.capabilities)` in the real handler.
    pub capabilities: Vec<String>,
    pub control_home: Option<String>,
    pub code_sha: Option<String>,
    pub ws_url: String,
    pub ws_protocol: String,
    pub ticket_protocol_prefix: String,
}

/// `resolve_profile()`'s `result` object. Credential-free by construction.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ResolveResult {
    pub resolve_protocol: u32,
    pub state: String,
    pub reason_code: Option<String>,
    pub detail: Option<String>,
    pub attachable: bool,
    pub update_fenced: bool,
    pub control: Option<String>,
    pub message: Option<String>,
    pub endpoint: Option<ResolveEndpointResult>,
    pub install_code_sha: Option<String>,
}

/// `_session_ticket()`'s `result` object. Produced only after the injected mint succeeded.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TicketGrantResult {
    pub ticket: String,
    pub expires_in_seconds: u64,
    pub instance_id: String,
    pub profile_id: String,
    pub runtime_protocol: u32,
}

/// One verb's successful `result`, kept untagged so it serializes as a plain object.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum ControlResult {
    Identify(IdentifyResult),
    Status(StatusResult),
    Resolve(ResolveResult),
    Ticket(TicketGrantResult),
}

impl ControlResult {
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

// --------------------------------------------------------------------------- #
// Typed errors and the response envelope
// --------------------------------------------------------------------------- #

/// Every way the core declines to answer a verb with a result. `message()` is the exact Python
/// `f"{error_type_name(exc)}: {exc}"` text; `as_str()` is a stable machine-readable code for Rust
/// callers (the wire only carries `message`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlError {
    UnknownVerb {
        verb_repr: String,
    },
    RequestMustBeObject,
    RequestNotJson,
    InvalidResolveEnvelope,
    InvalidResolveParameters,
    AuthenticatedRuntimeUnavailable,
    InvalidBootstrapEnvelope,
    InvalidBootstrapParameters,
    StaleRuntimeInstance,
    InvalidBootstrapSubject,
    /// A served-set binding refusal where the requested profile is not served by this gateway.
    UnknownProfile,
    /// Any other mint refusal (purpose/scope/subject/capacity).
    MintRejected {
        capacity: bool,
    },
    /// The store accepted but returned no ticket string: never synthesize a grant.
    TicketNotMinted,
    /// A verb the listener owns (private handlers, injected `verb_handlers`): no pure verdict.
    DeferredVerb {
        verb: String,
    },
}

impl ControlError {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::UnknownVerb { .. } => "unknown_verb",
            Self::RequestMustBeObject => "request_must_be_object",
            Self::RequestNotJson => "request_not_json",
            Self::InvalidResolveEnvelope => "invalid_resolve_envelope",
            Self::InvalidResolveParameters => "invalid_resolve_parameters",
            Self::AuthenticatedRuntimeUnavailable => "authenticated_runtime_unavailable",
            Self::InvalidBootstrapEnvelope => "invalid_bootstrap_envelope",
            Self::InvalidBootstrapParameters => "invalid_bootstrap_parameters",
            Self::StaleRuntimeInstance => "stale_runtime_instance",
            Self::InvalidBootstrapSubject => "invalid_bootstrap_subject",
            Self::UnknownProfile => "unknown_profile",
            Self::MintRejected { .. } => "mint_rejected",
            Self::TicketNotMinted => "ticket_not_minted",
            Self::DeferredVerb { .. } => "deferred_verb",
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::UnknownVerb { verb_repr } => format!("unknown verb: {verb_repr}"),
            Self::RequestMustBeObject => "ValueError: request must be a JSON object".to_string(),
            Self::RequestNotJson => "ValueError: request line is not JSON".to_string(),
            Self::InvalidResolveEnvelope => "PermissionError: invalid resolve envelope".to_string(),
            Self::InvalidResolveParameters => {
                "PermissionError: invalid resolve parameters".to_string()
            }
            Self::AuthenticatedRuntimeUnavailable => {
                "PermissionError: authenticated runtime bootstrap unavailable".to_string()
            }
            Self::InvalidBootstrapEnvelope => {
                "PermissionError: invalid bootstrap envelope".to_string()
            }
            Self::InvalidBootstrapParameters => {
                "PermissionError: invalid bootstrap parameters".to_string()
            }
            Self::StaleRuntimeInstance => "PermissionError: stale runtime instance".to_string(),
            Self::InvalidBootstrapSubject => {
                "PermissionError: invalid bootstrap subject".to_string()
            }
            // Python's TicketStore reports an unserved profile with the same generic message;
            // only the typed code distinguishes it for Rust callers.
            Self::UnknownProfile => "PermissionError: bootstrap binding rejected".to_string(),
            Self::MintRejected { capacity: true } => {
                "PermissionError: bootstrap capacity exhausted".to_string()
            }
            Self::MintRejected { capacity: false } => {
                "PermissionError: bootstrap binding rejected".to_string()
            }
            Self::TicketNotMinted => "PermissionError: ticket not minted".to_string(),
            Self::DeferredVerb { .. } => {
                "PermissionError: authenticated private request required".to_string()
            }
        }
    }
}

/// The one-line response. Field order is fixed for deterministic serialization; JSON object order
/// is not part of the wire contract (Python inserts `error` before `protocol`, which parses the
/// same). `result` and `error` are mutually exclusive.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ControlEnvelope {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub protocol: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supported_verbs: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<Value>,
}

impl ControlEnvelope {
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    pub fn is_ok(&self) -> bool {
        self.ok
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
}

// --------------------------------------------------------------------------- #
// Request validation (pure string/field checks — no paths are opened)
// --------------------------------------------------------------------------- #

const ENVELOPE_KEYS: [&str; 4] = ["protocol", "verb", "id", "params"];

fn envelope_keys_allowed(facts: &ControlFacts) -> bool {
    facts
        .envelope_keys
        .iter()
        .all(|key| ENVELOPE_KEYS.contains(&key.as_str()))
}

fn params_exact(facts: &ControlFacts, wanted: &[&str]) -> bool {
    facts.params_keys.len() == wanted.len()
        && wanted
            .iter()
            .all(|key| facts.params_keys.iter().any(|actual| actual == key))
}

/// `control_resolve._plain_spelling` plus `os.path.isabs`, answered from the string alone. Both
/// POSIX (`/homes/alice`) and Windows (`C:\homes\alice`, UNC) absolute spellings are accepted;
/// `.`/`..`/empty/repeated components are refused before anything under the home is read.
fn plain_absolute_home(home: &str) -> bool {
    if home.is_empty() || home.chars().count() > MAX_HOME_CHARS || home.contains('\0') {
        return false;
    }
    let (drive, rest) = match home.as_bytes() {
        [a, b':', c, ..] if a.is_ascii_alphabetic() && (*c == b'/' || *c == b'\\') => {
            (&home[..2], &home[2..])
        }
        _ => ("", home),
    };
    if drive.is_empty() && !home.starts_with('/') && !home.starts_with('\\') {
        return false;
    }
    let mut parts = rest.split(['/', '\\']);
    if parts.next() != Some("") {
        return false;
    }
    parts.all(|part| !part.is_empty() && part != "." && part != "..")
}

/// `auth:v1:[provider, issuer, user]` — the only subject a same-user peer may forward. Exposed so
/// the listener can compute the injected `ControlFacts::ticket_subject_is_structured` fact with the
/// same pure parser instead of duplicating the format check.
pub fn is_structured_login_subject(subject: &str) -> bool {
    let Some(payload) = subject.strip_prefix("auth:v1:") else {
        return false;
    };
    matches!(
        serde_json::from_str::<Vec<String>>(payload),
        Ok(parts) if parts.len() == 3
    )
}

// --------------------------------------------------------------------------- #
// Table-driven verb dispatch
// --------------------------------------------------------------------------- #

type VerbHandler = fn(&ControlFacts) -> Result<ControlResult, ControlError>;

/// The four core verbs in sorted order. A listener's private/injected verbs are not here: the
/// core refuses to guess their result (`DeferredVerb`) and the live handler owns them.
pub const CONTROL_VERBS: [(&str, VerbHandler); 4] = [
    ("identify", identify_result),
    ("resolve-profile", resolve_result),
    ("session-ticket", ticket_result),
    ("status", status_result),
];

/// All routable verb names in deterministic (sorted) order.
pub fn control_verb_names() -> Vec<&'static str> {
    CONTROL_VERBS.iter().map(|(name, _)| *name).collect()
}

/// The unknown-verb answer's `supported_verbs`: the injected handler names, sorted and deduped.
/// Empty facts use the default `identify`/`status` pair, exactly like a plain Python server.
pub fn supported_verbs(facts: &ControlFacts) -> Vec<String> {
    let mut names: Vec<String> = if facts.supported_verbs.is_empty() {
        DEFAULT_SUPPORTED_VERBS
            .iter()
            .map(|name| (*name).to_string())
            .collect()
    } else {
        facts.supported_verbs.clone()
    };
    names.sort();
    names.dedup();
    names
}

/// Decide one verb's typed result. Anything outside the table is a typed unknown verb; a verb the
/// caller declares as listener-owned is a typed `DeferredVerb`, never a fabricated result.
pub fn decide(facts: &ControlFacts) -> Result<ControlResult, ControlError> {
    match facts.request_shape {
        RequestShape::NotObject => return Err(ControlError::RequestMustBeObject),
        RequestShape::NotJson => return Err(ControlError::RequestNotJson),
        RequestShape::Object => {}
    }
    let Some((_, handler)) = CONTROL_VERBS.iter().find(|(name, _)| *name == facts.verb) else {
        if supported_verbs(facts).contains(&facts.verb) {
            return Err(ControlError::DeferredVerb {
                verb: facts.verb.clone(),
            });
        }
        return Err(ControlError::UnknownVerb {
            verb_repr: if facts.verb_repr.is_empty() {
                format!("'{}'", facts.verb)
            } else {
                facts.verb_repr.clone()
            },
        });
    };
    handler(facts)
}

/// Build the complete reply to one request line. Errors are carried in the envelope, never as a
/// `Result`, because the real server always answers with a line.
pub fn dispatch(facts: &ControlFacts) -> ControlEnvelope {
    let mut supported = None;
    let (ok, result, error) = match decide(facts) {
        Ok(verdict) => (true, Some(verdict.to_value()), None),
        Err(err) => {
            if matches!(&err, ControlError::UnknownVerb { .. }) {
                supported = Some(supported_verbs(facts));
            }
            (false, None, Some(err.message()))
        }
    };
    ControlEnvelope {
        ok,
        result,
        error,
        protocol: CONTROL_PROTOCOL_VERSION,
        supported_verbs: supported,
        id: facts.request_id.echo(),
    }
}

fn identify_result(facts: &ControlFacts) -> Result<ControlResult, ControlError> {
    Ok(ControlResult::Identify(IdentifyResult {
        protocol: CONTROL_PROTOCOL_VERSION,
        kind: facts.kind.clone(),
        pid: facts.pid,
        start_time: facts.start_time,
        hermes_home: facts.hermes_home.clone(),
        profile: facts.profile_label.clone(),
        supervisor: facts.supervisor.clone(),
        launch_supervisor: facts.launch_supervisor.clone(),
        code_sha: facts.code_sha.clone(),
        code_version: facts.code_version.clone(),
        served_profiles: facts.served_profiles.clone(),
    }))
}

fn status_result(facts: &ControlFacts) -> Result<ControlResult, ControlError> {
    let mut capabilities = facts.status_capabilities.clone();
    capabilities.sort();
    Ok(ControlResult::Status(StatusResult {
        gateway_running: facts.gateway_running,
        gateway_state: facts.gateway_state.clone(),
        profile_id: facts.status_profile_id.clone(),
        instance_id: facts.status_instance_id.clone(),
        capabilities,
        served_profiles: facts.status_served_profiles.clone(),
        protocol: CONTROL_PROTOCOL_VERSION,
        answered_at: facts.answered_at,
        answering_pid: facts.answering_pid,
    }))
}

fn resolve_result(facts: &ControlFacts) -> Result<ControlResult, ControlError> {
    if !envelope_keys_allowed(facts)
        || !facts.protocol_is_strict_int
        || !facts.protocol_is_one
        || !facts.request_id.acceptable()
    {
        return Err(ControlError::InvalidResolveEnvelope);
    }
    if !params_exact(facts, &["home"]) || !plain_absolute_home(&facts.requested_home) {
        return Err(ControlError::InvalidResolveParameters);
    }
    let endpoint = if facts.endpoint_present {
        let mut capabilities = facts.endpoint_capabilities.clone();
        capabilities.sort();
        Some(ResolveEndpointResult {
            profile_id: facts.endpoint_profile_id.clone(),
            instance_id: facts.endpoint_instance_id.clone(),
            authority_epoch: facts.endpoint_authority_epoch,
            runtime_protocol: facts.endpoint_runtime_protocol,
            api_origin: facts.endpoint_api_origin.clone(),
            supervisor: facts.endpoint_supervisor.clone(),
            capabilities,
            control_home: facts.endpoint_control_home.clone(),
            code_sha: facts.endpoint_code_sha.clone(),
            ws_url: facts.endpoint_ws_url.clone(),
            ws_protocol: GATEWAY_WS_PROTOCOL.to_string(),
            ticket_protocol_prefix: GATEWAY_WS_TICKET_PREFIX.to_string(),
        })
    } else {
        None
    };
    Ok(ControlResult::Resolve(ResolveResult {
        resolve_protocol: RESOLVE_PROTOCOL,
        state: facts.resolve_state.clone(),
        reason_code: facts.resolve_reason_code.clone(),
        detail: facts.resolve_detail.clone(),
        attachable: facts.resolve_attachable,
        update_fenced: facts.resolve_update_fenced,
        control: facts.resolve_control.clone(),
        message: facts.resolve_message.clone(),
        endpoint,
        install_code_sha: facts.install_code_sha.clone(),
    }))
}

/// Parse the client scope. An omitted scope is the Python default `"profile"`; an empty string
/// that was explicitly present is invalid, so it maps to `TicketScope::Invalid` and is rejected
/// by `ticket_matches`.
fn effective_scope(facts: &ControlFacts) -> crate::gateway_tickets::TicketScope {
    let scope = if facts.ticket_scope_present {
        facts.ticket_scope.as_str()
    } else if facts.ticket_scope.is_empty() {
        "profile"
    } else {
        facts.ticket_scope.as_str()
    };
    match scope {
        "profile" => crate::gateway_tickets::TicketScope::Profile,
        "host" => crate::gateway_tickets::TicketScope::Host,
        _ => crate::gateway_tickets::TicketScope::Invalid,
    }
}

fn ticket_result(facts: &ControlFacts) -> Result<ControlResult, ControlError> {
    // Peer and store are the trust boundary; scheduling a verb never authorizes it.
    let peer = facts.peer_subject.as_deref().unwrap_or("");
    if peer.is_empty() || !facts.authority_available {
        return Err(ControlError::AuthenticatedRuntimeUnavailable);
    }
    if !envelope_keys_allowed(facts) || !facts.protocol_is_one {
        return Err(ControlError::InvalidBootstrapEnvelope);
    }
    const REQUIRED: [&str; 3] = ["profile_id", "instance_id", "purpose"];
    const ALLOWED: [&str; 6] = [
        "profile_id",
        "instance_id",
        "purpose",
        "scope",
        "subject",
        "restart_wait",
    ];
    if !REQUIRED
        .iter()
        .all(|key| facts.params_keys.iter().any(|k| k == key))
        || !facts
            .params_keys
            .iter()
            .all(|key| ALLOWED.contains(&key.as_str()))
        || facts.ticket_restart_wait != "refuse"
    {
        return Err(ControlError::InvalidBootstrapParameters);
    }
    if facts.ticket_instance_id != facts.store_instance_id {
        return Err(ControlError::StaleRuntimeInstance);
    }
    let subject = if facts.ticket_subject.is_empty() {
        peer
    } else {
        &facts.ticket_subject
    };
    if subject.is_empty()
        || subject.chars().count() > MAX_SUBJECT_CHARS
        || (!facts.ticket_subject_is_structured && subject != peer)
    {
        return Err(ControlError::InvalidBootstrapSubject);
    }

    // Reuse the store's accept/reject decision — do not duplicate its binding rules here.
    let mint_facts = TicketFacts {
        served_profiles: facts.ticket_served_profiles.clone(),
        mint_profile_id: facts.ticket_profile_id.clone(),
        mint_purpose: facts.ticket_purpose.clone(),
        mint_subject_present: !subject.is_empty(),
        mint_scope: effective_scope(facts),
        mint_capacity_available: facts.ticket_capacity_available,
        // `TicketFacts::default()` intentionally selects Redeem; a mint must be explicit.
        match_kind: TicketMatchKind::Mint,
        ..TicketFacts::default()
    };
    let verdict = ticket_matches(&mint_facts);
    if verdict == TicketVerdict::Accepted {
        let Some(ticket) = facts.minted_ticket.as_deref().filter(|t| !t.is_empty()) else {
            return Err(ControlError::TicketNotMinted);
        };
        return Ok(ControlResult::Ticket(TicketGrantResult {
            ticket: ticket.to_string(),
            expires_in_seconds: TICKET_TTL_SECONDS,
            instance_id: facts.store_instance_id.clone(),
            profile_id: facts.ticket_profile_id.clone(),
            runtime_protocol: CONTROL_PROTOCOL_VERSION,
        }));
    }
    match verdict {
        TicketVerdict::CapacityExhausted => Err(ControlError::MintRejected { capacity: true }),
        TicketVerdict::BindingRejected => {
            if facts
                .ticket_served_profiles
                .iter()
                .any(|profile| profile == &facts.ticket_profile_id)
            {
                Err(ControlError::MintRejected { capacity: false })
            } else {
                Err(ControlError::UnknownProfile)
            }
        }
        _ => Err(ControlError::MintRejected { capacity: false }),
    }
}

// --------------------------------------------------------------------------- #
// Unit tests: request validation, error shapes, scope binding, fail-closed minting
// --------------------------------------------------------------------------- #

#[cfg(test)]
mod tests {
    use super::*;

    fn ready_facts() -> ControlFacts {
        ControlFacts {
            request_shape: RequestShape::Object,
            request_id: RequestId::Int { value: 1 },
            protocol_is_one: true,
            protocol_is_strict_int: true,
            envelope_keys: vec![
                "protocol".into(),
                "verb".into(),
                "id".into(),
                "params".into(),
            ],
            peer_subject: Some("uid:501".into()),
            authority_available: true,
            store_instance_id: "i-1".into(),
            ticket_served_profiles: vec!["default".into(), "alice".into()],
            ticket_capacity_available: true,
            minted_ticket: Some("tk-minted".into()),
            ticket_subject: "uid:501".into(),
            ticket_purpose: "interactive".into(),
            ticket_profile_id: "alice".into(),
            ticket_instance_id: "i-1".into(),
            ticket_scope: "profile".into(),
            ticket_restart_wait: "refuse".into(),
            ..ControlFacts::default()
        }
    }

    #[test]
    fn defaults_are_python_defaults() {
        let facts = ControlFacts::from_value(&Value::Null);
        assert_eq!(facts, ControlFacts::default());
        assert_eq!(super::supported_verbs(&facts), vec!["identify", "status"]);
        assert_eq!(CONTROL_VERBS.len(), 4);
        assert_eq!(
            control_verb_names(),
            vec!["identify", "resolve-profile", "session-ticket", "status"]
        );
        assert_eq!(TICKET_TTL_SECONDS, 30);
    }

    #[test]
    fn unknown_verb_is_typed_and_lists_injected_handlers() {
        let mut facts = ready_facts();
        facts.verb = "bogus".into();
        facts.verb_repr = "'bogus'".into();
        facts.supported_verbs = vec!["status".into(), "identify".into(), "identify".into()];
        let envelope = dispatch(&facts);
        assert!(!envelope.is_ok());
        assert_eq!(envelope.error(), Some("unknown verb: 'bogus'"));
        assert_eq!(
            envelope.supported_verbs,
            Some(vec!["identify".into(), "status".into()])
        );
        assert_eq!(envelope.id, Some(json!(1)));
    }

    #[test]
    fn request_shape_and_id_errors_are_distinct() {
        let mut facts = ready_facts();
        facts.request_shape = RequestShape::NotObject;
        assert_eq!(
            decide(&facts).unwrap_err(),
            ControlError::RequestMustBeObject
        );
        facts.request_shape = RequestShape::Object;
        facts.verb = "bogus".into();
        facts.verb_repr = "'bogus'".into();
        facts.request_id = RequestId::Invalid { echo: json!(true) };
        let envelope = dispatch(&facts);
        assert_eq!(envelope.error(), Some("unknown verb: 'bogus'"));
        assert_eq!(envelope.id, Some(json!(true)));
    }

    #[test]
    fn resolve_validates_envelope_then_parameters() {
        let mut facts = ready_facts();
        facts.verb = "resolve-profile".into();
        facts.params_keys = vec!["home".into()];
        facts.requested_home = "/homes/alice".into();
        facts.resolve_state = "ready".into();
        facts.resolve_attachable = true;
        facts.resolve_control = Some("self".into());
        assert!(decide(&facts).is_ok());

        facts.envelope_keys.push("extra".into());
        assert_eq!(
            decide(&facts).unwrap_err(),
            ControlError::InvalidResolveEnvelope
        );
        facts.envelope_keys.pop();
        facts.requested_home = "/homes/../etc".into();
        assert_eq!(
            decide(&facts).unwrap_err(),
            ControlError::InvalidResolveParameters
        );
    }

    #[test]
    fn scope_is_bound_by_the_store_decision() {
        let mut facts = ready_facts();
        facts.verb = "session-ticket".into();
        facts.params_keys = vec![
            "profile_id".into(),
            "instance_id".into(),
            "purpose".into(),
            "scope".into(),
        ];
        facts.ticket_scope = "host".into();
        facts.ticket_scope_present = true;
        // host scope with a non-interactive purpose is refused by TicketStore.mint.
        facts.ticket_purpose = "native-http".into();
        assert_eq!(
            decide(&facts).unwrap_err(),
            ControlError::MintRejected { capacity: false }
        );
        // interactive may carry host scope (Desktop ticketScope), and that is what was minted.
        facts.ticket_purpose = "interactive".into();
        let result = decide(&facts).unwrap();
        assert!(matches!(result, ControlResult::Ticket(_)));
    }

    #[test]
    fn ticket_minting_is_fail_closed() {
        let mut facts = ready_facts();
        facts.verb = "session-ticket".into();
        facts.params_keys = vec!["profile_id".into(), "instance_id".into(), "purpose".into()];
        facts.ticket_scope = "profile".into();
        assert!(matches!(
            decide(&facts).unwrap(),
            ControlResult::Ticket(TicketGrantResult {
                expires_in_seconds: 30,
                ..
            })
        ));

        facts.minted_ticket = None;
        assert_eq!(decide(&facts).unwrap_err(), ControlError::TicketNotMinted);
        facts.minted_ticket = Some("tk-minted".into());
        facts.peer_subject = None;
        facts.ticket_subject.clear();
        assert_eq!(
            decide(&facts).unwrap_err(),
            ControlError::AuthenticatedRuntimeUnavailable
        );
        facts.peer_subject = Some("uid:501".into());
        facts.ticket_profile_id = "ghost".into();
        assert_eq!(decide(&facts).unwrap_err(), ControlError::UnknownProfile);
    }

    #[test]
    fn forwarded_subject_must_be_structured() {
        let mut facts = ready_facts();
        facts.verb = "session-ticket".into();
        facts.params_keys = vec![
            "profile_id".into(),
            "instance_id".into(),
            "purpose".into(),
            "subject".into(),
        ];
        facts.ticket_subject = "admin".into();
        facts.ticket_subject_is_structured = false;
        assert_eq!(
            decide(&facts).unwrap_err(),
            ControlError::InvalidBootstrapSubject
        );
        facts.ticket_subject = r#"auth:v1:["github","","user-1"]"#.into();
        facts.ticket_subject_is_structured = true;
        assert!(is_structured_login_subject(&facts.ticket_subject));
        assert!(decide(&facts).is_ok());
    }
}
