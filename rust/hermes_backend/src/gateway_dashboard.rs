//! Pure decision core for the NON-GET dashboard / webapp REST surface.
//!
//! Scope: the writes behind the dashboard and webapp (`PUT/POST/PATCH/DELETE`) read with
//! `ast` from the pinned Python routers —
//! `hermes_cli/web_routers/{config_env,sessions,cron,messaging,skills,dashboard_ui}.py` —
//! plus the auth/profile/secret seams in `hermes_cli/web_server.py`,
//! `hermes_cli/web_server_dashboard.py`, `hermes_cli/web_routers/_common.py`,
//! `hermes_cli/web_server_profiles.py`, `hermes_cli/web_server_sessions.py`,
//! `hermes_cli/web_server_cron.py`, `hermes_cli/dashboard_auth/public_paths.py`,
//! `hermes_cli/config_credential_values.py` and `hermes_cli/web_models.py`.
//!
//! This core is the write sibling of [`crate::gateway_rest`] (which owns the six GET boot
//! routes). It does **not** duplicate those GET decisions and it never opens a socket,
//! reads a clock, env var, config file, profile home or `state.db`, binds a profile scope,
//! spawns a process or holds an HTTP server. A listener parses the request, injects
//! [`WriteFacts`] (auth verdicts, profile bindings, target state, parsed body) and calls
//! [`decide`] / [`dispatch`].
//!
//! Decisions are fail-closed: an unbound profile on a destructive route, a missing session
//! token (or, for the public cron-fire path, a missing NAS JWT grant), a disabled surface
//! route, or an unknown route is always a typed refusal — never a fabricated success.
//!
//! `hermes_cli/web_routers/auth.py` and `plugins.py` do not exist: auth is mounted from
//! `dashboard_auth` / the plugin API in `web_server.py`, and plugin writes live in
//! `dashboard_ui.py`. Their facts are injected; this core never mints a token or a grant.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::gateway_boot::is_secret_config_key;

// --------------------------------------------------------------------------- #
// Catalog vocabulary (mirrored exactly by migration/gen_gateway_dashboard_fixtures.py)
// --------------------------------------------------------------------------- #

pub const AUTH_SESSION: &str = "session";
pub const AUTH_SESSION_EXPLICIT: &str = "session_explicit";
pub const AUTH_CRON_FIRE_JWT: &str = "cron_fire_jwt";

pub const PROFILE_OPTIONAL: &str = "optional";
pub const PROFILE_EXPLICIT: &str = "explicit";

pub const IDEM_NONE: &str = "none";
pub const IDEM_ALREADY_ABSENT: &str = "already_absent";
pub const IDEM_MUTATION_IDENTITY: &str = "mutation_identity";
pub const IDEM_GONE_OK: &str = "gone_ok";

pub const BODY_CONFIG_SET: &str = "config_set";
pub const BODY_ENV_SET: &str = "env_set";
pub const BODY_ENV_UNSET: &str = "env_unset";
pub const BODY_ENV_REVEAL: &str = "env_reveal";
pub const BODY_SESSION_MUTATE: &str = "session_mutate";
pub const BODY_SESSION_BULK_DELETE: &str = "session_bulk_delete";
pub const BODY_SESSION_PRUNE: &str = "session_prune";
pub const BODY_CRON_CREATE: &str = "cron_create";
pub const BODY_CRON_UPDATE: &str = "cron_update";
pub const BODY_CRON_TARGET: &str = "cron_target";
pub const BODY_CRON_FIRE: &str = "cron_fire";
pub const BODY_PLUGIN_INSTALL: &str = "plugin_install";
pub const BODY_PLUGIN_NAMED: &str = "plugin_named";
pub const BODY_PLUGIN_PROVIDERS: &str = "plugin_providers";
pub const BODY_SKILL_CREATE: &str = "skill_create";
pub const BODY_SKILL_INSTALL: &str = "skill_install";
pub const BODY_SKILL_LOCK: &str = "skill_lock";
pub const BODY_MESSAGING_PLATFORM: &str = "messaging_platform";
pub const BODY_TELEGRAM_START: &str = "telegram_start";

pub const ERROR_DETAIL: &str = "detail";
pub const ERROR_ERROR: &str = "error";

/// One routed write operation. `path` may contain `{name}` templates (a `{name:path}`
/// segment is still a single wildcard). Catalog order is wire-visible: literal routes are
/// listed before templated ones so an exact match always wins in [`match_route`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct WriteRouteDef {
    pub id: &'static str,
    pub method: &'static str,
    pub path: &'static str,
    pub body: &'static str,
    pub auth: &'static str,
    pub profile: &'static str,
    pub secret_guard: bool,
    pub idempotency: &'static str,
    pub error_body: &'static str,
}

