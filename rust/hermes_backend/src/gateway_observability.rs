// Pure OBSERVABILITY / HEALTH / LOGGING decision core (native mirror of the Python seams).
//
// Every verdict here is a pure function of injected facts. This module never opens a file,
// reads a clock, env var, config, DB or socket, binds a profile scope, spawns a thread or
// writes to ~/.hermes. It is a decision core only; a live caller binds scope and supplies facts.
//
// Real Python sources mirrored (shapes are re-read with `ast` by the fixture generator):
// - hermes_cli/web_routers/status.py: get_health (health payload), _resolve_gateway_status
//   (the gateway_running / gateway_state ladder), _project_gateway_platforms,
//   _public_platform_entry, _status_platform_key_allowed.
// - gateway/status.py: retained_gateway_state, WATCHDOG_EXIT_REASONS, normalize_updated_at,
//   runtime_status_is_stale, GatewayLiveness, StormInfo / record_start_and_check_storm.
// - hermes_cli/doctor_report.py: check_bool, Finding.merge, ensure_dir, warn_on_error.
// - hermes_logging.py + hermes_cli/logs.py + agent/redact.py: canonical_logger_name,
//   COMPONENT_PREFIXES, _NOISY_LOGGERS, _LEVEL_ORDER, redact_detached_stdio, redact_sensitive_text.
// - gateway/warning_notifications.py + gateway/run_notifications.py: is_warning_status,
//   is_diagnostic_notice, diagnostic_turn_muted, present_notification, notice_delivery routing.
// - scripts/ci/prompt_surface.py: _signed, _tok, summarize, CHARS_PER_TOKEN (version stamp).
//
// Root AGENTS invariants honoured: no secrets in logs (a redaction verdict NEVER carries a raw
// message; it carries only a fixed placeholder), implementation-version observability (commit
// and code stamps decide attachability/stamp completeness), canary thresholds with deterministic
// backoff, and no change-detector logic. Fixtures:
// migration/fixtures/gateway_observability.json (generator gen_gateway_observability_fixtures.py).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

// Python vocabulary mirrors, each re-asserted against the pinned source by the generator.
pub const PRIVATE_PLATFORM_KEYS: [&str; 2] = ["writer_pid", "writer_start_time"];
pub const WATCHDOG_EXIT_REASONS: [&str; 2] = ["loop_liveness_watchdog", "shutdown_watchdog"];
pub const EPOCH_MIN_PLAUSIBLE: f64 = 946_684_800.0;
pub const STORM_MAX_STARTS: i64 = 5;
pub const STORM_WINDOW_S: f64 = 120.0;
pub const STORM_BACKOFF_CAP_S: f64 = 300.0;
pub const CHARS_PER_TOKEN: usize = 4;

const LEVEL_ORDER: [(&str, i64); 5] = [
    ("DEBUG", 0),
    ("INFO", 1),
    ("WARNING", 2),
    ("ERROR", 3),
    ("CRITICAL", 4),
];
const COMPONENT_PREFIXES: [(&str, &[&str]); 6] = [
    (
        "gateway",
        &[
            "gateway",
            "hermes_plugins",
            "plugins.platforms",
            "agent.memory_caller_scope",
        ],
    ),
    (
        "agent",
        &["agent", "run_agent", "model_tools", "batch_runner"],
    ),
    ("tools", &["tools"]),
    ("cli", &["hermes_cli", "cli"]),
    ("cron", &["cron"]),
    (
        "gui",
        &[
            "hermes_cli.web_server",
            "hermes_cli.pty_bridge",
            "hermes_cli.desktop",
            "tui_gateway",
            "uvicorn",
        ],
    ),
];
const SECRET_FIELD_NAMES: [&str; 7] = [
    "api_key",
    "token",
    "password",
    "secret",
    "authorization",
    "access_token",
    "credential",
];
const DIAGNOSTIC_LEVELS: [&str; 2] = ["warn", "error"];
const REDACTED: &str = "[REDACTED]";
const OMITTED: &str = "[OMITTED]";

