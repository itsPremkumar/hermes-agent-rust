// Live SSH remote-backend transport shell for the native Rust gateway.
//
// This is the real (injected) transport shell around the byte-verified pure core
// in `gateway_ssh.rs` (`SshFacts` + `gateway_ssh::decide`, 72 fixtures). It adds no
// decision rule of its own: it maps one connection request into the exact fact
// shape the core consumes, runs the composed six-verdict decision, and carries
// the verdict back to the host. Everything impure lives behind ONE seam:
// `SshTransport`. The host injects the only implementation; with no transport
// every operation refuses closed.
//
// All configuration is injected through `SshConfig` / `SshCaps`: target host,
// user, port (a `Value`, so a non-integer field fails closed exactly like the
// core), bound profile + served roster + allowlists, host-key policy, reach caps
// and already-computed ownership facts. Nothing here reads an env var, a home
// path, a process table, a config file or a clock. The host binds the owning
// profile scope before constructing the adapter (gateway/AGENTS.md § Profile
// scope). A request naming a different remote profile than the bound one is
// refused, never downgraded to the launch profile.
//
// Host-key policy follows OpenSSH TOFU: `accept-new` admits a first-use key, a
// changed key (or an unverifiable one) always fails closed, and the pure
// classifier's ordered `host-key-changed` check is fed the observation. A
// changed key forces both a teardown marker and a refusal of reuse, and no dial
// or exec happens after it. Remote failures are remote-only: `recover` can never
// authorize a local backend spawn, re-asserted as an always-false method rather
// than a mutable field.
//
// No emitted error or refusal carries a raw target string, token, ticket, path
// or diagnostic: errors are a closed vocabulary of static sentences and this
// module logs nothing. Tokens and tickets are never an input to the transport.
//
// INERT until the host adds `pub mod live_ssh_adapter;` to lib.rs and wires it to
// an SSH client (the injected `SshTransport` does not exist in this crate, and
// no branch here constructs one). Until then no socket, process or file is
// touched by this module.

#![deny(warnings)]

use std::rc::Rc;

use serde_json::Value;

use crate::gateway_ssh::{
    self, FailureDecision, FingerprintDecision, RecoveryDecision, SshAuthFacts, SshFacts,
    SshFailureFacts, SshFingerprintFacts, SshRecoveryFacts, SshTargetFacts, TargetDecision,
};

// --------------------------------------------------------------------------- //
// Closed error / refusal vocabulary (static sentences only)
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SshError {
    NoTransport,
    UnboundProfile,
    UnservedProfile,
    MalformedRequest,
    InvalidTarget,
    HostKeyMismatch,
    HostKeyUnverified,
    AuthFailed,
    Unreachable,
    TransportFailed,
    Refused,
}

impl SshError {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NoTransport => "no_transport",
            Self::UnboundProfile => "unbound_profile",
            Self::UnservedProfile => "unserved_profile",
            Self::MalformedRequest => "malformed_request",
            Self::InvalidTarget => "invalid_target",
            Self::HostKeyMismatch => "host_key_changed",
            Self::HostKeyUnverified => "host_key_unverified",
            Self::AuthFailed => "auth_failed",
            Self::Unreachable => "unreachable",
            Self::TransportFailed => "transport_failed",
            Self::Refused => "refused",
        }
    }

    pub fn message(&self) -> &'static str {
        match self {
            Self::NoTransport => "refused: SSH transport unavailable",
            Self::UnboundProfile => "refused: profile is unbound",
            Self::UnservedProfile => "refused: profile is not served by this adapter",
            Self::MalformedRequest => "refused: SSH connection request is malformed",
            Self::InvalidTarget => "refused: SSH target is invalid",
            Self::HostKeyMismatch => "refused: SSH host key changed; verify it before reconnecting",
            Self::HostKeyUnverified => "refused: SSH host key could not be verified",
            Self::AuthFailed => "refused: SSH authentication failed",
            Self::Unreachable => "refused: SSH host is unreachable",
            Self::TransportFailed => "refused: SSH transport operation failed",
            Self::Refused => "refused: SSH connection denied by policy",
        }
    }
}

impl std::fmt::Display for SshError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for SshError {}

// --------------------------------------------------------------------------- //
// The one impure seam: an injected SSH client. No implementation here has I/O.
// --------------------------------------------------------------------------- //