/// Representative non-GET writes of the specified surfaces, in deterministic order.
pub static WRITE_ROUTES: &[WriteRouteDef] = &[
    WriteRouteDef {
        id: "config_set",
        method: "PUT",
        path: "/api/config",
        body: BODY_CONFIG_SET,
        auth: AUTH_SESSION,
        profile: PROFILE_OPTIONAL,
        secret_guard: true,
        idempotency: IDEM_NONE,
        error_body: ERROR_DETAIL,
    },
    WriteRouteDef {
        id: "config_env_set",
        method: "PUT",
        path: "/api/env",
        body: BODY_ENV_SET,
        auth: AUTH_SESSION,
        profile: PROFILE_OPTIONAL,
        secret_guard: true,
        idempotency: IDEM_NONE,
        error_body: ERROR_DETAIL,
    },
    WriteRouteDef {
        id: "config_env_unset",
        method: "DELETE",
        path: "/api/env",
        body: BODY_ENV_UNSET,
        auth: AUTH_SESSION,
        profile: PROFILE_OPTIONAL,
        secret_guard: false,
        idempotency: IDEM_NONE,
        error_body: ERROR_DETAIL,
    },
    WriteRouteDef {
        id: "config_env_reveal",
        method: "POST",
        path: "/api/env/reveal",
        body: BODY_ENV_REVEAL,
        auth: AUTH_SESSION_EXPLICIT,
        profile: PROFILE_OPTIONAL,
        secret_guard: false,
        idempotency: IDEM_NONE,
        error_body: ERROR_DETAIL,
    },
    WriteRouteDef {
        id: "session_bulk_delete",
        method: "POST",
        path: "/api/sessions/bulk-delete",
        body: BODY_SESSION_BULK_DELETE,
        auth: AUTH_SESSION,
        profile: PROFILE_EXPLICIT,
        secret_guard: false,
        idempotency: IDEM_NONE,
        error_body: ERROR_DETAIL,
    },
    WriteRouteDef {
        id: "session_prune",
        method: "POST",
        path: "/api/sessions/prune",
        body: BODY_SESSION_PRUNE,
        auth: AUTH_SESSION,
        profile: PROFILE_EXPLICIT,
        secret_guard: false,
        idempotency: IDEM_NONE,
        error_body: ERROR_DETAIL,
    },
    WriteRouteDef {
        id: "session_delete",
        method: "DELETE",
        path: "/api/sessions/{session_id}",
        body: BODY_SESSION_MUTATE,
        auth: AUTH_SESSION,
        profile: PROFILE_OPTIONAL,
        secret_guard: false,
        idempotency: IDEM_ALREADY_ABSENT,
        error_body: ERROR_DETAIL,
    },
    WriteRouteDef {
        id: "session_rename",
        method: "PATCH",
        path: "/api/sessions/{session_id}",
        body: BODY_SESSION_MUTATE,
        auth: AUTH_SESSION,
        profile: PROFILE_OPTIONAL,
        secret_guard: false,
        idempotency: IDEM_MUTATION_IDENTITY,
        error_body: ERROR_DETAIL,
    },
    WriteRouteDef {
        id: "cron_fire",
        method: "POST",
        path: "/api/cron/fire",
        body: BODY_CRON_FIRE,
        auth: AUTH_CRON_FIRE_JWT,
        profile: PROFILE_OPTIONAL,
        secret_guard: false,
        idempotency: IDEM_GONE_OK,
        error_body: ERROR_ERROR,
    },
    WriteRouteDef {
        id: "cron_create",
        method: "POST",
        path: "/api/cron/jobs",
        body: BODY_CRON_CREATE,
        auth: AUTH_SESSION,
        profile: PROFILE_OPTIONAL,
        secret_guard: false,
        idempotency: IDEM_NONE,
        error_body: ERROR_DETAIL,
    },
    WriteRouteDef {
        id: "cron_update",
        method: "PUT",
        path: "/api/cron/jobs/{job_id}",
        body: BODY_CRON_UPDATE,
        auth: AUTH_SESSION,
        profile: PROFILE_OPTIONAL,
        secret_guard: false,
        idempotency: IDEM_NONE,
        error_body: ERROR_DETAIL,
    },
    WriteRouteDef {
        id: "cron_delete",
        method: "DELETE",
        path: "/api/cron/jobs/{job_id}",
        body: BODY_CRON_TARGET,
        auth: AUTH_SESSION,
        profile: PROFILE_OPTIONAL,
        secret_guard: false,
        idempotency: IDEM_NONE,
        error_body: ERROR_DETAIL,
    },
    WriteRouteDef {
        id: "cron_lifecycle",
        method: "POST",
        path: "/api/cron/jobs/{job_id}/{action}",
        body: BODY_CRON_TARGET,
        auth: AUTH_SESSION,
        profile: PROFILE_OPTIONAL,
        secret_guard: false,
        idempotency: IDEM_NONE,
        error_body: ERROR_DETAIL,
    },
    WriteRouteDef {
        id: "plugin_install",
        method: "POST",
        path: "/api/dashboard/agent-plugins/install",
        body: BODY_PLUGIN_INSTALL,
        auth: AUTH_SESSION_EXPLICIT,
        profile: PROFILE_OPTIONAL,
        secret_guard: false,
        idempotency: IDEM_NONE,
        error_body: ERROR_DETAIL,
    },
    WriteRouteDef {
        id: "plugin_update_all",
        method: "POST",
        path: "/api/dashboard/agent-plugins/update-all",
        body: BODY_PLUGIN_NAMED,
        auth: AUTH_SESSION_EXPLICIT,
        profile: PROFILE_OPTIONAL,
        secret_guard: false,
        idempotency: IDEM_NONE,
        error_body: ERROR_DETAIL,
    },
    WriteRouteDef {
        id: "plugin_activate",
        method: "POST",
        path: "/api/dashboard/agent-plugins/activate",
        body: BODY_PLUGIN_NAMED,
        auth: AUTH_SESSION_EXPLICIT,
        profile: PROFILE_OPTIONAL,
        secret_guard: false,
        idempotency: IDEM_NONE,
        error_body: ERROR_DETAIL,
    },
    WriteRouteDef {
        id: "plugin_enable",
        method: "POST",
        path: "/api/dashboard/agent-plugins/{name:path}/enable",
        body: BODY_PLUGIN_NAMED,
        auth: AUTH_SESSION_EXPLICIT,
        profile: PROFILE_OPTIONAL,
        secret_guard: false,
        idempotency: IDEM_NONE,
        error_body: ERROR_DETAIL,
    },
    WriteRouteDef {
        id: "plugin_disable",
        method: "POST",
        path: "/api/dashboard/agent-plugins/{name:path}/disable",
        body: BODY_PLUGIN_NAMED,
        auth: AUTH_SESSION_EXPLICIT,
        profile: PROFILE_OPTIONAL,
        secret_guard: false,
        idempotency: IDEM_NONE,
        error_body: ERROR_DETAIL,
    },
    WriteRouteDef {
        id: "plugin_delete",
        method: "DELETE",
        path: "/api/dashboard/agent-plugins/{name:path}",
        body: BODY_PLUGIN_NAMED,
        auth: AUTH_SESSION_EXPLICIT,
        profile: PROFILE_OPTIONAL,
        secret_guard: false,
        idempotency: IDEM_NONE,
        error_body: ERROR_DETAIL,
    },
    WriteRouteDef {
        id: "plugin_providers",
        method: "PUT",
        path: "/api/dashboard/plugin-providers",
        body: BODY_PLUGIN_PROVIDERS,
        auth: AUTH_SESSION_EXPLICIT,
        profile: PROFILE_OPTIONAL,
        secret_guard: false,
        idempotency: IDEM_NONE,
        error_body: ERROR_DETAIL,
    },
    WriteRouteDef {
        id: "skill_create",
        method: "POST",
        path: "/api/skills",
        body: BODY_SKILL_CREATE,
        auth: AUTH_SESSION,
        profile: PROFILE_OPTIONAL,
        secret_guard: false,
        idempotency: IDEM_NONE,
        error_body: ERROR_DETAIL,
    },
    WriteRouteDef {
        id: "skill_install",
        method: "POST",
        path: "/api/skills/hub/install",
        body: BODY_SKILL_INSTALL,
        auth: AUTH_SESSION,
        profile: PROFILE_OPTIONAL,
        secret_guard: false,
        idempotency: IDEM_NONE,
        error_body: ERROR_DETAIL,
    },
    WriteRouteDef {
        id: "skill_lock",
        method: "PUT",
        path: "/api/skills/lock",
        body: BODY_SKILL_LOCK,
        auth: AUTH_SESSION,
        profile: PROFILE_OPTIONAL,
        secret_guard: false,
        idempotency: IDEM_NONE,
        error_body: ERROR_DETAIL,
    },
    WriteRouteDef {
        id: "messaging_platform_update",
        method: "PUT",
        path: "/api/messaging/platforms/{platform_id}",
        body: BODY_MESSAGING_PLATFORM,
        auth: AUTH_SESSION,
        profile: PROFILE_OPTIONAL,
        secret_guard: false,
        idempotency: IDEM_NONE,
        error_body: ERROR_DETAIL,
    },
    WriteRouteDef {
        id: "telegram_onboarding_start",
        method: "POST",
        path: "/api/messaging/telegram/onboarding/start",
        body: BODY_TELEGRAM_START,
        auth: AUTH_SESSION,
        profile: PROFILE_OPTIONAL,
        secret_guard: false,
        idempotency: IDEM_NONE,
        error_body: ERROR_DETAIL,
    },
];

