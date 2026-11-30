// Live, fail-closed control socket for the Rust native gateway.
//
// This module makes the four control verbs real for a stock Desktop client:
// `identify`, `status`, `resolve-profile` and `session-ticket`. Every decision is
// delegated to the existing pure cores; nothing here re-implements a routing,
// binding or matching rule:
//
// - `gateway_control::{dispatch, decide, is_structured_login_subject}` parses the
//   `{protocol, id, verb, params}` envelope and produces the typed result /
//   refusal envelope. The reply is always one JSON line terminated by '\n'.
// - `gateway_tickets::{ticket_matches, ticket_matches with Mint, ...}` decides the
//   store binding. A mint is ALWAYS executed with `TicketMatchKind::Mint`
//   explicitly -- `TicketFacts::default()` selects `Redeem`, so relying on the
//   default would silently turn a grant into a redemption check.
//
// Transport (all std, no new dependency):
// - Unix: a private AF_UNIX socket at `<home>/gateway.sock`, matching Desktop's
//   `resolveControlSocket` in apps/desktop/electron/local-gateway.ts.
// - Windows: the std library has NO named-pipe listener. A named pipe would be
//   spelled `\\.\pipe\hermes-gw-<hash>\control.sock`, but std cannot bind one, so
//   this module binds a loopback TCP descriptor (`127.0.0.1:<port>`) instead and
//   advertises that exact address. The descriptor is the real bind target, never
//   an invented pipe name. Host wiring publishes the advertised address to the
//   client; no environment variable is read here.
//
// The socket path/address is injected by the caller (`ControlBind`); this module
// never derives a home from `~`, an env var, argv or a process table. The caller
// binds the owning profile scope before collecting `ControlFacts`. All dynamic
// facts (peer subject, served profiles, endpoint, clock, pid) are injected too.
//
// Ticket secrets never enter a log line or an error string: every refusal uses a
// closed vocabulary (`ControlSocketError` / `TicketStoreError`), and the minted
// value is echoed only in the successful wire result and held in the bounded
// in-memory store. One-use redemption is enforced by removing the entry and by
// a bounded consumed-ticket set that refuses replays fail-closed.
//
// E2E seam: this build cannot run cargo, so the parent compiles. The host must
// add `pub mod live_control_socket;` to `rust/hermes_backend/src/lib.rs`, then
// spawn `ControlListener::bind(...)` from a `serve --control` CLI branch.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;
use serde_json::{Map, Value};

use crate::gateway_attach::{GATEWAY_WS_PROTOCOL, GATEWAY_WS_TICKET_PREFIX};
use crate::gateway_control::{
    CONTROL_PROTOCOL_VERSION, ControlEnvelope, ControlFacts, MAX_ID_CHARS, RequestId, RequestShape,
    dispatch, is_structured_login_subject,
};
use crate::gateway_tickets::{
    MAX_REQUEST_LINE_BYTES, TICKET_TTL_SECONDS, TicketFacts, TicketMatchKind, TicketScope,
    TicketVerdict, ticket_matches,
};

// --------------------------------------------------------------------------- #
// Closed-vocabulary errors (never carry a secret or a ticket value)
// --------------------------------------------------------------------------- #

/// Listener-level refusal codes. No variant has a payload: the wire `error` and
/// any diagnostic are a fixed sentence from a closed vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlSocketError {
    BindFailed,
    AcceptFailed,
    ReadFailed,
    WriteFailed,
    LineTooLong,
    MalformedRequest,
    MissingCapability,
    MintCapacityExhausted,
    MintBindingRejected,
    ReplayRejected,
}

impl ControlSocketError {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::BindFailed => "bind_failed",
            Self::AcceptFailed => "accept_failed",
            Self::ReadFailed => "read_failed",
            Self::WriteFailed => "write_failed",
            Self::LineTooLong => "line_too_long",
            Self::MalformedRequest => "malformed_request",
            Self::MissingCapability => "missing_capability",
            Self::MintCapacityExhausted => "mint_capacity_exhausted",
            Self::MintBindingRejected => "mint_binding_rejected",
            Self::ReplayRejected => "replay_rejected",
        }
    }

    pub fn message(&self) -> &'static str {
        match self {
            Self::BindFailed => "refused: control socket unavailable",
            Self::AcceptFailed => "refused: control socket accept failed",
            Self::ReadFailed => "refused: control request unreadable",
            Self::WriteFailed => "refused: control reply unwritable",
            Self::LineTooLong => "refused: control request line too long",
            Self::MalformedRequest => "refused: control request is not UTF-8 text",
            Self::MissingCapability => "refused: required capability unavailable",
            Self::MintCapacityExhausted => "refused: ticket capacity exhausted",
            Self::MintBindingRejected => "refused: ticket binding rejected",
            Self::ReplayRejected => "refused: ticket already redeemed",
        }
    }
}

impl std::fmt::Display for ControlSocketError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for ControlSocketError {}