// Python-defaulted value helpers: a missing or wrong-typed field takes the same default
// Python's `.get(..., fallback)` would, so a malformed injected fact can never panic.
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

fn non_empty(value: &str) -> Option<String> {
    if value.is_empty() {
        None
    } else {
        Some(value.to_owned())
    }
}

// ---------------------------------------------------------------------------
// Typed injected facts (one bundle; no field is derived from the environment)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ObservabilityFacts {
    // health / version stamp
    #[serde(default)]
    pub base_version: String,
    #[serde(default)]
    pub display_version: String,
    #[serde(default)]
    pub commit: String,
    #[serde(default)]
    pub boot_commit: String,
    #[serde(default)]
    pub code_sha: String,
    #[serde(default)]
    pub code_version: String,
    #[serde(default)]
    pub auth_required: bool,
    // gateway_state derivation
    #[serde(default)]
    pub gateway_running: bool,
    #[serde(default)]
    pub local_state: String,
    #[serde(default)]
    pub desired_state: String,
    #[serde(default)]
    pub exit_reason: String,
    #[serde(default)]
    pub watchdog_exit: bool,
    #[serde(default)]
    pub updated_at: Value,
    #[serde(default)]
    pub now_epoch: f64,
    #[serde(default)]
    pub served_profiles: Vec<String>,
    #[serde(default)]
    pub runtime_stale: bool,
    #[serde(default)]
    pub heartbeat_age_s: f64,
    #[serde(default)]
    pub remote_health: bool,
    #[serde(default)]
    pub config_loaded: bool,
    #[serde(default)]
    pub configured_platforms: Vec<String>,
    #[serde(default)]
    pub runtime_platforms: Value,
    // doctor verdicts
    #[serde(default)]
    pub cond: bool,
    #[serde(default)]
    pub fail: bool,
    #[serde(default)]
    pub path_exists: bool,
    #[serde(default)]
    pub should_fix: bool,
    #[serde(default)]
    pub error_text: String,
    #[serde(default)]
    pub on_error_mode: String,
    #[serde(default)]
    pub prior_issues: i64,
    #[serde(default)]
    pub prior_manual: i64,
    #[serde(default)]
    pub prior_fixed: i64,
    // log_record redaction and level gating
    #[serde(default)]
    pub level: String,
    #[serde(default)]
    pub min_level: String,
    #[serde(default)]
    pub logger_name: String,
    #[serde(default)]
    pub component_prefixes: Vec<String>,
    #[serde(default)]
    pub noisy_logger: bool,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub has_secret: bool,
    #[serde(default)]
    pub secret_key: String,
    #[serde(default)]
    pub user_content: bool,
    #[serde(default)]
    pub detached_stdio: bool,
    // alert routing
    #[serde(default)]
    pub event_type: String,
    #[serde(default)]
    pub diagnostic_marker: bool,
    #[serde(default)]
    pub notice_level: String,
    #[serde(default)]
    pub notice_key: String,
    #[serde(default)]
    pub internal: bool,
    #[serde(default)]
    pub notification_category: String,
    #[serde(default)]
    pub suppress_warnings: bool,
    #[serde(default)]
    pub notice_delivery: String,
    #[serde(default)]
    pub has_user_id: bool,
    #[serde(default)]
    pub private_send_ok: bool,
    // metric sampling / canary thresholds
    #[serde(default)]
    pub sample_every_s: f64,
    #[serde(default)]
    pub now: f64,
    #[serde(default)]
    pub sampled_at: f64,
    #[serde(default)]
    pub deadline: f64,
    #[serde(default)]
    pub metric_value: f64,
    #[serde(default)]
    pub canary_threshold: f64,
    #[serde(default)]
    pub start_count: i64,
    #[serde(default)]
    pub storm_window_s: f64,
    #[serde(default)]
    pub max_starts: i64,
    #[serde(default)]
    pub backoff_cap_s: f64,
}