/// The `CronJobUpdate.updates` allowlist (`cron.py::_DASHBOARD_UPDATABLE_FIELDS`) in
/// source order. Any other key is a 400, never silently written to scheduler bookkeeping.
pub const CRON_UPDATABLE_FIELDS: &[&str] = &[
    "name",
    "prompt",
    "schedule",
    "deliver",
    "failure_deliver",
    "skills",
    "skill",
    "repeat",
    "enabled",
    "model",
    "provider",
    "base_url",
    "reasoning_effort",
    "pinned",
    "script",
    "monitor_script",
    "monitor_url",
    "interpreter",
    "context_from",
    "enabled_toolsets",
    "attach_to_session",
    "workdir",
    "no_agent",
    "timezone",
    "grace_minutes",
    "catch_up",
    "wrap_response",
];

// Refusal detail strings. The ones with a source-of-truth spelling are asserted by the
// fixture generator; the two marked "normalized" are stable stand-ins for backend text.
pub const DETAIL_UNAUTHORIZED: &str = "Unauthorized";
pub const DETAIL_SURFACE_DISABLED: &str = "Route not available on this surface";
pub const DETAIL_PROFILE_UNBOUND: &str = " requires an explicit profile: this backend serves several profiles, so an unnamed target would act on the wrong profile's data.";
pub const DETAIL_REDACTED_WRITE: &str =
    "Refusing to save a redacted credential preview; re-enter the full secret to replace it.";
pub const DETAIL_CONFIG_LOCKED: &str = "config write locked by managed scope"; // normalized
pub const DETAIL_CONFIG_SHAPE: &str = "config must be an object"; // normalized
pub const DETAIL_ENV_KEY: &str = "key is required"; // normalized
pub const DETAIL_ENV_VALUE: &str = "value is required"; // normalized
pub const DETAIL_CLIENT_UPGRADE: &str = "client_upgrade_required: this app is out of sync (different versions) with the Hermes backend; update the app to edit sessions";
pub const DETAIL_MUTATION_IDENTITY: &str = "mutation_identity_required";
pub const DETAIL_REVISION_CONFLICT: &str = "revision_conflict";
pub const DETAIL_GENERATION_CONFLICT: &str = "generation_conflict";
pub const DETAIL_CRON_SCHEDULE: &str = "schedule is required"; // normalized (Pydantic)
pub const DETAIL_CRON_REPEAT: &str = "repeat must be a positive integer";
pub const DETAIL_CRON_NO_AGENT_SCRIPT: &str = "no_agent=True requires a script";
pub const DETAIL_CRON_AGENT_EMPTY: &str = "agent cron jobs require a prompt, skill, or script";
pub const DETAIL_CRON_INTERNAL: &str = "Cron job field(s) cannot be updated: ";
pub const DETAIL_CRON_JOB_NOT_FOUND: &str = "Job not found";
pub const DETAIL_SKILL_IDENTIFIER: &str = "identifier is required";
pub const DETAIL_SKILL_NAME_CONTENT: &str = "name and content are required"; // normalized
pub const DETAIL_SKILL_NOT_FOUND: &str = " not found.";
pub const DETAIL_PLUGIN_IDENTIFIER: &str = "Provide an identifier or a catalog_name.";
pub const DETAIL_PLATFORM_ID: &str = "platform_id is required"; // normalized
pub const DETAIL_FIRE_INVALID_TOKEN: &str = "invalid fire token";
pub const DETAIL_FIRE_MISSING_JOB: &str = "missing job_id";

/// Session authority refusals with a non-default status (`_MUTATION_REFUSAL_STATUS`).
pub const MUTATION_REFUSAL_STATUS: &[(&str, u16)] = &[
    ("permission_denied", 403),
    ("profile_mismatch", 403),
    ("not_found", 404),
    ("invalid_params", 400),
    ("runtime_draining", 503),
    ("storage_unavailable", 503),
];