/// Store-level refusal codes. Equally payload-free.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TicketStoreError {
    StoreUnavailable,
    CapacityExhausted,
    BindingRejected,
    InvalidTicket,
    ExpiredTicket,
    WrongFamily,
    ReplayRejected,
}

impl TicketStoreError {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::StoreUnavailable => "store_unavailable",
            Self::CapacityExhausted => "capacity_exhausted",
            Self::BindingRejected => "binding_rejected",
            Self::InvalidTicket => "invalid_ticket",
            Self::ExpiredTicket => "expired_ticket",
            Self::WrongFamily => "wrong_ticket_family",
            Self::ReplayRejected => "replay_rejected",
        }
    }
}

impl std::fmt::Display for TicketStoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::error::Error for TicketStoreError {}

// --------------------------------------------------------------------------- #
// Bind target and discovery descriptor (all injected, nothing invented)
// --------------------------------------------------------------------------- #

/// The concrete address the listener binds. The caller supplies it; the OS
/// branch is chosen by the target, never by reading an environment variable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlBind {
    #[cfg(unix)]
    Unix(PathBuf),
    LoopbackTcp(String),
}

impl ControlBind {
    /// The exact address advertised in the discovery descriptor.
    pub fn label(&self) -> String {
        match self {
            #[cfg(unix)]
            Self::Unix(path) => path.to_string_lossy().into_owned(),
            Self::LoopbackTcp(addr) => addr.clone(),
        }
    }
}

/// Pure home -> bind-target derivation. On unix this is the Desktop spelling
/// `<home>/gateway.sock`. On Windows std cannot bind a named pipe (the would-be
/// name is `\\.\pipe\hermes-gw-<hash>\control.sock`), so a loopback TCP
/// descriptor is bound instead; `port` is caller-injected (0 = ephemeral).
pub fn control_bind_for_home(home: &Path, port: u16) -> ControlBind {
    #[cfg(unix)]
    {
        let _ = port;
        ControlBind::Unix(home.join("gateway.sock"))
    }
    #[cfg(not(unix))]
    {
        let _ = home;
        ControlBind::LoopbackTcp(format!("127.0.0.1:{port}"))
    }
}

/// Credential-free discovery data returned with `identify` and published to the
/// caller verbatim. Every field is copied from injected `ControlFacts`; only the
/// `control` address comes from the injected bind target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiscoveryDescriptor {
    pub control: String,
    pub ws_url: String,
    pub ws_protocol: String,
    pub ticket_protocol_prefix: String,
    pub profile_id: String,
    pub instance_id: String,
    pub api_origin: String,
    pub capabilities: Vec<String>,
    pub control_home: Option<String>,
}

impl DiscoveryDescriptor {
    pub fn from_facts(control: String, facts: &ControlFacts) -> Self {
        let mut capabilities = facts.endpoint_capabilities.clone();
        capabilities.sort();
        Self {
            control,
            ws_url: facts.endpoint_ws_url.clone(),
            ws_protocol: GATEWAY_WS_PROTOCOL.to_string(),
            ticket_protocol_prefix: GATEWAY_WS_TICKET_PREFIX.to_string(),
            profile_id: facts.endpoint_profile_id.clone(),
            instance_id: facts.endpoint_instance_id.clone(),
            api_origin: facts.endpoint_api_origin.clone(),
            capabilities,
            control_home: facts.endpoint_control_home.clone(),
        }
    }
}

// --------------------------------------------------------------------------- #
// Bounded, one-use ticket store
// --------------------------------------------------------------------------- #

/// Default `TicketStore.MAX_ENTRIES` bound.
pub const DEFAULT_MAX_ENTRIES: usize = 64;

#[derive(Debug, Clone)]
struct TicketEntry {
    profile_id: String,
    purpose: String,
    scope: String,
    expires_at: f64,
}

/// The grant returned by a successful, one-use redemption.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedeemGrant {
    pub profile_id: String,
    pub purpose: String,
}

/// A bounded in-memory store. Mint uses the pure core with `Mint` selected
/// explicitly; redeem uses it with `Redeem` selected explicitly and consumes
/// the entry. A consumed ticket is remembered in a bounded set so a replay is
/// refused even after its entry has been removed.
pub struct TicketStore {
    entries: Mutex<HashMap<String, TicketEntry>>,
    consumed: Mutex<(HashSet<String>, VecDeque<String>)>,
    capacity: usize,
}

