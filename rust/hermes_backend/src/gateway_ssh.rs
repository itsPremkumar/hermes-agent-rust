// Pure decision core for the SSH REMOTE-BACKEND attach path.
//
// Rust port of the decision layers of (all read from real Python / TS via ast or
// literal source assertions by `migration/gen_gateway_ssh_fixtures.py`):
//
// * hermes_cli/gateway_connections_ssh_transport.py — host/user/port/key
//   validation, the pinned OpenSSH options (BatchMode, accept-new, loopback
//   forward) and the ORDERED stderr classifier.
// * hermes_cli/gateway_connections_ssh_remote.py — profile arg normalization,
//   remote-home validation / install root, token fingerprint + lockfile reuse
//   proof, spawn-command argv with the profile's remote HERMES_HOME, and the
//   bounded probe / forward / connect loops.
// * hermes_cli/gateway_connections_ssh.py — the connection fingerprint tuple,
//   ownership id and the live-reuse / teardown / redial gate.
// * hermes_cli/gateway_runtime_attach.py — discover-only budget and the
//   elevated Windows session rule (attach, never start).
// * apps/desktop/electron/ssh-connection.ts / ssh-config.ts /
//   connection-config.ts — key-vs-agent auth, no password in the host field,
//   and the token/oauth auth-mode resolution ladder.
// * website/docs/developer-guide/gateway-ssh-clients.md — the six client rules:
//   probe first, service-session attach-only, attach --start on every dial,
//   forward the loopback port, keep one served channel, one path per connection.
// * gateway/AGENTS.md, tui_gateway/AGENTS.md, root AGENTS.md — a remote failure
//   is remote-only (never a local backend spawn), profile-scoped env reads fail
//   closed, and the attach carries URL + single-use ticket for the bound profile.
//
// Purity: no clock, env, config, filesystem, socket, process, thread or crypto
// read. Every input arrives through `SshFacts`. Hash computation, secret
// material and raw stderr stay with the caller: this core only compares already
// computed fingerprints and injected classification signals, and never emits a
// secret, token, nonce value or raw diagnostic detail. Live wiring is left to
// the parent: bind the owning profile scope at the attach seam before collecting
// these facts, then apply the verdicts at the SSH tunnel / connect loops.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use serde_json::Value;

// Pinned Python defaults (asserted against the sources by the generator).
pub const DEFAULT_SSH_PORT: u32 = 22;
pub const DEFAULT_CONNECT_TIMEOUT_S: f64 = 15.0;
pub const DEFAULT_EXEC_TIMEOUT_S: f64 = 20.0;
pub const DEFAULT_FORWARD_TIMEOUT_S: f64 = 15.0;
pub const REMOTE_PROBE_TIMEOUT_S: u32 = 15;
pub const CONTROL_PERSIST_S: u32 = 300;
pub const SUN_PATH_MAX: usize = 104;
pub const HEALTH_TIMEOUT_S: f64 = 30.0;
pub const DISCOVER_TIMEOUT: f64 = 5.0;
pub const PROTOCOL_VERSION: u32 = 1;
pub const LOCKFILE_SCHEMA_VERSION: u32 = 2;
pub const DEFAULT_READY_TIMEOUT_S: f64 = 120.0;
pub const PROBE_VERDICT_ATTEMPTS: u32 = 3;
pub const CONNECT_ATTEMPTS: u32 = 3;
pub const FORWARD_BIND_ATTEMPTS: u32 = 3;
pub const REMOTE_NOFILE_SOFT_LIMIT: u32 = 65_536;
pub const FINGERPRINT_HEX_LEN: usize = 32;
pub const CONTROL_DIGEST_HEX_LEN: usize = 16;
pub const REMOTE_LOCK_DIR: &str = "~/.hermes/desktop-ssh";
pub const SUPPORTED_REMOTE_OS: [&str; 2] = ["Linux", "Darwin"];
pub const SSH_AUTH_MODES: [&str; 2] = ["oauth", "token"];
// Ordered reconnect/recovery action vocabulary (fixture-pinned).
pub const RECOVERY_ACTIONS: [&str; 12] = [
    "use-previous-path",
    "attach-only",
    "refuse-start",
    "reuse",
    "cancel-forward-redial",
    "teardown-and-respawn",
    "retry-probe",
    "retry-forward",
    "wait-for-update",
    "reap-and-spawn",
    "retry-connect",
    "fail-closed",
];
// Failure kinds and their stable remedy codes (in classifier order).
pub const FAILURE_REMEDIES: [(&str, &str); 15] = [
    ("host-key-changed", "verify-host-key"),
    ("interactive-auth", "interactive-check"),
    ("auth-failed", "load-key-in-agent"),
    ("unreachable", "check-network"),
    ("timeout", "retry"),
    ("unknown", "none"),
    ("transient-transport-error", "retry"),
    ("remote-lockfile-skew", "delete-foreign-record"),
    ("update-in-progress", "wait-for-update"),
    ("update-required", "update-remote"),
    ("unsupported-platform", "unsupported-platform"),
    ("hermes-not-found", "install-hermes"),
    ("spawn-failed", "reap-and-spawn"),
    ("ready-timeout", "retry-long-timeout"),
    ("remote-ownership-contended", "retry-with-token"),
];
// Wire-shape pins: key order is the Rust struct field order, replayed byte-for-byte.
pub const TARGET_DECISION_KEYS: [&str; 10] = [
    "host",
    "user",
    "port",
    "target",
    "host_args",
    "batch_mode",
    "host_key_policy",
    "forward_bind",
    "valid",
    "reason",
];
pub const AUTH_DECISION_KEYS: [&str; 8] = [
    "credential",
    "resolved_auth_mode",
    "interactive_allowed",
    "password_allowed",
    "fresh_ticket_each_dial",
    "reauth_on_confirmed_401_403",
    "start_allowed",
    "reason",
];
pub const COMMAND_DECISION_KEYS: [&str; 15] = [
    "profile_arg",
    "profile_arg_valid",
    "hermes_home",
    "install_root",
    "home_expansion",
    "args",
    "profile_before_serve",
    "loopback_host",
    "port_zero",
    "isolated",
    "nofile_soft_limit",
    "dev_server_cleared",
    "dev_server_forwarded",
    "update_mutex",
    "reason",
];
pub const FAILURE_DECISION_KEYS: [&str; 5] = [
    "kind",
    "remedy",
    "retryable",
    "remote_only",
    "local_spawn_allowed",
];
pub const FINGERPRINT_DECISION_KEYS: [&str; 7] = [
    "reuse_proof",
    "lock_serves_connect",
    "fingerprint_changed",
    "reauth_required",
    "attach_again",
    "reuse_allowed",
    "reason",
];
pub const RECOVERY_DECISION_KEYS: [&str; 5] = [
    "action",
    "retries_remaining",
    "start_allowed",
    "local_spawn_allowed",
    "reason",
];