// --------------------------------------------------------------------------- #
// Request and injected facts (all caller-owned; Python-equivalent defaults)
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

fn strings_of(raw: &Value, key: &str) -> Vec<String> {
    raw.get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn value_or_null(raw: &Value, key: &str) -> Value {
    raw.get(key).cloned().unwrap_or(Value::Null)
}

/// One parsed write request. `body` is the already-decoded JSON body; the caller owns
/// URL decoding, body-size limits and ticket redemption.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WriteRequest {
    #[serde(default)]
    pub method: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub body: Value,
}

impl WriteRequest {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            method: s(raw, "method").to_ascii_uppercase(),
            path: s(raw, "path"),
            body: value_or_null(raw, "body"),
        }
    }

    pub fn new(method: &str, path: &str, body: Value) -> Self {
        Self {
            method: method.to_ascii_uppercase(),
            path: path.to_string(),
            body,
        }
    }
}

/// Auth verdicts the listener has already computed. Mirrors `_require_token`,
/// `auth_middleware`, `authenticate_native_http` and the cron-fire JWT verifier.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WriteAuthFacts {
    #[serde(default)]
    pub session_token: bool,
    #[serde(default)]
    pub native_principal: bool,
    #[serde(default)]
    pub hosted_authenticated: bool,
    /// `app.state.auth_required`: the OAuth cookie gate is active.
    #[serde(default)]
    pub auth_gate: bool,
    /// `request.state.session`: a verified gate session exists.
    #[serde(default)]
    pub gate_session: bool,
    /// The NAS-minted `purpose=cron_fire` JWT verified for the public fire path.
    #[serde(default)]
    pub fire_jwt_valid: bool,
    /// `_route_on(...)` surface gate: the webapp route exists on this surface.
    #[serde(default)]
    pub surface_enabled: bool,
}

impl WriteAuthFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            session_token: b(raw, "session_token"),
            native_principal: b(raw, "native_principal"),
            hosted_authenticated: b(raw, "hosted_authenticated"),
            auth_gate: b(raw, "auth_gate"),
            gate_session: b(raw, "gate_session"),
            fire_jwt_valid: b(raw, "fire_jwt_valid"),
            surface_enabled: b(raw, "surface_enabled"),
        }
    }

    fn authorized(&self, tier: &str) -> bool {
        match tier {
            AUTH_CRON_FIRE_JWT => self.fire_jwt_valid,
            AUTH_SESSION | AUTH_SESSION_EXPLICIT => {
                if self.native_principal || self.hosted_authenticated {
                    true
                } else if self.auth_gate {
                    self.gate_session
                } else {
                    self.session_token
                }
            }
            _ => false,
        }
    }
}

/// Profile binding facts. The listener resolves `body.profile` / `?profile=` and reports
/// the multiplex flag (`is_multiplex_active()`) and the known profile roster.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WriteProfileFacts {
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub multiplex: bool,
    #[serde(default)]
    pub known: Vec<String>,
}

impl WriteProfileFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            query: s(raw, "query"),
            body: s(raw, "body"),
            multiplex: b(raw, "multiplex"),
            known: strings_of(raw, "known"),
        }
    }

    /// `body.profile or ?profile=` with the same strip as `destructive_profile`.
    fn resolved(&self) -> String {
        let body = self.body.trim();
        if !body.is_empty() {
            body.to_string()
        } else {
            self.query.trim().to_string()
        }
    }
}

/// Target state facts. Never fabricated: a listener injects only what it actually knows.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WriteTargetFacts {
    #[serde(default)]
    pub exists: bool,
    #[serde(default)]
    pub revision: i64,
    #[serde(default)]
    pub generation: i64,
    #[serde(default)]
    pub config_locked: bool,
    #[serde(default)]
    pub refusal: String,
}

impl WriteTargetFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            exists: b(raw, "exists"),
            revision: i64v(raw, "revision"),
            generation: i64v(raw, "generation"),
            config_locked: b(raw, "config_locked"),
            refusal: s(raw, "refusal"),
        }
    }
}

/// Every fact group a listener injects. Missing groups take Python-equivalent defaults.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WriteFacts {
    #[serde(default)]
    pub auth: WriteAuthFacts,
    #[serde(default)]
    pub profile: WriteProfileFacts,
    #[serde(default)]
    pub target: WriteTargetFacts,
}

impl WriteFacts {
    pub fn from_value(raw: &Value) -> Self {
        let group = |key: &str| raw.get(key).cloned().unwrap_or(Value::Null);
        Self {
            auth: WriteAuthFacts::from_value(&group("auth")),
            profile: WriteProfileFacts::from_value(&group("profile")),
            target: WriteTargetFacts::from_value(&group("target")),
        }
    }
}