impl TicketStore {
    pub fn new(capacity: usize) -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            consumed: Mutex::new((HashSet::new(), VecDeque::new())),
            capacity: capacity.max(1),
        }
    }

    pub fn len(&self) -> usize {
        self.entries
            .lock()
            .map(|entries| entries.len())
            .unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn has_capacity(&self) -> bool {
        self.len() < self.capacity
    }

    /// Mint a fresh grant. `facts` carries the binding fields; this method sets
    /// `match_kind = Mint` explicitly before calling the pure matcher, so the
    /// `Redeem` default can never turn a grant check into a redemption check.
    pub fn mint(
        &self,
        ticket: &str,
        facts: &TicketFacts,
        now: f64,
    ) -> Result<(), TicketStoreError> {
        let mut entries = self
            .entries
            .lock()
            .map_err(|_| TicketStoreError::StoreUnavailable)?;
        if entries.len() >= self.capacity {
            return Err(TicketStoreError::CapacityExhausted);
        }
        let mut mint_facts = facts.clone();
        mint_facts.match_kind = TicketMatchKind::Mint;
        mint_facts.mint_capacity_available = true;
        if ticket_matches(&mint_facts) != TicketVerdict::Accepted {
            return Err(TicketStoreError::BindingRejected);
        }
        entries.insert(
            ticket.to_string(),
            TicketEntry {
                profile_id: mint_facts.mint_profile_id.clone(),
                purpose: mint_facts.mint_purpose.clone(),
                scope: scope_label(mint_facts.mint_scope).to_string(),
                expires_at: now + TICKET_TTL_SECONDS as f64,
            },
        );
        Ok(())
    }

    /// Redeem once. The entry is removed before the grant is returned; a second
    /// attempt hits the bounded consumed set and is refused.
    pub fn redeem(
        &self,
        ticket: &str,
        profile: Option<&str>,
        purpose: &str,
        scope: Option<&str>,
        served_profiles: &[String],
        now: f64,
    ) -> Result<RedeemGrant, TicketStoreError> {
        {
            let consumed = self
                .consumed
                .lock()
                .map_err(|_| TicketStoreError::StoreUnavailable)?;
            if consumed.0.contains(ticket) {
                return Err(TicketStoreError::ReplayRejected);
            }
        }
        let mut entries = self
            .entries
            .lock()
            .map_err(|_| TicketStoreError::StoreUnavailable)?;
        let Some(entry) = entries.get(ticket).cloned() else {
            return Err(TicketStoreError::InvalidTicket);
        };
        let redeem_facts = TicketFacts {
            match_kind: TicketMatchKind::Redeem,
            served_profiles: served_profiles.to_vec(),
            redeem_ticket: Some(ticket.to_string()),
            redeem_entry_exists: true,
            redeem_expires_at: entry.expires_at,
            redeem_now: now,
            redeem_grant_profile: entry.profile_id.clone(),
            redeem_grant_purpose: entry.purpose.clone(),
            redeem_profile: profile.map(str::to_string),
            redeem_purpose: purpose.to_string(),
            ..TicketFacts::default()
        };
        match ticket_matches(&redeem_facts) {
            TicketVerdict::Accepted => {}
            TicketVerdict::InvalidTicket => return Err(TicketStoreError::InvalidTicket),
            TicketVerdict::ExpiredTicket => return Err(TicketStoreError::ExpiredTicket),
            _ => return Err(TicketStoreError::BindingRejected),
        }
        if scope.is_some_and(|requested| requested != entry.scope.as_str()) {
            return Err(TicketStoreError::WrongFamily);
        }
        entries.remove(ticket);
        drop(entries);
        self.remember_consumed(ticket)?;
        Ok(RedeemGrant {
            profile_id: entry.profile_id,
            purpose: entry.purpose,
        })
    }

    fn remember_consumed(&self, ticket: &str) -> Result<(), TicketStoreError> {
        let mut consumed = self
            .consumed
            .lock()
            .map_err(|_| TicketStoreError::StoreUnavailable)?;
        if !consumed.0.insert(ticket.to_string()) {
            return Ok(());
        }
        consumed.1.push_back(ticket.to_string());
        while consumed.1.len() > self.capacity {
            if let Some(old) = consumed.1.pop_front() {
                consumed.0.remove(&old);
            }
        }
        Ok(())
    }
}

impl Default for TicketStore {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_ENTRIES)
    }
}

fn scope_label(scope: TicketScope) -> &'static str {
    match scope {
        TicketScope::Profile => "profile",
        TicketScope::Host => "host",
        TicketScope::Invalid => "invalid",
    }
}

// --------------------------------------------------------------------------- #
// Request parsing (envelope facts are derived from the line, everything else injected)
// --------------------------------------------------------------------------- #

/// The single wire reply: a typed envelope plus its ready-to-write line.
#[derive(Debug, Clone, PartialEq)]
pub struct ControlReply {
    pub envelope: ControlEnvelope,
    pub line: String,
}

impl ControlReply {
    pub fn refusal(code: ControlSocketError, id: Option<Value>) -> Self {
        Self::from_envelope(ControlEnvelope {
            ok: false,
            result: None,
            error: Some(code.message().to_string()),
            protocol: CONTROL_PROTOCOL_VERSION,
            supported_verbs: None,
            id,
        })
    }