// --------------------------------------------------------------------------- //
// Injected facts (all reads are from caller-supplied values)
// --------------------------------------------------------------------------- //

// `port` is a Value so a non-integer connection field fails closed exactly as
// Python's `type(port) is not int` does; the caller supplies it unmodified.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SshTargetFacts {
    pub host: String,
    pub user: String,
    pub port: Value,
    pub key_path: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SshAuthFacts {
    // local | ssh | remote | cloud
    pub kind: String,
    pub auth_mode: String,
    pub stored_auth_mode: String,
    pub key_path: String,
    pub status_present: bool,
    pub status_auth_required: bool,
    pub windows_service_session: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SshCommandFacts {
    pub profile: String,
    pub remote_hermes_path: String,
    pub hermes_home: String,
    pub token_file_path: String,
    pub nonce: String,
    pub ownership_id: String,
    pub dev_server: String,
}

// Classification signals are injected booleans: regex detection stays Python /
// TS-owned, mirroring how the approval core injects secret spans.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SshFailureFacts {
    pub host_key_changed: bool,
    pub interactive_auth: bool,
    pub auth_failed: bool,
    pub unreachable: bool,
    pub timeout: bool,
    pub signal_death_empty_stderr: bool,
    pub skew: bool,
    pub update_in_progress: bool,
    pub update_required: bool,
    pub unsupported_platform: bool,
    pub hermes_not_found: bool,
    pub profile_missing: bool,
    pub spawn_failed: bool,
    pub ready_timeout: bool,
    pub ownership_contended: bool,
    pub transport_error: bool,
    pub pid_exited: bool,
}