impl ObservabilityFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            base_version: s(raw, "base_version"),
            display_version: s(raw, "display_version"),
            commit: s(raw, "commit"),
            boot_commit: s(raw, "boot_commit"),
            code_sha: s(raw, "code_sha"),
            code_version: s(raw, "code_version"),
            auth_required: b(raw, "auth_required"),
            gateway_running: b(raw, "gateway_running"),
            local_state: s(raw, "local_state"),
            desired_state: s(raw, "desired_state"),
            exit_reason: s(raw, "exit_reason"),
            watchdog_exit: b(raw, "watchdog_exit"),
            updated_at: raw.get("updated_at").cloned().unwrap_or(Value::Null),
            now_epoch: f64v(raw, "now_epoch"),
            served_profiles: strings(raw, "served_profiles"),
            runtime_stale: b(raw, "runtime_stale"),
            heartbeat_age_s: f64v(raw, "heartbeat_age_s"),
            remote_health: b(raw, "remote_health"),
            config_loaded: b(raw, "config_loaded"),
            configured_platforms: strings(raw, "configured_platforms"),
            runtime_platforms: raw.get("runtime_platforms").cloned().unwrap_or(Value::Null),
            cond: b(raw, "cond"),
            fail: b(raw, "fail"),
            path_exists: b(raw, "path_exists"),
            should_fix: b(raw, "should_fix"),
            error_text: s(raw, "error_text"),
            on_error_mode: s(raw, "on_error_mode"),
            prior_issues: i64v(raw, "prior_issues"),
            prior_manual: i64v(raw, "prior_manual"),
            prior_fixed: i64v(raw, "prior_fixed"),
            level: s(raw, "level"),
            min_level: s(raw, "min_level"),
            logger_name: s(raw, "logger_name"),
            component_prefixes: strings(raw, "component_prefixes"),
            noisy_logger: b(raw, "noisy_logger"),
            message: s(raw, "message"),
            has_secret: b(raw, "has_secret"),
            secret_key: s(raw, "secret_key"),
            user_content: b(raw, "user_content"),
            detached_stdio: b(raw, "detached_stdio"),
            event_type: s(raw, "event_type"),
            diagnostic_marker: b(raw, "diagnostic_marker"),
            notice_level: s(raw, "notice_level"),
            notice_key: s(raw, "notice_key"),
            internal: b(raw, "internal"),
            notification_category: s(raw, "notification_category"),
            suppress_warnings: b(raw, "suppress_warnings"),
            notice_delivery: s(raw, "notice_delivery"),
            has_user_id: b(raw, "has_user_id"),
            private_send_ok: b(raw, "private_send_ok"),
            sample_every_s: f64v(raw, "sample_every_s"),
            now: f64v(raw, "now"),
            sampled_at: f64v(raw, "sampled_at"),
            deadline: f64v(raw, "deadline"),
            metric_value: f64v(raw, "metric_value"),
            canary_threshold: f64v(raw, "canary_threshold"),
            start_count: i64v(raw, "start_count"),
            storm_window_s: f64v(raw, "storm_window_s"),
            max_starts: i64v(raw, "max_starts"),
            backoff_cap_s: f64v(raw, "backoff_cap_s"),
        }
    }
}