    fn from_envelope(envelope: ControlEnvelope) -> Self {
        let line = format!(
            "{}\n",
            serde_json::to_string(&envelope).unwrap_or_else(|_| "{}".to_string())
        );
        Self { envelope, line }
    }
}

/// Parse one request line into `ControlFacts`, overlaying the envelope/params
/// fields from the line onto the caller-injected facts. No path, clock or env is
/// read here.
fn facts_from_line(base: &ControlFacts, raw: &str) -> ControlFacts {
    let mut facts = base.clone();
    let value = match serde_json::from_str::<Value>(raw) {
        Ok(value) => value,
        Err(_) => {
            facts.request_shape = RequestShape::NotJson;
            return facts;
        }
    };
    let Some(object) = value.as_object() else {
        facts.request_shape = RequestShape::NotObject;
        return facts;
    };
    facts.request_shape = RequestShape::Object;
    facts.envelope_keys = object.keys().cloned().collect();
    facts.request_id = parse_request_id(object.get("id"));
    facts.protocol_is_one = object
        .get("protocol")
        .is_some_and(|value| value.as_i64() == Some(1) || value.as_bool() == Some(true));
    facts.protocol_is_strict_int = object.get("protocol").and_then(Value::as_i64) == Some(1);

    let verb = object.get("verb").and_then(Value::as_str).unwrap_or("");
    facts.verb_repr = if verb.is_empty() {
        "<non-string>".to_string()
    } else {
        format!("'{}'", truncate_verb(verb))
    };
    facts.verb = truncate_verb(verb).to_string();

    let params = object.get("params").and_then(Value::as_object);
    facts.params_keys = params
        .map(|params| params.keys().cloned().collect())
        .unwrap_or_default();
    apply_params(&mut facts, params);
    facts
}

fn truncate_verb(verb: &str) -> &str {
    if verb.chars().count() <= MAX_ID_CHARS {
        return verb;
    }
    let mut end = verb.len();
    for (count, (index, _)) in verb.char_indices().enumerate() {
        if count == MAX_ID_CHARS {
            end = index;
            break;
        }
    }
    &verb[..end]
}

fn parse_request_id(value: Option<&Value>) -> RequestId {
    match value {
        None => RequestId::Absent,
        Some(Value::Number(number)) if number.is_i64() => RequestId::Int {
            value: number.as_i64().unwrap_or(0),
        },
        Some(Value::String(text)) if text.chars().count() <= MAX_ID_CHARS => RequestId::Text {
            value: text.clone(),
        },
        Some(other) => RequestId::Invalid {
            echo: other.clone(),
        },
    }
}

fn apply_params(facts: &mut ControlFacts, params: Option<&Map<String, Value>>) {
    let Some(params) = params else {
        return;
    };
    if facts.verb == "resolve-profile" {
        if let Some(home) = params.get("home").and_then(Value::as_str) {
            facts.requested_home = home.to_string();
        }
    }
    if facts.verb != "session-ticket" {
        return;
    }
    if let Some(value) = params.get("profile_id").and_then(Value::as_str) {
        facts.ticket_profile_id = value.to_string();
    }
    if let Some(value) = params.get("instance_id").and_then(Value::as_str) {
        facts.ticket_instance_id = value.to_string();
    }
    if let Some(value) = params.get("purpose").and_then(Value::as_str) {
        facts.ticket_purpose = value.to_string();
    }
    facts.ticket_scope_present = params.contains_key("scope");
    if let Some(value) = params.get("scope").and_then(Value::as_str) {
        facts.ticket_scope = value.to_string();
    }
    if let Some(value) = params.get("subject").and_then(Value::as_str) {
        facts.ticket_subject = value.to_string();
    } else if let Some(peer) = &facts.peer_subject {
        facts.ticket_subject = peer.clone();
    }
    facts.ticket_subject_is_structured = is_structured_login_subject(&facts.ticket_subject);
    facts.ticket_restart_wait = params
        .get("restart_wait")
        .and_then(Value::as_str)
        .unwrap_or("refuse")
        .to_string();
}

fn effective_scope(facts: &ControlFacts) -> TicketScope {
    let scope = if facts.ticket_scope_present {
        facts.ticket_scope.as_str()
    } else if facts.ticket_scope.is_empty() {
        "profile"
    } else {
        facts.ticket_scope.as_str()
    };
    match scope {
        "profile" => TicketScope::Profile,
        "host" => TicketScope::Host,
        _ => TicketScope::Invalid,
    }
}

fn mint_ticket_facts(facts: &ControlFacts) -> TicketFacts {
    TicketFacts {
        match_kind: TicketMatchKind::Mint,
        served_profiles: facts.ticket_served_profiles.clone(),
        mint_profile_id: facts.ticket_profile_id.clone(),
        mint_purpose: facts.ticket_purpose.clone(),
        mint_subject_present: !facts.ticket_subject.is_empty(),
        mint_scope: effective_scope(facts),
        mint_capacity_available: true,
        ..TicketFacts::default()
    }
}