// Fingerprints are already-computed hashes supplied by the caller: this core
// never hashes and never sees a raw token.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SshFingerprintFacts {
    pub lock_port: i64,
    pub lock_profile: String,
    pub lock_hermes_path: String,
    pub lock_hermes_home: String,
    pub lock_dev_server: String,
    pub lock_token_fingerprint: String,
    pub candidate_profile: String,
    pub candidate_hermes_path: String,
    pub candidate_hermes_home: String,
    pub candidate_token_fingerprint: String,
    pub proof_ok: bool,
    pub proof_nonce_match: bool,
    pub proof_protocol_match: bool,
    // None models an unreadable runtimeIntact field; only Some(false) is stale.
    pub proof_runtime_intact: Option<bool>,
    pub instance_id_match: bool,
    pub auth_mode: String,
    pub confirmed_401_403: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SshRecoveryFacts {
    pub probe_succeeded: bool,
    pub path_mixed: bool,
    pub windows_service_session: bool,
    pub fingerprint_same: bool,
    pub live_reuse_ok: bool,
    pub probe_verdict_indeterminate: bool,
    pub forward_collision: bool,
    pub update_clear: bool,
    pub ownership_verified: bool,
    pub owner_alive: bool,
    pub start_requested: bool,
    pub attempt: u32,
    pub probe_attempt: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SshFacts {
    pub target: SshTargetFacts,
    pub auth: SshAuthFacts,
    pub command: SshCommandFacts,
    pub failure: SshFailureFacts,
    pub fingerprint: SshFingerprintFacts,
    pub recovery: SshRecoveryFacts,
}

// --------------------------------------------------------------------------- //
// Verdicts (field order is the replay wire shape)
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TargetDecision {
    pub host: String,
    pub user: String,
    pub port: u32,
    pub target: String,
    pub host_args: Vec<String>,
    pub batch_mode: bool,
    pub host_key_policy: &'static str,
    pub forward_bind: &'static str,
    pub valid: bool,
    pub reason: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuthDecision {
    pub credential: String,
    pub resolved_auth_mode: String,
    pub interactive_allowed: bool,
    pub password_allowed: bool,
    pub fresh_ticket_each_dial: bool,
    pub reauth_on_confirmed_401_403: bool,
    pub start_allowed: bool,
    pub reason: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommandDecision {
    pub profile_arg: String,
    pub profile_arg_valid: bool,
    pub hermes_home: String,
    pub install_root: String,
    pub home_expansion: String,
    pub args: Vec<String>,
    pub profile_before_serve: bool,
    pub loopback_host: &'static str,
    pub port_zero: bool,
    pub isolated: bool,
    pub nofile_soft_limit: u32,
    pub dev_server_cleared: bool,
    pub dev_server_forwarded: bool,
    pub update_mutex: bool,
    pub reason: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FailureDecision {
    pub kind: &'static str,
    pub remedy: &'static str,
    pub retryable: bool,
    pub remote_only: bool,
    pub local_spawn_allowed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FingerprintDecision {
    pub reuse_proof: &'static str,
    pub lock_serves_connect: bool,
    pub fingerprint_changed: bool,
    pub reauth_required: bool,
    pub attach_again: bool,
    pub reuse_allowed: bool,
    pub reason: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecoveryDecision {
    pub action: &'static str,
    pub retries_remaining: u32,
    pub start_allowed: bool,
    pub local_spawn_allowed: bool,
    pub reason: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SshVerdict {
    pub target: TargetDecision,
    pub auth: AuthDecision,
    pub command: CommandDecision,
    pub failure: FailureDecision,
    pub fingerprint: FingerprintDecision,
    pub recovery: RecoveryDecision,
}

// --------------------------------------------------------------------------- //
// Small pure helpers (no regex dependency)
// --------------------------------------------------------------------------- //

fn control_char(value: &str) -> bool {
    value.chars().any(|c| (c as u32) <= 0x1f || c == '\u{7f}')
}

fn hostname(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'_' || c == b'-')
}

fn ipv6(value: &str) -> bool {
    let (head, zone) = match value.split_once('%') {
        Some((head, zone)) => (head, Some(zone)),
        None => (value, None),
    };
    if let Some(zone) = zone {
        if !hostname(zone) {
            return false;
        }
    }
    !head.is_empty()
        && head
            .bytes()
            .all(|c| c.is_ascii_hexdigit() || c == b':' || c == b'.')
}

fn normalize_port(raw: &Value) -> Option<u32> {
    let parsed = match raw {
        Value::Null => 22,
        Value::Number(number) => number.as_u64()?,
        Value::Bool(_) | Value::Array(_) | Value::Object(_) => return None,
        Value::String(text) => {
            let text = text.trim();
            if text.is_empty() {
                22
            } else {
                text.parse::<u64>().ok()?
            }
        }
    };
    if parsed == 0 {
        Some(DEFAULT_SSH_PORT)
    } else if (1..=65535).contains(&parsed) {
        Some(parsed as u32)
    } else {
        None
    }
}

fn profile_id(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    let tail_ok = bytes[1..]
        .iter()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_' || *c == b'-');
    (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit()) && tail_ok
}

fn backend_profile_arg(profile: &str) -> String {
    let name = profile.trim().to_ascii_lowercase();
    if name.is_empty() {
        return String::new();
    }
    if name == "default" || profile_id(&name) {
        name
    } else {
        String::new()
    }
}

fn safe_remote_home(home: &str) -> String {
    let value = home.trim();
    let rest = if let Some(rest) = value.strip_prefix("~/") {
        rest
    } else if let Some(rest) = value.strip_prefix('/') {
        rest
    } else {
        return String::new();
    };
    if rest.is_empty()
        || value.contains("..")
        || !rest
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._/+-".contains(c))
    {
        return String::new();
    }
    value.trim_end_matches('/').to_string()
}

fn remote_install_root(home: &str) -> String {
    const MARKER: &str = "/profiles/";
    if let Some(index) = home.rfind(MARKER) {
        let tail = &home[index + MARKER.len()..];
        if !tail.is_empty() && !tail.contains('/') {
            return home[..index].to_string();
        }
    }
    home.to_string()
}

fn shq(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn expand_remote_path(path: &str) -> String {
    if path == "~" {
        return "\"$HOME\"".to_string();
    }
    if path.starts_with("~/") {
        return format!("\"$HOME\"{}", shq(&path[1..]));
    }
    shq(path)
}

fn hex_full(value: &str, len: usize) -> bool {
    // Python's [0-9a-f] is lowercase-only; is_ascii_hexdigit would also accept A-F.
    value.len() == len
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn remedy_for(kind: &str) -> &'static str {
    FAILURE_REMEDIES
        .iter()
        .find(|(code, _)| *code == kind)
        .map(|(_, remedy)| *remedy)
        .unwrap_or("none")
}

// --------------------------------------------------------------------------- //
// 1. SSH target normalization / validation
// --------------------------------------------------------------------------- //

pub fn target_decision(facts: &SshTargetFacts) -> TargetDecision {
    let host = facts.host.as_str();
    let user = facts.user.as_str();
    let key_path = facts.key_path.as_str();
    let port = normalize_port(&facts.port);
    let reason: &'static str = if host.is_empty() {
        "host-required"
    } else if host.starts_with('-') {
        "host-leading-dash"
    } else if control_char(host) {
        "host-control-chars"
    } else if host.chars().any(char::is_whitespace) {
        "host-whitespace"
    } else if host.contains(',') {
        "host-comma"
    } else if host.contains(':') && (host.matches(':').count() < 2 || !ipv6(host)) {
        "host-colon"
    } else if !host.contains(':') && !hostname(host) {
        "host-invalid"
    } else if control_char(user) {
        "user-control-chars"
    } else if user.starts_with('-') {
        "user-leading-dash"
    } else if user.chars().any(char::is_whitespace) || user.contains('@') {
        "user-whitespace-or-at"
    } else if port.is_none() {
        "port-invalid"
    } else if control_char(key_path) {
        "key-control-chars"
    } else if key_path.starts_with('-') {
        "key-leading-dash"
    } else {
        "ok"
    };
    let mut host_args: Vec<String> = Vec::new();
    if let Some(port) = port {
        if port != DEFAULT_SSH_PORT {
            host_args.push("-p".to_string());
            host_args.push(port.to_string());
        }
    }
    if !key_path.is_empty() {
        host_args.push("-i".to_string());
        host_args.push(key_path.to_string());
    }
    TargetDecision {
        host: facts.host.clone(),
        user: facts.user.clone(),
        port: port.unwrap_or(0),
        target: if user.is_empty() {
            host.to_string()
        } else {
            format!("{user}@{host}")
        },
        host_args,
        batch_mode: true,
        host_key_policy: "accept-new",
        forward_bind: "127.0.0.1",
        valid: reason == "ok",
        reason,
    }
}

// --------------------------------------------------------------------------- //
// 2. Auth mode selection (key / agent / token / oauth)
// --------------------------------------------------------------------------- //

fn norm_auth(mode: &str) -> &'static str {
    if mode == "oauth" { "oauth" } else { "token" }
}

fn resolve_auth(explicit: &str, existing: &str) -> &'static str {
    if explicit == "oauth" {
        "oauth"
    } else if explicit == "token" {
        "token"
    } else if existing == "oauth" {
        "oauth"
    } else {
        "token"
    }
}

pub fn auth_decision(facts: &SshAuthFacts) -> AuthDecision {
    let status_mode = if facts.status_present && facts.status_auth_required {
        "oauth"
    } else {
        "token"
    };
    let base = if facts.stored_auth_mode.is_empty() {
        status_mode
    } else {
        facts.stored_auth_mode.as_str()
    };
    let resolved = if facts.kind == "cloud" {
        // A stored cloud entry left on token auth reads back as oauth (#89529).
        "oauth"
    } else if facts.kind == "remote" {
        resolve_auth(&facts.auth_mode, base)
    } else {
        "none"
    };
    let credential = match facts.kind.as_str() {
        "ssh" => {
            if facts.key_path.is_empty() {
                "agent"
            } else {
                "key"
            }
        }
        "cloud" => "oauth",
        "remote" => norm_auth(resolved),
        _ => "none",
    };
    let oauth = resolved == "oauth";
    AuthDecision {
        credential: credential.to_string(),
        resolved_auth_mode: resolved.to_string(),
        interactive_allowed: false,
        password_allowed: false,
        fresh_ticket_each_dial: oauth,
        reauth_on_confirmed_401_403: oauth,
        start_allowed: matches!(facts.kind.as_str(), "ssh" | "remote" | "cloud")
            && !facts.windows_service_session,
        reason: if matches!(facts.kind.as_str(), "ssh" | "remote" | "cloud" | "local") {
            "ok"
        } else {
            "unsupported-kind"
        },
    }
}

// --------------------------------------------------------------------------- //
// 3. Spawn command construction with the profile's remote HERMES_HOME
// --------------------------------------------------------------------------- //

pub fn command_decision(facts: &SshCommandFacts) -> CommandDecision {
    let profile_arg = backend_profile_arg(&facts.profile);
    let home = safe_remote_home(&facts.hermes_home);
    let reason: &'static str = if home.is_empty() {
        "unsafe-remote-home"
    } else if !hex_full(&facts.nonce, CONTROL_DIGEST_HEX_LEN) {
        "invalid-nonce"
    } else if !hex_full(&facts.ownership_id, FINGERPRINT_HEX_LEN) {
        "invalid-ownership-id"
    } else {
        "ok"
    };
    let mut args: Vec<String> = Vec::new();
    if reason == "ok" {
        if !profile_arg.is_empty() {
            args.push("--profile".to_string());
            args.push(profile_arg.clone());
        }
        args.extend(
            [
                "serve",
                "--isolated",
                "--host",
                "127.0.0.1",
                "--port",
                "0",
                "--ssh-session-token-file",
                facts.token_file_path.as_str(),
                "--ssh-owner-nonce",
                facts.nonce.as_str(),
            ]
            .iter()
            .map(|part| (*part).to_string()),
        );
    }
    let profile_index = args.iter().position(|part| part == "--profile");
    let serve_index = args.iter().position(|part| part == "serve");
    CommandDecision {
        profile_arg_valid: !profile_arg.is_empty(),
        profile_arg,
        hermes_home: home.clone(),
        install_root: if home.is_empty() {
            String::new()
        } else {
            remote_install_root(&home)
        },
        home_expansion: if home.is_empty() {
            String::new()
        } else {
            expand_remote_path(&home)
        },
        args,
        profile_before_serve: matches!((profile_index, serve_index), (Some(p), Some(s)) if p < s),
        loopback_host: "127.0.0.1",
        port_zero: serve_index.is_some(),
        isolated: serve_index.is_some(),
        nofile_soft_limit: REMOTE_NOFILE_SOFT_LIMIT,
        dev_server_cleared: true,
        dev_server_forwarded: false,
        update_mutex: true,
        reason,
    }
}

// --------------------------------------------------------------------------- //
// 4. Remote failure classification — always remote-only, never a local spawn
// --------------------------------------------------------------------------- //

pub fn failure_decision(facts: &SshFailureFacts) -> FailureDecision {
    let kind: &'static str = if facts.host_key_changed {
        "host-key-changed"
    } else if facts.interactive_auth {
        "interactive-auth"
    } else if facts.auth_failed {
        "auth-failed"
    } else if facts.unreachable {
        "unreachable"
    } else if facts.signal_death_empty_stderr {
        "unknown"
    } else if facts.timeout {
        "timeout"
    } else if facts.skew {
        "remote-lockfile-skew"
    } else if facts.update_in_progress {
        "update-in-progress"
    } else if facts.update_required {
        "update-required"
    } else if facts.unsupported_platform {
        "unsupported-platform"
    } else if facts.hermes_not_found {
        "hermes-not-found"
    } else if facts.profile_missing || facts.spawn_failed || facts.pid_exited {
        "spawn-failed"
    } else if facts.ready_timeout {
        "ready-timeout"
    } else if facts.ownership_contended {
        "remote-ownership-contended"
    } else if facts.transport_error {
        "transient-transport-error"
    } else {
        "unknown"
    };
    FailureDecision {
        kind,
        remedy: remedy_for(kind),
        retryable: matches!(
            kind,
            "timeout" | "transient-transport-error" | "remote-ownership-contended"
        ),
        remote_only: true,
        local_spawn_allowed: false,
    }
}

// --------------------------------------------------------------------------- //
// 5. Credential fingerprint changes / reuse proof
// --------------------------------------------------------------------------- //

pub fn fingerprint_decision(facts: &SshFingerprintFacts) -> FingerprintDecision {
    let proof = if facts.proof_ok
        && facts.proof_nonce_match
        && facts.proof_protocol_match
        && facts.proof_runtime_intact != Some(false)
    {
        "authenticated-ok"
    } else {
        "authenticated-stale"
    };
    let serves = facts.lock_port > 0
        && facts.lock_profile == facts.candidate_profile
        && !facts.candidate_token_fingerprint.is_empty()
        && facts.lock_token_fingerprint == facts.candidate_token_fingerprint
        && facts.lock_hermes_path == facts.candidate_hermes_path
        && facts.lock_hermes_home == facts.candidate_hermes_home
        && facts.lock_dev_server.is_empty();
    let changed = facts.lock_token_fingerprint != facts.candidate_token_fingerprint;
    let reason: &'static str = if !facts.instance_id_match {
        "instance-replaced"
    } else if facts.confirmed_401_403 && facts.auth_mode == "oauth" {
        "auth-expired"
    } else if proof == "authenticated-stale" {
        "authenticated-stale"
    } else if changed {
        "token-fingerprint-changed"
    } else if !serves {
        "not-serving-connect"
    } else {
        "authenticated-ok"
    };
    FingerprintDecision {
        reuse_proof: proof,
        lock_serves_connect: serves,
        fingerprint_changed: changed,
        reauth_required: facts.confirmed_401_403 && facts.auth_mode == "oauth",
        attach_again: !facts.instance_id_match
            || proof == "authenticated-stale"
            || (facts.confirmed_401_403 && facts.auth_mode != "oauth"),
        reuse_allowed: reason == "authenticated-ok",
        reason,
    }
}

// --------------------------------------------------------------------------- //
// 6. Connection attempt ordering / reconnect + recovery gates
// --------------------------------------------------------------------------- //

pub fn recovery_decision(facts: &SshRecoveryFacts) -> RecoveryDecision {
    let (action, reason): (&'static str, &'static str) = if facts.probe_succeeded
        && facts.path_mixed
    {
        ("fail-closed", "one-path-per-connection")
    } else if !facts.probe_succeeded {
        ("use-previous-path", "probe-first")
    } else if facts.windows_service_session && !facts.owner_alive {
        ("refuse-start", "service-session-attach-only")
    } else if facts.windows_service_session {
        ("attach-only", "service-session-attach-only")
    } else if !facts.fingerprint_same {
        ("teardown-and-respawn", "fingerprint-changed")
    } else if facts.live_reuse_ok {
        ("reuse", "live")
    } else if facts.probe_verdict_indeterminate && facts.probe_attempt < PROBE_VERDICT_ATTEMPTS {
        ("retry-probe", "retry")
    } else if facts.forward_collision && facts.attempt < FORWARD_BIND_ATTEMPTS {
        ("retry-forward", "retry")
    } else if !facts.update_clear {
        ("wait-for-update", "update-in-progress")
    } else if !facts.ownership_verified || !facts.owner_alive {
        ("reap-and-spawn", "foreign-or-dead-owner")
    } else if facts.attempt < CONNECT_ATTEMPTS {
        // A same-target stale tunnel cancels only its forward and redials the master;
        // later connect-loop passes are plain bounded retries.
        if facts.attempt == 0 {
            ("cancel-forward-redial", "cancel-forward")
        } else {
            ("retry-connect", "retry")
        }
    } else {
        ("fail-closed", "exhausted")
    };
    let retries_remaining = match action {
        "retry-forward" => FORWARD_BIND_ATTEMPTS.saturating_sub(facts.attempt),
        "retry-probe" => PROBE_VERDICT_ATTEMPTS.saturating_sub(facts.probe_attempt),
        "retry-connect" => CONNECT_ATTEMPTS.saturating_sub(facts.attempt),
        _ => 0,
    };
    RecoveryDecision {
        action,
        retries_remaining,
        start_allowed: facts.probe_succeeded
            && facts.start_requested
            && !facts.windows_service_session,
        local_spawn_allowed: false,
        reason,
    }
}

// Compose all six decisions over one injected fact bundle.
pub fn decide(facts: &SshFacts) -> SshVerdict {
    SshVerdict {
        target: target_decision(&facts.target),
        auth: auth_decision(&facts.auth),
        command: command_decision(&facts.command),
        failure: failure_decision(&facts.failure),
        fingerprint: fingerprint_decision(&facts.fingerprint),
        recovery: recovery_decision(&facts.recovery),
    }
}

// --------------------------------------------------------------------------- //
// Unit tests
// --------------------------------------------------------------------------- //

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn target_normalizes_port_and_formats_target() {
        let facts: SshTargetFacts = serde_json::from_value(json!({
            "host": "build.example", "user": "deploy", "port": 2222,
            "key_path": "~/.ssh/id_ed25519"
        }))
        .unwrap();
        let verdict = target_decision(&facts);
        assert!(verdict.valid);
        assert_eq!(verdict.target, "deploy@build.example");
        assert_eq!(verdict.port, 2222);
        assert_eq!(verdict.host_args, ["-p", "2222", "-i", "~/.ssh/id_ed25519"]);
        assert!(verdict.batch_mode);
        assert_eq!(verdict.host_key_policy, "accept-new");
        assert_eq!(verdict.forward_bind, "127.0.0.1");
        let default_port: SshTargetFacts =
            serde_json::from_value(json!({"host": "h", "port": 0})).unwrap();
        assert_eq!(target_decision(&default_port).port, DEFAULT_SSH_PORT);
    }

    #[test]
    fn target_rejects_injection_shapes() {
        for (host, user, port, reason) in [
            ("", "", json!(22), "host-required"),
            ("-oProxyCommand=x", "", json!(22), "host-leading-dash"),
            ("bad host", "", json!(22), "host-whitespace"),
            ("h,other", "", json!(22), "host-comma"),
            ("h:2222", "", json!(22), "host-colon"),
            ("h", "a@b", json!(22), "user-whitespace-or-at"),
            ("h", "", json!("22.5"), "port-invalid"),
        ] {
            let facts: SshTargetFacts = serde_json::from_value(json!({
                "host": host, "user": user, "port": port
            }))
            .unwrap();
            let verdict = target_decision(&facts);
            assert!(!verdict.valid, "{host}");
            assert_eq!(verdict.reason, reason, "{host}");
        }
        assert!(ipv6("2001:db8::1"));
        assert!(ipv6("fe80::1%eth0"));
        assert!(!ipv6("2001:db8::1%"));
    }

    #[test]
    fn auth_never_allows_a_password_or_interactive_prompt() {
        let ssh_key: SshAuthFacts = serde_json::from_value(json!({
            "kind": "ssh", "key_path": "~/.ssh/id_ed25519"
        }))
        .unwrap();
        let verdict = auth_decision(&ssh_key);
        assert_eq!(verdict.credential, "key");
        assert!(!verdict.interactive_allowed);
        assert!(!verdict.password_allowed);
        let agent: SshAuthFacts = serde_json::from_value(json!({"kind": "ssh"})).unwrap();
        assert_eq!(auth_decision(&agent).credential, "agent");
    }

    #[test]
    fn oauth_resolution_ladder_mints_a_fresh_ticket_and_reauths_on_401() {
        let facts: SshAuthFacts = serde_json::from_value(json!({
            "kind": "remote", "status_present": true, "status_auth_required": true
        }))
        .unwrap();
        let verdict = auth_decision(&facts);
        assert_eq!(verdict.resolved_auth_mode, "oauth");
        assert!(verdict.fresh_ticket_each_dial);
        assert!(verdict.reauth_on_confirmed_401_403);
        let explicit: SshAuthFacts = serde_json::from_value(json!({
            "kind": "remote", "auth_mode": "token", "stored_auth_mode": "oauth"
        }))
        .unwrap();
        assert_eq!(auth_decision(&explicit).resolved_auth_mode, "token");
    }

    #[test]
    fn service_session_never_starts_a_backend() {
        let facts: SshAuthFacts = serde_json::from_value(json!({
            "kind": "ssh", "windows_service_session": true
        }))
        .unwrap();
        assert!(!auth_decision(&facts).start_allowed);
    }

    #[test]
    fn command_places_profile_before_serve_and_uses_loopback_home() {
        let facts: SshCommandFacts = serde_json::from_value(json!({
            "profile": "  Research  ", "hermes_home": "/home/u/.hermes/profiles/research",
            "token_file_path": "~/.hermes/desktop-ssh/0123456789abcdef0123456789abcdef/0011223344556677.token",
            "nonce": "0011223344556677", "ownership_id": "0123456789abcdef0123456789abcdef"
        }))
        .unwrap();
        let verdict = command_decision(&facts);
        assert_eq!(verdict.profile_arg, "research");
        assert!(verdict.profile_before_serve);
        assert_eq!(verdict.install_root, "/home/u/.hermes");
        assert_eq!(verdict.loopback_host, "127.0.0.1");
        assert!(verdict.port_zero && verdict.isolated && verdict.update_mutex);
        assert!(verdict.dev_server_cleared);
        assert_eq!(verdict.args[0], "--profile");
        assert_eq!(verdict.args[2], "serve");
        assert_eq!(verdict.nofile_soft_limit, REMOTE_NOFILE_SOFT_LIMIT);
    }

    #[test]
    fn command_fails_closed_on_unsafe_home_or_bad_nonce() {
        let facts: SshCommandFacts = serde_json::from_value(json!({
            "hermes_home": "../etc", "nonce": "0011223344556677",
            "ownership_id": "0123456789abcdef0123456789abcdef"
        }))
        .unwrap();
        let verdict = command_decision(&facts);
        assert_eq!(verdict.reason, "unsafe-remote-home");
        assert!(verdict.args.is_empty());
        let bad_nonce: SshCommandFacts = serde_json::from_value(json!({
            "hermes_home": "~/.hermes", "nonce": "NOPE",
            "ownership_id": "0123456789abcdef0123456789abcdef"
        }))
        .unwrap();
        assert_eq!(command_decision(&bad_nonce).reason, "invalid-nonce");
    }

    #[test]
    fn failure_classifier_checks_host_key_change_before_auth() {
        let facts: SshFailureFacts = serde_json::from_value(json!({
            "host_key_changed": true, "auth_failed": true, "unreachable": true
        }))
        .unwrap();
        let verdict = failure_decision(&facts);
        assert_eq!(verdict.kind, "host-key-changed");
        assert_eq!(verdict.remedy, "verify-host-key");
        assert!(verdict.remote_only);
        assert!(!verdict.local_spawn_allowed);
        let signal: SshFailureFacts = serde_json::from_value(json!({
            "signal_death_empty_stderr": true
        }))
        .unwrap();
        assert_eq!(failure_decision(&signal).kind, "unknown");
        let skew: SshFailureFacts = serde_json::from_value(json!({"skew": true})).unwrap();
        assert_eq!(failure_decision(&skew).kind, "remote-lockfile-skew");
        assert!(!failure_decision(&skew).retryable);
    }

    #[test]
    fn fingerprint_change_forces_reuse_refusal() {
        let facts: SshFingerprintFacts = serde_json::from_value(json!({
            "lock_port": 8421, "lock_profile": "default",
            "lock_hermes_path": "hermes", "lock_hermes_home": "~/.hermes",
            "lock_token_fingerprint": "a".repeat(32),
            "candidate_profile": "default", "candidate_hermes_path": "hermes",
            "candidate_hermes_home": "~/.hermes", "candidate_token_fingerprint": "b".repeat(32),
            "proof_ok": true, "proof_nonce_match": true, "proof_protocol_match": true,
            "instance_id_match": true
        }))
        .unwrap();
        let verdict = fingerprint_decision(&facts);
        assert!(verdict.fingerprint_changed);
        assert!(!verdict.reuse_allowed);
        assert_eq!(verdict.reason, "token-fingerprint-changed");
        assert!(!verdict.attach_again);
    }

    #[test]
    fn oauth_expiry_requires_reauth_but_token_staleness_remints() {
        let oauth: SshFingerprintFacts = serde_json::from_value(json!({
            "lock_port": 8421, "lock_profile": "default", "lock_hermes_path": "hermes",
            "lock_hermes_home": "~/.hermes", "lock_token_fingerprint": "a".repeat(32),
            "candidate_profile": "default", "candidate_hermes_path": "hermes",
            "candidate_hermes_home": "~/.hermes", "candidate_token_fingerprint": "a".repeat(32),
            "proof_ok": true, "proof_nonce_match": true, "proof_protocol_match": true,
            "instance_id_match": true, "auth_mode": "oauth", "confirmed_401_403": true
        }))
        .unwrap();
        let verdict = fingerprint_decision(&oauth);
        assert!(verdict.reauth_required);
        assert!(!verdict.attach_again);
        assert_eq!(verdict.reason, "auth-expired");
    }

    #[test]
    fn recovery_gates_never_start_a_local_backend() {
        let facts: SshRecoveryFacts = serde_json::from_value(json!({
            "probe_succeeded": true, "fingerprint_same": true, "live_reuse_ok": true,
            "ownership_verified": true, "owner_alive": true, "start_requested": true,
            "update_clear": true
        }))
        .unwrap();
        assert_eq!(recovery_decision(&facts).action, "reuse");
        let mut stale = facts.clone();
        stale.live_reuse_ok = false;
        assert_eq!(recovery_decision(&stale).action, "cancel-forward-redial");
        let mut changed = stale.clone();
        changed.fingerprint_same = false;
        assert_eq!(recovery_decision(&changed).action, "teardown-and-respawn");
        let mut service = facts.clone();
        service.windows_service_session = true;
        let verdict = recovery_decision(&service);
        assert_eq!(verdict.action, "attach-only");
        assert!(!verdict.start_allowed);
        let mixed = SshRecoveryFacts {
            probe_succeeded: true,
            path_mixed: true,
            ..SshRecoveryFacts::default()
        };
        assert_eq!(recovery_decision(&mixed).reason, "one-path-per-connection");
        assert!(!recovery_decision(&mixed).local_spawn_allowed);
    }

    #[test]
    fn decide_composes_all_six_verdicts() {
        let facts: SshFacts = serde_json::from_value(json!({
            "target": {"host": "build.example", "user": "deploy", "port": 22},
            "auth": {"kind": "ssh"},
            "command": {"nonce": "0011223344556677",
                        "ownership_id": "0123456789abcdef0123456789abcdef"},
            "fingerprint": {"instance_id_match": true, "proof_ok": true,
                            "proof_nonce_match": true, "proof_protocol_match": true,
                            "lock_token_fingerprint": "a".repeat(32),
                            "candidate_token_fingerprint": "a".repeat(32)},
            "recovery": {"probe_succeeded": true, "live_reuse_ok": true,
                         "fingerprint_same": true,
                         "ownership_verified": true, "owner_alive": true}
        }))
        .unwrap();
        let verdict = decide(&facts);
        assert!(verdict.target.valid);
        assert_eq!(verdict.auth.credential, "agent");
        assert_eq!(verdict.recovery.action, "reuse");
        assert!(!verdict.failure.local_spawn_allowed);
        assert_eq!(
            serde_json::to_value(&verdict)
                .unwrap()
                .as_object()
                .unwrap()
                .len(),
            6
        );
    }
}