// ---------------------------------------------------------------------------
// Typed verdicts (field order == Python dict order; `kind` is the serde internal tag)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HealthVerdict {
    pub ok: bool,
    pub version: String,
    pub display_version: String,
    pub commit: String,
    pub auth_required: bool,
    pub attachable: bool,
    pub stamp_complete: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GatewayStateVerdict {
    pub gateway_running: bool,
    pub gateway_state: Option<String>,
    pub gateway_exit_reason: Option<String>,
    pub gateway_updated_at: Option<String>,
    pub gateway_platforms: Value,
    pub gateway_heartbeat_stale_s: Option<f64>,
    pub gateway_shared_with: Option<Vec<String>>,
    pub state_source: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DoctorVerdict {
    pub check_status: String,
    pub dir_status: String,
    pub issues_count: i64,
    pub manual_count: i64,
    pub fixed_count: i64,
    pub swallowed: bool,
    pub emitted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LogRecordVerdict {
    pub level_ok: bool,
    pub admitted: bool,
    pub redacted: bool,
    pub safe_message: String,
    pub component: String,
    pub public_safe: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AlertVerdict {
    pub is_warning_status: bool,
    pub is_diagnostic_notice: bool,
    pub warnings_enabled: bool,
    pub route: String,
    pub muted: bool,
    pub presented: bool,
    pub diagnostic_metadata: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MetricVerdict {
    pub sample_due: bool,
    pub canary_exceeded: bool,
    pub storm: bool,
    pub backoff_s: f64,
    pub seen_count: i64,
    pub window_s: f64,
    pub band: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ObservabilityVerdict {
    Health(HealthVerdict),
    GatewayState(GatewayStateVerdict),
    Doctor(DoctorVerdict),
    LogRecord(LogRecordVerdict),
    Alert(AlertVerdict),
    Metric(MetricVerdict),
}

// ---------------------------------------------------------------------------
// Pure helpers (reused by the decisions and exported for live wiring)
// ---------------------------------------------------------------------------

fn segment_valid(segment: &str) -> bool {
    let bytes = segment.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    if !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit() {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_' || *c == b'-')
}

// gateway.status / web status: namespaced `<profile>:<platform>` keys are validated
// unconditionally (a failed config load must not fail open into arbitrary projected keys).
pub fn status_key_allowed(key: &str, configured: Option<&[String]>) -> bool {
    if key.contains(':') {
        let mut parts = key.split(':');
        let (Some(head), Some(tail), None) = (parts.next(), parts.next(), parts.next()) else {
            return false;
        };
        segment_valid(head) && segment_valid(tail)
    } else {
        configured.is_none_or(|allowed| allowed.iter().any(|entry| entry == key))
    }
}

// Strip per-entry writer-identity stamps: process recon must never reach a public payload.
pub fn public_platform_entry(value: &Value) -> Value {
    let Some(object) = value.as_object() else {
        return value.clone();
    };
    let mut public = object.clone();
    for key in PRIVATE_PLATFORM_KEYS {
        public.remove(key);
    }
    Value::Object(public)
}

// gateway.status.retained_gateway_state: a durable stop outranks retained failures.
pub fn retained_gateway_state(
    local_state: &str,
    desired_state: &str,
    watchdog_exit: bool,
) -> String {
    if desired_state != "stopped" {
        if local_state == "startup_failed" {
            return "startup_failed".to_owned();
        }
        if local_state == "degraded" && watchdog_exit {
            return "degraded".to_owned();
        }
    }
    "stopped".to_owned()
}

// Howard Hinnant's civil_from_days, in pure integer arithmetic: no chrono dependency and
// no clock read. Integer epochs only, matching the pinned Python mirror.
fn epoch_to_rfc3339(seconds: i64) -> Option<String> {
    let days = seconds.div_euclid(86_400);
    let rem = seconds.rem_euclid(86_400);
    let z = days + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if month <= 2 { 1 } else { 0 };
    Some(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}+00:00",
        year,
        month,
        day,
        rem / 3_600,
        (rem % 3_600) / 60,
        rem % 60
    ))
}

fn iso_string_shape_ok(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() < 19 {
        return false;
    }
    let digits = |range: std::ops::Range<usize>| bytes[range].iter().all(u8::is_ascii_digit);
    if !digits(0..4)
        || bytes[4] != b'-'
        || !digits(5..7)
        || bytes[7] != b'-'
        || !digits(8..10)
        || bytes[10] != b'T'
        || !digits(11..13)
        || bytes[13] != b':'
        || !digits(14..16)
        || bytes[16] != b':'
        || !digits(17..19)
    {
        return false;
    }
    let mut pos = 19;
    if bytes.get(pos) == Some(&b'.') {
        pos += 1;
        let start = pos;
        while bytes.get(pos).is_some_and(u8::is_ascii_digit) {
            pos += 1;
        }
        if pos == start {
            return false;
        }
    }
    if pos == bytes.len() {
        return true;
    }
    if !matches!(bytes.get(pos), Some(&b'+' | &b'-')) || pos + 6 != bytes.len() {
        return false;
    }
    bytes.get(pos + 3) == Some(&b':') && digits(pos + 1..pos + 3) && digits(pos + 4..pos + 6)
}

// gateway.status.normalize_updated_at: RFC3339 string | null, never a raw number on the wire.
pub fn normalize_updated_at(value: &Value, now: f64) -> Option<String> {
    if let Some(raw) = value.as_str() {
        let trimmed = raw.trim();
        let mut text = trimmed.to_owned();
        if text.ends_with('Z') || text.ends_with('z') {
            text.pop();
            text.push_str("+00:00");
        }
        if !iso_string_shape_ok(&text) {
            return None;
        }
        let has_tz = text.ends_with("+00:00")
            || (text.len() > 5 && matches!(text.as_bytes()[text.len() - 5], b'+' | b'-'));
        if !has_tz {
            text.push_str("+00:00");
        }
        return Some(text);
    }
    if let Some(number) = value.as_f64() {
        if !number.is_finite() || number < EPOCH_MIN_PLAUSIBLE || number > now + 86_400.0 {
            return None;
        }
        return epoch_to_rfc3339(number.floor() as i64);
    }
    None
}

fn level_index(level: &str) -> Option<i64> {
    LEVEL_ORDER
        .iter()
        .find(|(name, _)| *name == level)
        .map(|(_, idx)| *idx)
}

// hermes_logging.canonical_logger_name: strip the package prefix only.
pub fn canonical_logger_name(name: &str) -> String {
    name.strip_prefix("hermes_agent.")
        .unwrap_or(name)
        .to_owned()
}

fn component_of(name: &str) -> String {
    let canonical = canonical_logger_name(name);
    for (component, prefixes) in COMPONENT_PREFIXES {
        if prefixes.iter().any(|prefix| canonical.starts_with(prefix)) {
            return component.to_owned();
        }
    }
    String::new()
}

fn level_ok(level: &str, min_level: &str) -> bool {
    match level_index(level) {
        None => true,
        Some(idx) => idx >= level_index(min_level).unwrap_or(0),
    }
}

fn sample_due(now: f64, sampled_at: f64, sample_every_s: f64, deadline: f64) -> bool {
    now - sampled_at >= sample_every_s || now >= deadline
}

fn storm_backoff(start_count: i64, max_starts: i64, cap: f64) -> f64 {
    if start_count <= max_starts {
        return 0.0;
    }
    let exponent = (start_count - max_starts).clamp(0, 6) as i32;
    cap.min(5.0 * 2_f64.powi(exponent))
}

// ---------------------------------------------------------------------------
// Pure decisions
// ---------------------------------------------------------------------------

// hermes_cli/web_routers/status.py::get_health — version + implementation stamp.
pub fn health_verdict(facts: &ObservabilityFacts) -> HealthVerdict {
    HealthVerdict {
        ok: true,
        version: facts.base_version.clone(),
        display_version: facts.display_version.clone(),
        commit: facts.commit.clone(),
        auth_required: facts.auth_required,
        attachable: !facts.commit.is_empty() && facts.commit == facts.boot_commit,
        stamp_complete: !facts.code_sha.is_empty() && !facts.code_version.is_empty(),
    }
}

// web_routers/status.py::_resolve_gateway_status — liveness/runtime ladder + public projection.
pub fn gateway_state_verdict(facts: &ObservabilityFacts) -> GatewayStateVerdict {
    let mut state = non_empty(&facts.local_state);
    let mut source = "local".to_owned();
    let mut heartbeat: Option<f64> = None;

    if !facts.gateway_running {
        state = Some(retained_gateway_state(
            &facts.local_state,
            &facts.desired_state,
            facts.watchdog_exit,
        ));
        source = "retained".to_owned();
    } else if facts.remote_health && matches!(state.as_deref(), None | Some("stopped")) {
        state = Some("running".to_owned());
        source = "remote_override".to_owned();
    } else if matches!(state.as_deref(), Some("running" | "degraded" | "starting"))
        && facts.runtime_stale
    {
        heartbeat = Some(facts.heartbeat_age_s);
        source = "stale_heartbeat".to_owned();
    }
    if facts.gateway_running && state.is_none() && facts.remote_health {
        state = Some("running".to_owned());
        source = "default_running".to_owned();
    }

    let configured: Option<&[String]> = if facts.config_loaded {
        Some(&facts.configured_platforms)
    } else {
        None
    };
    let mut platforms = Map::new();
    if let Some(entries) = facts.runtime_platforms.as_object() {
        for (key, value) in entries {
            if status_key_allowed(key, configured) {
                platforms.insert(key.clone(), public_platform_entry(value));
            }
        }
    }
    if !facts.gateway_running {
        if state.as_deref() == Some("startup_failed") {
            platforms.retain(|_, value| {
                value
                    .as_object()
                    .and_then(|entry| entry.get("state"))
                    .and_then(Value::as_str)
                    == Some("fatal")
            });
        } else {
            platforms.clear();
        }
    }

    let exit_reason = if state.as_deref() == Some("stopped") {
        None
    } else {
        non_empty(&facts.exit_reason)
    };
    let shared = if facts.gateway_running {
        Some(facts.served_profiles.clone())
    } else {
        None
    };

    GatewayStateVerdict {
        gateway_running: facts.gateway_running,
        gateway_state: state,
        gateway_exit_reason: exit_reason,
        gateway_updated_at: normalize_updated_at(&facts.updated_at, facts.now_epoch),
        gateway_platforms: Value::Object(platforms),
        gateway_heartbeat_stale_s: heartbeat,
        gateway_shared_with: shared,
        state_source: source,
    }
}

// hermes_cli/doctor_report.py — check_bool, ensure_dir, Finding.merge, warn_on_error.
pub fn doctor_verdict(facts: &ObservabilityFacts) -> DoctorVerdict {
    let check_status = if facts.cond {
        "ok"
    } else if facts.fail {
        "fail"
    } else {
        "warn"
    };
    let dir_status = if facts.path_exists {
        "exists"
    } else if facts.should_fix {
        "created"
    } else {
        "missing"
    };
    let issues = facts.prior_issues + i64::from(!facts.cond && facts.fail);
    let manual = facts.prior_manual + i64::from(!facts.cond) + i64::from(dir_status == "missing");
    let fixed = facts.prior_fixed + i64::from(dir_status == "created");
    let has_error = !facts.error_text.is_empty();
    let swallowed = has_error && (facts.on_error_mode == "warn" || facts.on_error_mode == "silent");
    let emitted = swallowed && facts.on_error_mode == "warn";
    DoctorVerdict {
        check_status: check_status.to_owned(),
        dir_status: dir_status.to_owned(),
        issues_count: issues,
        manual_count: manual,
        fixed_count: fixed,
        swallowed,
        emitted,
    }
}

// hermes_logging + hermes_cli/logs.py + agent/redact.py — level gating and secret redaction.
// The safe message is ALWAYS a fixed placeholder when a secret is present: no raw value ever
// reaches a log verdict (root AGENTS.md: no secrets in logs, HX017: no user content at INFO+).
pub fn log_record_verdict(facts: &ObservabilityFacts) -> LogRecordVerdict {
    let known = level_index(&facts.level);
    let passes_level = level_ok(&facts.level, &facts.min_level);
    let canonical = canonical_logger_name(&facts.logger_name);
    let component = component_of(&facts.logger_name);
    let component_ok = facts.component_prefixes.is_empty()
        || facts
            .component_prefixes
            .iter()
            .any(|prefix| canonical.starts_with(prefix));
    let admitted = passes_level && component_ok && !facts.noisy_logger;
    let secret_named = SECRET_FIELD_NAMES
        .iter()
        .any(|name| *name == facts.secret_key.trim().to_ascii_lowercase());
    let redacted = facts.has_secret || facts.detached_stdio || secret_named;
    let public_safe = !(known.unwrap_or(0) >= 1 && facts.user_content);
    let safe_message = if redacted {
        REDACTED.to_owned()
    } else if !public_safe {
        OMITTED.to_owned()
    } else {
        facts.message.clone()
    };
    LogRecordVerdict {
        level_ok: passes_level,
        admitted,
        redacted,
        safe_message,
        component,
        public_safe,
    }
}

// gateway/warning_notifications.py + run_notifications.py — warning vs private routing.
pub fn alert_verdict(facts: &ObservabilityFacts) -> AlertVerdict {
    let is_warning_status = facts.event_type == "warn" || facts.diagnostic_marker;
    let is_diagnostic_notice = DIAGNOSTIC_LEVELS.contains(&facts.notice_level.as_str())
        || facts.notice_key.starts_with("credits.");
    let warnings_enabled = !facts.suppress_warnings;
    let diagnostic_metadata = facts.internal && facts.notification_category == "diagnostic";
    let muted = diagnostic_metadata && !warnings_enabled;
    let presented = !(is_diagnostic_notice && !warnings_enabled);
    let route = if muted {
        "suppressed"
    } else if facts.notice_delivery == "private" && facts.has_user_id && facts.private_send_ok {
        "private"
    } else {
        "public"
    };
    AlertVerdict {
        is_warning_status,
        is_diagnostic_notice,
        warnings_enabled,
        route: route.to_owned(),
        muted,
        presented,
        diagnostic_metadata,
    }
}

// gateway/status.py StormInfo + scripts/ci/prompt_surface.py canary threshold vocabulary.
pub fn metric_verdict(facts: &ObservabilityFacts) -> MetricVerdict {
    let due = sample_due(
        facts.now,
        facts.sampled_at,
        facts.sample_every_s,
        facts.deadline,
    );
    let exceeded = facts.metric_value > facts.canary_threshold;
    let storm = facts.start_count > facts.max_starts;
    let backoff = storm_backoff(facts.start_count, facts.max_starts, STORM_BACKOFF_CAP_S);
    let band = if storm {
        "storm"
    } else if exceeded {
        "canary"
    } else {
        "nominal"
    };
    MetricVerdict {
        sample_due: due,
        canary_exceeded: exceeded,
        storm,
        backoff_s: backoff,
        seen_count: facts.start_count,
        window_s: facts.storm_window_s,
        band: band.to_owned(),
    }
}

// One kind -> one verdict. `None` for an unknown kind (the caller rejects it).
pub fn decide(facts: &ObservabilityFacts, kind: &str) -> Option<ObservabilityVerdict> {
    match kind {
        "health" => Some(ObservabilityVerdict::Health(health_verdict(facts))),
        "gateway_state" => Some(ObservabilityVerdict::GatewayState(gateway_state_verdict(
            facts,
        ))),
        "doctor" => Some(ObservabilityVerdict::Doctor(doctor_verdict(facts))),
        "log_record" => Some(ObservabilityVerdict::LogRecord(log_record_verdict(facts))),
        "alert" => Some(ObservabilityVerdict::Alert(alert_verdict(facts))),
        "metric" => Some(ObservabilityVerdict::Metric(metric_verdict(facts))),
        _ => None,
    }
}