// --------------------------------------------------------------------------- #
// Stateful request handling (no socket needed; directly unit-testable)
// --------------------------------------------------------------------------- #

/// All state a listener owns: injected facts, the discovery descriptor and the
/// bounded one-use store. Deliberately free of any socket so tests can drive
/// `handle_request` with no real daemon.
pub struct ControlState {
    facts: ControlFacts,
    descriptor: DiscoveryDescriptor,
    store: TicketStore,
    next_ticket: AtomicU64,
}

impl ControlState {
    pub fn new(facts: ControlFacts, control: impl Into<String>) -> Self {
        Self::with_capacity(facts, control, DEFAULT_MAX_ENTRIES)
    }

    pub fn with_capacity(facts: ControlFacts, control: impl Into<String>, capacity: usize) -> Self {
        let descriptor = DiscoveryDescriptor::from_facts(control.into(), &facts);
        Self {
            facts,
            descriptor,
            store: TicketStore::new(capacity),
            next_ticket: AtomicU64::new(0),
        }
    }

    pub fn facts(&self) -> &ControlFacts {
        &self.facts
    }

    pub fn discovery_descriptor(&self) -> &DiscoveryDescriptor {
        &self.descriptor
    }

    pub fn store(&self) -> &TicketStore {
        &self.store
    }

    /// Parse and answer one request line. Every refusal is closed-vocabulary.
    pub fn handle_request(&self, raw: &str) -> ControlReply {
        let mut facts = facts_from_line(&self.facts, raw);
        let id = facts.request_id.echo();
        if facts.request_shape != RequestShape::Object {
            return ControlReply::refusal(ControlSocketError::MalformedRequest, id);
        }
        // Missing capability: a grant requires the injected session-authority
        // capability. Scheduling the verb never authorizes it.
        if facts.verb == "session-ticket" && !self.has_capability("session_authority") {
            return ControlReply::refusal(ControlSocketError::MissingCapability, id);
        }

        let is_ticket = facts.verb == "session-ticket";
        let candidate = if is_ticket {
            Some(self.new_ticket(&facts))
        } else {
            None
        };
        if let Some(ticket) = &candidate {
            facts.minted_ticket = Some(ticket.clone());
        }
        facts.ticket_capacity_available = self.store.has_capacity();

        let mut envelope = dispatch(&facts);
        if is_ticket && envelope.ok {
            let code = match self.store.mint(
                candidate.as_deref().unwrap_or(""),
                &mint_ticket_facts(&facts),
                facts.answered_at,
            ) {
                Ok(()) => None,
                Err(TicketStoreError::CapacityExhausted) => {
                    Some(ControlSocketError::MintCapacityExhausted)
                }
                Err(TicketStoreError::ReplayRejected) => Some(ControlSocketError::ReplayRejected),
                Err(_) => Some(ControlSocketError::MintBindingRejected),
            };
            if let Some(code) = code {
                envelope = ControlReply::refusal(code, id).envelope;
            }
        }

        if facts.verb == "identify" {
            if let Some(Value::Object(result)) = envelope.result.as_mut() {
                if let Ok(descriptor) = serde_json::to_value(self.discovery_descriptor()) {
                    result.insert("discovery".to_string(), descriptor);
                }
            }
        }
        ControlReply::from_envelope(envelope)
    }

    fn has_capability(&self, name: &str) -> bool {
        self.facts
            .status_capabilities
            .iter()
            .any(|capability| capability == name)
    }

    /// A deterministic, dependency-free token derived only from injected facts
    /// and a monotonic counter. It is never logged; only echoed in the success
    /// result and held in the store.
    fn new_ticket(&self, facts: &ControlFacts) -> String {
        let counter = self.next_ticket.fetch_add(1, Ordering::Relaxed);
        let mut state: u64 = facts.answered_at.to_bits()
            ^ (facts.answering_pid as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ facts
                .start_time
                .to_bits()
                .wrapping_mul(0xBF58_476D_1CE4_E5B9)
            ^ counter.wrapping_mul(0x94D0_49BB_1331_11EB);
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        state = state.wrapping_mul(0x2545_F491_4F6C_DD1D);
        format!("hgt-{:016x}{:016x}", state, counter)
    }
}

// --------------------------------------------------------------------------- #
// Live OS listener
// --------------------------------------------------------------------------- #

enum OsListener {
    #[cfg(unix)]
    Unix(std::os::unix::net::UnixListener),
    Tcp(std::net::TcpListener),
}

/// Owns one bound control socket and the state behind it. `serve_one` accepts
/// exactly one connection, reads one request line, writes one reply line.
pub struct ControlListener {
    state: ControlState,
    listener: OsListener,
}

impl ControlListener {
    /// Bind the caller-supplied target. No home, env or profile identity is
    /// derived here -- the caller already bound the owning profile scope.
    pub fn bind(bind: ControlBind, facts: ControlFacts) -> Result<Self, ControlSocketError> {
        let listener = match &bind {
            #[cfg(unix)]
            ControlBind::Unix(path) => OsListener::Unix(
                std::os::unix::net::UnixListener::bind(path)
                    .map_err(|_| ControlSocketError::BindFailed)?,
            ),
            ControlBind::LoopbackTcp(addr) => OsListener::Tcp(
                std::net::TcpListener::bind(addr).map_err(|_| ControlSocketError::BindFailed)?,
            ),
        };
        Ok(Self {
            state: ControlState::new(facts, bind.label()),
            listener,
        })
    }