// Opaque, host-owned session handle. Its value is never copied into an error, a
// verdict or a log; it only travels back into later transport calls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRef {
    pub id: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DialRequest {
    pub target: String,
    pub host: String,
    pub port: Value,
    pub key_path: String,
    pub connect_timeout_s: f64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthRequest {
    pub session: SessionRef,
    pub credential: String,
    pub profile: String,
    pub fresh_ticket: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HostKeyRequest {
    pub host: String,
    pub port: Value,
    pub policy: String,
}

// Host-key identity as judged by the host against its known-hosts store. The
// adapter never sees a raw key and never compares one itself; it only enforces
// the injected policy over this closed verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKeyVerdict {
    Matched,
    NewAccepted,
    Changed,
    Unverifiable,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ForwardRequest {
    pub session: SessionRef,
    pub local_host: String,
    pub local_port: u32,
    pub remote_host: String,
    pub remote_port: u32,
    pub timeout_s: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExecRequest {
    pub session: SessionRef,
    pub command: String,
    pub timeout_s: f64,
}

pub trait SshTransport {
    fn dial(&self, request: &DialRequest) -> Result<SessionRef, SshError>;
    fn authenticate(&self, request: &AuthRequest) -> Result<(), SshError>;
    fn verify_host_key(&self, request: &HostKeyRequest) -> HostKeyVerdict;
    fn open_forward(&self, request: &ForwardRequest) -> Result<(), SshError>;
    fn exec_remote(&self, request: &ExecRequest) -> Result<String, SshError>;
}

// --------------------------------------------------------------------------- //
// Explicit configuration. No env, clock, home or process-global reads anywhere.
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SshCaps {
    pub connect_timeout_s: f64,
    pub exec_timeout_s: f64,
    pub forward_timeout_s: f64,
    pub max_attempts: u32,
}

impl Default for SshCaps {
    fn default() -> Self {
        Self {
            connect_timeout_s: gateway_ssh::DEFAULT_CONNECT_TIMEOUT_S,
            exec_timeout_s: gateway_ssh::DEFAULT_EXEC_TIMEOUT_S,
            forward_timeout_s: gateway_ssh::DEFAULT_FORWARD_TIMEOUT_S,
            max_attempts: gateway_ssh::CONNECT_ATTEMPTS,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SshConfig {
    // Injected connection target. `port` stays a Value so a non-integer field
    // fails closed through the core, exactly like Python's `type(port) is int`.
    pub host: String,
    pub user: String,
    pub port: Value,
    pub key_path: String,

    // Injected scope. `profile_bound` is an explicit host fact, never inferred.
    pub profile: String,
    pub served_profiles: Vec<String>,
    pub profile_bound: bool,

    // Injected allowlists. An empty list admits nothing.
    pub allowed_hosts: Vec<String>,
    pub allowed_remote_homes: Vec<String>,

    // Host-key policy: "accept-new" or "pinned". A pinned policy requires an
    // already-computed fingerprint (no raw key material reaches this module).
    pub host_key_policy: String,
    pub pinned_host_key: String,

    // Injected auth facts for the core's key/agent/token/oauth ladder.
    pub auth_kind: String,
    pub auth_mode: String,
    pub stored_auth_mode: String,
    pub status_auth_required: bool,
    pub ticket_present: bool,
    pub windows_service_session: bool,

    // Injected command facts (opaque ownership values, never minted here).
    pub remote_hermes_path: String,
    pub hermes_home: String,
    pub ownership_id: String,
    pub nonce: String,

    pub caps: SshCaps,
}

impl SshConfig {
    // Bind one explicit target/scope. Allowlists are seeded from those injected
    // values; every other field is a caller-supplied fact that the host may
    // override before construction. Nothing is derived from the environment.
    pub fn new(
        host: impl Into<String>,
        user: impl Into<String>,
        port: impl Into<Value>,
        profile: impl Into<String>,
    ) -> Self {
        let host = host.into();
        let profile = profile.into();
        Self {
            allowed_hosts: vec![host.clone()],
            host,
            user: user.into(),
            port: port.into(),
            key_path: String::new(),
            profile: profile.clone(),
            served_profiles: vec![profile],
            profile_bound: true,
            allowed_remote_homes: vec!["~/.hermes".to_string()],
            host_key_policy: "accept-new".to_string(),
            pinned_host_key: String::new(),
            auth_kind: "ssh".to_string(),
            auth_mode: String::new(),
            stored_auth_mode: String::new(),
            status_auth_required: false,
            ticket_present: false,
            windows_service_session: false,
            remote_hermes_path: "~/.local/bin/hermes".to_string(),
            hermes_home: "~/.hermes".to_string(),
            ownership_id: String::new(),
            nonce: String::new(),
            caps: SshCaps::default(),
        }
    }
}

// --------------------------------------------------------------------------- //
// Verdicts carried back to the host
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectAction {
    Reuse,
    Teardown,
    Refuse,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectVerdict {
    pub action: ConnectAction,
    pub refusal: Option<SshError>,
    // A changed host key or fingerprint invalidates the existing path even when
    // the caller is refused: the host must drop it before any fresh dial.
    pub teardown_required: bool,
    pub target: TargetDecision,
    pub fingerprint: FingerprintDecision,
    pub failure: FailureDecision,
    pub recovery: RecoveryDecision,
}

impl ConnectVerdict {
    pub fn is_reuse(&self) -> bool {
        self.action == ConnectAction::Reuse
    }

    pub fn is_teardown(&self) -> bool {
        self.action == ConnectAction::Teardown
    }

    pub fn is_refused(&self) -> bool {
        self.action == ConnectAction::Refuse
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryAction {
    Reuse,
    Teardown,
    Retry,
    Wait,
    Refuse,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryVerdict {
    pub action: RecoveryAction,
    pub core_action: &'static str,
    pub retries_remaining: u32,
    // Whether a REMOTE serve may be (re)started. This is not a local spawn.
    pub start_allowed: bool,
    pub reason: &'static str,
    pub refusal: Option<SshError>,
}

impl RecoveryVerdict {
    // Hard invariant: a remote SSH failure is remote-only. This is a method,
    // not a field, so no request and no verdict can ever set it to true.
    pub fn local_spawn_allowed(&self) -> bool {
        false
    }

    pub fn is_refused(&self) -> bool {
        self.refusal.is_some()
    }
}

// --------------------------------------------------------------------------- //
// Pure mapping helpers (no I/O, no clock, no secret reads)
// --------------------------------------------------------------------------- //

fn field<'a>(object: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    object.and_then(|value| value.get(key))
}

fn str_field(object: Option<&Value>, key: &str) -> String {
    field(object, key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn bool_field(object: Option<&Value>, key: &str) -> bool {
    field(object, key).and_then(Value::as_bool).unwrap_or(false)
}

fn u32_field(object: Option<&Value>, key: &str) -> u32 {
    match field(object, key) {
        Some(Value::Number(number)) => number.as_u64().unwrap_or(0) as u32,
        Some(Value::String(text)) => text.trim().parse::<u32>().unwrap_or(0),
        _ => 0,
    }
}

fn i64_field(object: Option<&Value>, key: &str) -> i64 {
    match field(object, key) {
        Some(Value::Number(number)) => number.as_i64().unwrap_or(0),
        Some(Value::String(text)) => text.trim().parse::<i64>().unwrap_or(0),
        _ => 0,
    }
}

fn overlay_str(facts: &mut String, object: &Value, key: &str) {
    let value = str_field(Some(object), key);
    if !value.is_empty() {
        *facts = value;
    }
}

fn overlay_bool(facts: &mut bool, object: &Value, key: &str) {
    if let Some(value) = field(Some(object), key).and_then(Value::as_bool) {
        *facts = value;
    }
}

// Host-owned classification signals arrive under `_hermes`. They can only ADD
// restrictive facts (booleans OR together); a caller cannot clear one.
fn overlay_failure(facts: &mut SshFailureFacts, host: &Value) {
    facts.host_key_changed |= bool_field(Some(host), "host_key_changed");
    facts.interactive_auth |= bool_field(Some(host), "interactive_auth");
    facts.auth_failed |= bool_field(Some(host), "auth_failed");
    facts.unreachable |= bool_field(Some(host), "unreachable");
    facts.timeout |= bool_field(Some(host), "timeout");
    facts.signal_death_empty_stderr |= bool_field(Some(host), "signal_death_empty_stderr");
    facts.skew |= bool_field(Some(host), "skew");
    facts.update_in_progress |= bool_field(Some(host), "update_in_progress");
    facts.update_required |= bool_field(Some(host), "update_required");
    facts.unsupported_platform |= bool_field(Some(host), "unsupported_platform");
    facts.hermes_not_found |= bool_field(Some(host), "hermes_not_found");
    facts.profile_missing |= bool_field(Some(host), "profile_missing");
    facts.spawn_failed |= bool_field(Some(host), "spawn_failed");
    facts.ready_timeout |= bool_field(Some(host), "ready_timeout");
    facts.ownership_contended |= bool_field(Some(host), "ownership_contended");
    facts.transport_error |= bool_field(Some(host), "transport_error");
    facts.pid_exited |= bool_field(Some(host), "pid_exited");
}

fn overlay_fingerprint(facts: &mut SshFingerprintFacts, host: &Value) {
    let lock_port = i64_field(Some(host), "lock_port");
    if lock_port != 0 {
        facts.lock_port = lock_port;
    }
    overlay_str(&mut facts.lock_profile, host, "lock_profile");
    overlay_str(&mut facts.lock_hermes_path, host, "lock_hermes_path");
    overlay_str(&mut facts.lock_hermes_home, host, "lock_hermes_home");
    overlay_str(&mut facts.lock_dev_server, host, "lock_dev_server");
    overlay_str(
        &mut facts.lock_token_fingerprint,
        host,
        "lock_token_fingerprint",
    );
    overlay_str(&mut facts.candidate_profile, host, "candidate_profile");
    overlay_str(
        &mut facts.candidate_hermes_path,
        host,
        "candidate_hermes_path",
    );
    overlay_str(
        &mut facts.candidate_hermes_home,
        host,
        "candidate_hermes_home",
    );
    overlay_str(
        &mut facts.candidate_token_fingerprint,
        host,
        "candidate_token_fingerprint",
    );
    overlay_str(&mut facts.auth_mode, host, "auth_mode");
    overlay_bool(&mut facts.proof_ok, host, "proof_ok");
    overlay_bool(&mut facts.proof_nonce_match, host, "proof_nonce_match");
    overlay_bool(
        &mut facts.proof_protocol_match,
        host,
        "proof_protocol_match",
    );
    overlay_bool(&mut facts.instance_id_match, host, "instance_id_match");
    overlay_bool(&mut facts.confirmed_401_403, host, "confirmed_401_403");
    if let Some(value) = field(Some(host), "proof_runtime_intact").and_then(Value::as_bool) {
        facts.proof_runtime_intact = Some(value);
    }
}

fn overlay_recovery(facts: &mut SshRecoveryFacts, host: &Value) {
    overlay_bool(&mut facts.probe_succeeded, host, "probe_succeeded");
    overlay_bool(&mut facts.path_mixed, host, "path_mixed");
    overlay_bool(
        &mut facts.windows_service_session,
        host,
        "windows_service_session",
    );
    overlay_bool(&mut facts.fingerprint_same, host, "fingerprint_same");
    overlay_bool(&mut facts.live_reuse_ok, host, "live_reuse_ok");
    overlay_bool(
        &mut facts.probe_verdict_indeterminate,
        host,
        "probe_verdict_indeterminate",
    );
    overlay_bool(&mut facts.forward_collision, host, "forward_collision");
    overlay_bool(&mut facts.update_clear, host, "update_clear");
    overlay_bool(&mut facts.ownership_verified, host, "ownership_verified");
    overlay_bool(&mut facts.owner_alive, host, "owner_alive");
    overlay_bool(&mut facts.start_requested, host, "start_requested");
    let attempt = u32_field(Some(host), "attempt");
    if attempt != 0 {
        facts.attempt = attempt;
    }
    let probe_attempt = u32_field(Some(host), "probe_attempt");
    if probe_attempt != 0 {
        facts.probe_attempt = probe_attempt;
    }
}

// Translate an injected transport failure into the pure core's classification
// signals. No raw transport diagnostic is ever carried.
fn mark_failure(facts: &mut SshFacts, error: SshError) {
    match error {
        SshError::HostKeyMismatch => facts.failure.host_key_changed = true,
        SshError::AuthFailed => facts.failure.auth_failed = true,
        SshError::Unreachable => facts.failure.unreachable = true,
        SshError::TransportFailed => facts.failure.transport_error = true,
        _ => {}
    }
}

fn recovery_action(action: &'static str) -> RecoveryAction {
    match action {
        "reuse" => RecoveryAction::Reuse,
        "teardown-and-respawn" => RecoveryAction::Teardown,
        "use-previous-path"
        | "cancel-forward-redial"
        | "reap-and-spawn"
        | "retry-probe"
        | "retry-forward"
        | "retry-connect" => RecoveryAction::Retry,
        "wait-for-update" => RecoveryAction::Wait,
        _ => RecoveryAction::Refuse,
    }
}

// --------------------------------------------------------------------------- //
// The shell: config bound once, transport injected, decisions delegated
// --------------------------------------------------------------------------- //

pub struct SshAdapter {
    config: SshConfig,
    transport: Option<Rc<dyn SshTransport>>,
}

impl std::fmt::Debug for SshAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SshAdapter")
            .field("profile", &self.config.profile)
            .field("host", &self.config.host)
            .field("transport_present", &self.transport.is_some())
            .finish_non_exhaustive()
    }
}

impl SshAdapter {
    // No transport: every operation that would touch SSH refuses closed.
    pub fn new(config: SshConfig) -> Self {
        Self {
            config,
            transport: None,
        }
    }

    pub fn with_transport(config: SshConfig, transport: Rc<dyn SshTransport>) -> Self {
        Self {
            config,
            transport: Some(transport),
        }
    }

    pub fn config(&self) -> &SshConfig {
        &self.config
    }

    pub fn has_transport(&self) -> bool {
        self.transport.is_some()
    }

    // Map one connection request into the exact fact shape `decide` consumes.
    // A fixture-shaped object (target/auth/command/failure/fingerprint/recovery)
    // replays as-is; a flat registry entry yields defaults for the sections it
    // omits. Config is authoritative for target, scope and ownership, and a
    // request naming a different remote profile is refused before any I/O.
    pub fn facts_from_request(&self, request: &Value) -> Result<SshFacts, SshError> {
        if !request.is_object() {
            return Err(SshError::MalformedRequest);
        }
        let requested = str_field(Some(request), "remoteProfile");
        if !requested.is_empty() && requested != self.config.profile {
            return Err(SshError::UnservedProfile);
        }
        let mut facts: SshFacts =
            serde_json::from_value(request.clone()).map_err(|_| SshError::MalformedRequest)?;
        facts.target = SshTargetFacts {
            host: self.config.host.clone(),
            user: self.config.user.clone(),
            port: self.config.port.clone(),
            key_path: self.config.key_path.clone(),
        };
        facts.auth = SshAuthFacts {
            kind: self.config.auth_kind.clone(),
            auth_mode: self.config.auth_mode.clone(),
            stored_auth_mode: self.config.stored_auth_mode.clone(),
            key_path: self.config.key_path.clone(),
            status_present: self.config.ticket_present,
            status_auth_required: self.config.status_auth_required,
            windows_service_session: self.config.windows_service_session,
        };
        facts.command.profile = self.config.profile.clone();
        facts.command.remote_hermes_path = self.config.remote_hermes_path.clone();
        facts.command.hermes_home = self.config.hermes_home.clone();
        facts.command.nonce = self.config.nonce.clone();
        facts.command.ownership_id = self.config.ownership_id.clone();
        facts.command.dev_server = String::new();
        if let Some(host) = request.get("_hermes").filter(|value| value.is_object()) {
            overlay_failure(&mut facts.failure, host);
            overlay_fingerprint(&mut facts.fingerprint, host);
            overlay_recovery(&mut facts.recovery, host);
        }
        Ok(facts)
    }

    // Fail-closed preflight. All of these are injected facts; none of them
    // touches the transport or derives a scope from process globals.
    fn preflight(&self, facts: &SshFacts) -> Result<(), SshError> {
        if !self.config.profile_bound || self.config.profile.trim().is_empty() {
            return Err(SshError::UnboundProfile);
        }
        if !self
            .config
            .served_profiles
            .iter()
            .any(|name| name == &self.config.profile)
        {
            return Err(SshError::UnservedProfile);
        }
        if !gateway_ssh::target_decision(&facts.target).valid {
            return Err(SshError::InvalidTarget);
        }
        if !self
            .config
            .allowed_hosts
            .iter()
            .any(|host| host == &self.config.host)
        {
            return Err(SshError::InvalidTarget);
        }
        if !self
            .config
            .allowed_remote_homes
            .iter()
            .any(|home| home == &facts.command.hermes_home)
        {
            return Err(SshError::Refused);
        }
        if self.config.host_key_policy != "accept-new" && self.config.host_key_policy != "pinned" {
            return Err(SshError::Refused);
        }
        if self.config.host_key_policy == "pinned" && self.config.pinned_host_key.is_empty() {
            return Err(SshError::HostKeyUnverified);
        }
        Ok(())
    }

    // The only impure path. Host-key verification precedes every other call; a
    // changed or unverifiable key leaves a teardown marker and no dial happens.
    fn apply_transport(&self, facts: &mut SshFacts) -> Result<(), SshError> {
        let transport = self.transport.as_deref().ok_or(SshError::NoTransport)?;
        let key_request = HostKeyRequest {
            host: self.config.host.clone(),
            port: self.config.port.clone(),
            policy: self.config.host_key_policy.clone(),
        };
        match transport.verify_host_key(&key_request) {
            HostKeyVerdict::Matched => {}
            HostKeyVerdict::NewAccepted => {
                if self.config.host_key_policy != "accept-new" {
                    facts.failure.host_key_changed = true;
                    return Err(SshError::HostKeyUnverified);
                }
            }
            HostKeyVerdict::Changed => {
                facts.failure.host_key_changed = true;
                return Err(SshError::HostKeyMismatch);
            }
            HostKeyVerdict::Unverifiable => {
                facts.failure.host_key_changed = true;
                return Err(SshError::HostKeyUnverified);
            }
        }
        let target = if self.config.user.is_empty() {
            self.config.host.clone()
        } else {
            format!("{}@{}", self.config.user, self.config.host)
        };
        let session = transport
            .dial(&DialRequest {
                target,
                host: self.config.host.clone(),
                port: self.config.port.clone(),
                key_path: self.config.key_path.clone(),
                connect_timeout_s: self.config.caps.connect_timeout_s,
            })
            .inspect_err(|error| mark_failure(facts, *error))?;
        let credential = gateway_ssh::auth_decision(&facts.auth).credential;
        transport
            .authenticate(&AuthRequest {
                session: session.clone(),
                credential,
                profile: self.config.profile.clone(),
                fresh_ticket: self.config.ticket_present,
            })
            .inspect_err(|error| mark_failure(facts, *error))?;
        let probe = transport
            .exec_remote(&ExecRequest {
                session: session.clone(),
                command: "uname -s".to_string(),
                timeout_s: self.config.caps.exec_timeout_s,
            })
            .inspect_err(|error| mark_failure(facts, *error))?;
        if probe.trim() != "Linux" && probe.trim() != "Darwin" {
            facts.failure.unsupported_platform = true;
            return Err(SshError::Refused);
        }
        let remote_port = match facts.fingerprint.lock_port {
            port if port > 0 && port <= 65535 => port as u32,
            _ => 0,
        };
        transport
            .open_forward(&ForwardRequest {
                session,
                local_host: "127.0.0.1".to_string(),
                local_port: 0,
                remote_host: "127.0.0.1".to_string(),
                remote_port,
                timeout_s: self.config.caps.forward_timeout_s,
            })
            .inspect_err(|error| mark_failure(facts, *error))?;
        Ok(())
    }

    // Map one connection request into facts, run the pure core, and return a
    // reuse / teardown / refuse action with the target and fingerprint verdicts.
    pub fn connect(&self, request: &Value) -> ConnectVerdict {
        let mut refusal = None;
        let mut facts = match self.facts_from_request(request) {
            Ok(facts) => facts,
            Err(error) => {
                refusal = Some(error);
                SshFacts::default()
            }
        };
        if refusal.is_none() {
            refusal = self.preflight(&facts).err();
        }
        if refusal.is_none() {
            refusal = self.apply_transport(&mut facts).err();
        }
        let teardown_required = facts.failure.host_key_changed
            || gateway_ssh::fingerprint_decision(&facts.fingerprint).fingerprint_changed;
        let verdict = gateway_ssh::decide(&facts);
        let action = if refusal.is_some() || verdict.recovery.action == "fail-closed" {
            ConnectAction::Refuse
        } else if teardown_required || verdict.recovery.action == "teardown-and-respawn" {
            ConnectAction::Teardown
        } else if verdict.recovery.action == "reuse" && verdict.fingerprint.reuse_allowed {
            ConnectAction::Reuse
        } else {
            ConnectAction::Refuse
        };
        ConnectVerdict {
            action,
            refusal,
            teardown_required,
            target: verdict.target,
            fingerprint: verdict.fingerprint,
            failure: verdict.failure,
            recovery: verdict.recovery,
        }
    }

    // Recovery never starts a LOCAL backend. The core already refuses every
    // local spawn; this re-asserts the invariant and forces a refusal when the
    // observed failure is a host-key change. `start_allowed` concerns the remote
    // serve only and is kept independent of the always-false local spawn.
    pub fn recover(&self, request: &Value, facts: &SshFacts) -> RecoveryVerdict {
        if !self.config.profile_bound || self.config.profile.trim().is_empty() {
            return RecoveryVerdict {
                action: RecoveryAction::Refuse,
                core_action: "fail-closed",
                retries_remaining: 0,
                start_allowed: false,
                reason: "unbound-profile",
                refusal: Some(SshError::UnboundProfile),
            };
        }
        let mut recovery = facts.recovery.clone();
        if let Some(host) = request.get("_hermes").filter(|value| value.is_object()) {
            overlay_recovery(&mut recovery, host);
        }
        if request.get("recovery").is_none() {
            overlay_recovery(&mut recovery, request);
        }
        let core = gateway_ssh::recovery_decision(&recovery);
        let mut action = recovery_action(core.action);
        let mut reason = core.reason;
        let mut refusal = None;
        let mut start_allowed = core.start_allowed;
        if facts.failure.host_key_changed {
            action = RecoveryAction::Refuse;
            reason = "host-key-changed";
            start_allowed = false;
            refusal = Some(SshError::HostKeyMismatch);
        }
        RecoveryVerdict {
            action,
            core_action: core.action,
            retries_remaining: core.retries_remaining,
            start_allowed,
            reason,
            refusal,
        }
    }
}

// --------------------------------------------------------------------------- //
// Unit tests (fake transport: no socket, no clock, no home, no secret echo)
// --------------------------------------------------------------------------- //

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum KeyAnswer {
        Matched,
        Changed,
    }

    #[derive(Debug)]
    struct FakeTransport {
        key: KeyAnswer,
        fail_dial: bool,
        calls: RefCell<Vec<&'static str>>,
    }

    impl FakeTransport {
        fn new(key: KeyAnswer) -> Self {
            Self {
                key,
                fail_dial: false,
                calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl SshTransport for FakeTransport {
        fn dial(&self, _request: &DialRequest) -> Result<SessionRef, SshError> {
            self.calls.borrow_mut().push("dial");
            if self.fail_dial {
                Err(SshError::Unreachable)
            } else {
                Ok(SessionRef {
                    id: "session-1".to_string(),
                })
            }
        }

        fn authenticate(&self, _request: &AuthRequest) -> Result<(), SshError> {
            self.calls.borrow_mut().push("authenticate");
            Ok(())
        }

        fn verify_host_key(&self, _request: &HostKeyRequest) -> HostKeyVerdict {
            self.calls.borrow_mut().push("verify_host_key");
            match self.key {
                KeyAnswer::Matched => HostKeyVerdict::Matched,
                KeyAnswer::Changed => HostKeyVerdict::Changed,
            }
        }

        fn open_forward(&self, _request: &ForwardRequest) -> Result<(), SshError> {
            self.calls.borrow_mut().push("open_forward");
            Ok(())
        }

        fn exec_remote(&self, _request: &ExecRequest) -> Result<String, SshError> {
            self.calls.borrow_mut().push("exec_remote");
            Ok("Linux".to_string())
        }
    }

    fn reuse_request() -> Value {
        json!({
            "fingerprint": {
                "lock_port": 8421,
                "lock_profile": "default",
                "lock_hermes_path": "~/.local/bin/hermes",
                "lock_hermes_home": "~/.hermes",
                "lock_dev_server": "",
                "lock_token_fingerprint": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "candidate_profile": "default",
                "candidate_hermes_path": "~/.local/bin/hermes",
                "candidate_hermes_home": "~/.hermes",
                "candidate_token_fingerprint": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "proof_ok": true,
                "proof_nonce_match": true,
                "proof_protocol_match": true,
                "proof_runtime_intact": true,
                "instance_id_match": true
            },
            "recovery": {
                "probe_succeeded": true,
                "fingerprint_same": true,
                "live_reuse_ok": true,
                "ownership_verified": true,
                "owner_alive": true,
                "update_clear": true
            }
        })
    }

    fn adapter(key: KeyAnswer) -> SshAdapter {
        let config = SshConfig::new("build.example", "deploy", 22u32, "default");
        SshAdapter::with_transport(config, Rc::new(FakeTransport::new(key)))
    }

    #[test]
    fn valid_target_is_admitted_for_reuse() {
        let adapter = adapter(KeyAnswer::Matched);
        let verdict = adapter.connect(&reuse_request());
        assert!(verdict.is_reuse());
        assert_eq!(verdict.refusal, None);
        assert!(verdict.target.valid);
        assert_eq!(verdict.target.target, "deploy@build.example");
        assert!(verdict.fingerprint.reuse_allowed);
        assert!(!verdict.teardown_required);
        assert_eq!(verdict.recovery.action, "reuse");
    }

    #[test]
    fn injection_shapes_are_refused_by_the_core() {
        for (host, user, port, reason) in [
            (
                "-oProxyCommand=x",
                "",
                Value::from(22u32),
                "host-leading-dash",
            ),
            ("bad host", "", Value::from(22u32), "host-whitespace"),
            ("h,other", "", Value::from(22u32), "host-comma"),
            ("h:2222", "", Value::from(22u32), "host-colon"),
            ("h", "a@b", Value::from(22u32), "user-whitespace-or-at"),
            ("h", "", json!("22.5"), "port-invalid"),
        ] {
            let config = SshConfig::new(host, user, port, "default");
            let transport = Rc::new(FakeTransport::new(KeyAnswer::Matched));
            let adapter =
                SshAdapter::with_transport(config, transport.clone() as Rc<dyn SshTransport>);
            let verdict = adapter.connect(&reuse_request());
            assert!(verdict.is_refused(), "{host}");
            assert_eq!(verdict.refusal, Some(SshError::InvalidTarget), "{host}");
            assert_eq!(verdict.target.reason, reason, "{host}");
        }
    }

    #[test]
    fn host_key_change_forces_refusal_and_teardown_before_dial() {
        let transport = Rc::new(FakeTransport::new(KeyAnswer::Changed));
        let config = SshConfig::new("build.example", "deploy", 22u32, "default");
        let adapter = SshAdapter::with_transport(config, transport.clone() as Rc<dyn SshTransport>);
        let verdict = adapter.connect(&reuse_request());
        assert!(verdict.is_refused());
        assert_eq!(verdict.refusal, Some(SshError::HostKeyMismatch));
        assert!(verdict.teardown_required);
        assert_eq!(verdict.failure.kind, "host-key-changed");
        assert_eq!(verdict.failure.remedy, "verify-host-key");
        let calls = transport.calls.borrow();
        assert!(calls.contains(&"verify_host_key"));
        assert!(!calls.contains(&"dial"));
        assert!(!calls.contains(&"exec_remote"));
    }

    #[test]
    fn recovery_never_allows_a_local_backend_spawn() {
        let adapter = adapter(KeyAnswer::Matched);
        let request = json!({
            "recovery": {
                "probe_succeeded": true,
                "start_requested": true,
                "fingerprint_same": true,
                "live_reuse_ok": false,
                "ownership_verified": true,
                "owner_alive": true,
                "update_clear": true,
                "attempt": 0
            }
        });
        let facts = adapter.facts_from_request(&request).expect("facts replay");
        let verdict = adapter.recover(&request, &facts);
        assert_eq!(verdict.action, RecoveryAction::Retry);
        assert!(verdict.start_allowed);
        assert!(!verdict.local_spawn_allowed());
        assert!(!verdict.is_refused());

        let mut changed = facts.clone();
        changed.failure.host_key_changed = true;
        let changed_verdict = adapter.recover(&request, &changed);
        assert_eq!(changed_verdict.action, RecoveryAction::Refuse);
        assert_eq!(changed_verdict.refusal, Some(SshError::HostKeyMismatch));
        assert!(!changed_verdict.local_spawn_allowed());
    }

    #[test]
    fn missing_transport_refuses_closed() {
        let config = SshConfig::new("build.example", "deploy", 22u32, "default");
        let adapter = SshAdapter::new(config);
        assert!(!adapter.has_transport());
        let verdict = adapter.connect(&reuse_request());
        assert!(verdict.is_refused());
        assert_eq!(verdict.refusal, Some(SshError::NoTransport));
        assert!(!verdict.teardown_required);
    }

    #[test]
    fn unbound_profile_refuses_before_any_transport_call() {
        let mut config = SshConfig::new("build.example", "deploy", 22u32, "default");
        config.profile_bound = false;
        let transport = Rc::new(FakeTransport::new(KeyAnswer::Matched));
        let adapter = SshAdapter::with_transport(config, transport.clone() as Rc<dyn SshTransport>);
        let verdict = adapter.connect(&reuse_request());
        assert_eq!(verdict.refusal, Some(SshError::UnboundProfile));
        assert!(transport.calls.borrow().is_empty());
    }

    #[test]
    fn no_secret_value_appears_in_any_verdict_or_error() {
        let secret = "ticket-super-secret-token-value";
        let mut request = reuse_request();
        request["ticket"] = json!(secret);
        request["_hermes"] = json!({ "ticket": secret, "token": secret });
        let adapter = adapter(KeyAnswer::Matched);
        let verdict = adapter.connect(&request);
        assert!(!format!("{verdict:?}").contains(secret));
        for error in [
            SshError::NoTransport,
            SshError::UnboundProfile,
            SshError::UnservedProfile,
            SshError::MalformedRequest,
            SshError::InvalidTarget,
            SshError::HostKeyMismatch,
            SshError::HostKeyUnverified,
            SshError::AuthFailed,
            SshError::Unreachable,
            SshError::TransportFailed,
            SshError::Refused,
        ] {
            assert!(!error.to_string().contains(secret));
            assert!(!error.message().contains(secret));
            assert!(!error.as_str().contains(secret));
        }
    }
}