// --------------------------------------------------------------------------- #
// Typed verdicts (Serialize; field order == the real wire body)
// --------------------------------------------------------------------------- #

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct WriteOkVerdict {
    pub ok: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct BulkDeleteVerdict {
    pub ok: bool,
    pub deleted: i64,
    pub skipped_active: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct AlreadyAbsentVerdict {
    pub ok: bool,
    pub already_absent: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct MutationVerdict {
    pub ok: bool,
    pub revision: i64,
    pub generation: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct CronFireGoneVerdict {
    pub status: String,
    pub job_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct TelegramStartVerdict {
    pub ok: bool,
    pub bot_name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum WriteVerdict {
    Ok(WriteOkVerdict),
    BulkDelete(BulkDeleteVerdict),
    AlreadyAbsent(AlreadyAbsentVerdict),
    Mutation(MutationVerdict),
    CronFireGone(CronFireGoneVerdict),
    TelegramStart(TelegramStartVerdict),
}

impl WriteVerdict {
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

// --------------------------------------------------------------------------- #
// Typed errors and dispatch outcome
// --------------------------------------------------------------------------- #

/// A REST refusal. `BootError` / `gateway_rest::RestError` cannot express all of these
/// status/body combinations, so the write surface carries its own typed error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WriteError {
    Unauthorized {
        detail: String,
    },
    Forbidden {
        detail: String,
    },
    NotFound {
        detail: String,
    },
    BadRequest {
        detail: String,
    },
    Conflict {
        detail: String,
    },
    /// `{"error": "invalid fire token"}` — the cron-fire webhook's own body shape.
    FireInvalidToken,
    /// `{"error": "missing job_id"}` — the cron-fire webhook's own body shape.
    FireMissingJobId,
}

impl WriteError {
    pub fn status(&self) -> u16 {
        match self {
            Self::Unauthorized { .. } | Self::FireInvalidToken => 401,
            Self::Forbidden { .. } => 403,
            Self::NotFound { .. } => 404,
            Self::BadRequest { .. } | Self::FireMissingJobId => 400,
            Self::Conflict { .. } => 409,
        }
    }

    pub fn detail(&self) -> &str {
        match self {
            Self::Unauthorized { detail }
            | Self::Forbidden { detail }
            | Self::NotFound { detail }
            | Self::BadRequest { detail }
            | Self::Conflict { detail } => detail,
            Self::FireInvalidToken => DETAIL_FIRE_INVALID_TOKEN,
            Self::FireMissingJobId => DETAIL_FIRE_MISSING_JOB,
        }
    }

    /// FastAPI `HTTPException(status_code, detail=...)` body, except the two cron-fire
    /// variants which use the webhook's `{"error": ...}` body.
    pub fn to_body(&self) -> Value {
        match self {
            Self::FireInvalidToken | Self::FireMissingJobId => {
                json!({"error": self.detail()})
            }
            _ => json!({"detail": self.detail()}),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WriteResponse {
    pub status: u16,
    pub body: Value,
}

// --------------------------------------------------------------------------- #
// Pure helpers
// --------------------------------------------------------------------------- #

fn is_template_segment(segment: &str) -> bool {
    segment.starts_with('{') && segment.ends_with('}')
}

/// Route lookup: exact method + path first, then template segments. Returns the captured
/// path variables in declaration order (later duplicates do not overwrite earlier ones
/// for identical template names — there are none in the catalog).
pub fn match_route(
    method: &str,
    path: &str,
) -> Option<(&'static WriteRouteDef, Vec<(String, String)>)> {
    let method = method.to_ascii_uppercase();
    for route in WRITE_ROUTES {
        if route.method == method && route.path == path {
            return Some((route, Vec::new()));
        }
    }
    let wanted: Vec<&str> = path.split('/').collect();
    for route in WRITE_ROUTES {
        if route.method != method {
            continue;
        }
        let template: Vec<&str> = route.path.split('/').collect();
        let has_path_converter = template
            .iter()
            .any(|segment| is_template_segment(segment) && segment.contains(":path}"));
        if has_path_converter {
            if wanted.len() < template.len() {
                continue;
            }
        } else if template.len() != wanted.len() {
            continue;
        }
        let mut captured = Vec::new();
        let mut ok = true;
        for (index, (t, w)) in template.iter().zip(wanted.iter()).enumerate() {
            if is_template_segment(t) {
                let raw = t.trim_start_matches('{').trim_end_matches('}');
                let (name, converter) = raw.split_once(':').unwrap_or((raw, ""));
                if converter == "path" {
                    // FastAPI's `{name:path}` swallows every remaining segment.
                    captured.push((name.to_string(), wanted[index..].join("/")));
                    ok = true;
                    break;
                }
                captured.push((name.to_string(), (*w).to_string()));
            } else if t != w {
                ok = false;
                break;
            }
        }
        if ok {
            return Some((route, captured));
        }
    }
    None
}

/// All routed write operations in catalog order; a listener can gate its write surface on
/// this list (it never overlaps [`crate::gateway_rest::rest_paths`]).
pub fn write_route_defs() -> Vec<&'static WriteRouteDef> {
    WRITE_ROUTES.iter().collect()
}

fn param<'a>(params: &'a [(String, String)], name: &str) -> &'a str {
    params
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
        .unwrap_or_default()
}

fn required_text(body: &Value, key: &str, detail: &str) -> Result<String, WriteError> {
    let text = body.get(key).and_then(Value::as_str).unwrap_or_default();
    let stripped = text.trim();
    if stripped.is_empty() {
        return Err(WriteError::BadRequest {
            detail: detail.to_string(),
        });
    }
    Ok(stripped.to_string())
}

/// `config_credential_values._ELLIPSIS_MASK_RE = \S{0,8}(?:\.\.\.|…)(?:\S{4})?`
/// under `fullmatch`. Implemented without a regex crate, character by character.
fn ellipsis_mask_fullmatch(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let candidates: &[(usize, &str)] = &[(3, "..."), (1, "…")];
    for (mark_len, mark) in candidates {
        for i in 0..=8usize.min(chars.len().saturating_sub(*mark_len)) {
            if chars[i..].len() < *mark_len {
                continue;
            }
            let marker: String = chars[i..i + *mark_len].iter().collect();
            if marker != *mark {
                continue;
            }
            if chars[..i].iter().any(|c| c.is_whitespace()) {
                continue;
            }
            let tail = &chars[i + *mark_len..];
            if tail.is_empty() {
                return true;
            }
            if tail.len() == 4 && !tail.iter().any(|c| c.is_whitespace()) {
                return true;
            }
        }
    }
    false
}

/// `config_credential_values._STARS_RE = \*{3,}\S{0,4}` under `fullmatch`.
fn stars_mask_fullmatch(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    if chars.iter().any(|c| c.is_whitespace()) {
        return false;
    }
    let leading = chars.iter().take_while(|c| **c == '*').count();
    leading >= 3 && chars.len() - leading <= 4
}

fn is_marker_word(candidate: &str) -> bool {
    let low = candidate.to_ascii_lowercase();
    matches!(
        low.as_str(),
        "[redacted]" | "<redacted>" | "(redacted)" | "redacted"
    ) || low.starts_with("«redacted")
        || low.starts_with("[redacted")
}

/// `config_credential_values.is_redacted_credential_value` with `shapes = true`.
fn is_redacted_credential_value(value: &str) -> bool {
    let mut candidate = value.trim().trim_matches(|c| c == '"' || c == '\'');
    for scheme in ["bearer ", "basic ", "token ", "digest "] {
        let lower = candidate.to_ascii_lowercase();
        if lower.starts_with(scheme) {
            candidate = candidate[scheme.len()..].trim_start();
            break;
        }
    }
    if candidate.is_empty() {
        return false;
    }
    // `${VAR}` references are never masks.
    if candidate.starts_with("${") && candidate.ends_with('}') && candidate.len() > 3 {
        return false;
    }
    if is_marker_word(candidate) {
        return true;
    }
    candidate.split_whitespace().all(|token| {
        is_marker_word(token) || stars_mask_fullmatch(token) || ellipsis_mask_fullmatch(token)
    })
}

/// `hermes_cli/web_routers/_common.py::is_redacted_credential_preview` (env writes).
fn is_redacted_credential_preview(value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    if value.starts_with("«redacted") || value == "***" {
        return true;
    }
    let chars: Vec<char> = value.chars().collect();
    chars.len() == 11 && chars[4..7] == ['.', '.', '.'] && chars.iter().all(|c| *c != '\n')
}

fn holds_redacted_config(value: &Value, key: &str) -> bool {
    match value {
        Value::Object(object) => object
            .iter()
            .any(|(child_key, child)| holds_redacted_config(child, child_key)),
        Value::Array(items) => items.iter().any(|child| holds_redacted_config(child, key)),
        Value::String(text) => is_secret_config_key(key) && is_redacted_credential_value(text),
        _ => false,
    }
}

fn is_nonempty_text(value: Option<&Value>) -> bool {
    match value {
        Some(Value::String(text)) => !text.trim().is_empty(),
        Some(Value::Number(_)) | Some(Value::Bool(_)) => true,
        _ => false,
    }
}

// --------------------------------------------------------------------------- #
// Body validation (the write-path chokepoint)
// --------------------------------------------------------------------------- #

fn validate_body(
    route: &WriteRouteDef,
    request: &WriteRequest,
    facts: &WriteFacts,
    params: &[(String, String)],
) -> Result<(), WriteError> {
    let body = &request.body;
    match route.body {
        BODY_CONFIG_SET => {
            let config = body.get("config");
            if !matches!(config, Some(Value::Object(_))) {
                return Err(WriteError::BadRequest {
                    detail: DETAIL_CONFIG_SHAPE.to_string(),
                });
            }
            if facts.target.config_locked {
                return Err(WriteError::Forbidden {
                    detail: DETAIL_CONFIG_LOCKED.to_string(),
                });
            }
            if route.secret_guard {
                if let Some(Value::Object(object)) = config {
                    for (key, value) in object {
                        if holds_redacted_config(value, key) {
                            return Err(WriteError::BadRequest {
                                detail: DETAIL_REDACTED_WRITE.to_string(),
                            });
                        }
                    }
                }
            }
        }
        BODY_ENV_SET => {
            required_text(body, "key", DETAIL_ENV_KEY)?;
            let value = body
                .get("value")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if value.is_empty() {
                return Err(WriteError::BadRequest {
                    detail: DETAIL_ENV_VALUE.to_string(),
                });
            }
            if route.secret_guard && is_redacted_credential_preview(value) {
                return Err(WriteError::BadRequest {
                    detail: DETAIL_REDACTED_WRITE.to_string(),
                });
            }
        }
        BODY_ENV_UNSET | BODY_ENV_REVEAL => {
            required_text(body, "key", DETAIL_ENV_KEY)?;
        }
        BODY_SESSION_MUTATE => {
            let request_id = body
                .get("request_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let revision = body.get("expected_revision").and_then(Value::as_i64);
            let generation = body.get("expected_generation").and_then(Value::as_i64);
            if request_id.is_empty() && revision.is_none() && generation.is_none() {
                return Err(WriteError::Conflict {
                    detail: DETAIL_CLIENT_UPGRADE.to_string(),
                });
            }
            if request_id.is_empty() || revision.is_none() {
                return Err(WriteError::Conflict {
                    detail: DETAIL_MUTATION_IDENTITY.to_string(),
                });
            }
            if let Some(expected) = revision {
                if expected != facts.target.revision {
                    return Err(WriteError::Conflict {
                        detail: DETAIL_REVISION_CONFLICT.to_string(),
                    });
                }
            }
            if let Some(expected) = generation {
                if expected != facts.target.generation {
                    return Err(WriteError::Conflict {
                        detail: DETAIL_GENERATION_CONFLICT.to_string(),
                    });
                }
            }
        }
        BODY_SESSION_BULK_DELETE => {
            let ids = body.get("ids").and_then(Value::as_array);
            let count = ids.map(|items| items.len()).unwrap_or(0);
            if count > 500 {
                return Err(WriteError::BadRequest {
                    detail: "ids must contain at most 500 entries".to_string(),
                });
            }
        }
        // Prune over an empty store is a no-op (a successful `{"ok": true}`), never a
        // fabricated deleted count; there is no body shape to refuse here.
        BODY_SESSION_PRUNE => {}
        BODY_CRON_CREATE => {
            required_text(body, "schedule", DETAIL_CRON_SCHEDULE)?;
            if let Some(repeat) = body.get("repeat") {
                if let Some(count) = repeat.as_i64() {
                    if count < 1 {
                        return Err(WriteError::BadRequest {
                            detail: DETAIL_CRON_REPEAT.to_string(),
                        });
                    }
                }
            }
            let no_agent = body
                .get("no_agent")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let script = is_nonempty_text(body.get("script"));
            let prompt = is_nonempty_text(body.get("prompt"));
            let skills = is_nonempty_text(body.get("skills"));
            let skill = is_nonempty_text(body.get("skill"));
            if no_agent {
                if !script {
                    return Err(WriteError::BadRequest {
                        detail: DETAIL_CRON_NO_AGENT_SCRIPT.to_string(),
                    });
                }
            } else if !(prompt || skills || skill || script) {
                return Err(WriteError::BadRequest {
                    detail: DETAIL_CRON_AGENT_EMPTY.to_string(),
                });
            }
        }
        BODY_CRON_UPDATE => {
            let updates = body.get("updates");
            let Some(Value::Object(object)) = updates else {
                return Err(WriteError::BadRequest {
                    detail: "updates must be an object".to_string(),
                });
            };
            let internal: Vec<&str> = object
                .keys()
                .filter(|key| !CRON_UPDATABLE_FIELDS.contains(&key.as_str()))
                .map(String::as_str)
                .collect();
            if !internal.is_empty() {
                let mut sorted = internal;
                sorted.sort_unstable();
                return Err(WriteError::BadRequest {
                    detail: format!("{}{}", DETAIL_CRON_INTERNAL, sorted.join(", ")),
                });
            }
        }
        BODY_CRON_FIRE => {
            // The fire webhook answers with its own `{"error": ...}` body, not `detail`.
            if body
                .get("job_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .is_empty()
            {
                return Err(WriteError::FireMissingJobId);
            }
        }
        BODY_PLUGIN_INSTALL => {
            let identifier = body
                .get("identifier")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let catalog = body
                .get("catalog_name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if identifier.trim().is_empty() && catalog.trim().is_empty() {
                return Err(WriteError::BadRequest {
                    detail: DETAIL_PLUGIN_IDENTIFIER.to_string(),
                });
            }
        }
        BODY_SKILL_CREATE => {
            required_text(body, "name", DETAIL_SKILL_NAME_CONTENT)?;
            required_text(body, "content", DETAIL_SKILL_NAME_CONTENT)?;
        }
        BODY_SKILL_INSTALL => {
            required_text(body, "identifier", DETAIL_SKILL_IDENTIFIER)?;
        }
        BODY_SKILL_LOCK => {
            required_text(body, "name", DETAIL_SKILL_NAME_CONTENT)?;
        }
        BODY_MESSAGING_PLATFORM => {
            // The id arrives as a path template; an empty capture is a client error.
            if param(params, "platform_id").is_empty() {
                return Err(WriteError::BadRequest {
                    detail: DETAIL_PLATFORM_ID.to_string(),
                });
            }
        }
        BODY_TELEGRAM_START => {
            // `bot_name` defaults to "Hermes Agent" in the handler; no refusal path.
        }
        BODY_PLUGIN_NAMED | BODY_PLUGIN_PROVIDERS => {}
        _ => {}
    }
    Ok(())
}

fn route_refusal_status(refusal: &str) -> u16 {
    MUTATION_REFUSAL_STATUS
        .iter()
        .find(|(reason, _)| *reason == refusal)
        .map(|(_, status)| *status)
        .unwrap_or(409)
}

// --------------------------------------------------------------------------- #
// Pure decisions
// --------------------------------------------------------------------------- #

/// Decide one write verdict. The order is load-bearing and mirrors the Python request
/// lifecycle: route → surface gate → authorization → profile binding → body validation →
/// target/idempotency → success. Every failure is a typed refusal (fail closed).
pub fn decide(facts: &WriteFacts, request: &WriteRequest) -> Result<WriteVerdict, WriteError> {
    let (route, params) =
        match_route(&request.method, &request.path).ok_or_else(|| WriteError::NotFound {
            detail: format!("No such API endpoint: {} {}", request.method, request.path),
        })?;

    if !facts.auth.surface_enabled {
        return Err(WriteError::NotFound {
            detail: DETAIL_SURFACE_DISABLED.to_string(),
        });
    }

    if !facts.auth.authorized(route.auth) {
        return Err(if route.error_body == ERROR_ERROR {
            WriteError::FireInvalidToken
        } else {
            WriteError::Unauthorized {
                detail: DETAIL_UNAUTHORIZED.to_string(),
            }
        });
    }

    let resolved = facts.profile.resolved();
    if route.profile == PROFILE_EXPLICIT && resolved.is_empty() && facts.profile.multiplex {
        return Err(WriteError::BadRequest {
            detail: format!("{}{}", route.path, DETAIL_PROFILE_UNBOUND),
        });
    }
    if !resolved.is_empty() && !facts.profile.known.iter().any(|name| name == &resolved) {
        return Err(WriteError::NotFound {
            detail: format!("Profile '{}' does not exist.", resolved),
        });
    }

    validate_body(route, request, facts, &params)?;

    let target = &facts.target;
    if !target.refusal.is_empty() {
        let is_session_delete = route.id == "session_delete";
        let absent = is_session_delete && !target.exists && target.refusal == "not_found";
        if !absent {
            let status = route_refusal_status(&target.refusal);
            return Err(match status {
                401 => WriteError::Unauthorized {
                    detail: target.refusal.clone(),
                },
                403 => WriteError::Forbidden {
                    detail: target.refusal.clone(),
                },
                404 => WriteError::NotFound {
                    detail: target.refusal.clone(),
                },
                400 => WriteError::BadRequest {
                    detail: target.refusal.clone(),
                },
                _ => WriteError::Conflict {
                    detail: target.refusal.clone(),
                },
            });
        }
    }

    let needs_target = matches!(
        route.body,
        BODY_CRON_UPDATE | BODY_CRON_TARGET | BODY_SKILL_LOCK
    );
    if needs_target && !target.exists {
        return Err(WriteError::NotFound {
            detail: if route.body == BODY_SKILL_LOCK {
                format!("'{}'{}", param(&params, "name"), DETAIL_SKILL_NOT_FOUND)
            } else {
                DETAIL_CRON_JOB_NOT_FOUND.to_string()
            },
        });
    }

    match route.idempotency {
        IDEM_ALREADY_ABSENT if !target.exists => {
            Ok(WriteVerdict::AlreadyAbsent(AlreadyAbsentVerdict {
                ok: true,
                already_absent: true,
            }))
        }
        IDEM_MUTATION_IDENTITY => Ok(WriteVerdict::Mutation(MutationVerdict {
            ok: true,
            revision: target.revision + 1,
            generation: target.generation,
        })),
        IDEM_GONE_OK if !target.exists => Ok(WriteVerdict::CronFireGone(CronFireGoneVerdict {
            status: "gone".to_string(),
            // The fire webhook carries `job_id` in its body, not in a path template.
            job_id: {
                let from_path = param(&params, "job_id");
                if from_path.is_empty() {
                    s(&request.body, "job_id")
                } else {
                    from_path.to_string()
                }
            },
        })),
        _ => match route.id {
            "session_bulk_delete" => {
                let deleted = target.revision.max(0);
                let skipped = strings_of(&request.body, "skipped_active");
                Ok(WriteVerdict::BulkDelete(BulkDeleteVerdict {
                    ok: true,
                    deleted,
                    skipped_active: skipped,
                }))
            }
            "telegram_onboarding_start" => {
                let name = request
                    .body
                    .get("bot_name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                let name = if name.is_empty() {
                    "Hermes Agent".to_string()
                } else {
                    name
                };
                Ok(WriteVerdict::TelegramStart(TelegramStartVerdict {
                    ok: true,
                    bot_name: name,
                }))
            }
            _ => Ok(WriteVerdict::Ok(WriteOkVerdict { ok: true })),
        },
    }
}

/// One-call form for a listener: HTTP status plus the ready-to-send JSON body.
pub fn dispatch(facts: &WriteFacts, request: &WriteRequest) -> WriteResponse {
    match decide(facts, request) {
        Ok(verdict) => WriteResponse {
            status: 200,
            body: verdict.to_value(),
        },
        Err(error) => WriteResponse {
            status: error.status(),
            body: error.to_body(),
        },
    }
}

// --------------------------------------------------------------------------- #
// Unit tests (pure: no fixture, no I/O)
// --------------------------------------------------------------------------- #

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> WriteFacts {
        let raw = json!({
            "auth": {"session_token": true, "surface_enabled": true},
            "profile": {"known": ["default"]},
            "target": {"exists": true, "revision": 3, "generation": 1}
        });
        WriteFacts::from_value(&raw)
    }

    #[test]
    fn session_token_authorizes_but_gate_needs_a_session() {
        let mut f = facts();
        assert!(f.auth.authorized(AUTH_SESSION));
        f.auth.session_token = false;
        f.auth.auth_gate = true;
        assert!(!f.auth.authorized(AUTH_SESSION));
        f.auth.gate_session = true;
        assert!(f.auth.authorized(AUTH_SESSION_EXPLICIT));
    }

    #[test]
    fn native_principal_bypasses_the_token() {
        let mut f = facts();
        f.auth.session_token = false;
        f.auth.native_principal = true;
        assert!(f.auth.authorized(AUTH_SESSION));
    }

    #[test]
    fn fire_path_needs_its_own_grant() {
        let mut f = facts();
        assert!(!f.auth.authorized(AUTH_CRON_FIRE_JWT));
        f.auth.fire_jwt_valid = true;
        assert!(f.auth.authorized(AUTH_CRON_FIRE_JWT));
    }

    #[test]
    fn destructive_fails_closed_on_unbound_multiplexed_profile() {
        let mut f = facts();
        f.profile.multiplex = true;
        let req = WriteRequest::new("POST", "/api/sessions/bulk-delete", json!({"ids": ["a"]}));
        let err = decide(&f, &req).unwrap_err();
        assert_eq!(err.status(), 400);
        f.profile.query = "default".to_string();
        assert!(decide(&f, &req).is_ok());
    }

    #[test]
    fn redacted_preview_shapes_are_refused() {
        assert!(is_redacted_credential_preview("***"));
        assert!(is_redacted_credential_preview("«redacted:sk-abc»"));
        assert!(is_redacted_credential_preview("sk-p...7890"));
        assert!(!is_redacted_credential_preview("sk-live-abcdefgh"));
    }

    #[test]
    fn mask_value_detection_matches_the_python_shapes() {
        assert!(is_redacted_credential_value("sk-pro...WXYZ"));
        assert!(is_redacted_credential_value("[REDACTED]"));
        assert!(is_redacted_credential_value("Bearer ***"));
        assert!(!is_redacted_credential_value("${OPENAI_API_KEY}"));
        assert!(!is_redacted_credential_value("sk-live-abcdefgh"));
    }

    #[test]
    fn cron_updates_refuse_internal_fields() {
        let f = facts();
        let req = WriteRequest::new(
            "PUT",
            "/api/cron/jobs/j-1",
            json!({"updates": {"next_run_at": 1, "name": "x"}}),
        );
        let err = decide(&f, &req).unwrap_err();
        assert_eq!(err.status(), 400);
        assert!(err.detail().ends_with("next_run_at"));
    }

    #[test]
    fn idempotent_delete_and_gone_are_distinct() {
        let mut f = facts();
        f.target.exists = false;
        let del = WriteRequest::new(
            "DELETE",
            "/api/sessions/s-1",
            json!({"request_id": "r1", "expected_revision": 3}),
        );
        assert_eq!(
            decide(&f, &del).unwrap().to_value(),
            json!({"ok": true, "already_absent": true})
        );
        let mut ff = facts();
        ff.auth.session_token = false;
        ff.auth.fire_jwt_valid = true;
        ff.target.exists = false;
        let fire = WriteRequest::new("POST", "/api/cron/fire", json!({"job_id": "j-1"}));
        assert_eq!(
            decide(&ff, &fire).unwrap().to_value(),
            json!({"status": "gone", "job_id": "j-1"})
        );
    }

    #[test]
    fn unknown_and_disabled_routes_refuse() {
        let f = facts();
        let unknown = WriteRequest::new("POST", "/api/nope", json!({}));
        assert_eq!(decide(&f, &unknown).unwrap_err().status(), 404);
        let mut off = facts();
        off.auth.surface_enabled = false;
        let req = WriteRequest::new("PUT", "/api/config", json!({"config": {}}));
        assert_eq!(decide(&off, &req).unwrap_err().status(), 404);
    }
}