    pub fn state(&self) -> &ControlState {
        &self.state
    }

    pub fn serve_one(&self) -> Result<ControlReply, ControlSocketError> {
        match &self.listener {
            #[cfg(unix)]
            OsListener::Unix(listener) => {
                let (mut stream, _) = listener
                    .accept()
                    .map_err(|_| ControlSocketError::AcceptFailed)?;
                self.serve_stream(&mut stream)
            }
            OsListener::Tcp(listener) => {
                let (mut stream, _) = listener
                    .accept()
                    .map_err(|_| ControlSocketError::AcceptFailed)?;
                self.serve_stream(&mut stream)
            }
        }
    }

    fn serve_stream<S: Read + Write>(
        &self,
        stream: &mut S,
    ) -> Result<ControlReply, ControlSocketError> {
        let line = match read_request_line(stream) {
            Ok(line) => line,
            Err(code) => {
                let reply = ControlReply::refusal(code, None);
                let _ = stream.write_all(reply.line.as_bytes());
                return Ok(reply);
            }
        };
        let reply = self.state.handle_request(&line);
        stream
            .write_all(reply.line.as_bytes())
            .map_err(|_| ControlSocketError::WriteFailed)?;
        Ok(reply)
    }
}

fn read_request_line<R: Read>(stream: &mut R) -> Result<String, ControlSocketError> {
    let mut bytes = Vec::with_capacity(256);
    let mut one = [0u8; 1];
    loop {
        let read = stream
            .read(&mut one)
            .map_err(|_| ControlSocketError::ReadFailed)?;
        if read == 0 || one[0] == b'\n' {
            break;
        }
        if one[0] != b'\r' {
            bytes.push(one[0]);
        }
        if bytes.len() > MAX_REQUEST_LINE_BYTES {
            return Err(ControlSocketError::LineTooLong);
        }
    }
    String::from_utf8(bytes).map_err(|_| ControlSocketError::MalformedRequest)
}

// --------------------------------------------------------------------------- #
// Unit tests (no real daemon: temp path labels and in-process handle_request)
// --------------------------------------------------------------------------- #

#[cfg(test)]
mod tests {
    use super::*;

    fn test_facts() -> ControlFacts {
        ControlFacts {
            protocol_is_one: true,
            protocol_is_strict_int: true,
            request_shape: RequestShape::Object,
            request_id: RequestId::Int { value: 1 },
            envelope_keys: vec![
                "protocol".to_string(),
                "verb".to_string(),
                "id".to_string(),
                "params".to_string(),
            ],
            peer_subject: Some("uid:501".to_string()),
            authority_available: true,
            status_capabilities: vec!["session_authority".to_string(), "config_full".to_string()],
            status_profile_id: "default".to_string(),
            status_instance_id: "i-1".to_string(),
            gateway_running: true,
            gateway_state: "running".to_string(),
            answered_at: 1000.0,
            answering_pid: 42,
            store_instance_id: "i-1".to_string(),
            ticket_served_profiles: vec!["default".to_string(), "alice".to_string()],
            ticket_profile_id: "alice".to_string(),
            ticket_instance_id: "i-1".to_string(),
            ticket_purpose: "interactive".to_string(),
            ticket_subject: "uid:501".to_string(),
            ticket_scope: "host".to_string(),
            ticket_scope_present: true,
            ticket_restart_wait: "refuse".to_string(),
            endpoint_present: true,
            endpoint_profile_id: "alice".to_string(),
            endpoint_instance_id: "i-1".to_string(),
            endpoint_capabilities: vec!["session_authority".to_string(), "a_first".to_string()],
            endpoint_api_origin: "http://127.0.0.1:8792".to_string(),
            endpoint_ws_url: "ws://127.0.0.1:8792/api/ws".to_string(),
            endpoint_control_home: None,
            resolve_state: "ready".to_string(),
            resolve_attachable: true,
            resolve_control: Some("self".to_string()),
            requested_home: "/homes/alice".to_string(),
            kind: "gateway".to_string(),
            pid: 42,
            start_time: 1.0,
            hermes_home: "/homes/alice".to_string(),
            ..ControlFacts::default()
        }
    }

    fn test_state() -> ControlState {
        ControlState::new(test_facts(), "/tmp/hermes-control-test/gateway.sock")
    }

    const TICKET_REQUEST: &str = r#"{"protocol":1,"id":1,"verb":"session-ticket","params":{"profile_id":"alice","instance_id":"i-1","purpose":"interactive","scope":"host"}}"#;

    fn mint_ticket(state: &ControlState) -> String {
        let reply = state.handle_request(TICKET_REQUEST);
        assert!(
            reply.envelope.ok,
            "mint refused: {:?}",
            reply.envelope.error
        );
        reply
            .envelope
            .result
            .as_ref()
            .and_then(|result| result.get("ticket"))
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("no ticket in result"))
            .to_string()
    }

    #[test]
    fn identify_carries_a_discovery_descriptor_built_from_injected_facts() {
        let state = test_state();
        let reply = state.handle_request(r#"{"protocol":1,"id":1,"verb":"identify","params":{}}"#);
        assert!(reply.envelope.ok);
        let result = reply.envelope.result.as_ref().expect("identify result");
        let discovery = result.get("discovery").expect("discovery descriptor");
        assert_eq!(
            discovery.get("ws_url").and_then(Value::as_str),
            Some("ws://127.0.0.1:8792/api/ws")
        );
        assert_eq!(
            discovery.get("profile_id").and_then(Value::as_str),
            Some("alice")
        );
        assert_eq!(
            discovery.get("control").and_then(Value::as_str),
            Some("/tmp/hermes-control-test/gateway.sock")
        );
        let capabilities = discovery
            .get("capabilities")
            .and_then(Value::as_array)
            .expect("capabilities");
        let names: Vec<&str> = capabilities.iter().filter_map(Value::as_str).collect();
        assert_eq!(names, vec!["a_first", "session_authority"]);
    }

    #[test]
    fn status_and_resolve_happy_paths() {
        let state = test_state();
        let status = state.handle_request(r#"{"protocol":1,"id":1,"verb":"status","params":{}}"#);
        assert!(status.envelope.ok);
        let status_result = status.envelope.result.as_ref().expect("status result");
        assert_eq!(
            status_result.get("gateway_state").and_then(Value::as_str),
            Some("running")
        );

        let resolve = state.handle_request(
            r#"{"protocol":1,"id":7,"verb":"resolve-profile","params":{"home":"/homes/alice"}}"#,
        );
        assert!(
            resolve.envelope.ok,
            "resolve refused: {:?}",
            resolve.envelope.error
        );
        let resolve_result = resolve.envelope.result.as_ref().expect("resolve result");
        assert_eq!(
            resolve_result.get("state").and_then(Value::as_str),
            Some("ready")
        );
        assert_eq!(resolve.envelope.id, Some(json_number(7)));
    }

    fn json_number(value: i64) -> Value {
        Value::Number(serde_json::Number::from(value))
    }

    #[test]
    fn ticket_mint_one_use_redeem_and_replay_refusal() {
        let state = test_state();
        let ticket = mint_ticket(&state);
        assert!(ticket.starts_with("hgt-"));
        assert_eq!(state.store().len(), 1);

        let served = vec!["alice".to_string()];
        let first = state
            .store()
            .redeem(&ticket, None, "interactive", Some("host"), &served, 1001.0)
            .expect("first redeem succeeds");
        assert_eq!(first.profile_id, "alice");
        assert_eq!(state.store().len(), 0);

        let replay = state
            .store()
            .redeem(&ticket, None, "interactive", Some("host"), &served, 1001.0)
            .unwrap_err();
        assert_eq!(replay, TicketStoreError::ReplayRejected);
    }

    #[test]
    fn mint_vs_redeem_are_distinct_match_kinds() {
        assert_eq!(TicketMatchKind::default(), TicketMatchKind::Redeem);
        assert_ne!(TicketMatchKind::Mint, TicketMatchKind::Redeem);
        let facts = TicketFacts {
            match_kind: TicketMatchKind::Redeem,
            served_profiles: vec!["alice".to_string()],
            redeem_ticket: Some("t".to_string()),
            redeem_entry_exists: true,
            redeem_expires_at: 10.0,
            redeem_now: 1.0,
            redeem_grant_profile: "alice".to_string(),
            redeem_grant_purpose: "interactive".to_string(),
            redeem_purpose: "interactive".to_string(),
            ..TicketFacts::default()
        };
        assert_eq!(ticket_matches(&facts), TicketVerdict::Accepted);
        let mut mint_facts = facts.clone();
        mint_facts.match_kind = TicketMatchKind::Mint;
        assert_eq!(ticket_matches(&mint_facts), TicketVerdict::BindingRejected);
    }

    #[test]
    fn unknown_verb_and_malformed_requests_are_refused() {
        let state = test_state();
        let unknown = state.handle_request(r#"{"protocol":1,"id":1,"verb":"bogus","params":{}}"#);
        assert!(!unknown.envelope.ok);
        assert_eq!(
            unknown.envelope.error.as_deref(),
            Some("unknown verb: 'bogus'")
        );

        let not_json = state.handle_request("not json");
        assert!(!not_json.envelope.ok);
        assert_eq!(
            not_json.envelope.error.as_deref(),
            Some(ControlSocketError::MalformedRequest.message())
        );

        let not_object = state.handle_request("[]");
        assert!(!not_object.envelope.ok);
        assert_eq!(
            not_object.envelope.error.as_deref(),
            Some(ControlSocketError::MalformedRequest.message())
        );
    }

    #[test]
    fn no_secret_or_ticket_value_appears_in_errors_or_lines() {
        let state = test_state();
        let ticket = mint_ticket(&state);
        let bad = state.handle_request(&format!(
            r#"{{"protocol":1,"id":1,"verb":"bogus","params":{{"ticket":"{ticket}"}}}}"#
        ));
        assert!(!bad.line.contains(&ticket));
        assert!(!bad.envelope.error.unwrap_or_default().contains(&ticket));

        let replay_refusal = ControlReply::refusal(ControlSocketError::ReplayRejected, None);
        assert!(!replay_refusal.line.contains(&ticket));
        for code in [
            ControlSocketError::BindFailed,
            ControlSocketError::AcceptFailed,
            ControlSocketError::ReadFailed,
            ControlSocketError::WriteFailed,
            ControlSocketError::LineTooLong,
            ControlSocketError::MalformedRequest,
            ControlSocketError::MissingCapability,
            ControlSocketError::MintCapacityExhausted,
            ControlSocketError::MintBindingRejected,
            ControlSocketError::ReplayRejected,
        ] {
            assert!(!code.message().contains(&ticket));
            assert!(!code.as_str().contains(&ticket));
        }
    }

    #[test]
    fn missing_capability_and_unknown_profile_fail_closed() {
        let mut facts = test_facts();
        facts.status_capabilities = vec!["config_full".to_string()];
        let state = ControlState::new(facts, "/tmp/hermes-control-test/gateway.sock");
        let reply = state.handle_request(TICKET_REQUEST);
        assert!(!reply.envelope.ok);
        assert_eq!(
            reply.envelope.error.as_deref(),
            Some(ControlSocketError::MissingCapability.message())
        );

        let state = test_state();
        let unknown = state.handle_request(
            r#"{"protocol":1,"id":1,"verb":"session-ticket","params":{"profile_id":"ghost","instance_id":"i-1","purpose":"interactive"}}"#,
        );
        assert!(!unknown.envelope.ok);
        assert!(unknown.envelope.error.is_some());
        assert_eq!(state.store().len(), 0);
    }

    #[test]
    fn wrong_ticket_family_is_refused_at_redeem() {
        let state = test_state();
        let ticket = mint_ticket(&state);
        let served = vec!["alice".to_string()];
        let wrong_purpose = state
            .store()
            .redeem(&ticket, None, "native-http", Some("host"), &served, 1001.0)
            .unwrap_err();
        assert_eq!(wrong_purpose, TicketStoreError::BindingRejected);
        let wrong_scope = state
            .store()
            .redeem(
                &ticket,
                None,
                "interactive",
                Some("profile"),
                &served,
                1001.0,
            )
            .unwrap_err();
        assert_eq!(wrong_scope, TicketStoreError::WrongFamily);
        // Both refusals left the one-use entry intact.
        assert_eq!(state.store().len(), 1);
    }

    #[test]
    fn capacity_is_bounded_and_temp_bind_labels_are_explicit() {
        let state =
            ControlState::with_capacity(test_facts(), "/tmp/hermes-control-test/gateway.sock", 1);
        let first = mint_ticket(&state);
        assert_eq!(state.store().len(), 1);
        assert!(!state.store().has_capacity());
        let second = state.handle_request(TICKET_REQUEST);
        assert!(!second.envelope.ok);
        assert_eq!(
            second.envelope.error.as_deref(),
            Some("PermissionError: bootstrap capacity exhausted")
        );
        // The first grant is still redeemable even though the store is full.
        let served = vec!["alice".to_string()];
        assert!(
            state
                .store()
                .redeem(&first, None, "interactive", Some("host"), &served, 1001.0)
                .is_ok()
        );

        let home = std::env::temp_dir().join("hermes-control-test");
        let bind = control_bind_for_home(&home, 0);
        let label = bind.label();
        #[cfg(unix)]
        assert!(label.ends_with("gateway.sock"));
        #[cfg(not(unix))]
        assert_eq!(label, "127.0.0.1:0");
        let descriptor = DiscoveryDescriptor::from_facts(label, &test_facts());
        assert_eq!(descriptor.ws_protocol, GATEWAY_WS_PROTOCOL.to_string());
        assert_eq!(
            descriptor.ticket_protocol_prefix,
            GATEWAY_WS_TICKET_PREFIX.to_string()
        );
    }
}
