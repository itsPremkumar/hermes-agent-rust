//! Pure decision cores for the REST GET endpoints the Desktop renderer fetches at boot.
//!
//! Scope: the four read-only dashboard/gateway routes named in
//! `website/docs/developer-guide/rust-desktop-wiring.md` Ã‚Â§3.2 plus the one real, cheap
//! health probe found in the router tree. Every value is injected: this module opens no
//! socket, reads no clock, environment, config file, profile home or `state.db`, and owns
//! no HTTP server. A listener parses a request into [`RestRequest`], injects [`RestFacts`],
//! and calls [`decide`] / [`dispatch`].
//!
//! Real wire shapes mirrored here (all citations are source-of-truth lines, not guesses):
//!
//! * `GET /api/config` Ã¢â‚¬â€ `hermes_cli/web_routers/config_env.py:82-93` (effective config,
//!   `include_defaults` selects `load_config()` vs `read_raw_config()`, internal `_` keys
//!   stripped), `hermes_cli/web_server_config.py:422-434` (`model` dict flattened to a
//!   string plus `model_context_length`). Secret-shaped leaves are structurally masked with
//!   the predicates from `hermes_cli/config.py:2726-2748`,
//!   `hermes_cli/config_secret_display.py:9-37` and `agent/redact.py:931-939`. The secret
//!   key predicate and depth cap are reused from [`crate::gateway_boot`]; the mask itself is
//!   mirrored here because the Python regex strips C1/zero-width bytes that Rust's
//!   `char::is_control` does not.
//! * `GET /api/config/defaults` Ã¢â‚¬â€ `config_env.py:96-98` returns `DEFAULT_CONFIG`. This core
//!   projects the **Desktop form subset** ([`DESKTOP_DEFAULT_SECTIONS`]) in a fixed order;
//!   the subset is a subset of the real `DEFAULT_CONFIG` top-level keys (asserted by the
//!   fixture generator).
//! * `GET /api/sessions` (sidebar read) Ã¢â‚¬â€ the canonical lightweight row shape is
//!   `tui_gateway/methods_session.py:98-111` (`_session_row_summary`) +
//!   `:140-145` (`_listing_rows`) + `:440-458` (`session.list`: `title`, `include_hidden`,
//!   `limit`); the source deny-list is `persistence/conversation/sessions.py:131`. This is
//!   the `{sessions:[...]}` body Rust can honestly serve; the SQLite-backed REST variant in
//!   `hermes_cli/web_routers/sessions.py:205-268` additionally needs `total`/`storage` from
//!   a live store and is deliberately NOT fabricated here.
//! * `GET /api/profiles` Ã¢â‚¬â€ `hermes_cli/web_routers/profiles.py:84-102` (`_profile_to_dict`)
//!   and `:748-762` (`{"profiles": [...]}`).
//! * `GET /api/health` Ã¢â‚¬â€ `hermes_cli/web_routers/status.py:123-134`: the only real,
//!   unauthenticated liveness route with a cheap wire shape. `/api/status` also exists
//!   (`:558`) but is a machine-level rollup over many live facts; it is not mirrored here.
//!
//! # Deliberately PARTIAL (documented, never faked)
//!
//! * No auth/grant check, no `?profile=` resolution and no HTTP server. A listener must
//!   bind the profile scope and enforce the native HTTP ticket before calling this core.
//! * `include_defaults` merging is a plain recursive overlay of injected objects; no YAML,
//!   `${VAR}` expansion or managed overlay runs here.
//! * Typed errors are REST-shaped (`404`/`400` + `{"detail": ...}`), not JSON-RPC codes;
//!   [`crate::gateway_boot::BootError`] carries `-32601`/`-32602` and cannot express them.
//! * Non-GET methods share the `NotFound` refusal: there is no `405` variant yet.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::gateway_boot::is_secret_config_key;
use crate::gateway_state::DENIED_SOURCES;

// --------------------------------------------------------------------------- #
// Paths, defaults and request
// --------------------------------------------------------------------------- #

pub const PATH_CONFIG: &str = "/api/config";
pub const PATH_CONFIG_DEFAULTS: &str = "/api/config/defaults";
pub const PATH_SESSIONS: &str = "/api/sessions";
pub const PATH_PROFILES: &str = "/api/profiles";
pub const PATH_HEALTH: &str = "/api/health";
pub const PATH_STATUS: &str = "/api/status";

/// Top-level `DEFAULT_CONFIG` sections the Desktop config forms/composer actually read
/// (`use-hermes-config.ts:80-176`, `voice-prefs.ts:83-167`, `settings/index.tsx:243`).
/// Declared in sorted order so the projected object is byte-stable regardless of the
/// insertion order of the injected defaults.
pub const DESKTOP_DEFAULT_SECTIONS: &[&str] = &[
    "agent",
    "approvals",
    "desktop",
    "display",
    "model",
    "personalities",
    "stt",
    "terminal",
    "tts",
    "voice",
];

/// One parsed REST request. The caller owns URL decoding and ticket checks; `query` is a
/// JSON object of already-decoded parameter values (strings, numbers or booleans).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RestRequest {
    #[serde(default)]
    pub method: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub query: Value,
}

impl RestRequest {
    pub fn from_value(raw: &Value) -> Self {
        let method = s(raw, "method").to_ascii_uppercase();
        Self {
            method: if method.is_empty() {
                "GET".to_string()
            } else {
                method
            },
            path: s(raw, "path"),
            query: value_or_null(raw, "query"),
        }
    }

    pub fn new(method: &str, path: &str, query: Value) -> Self {
        Self {
            method: if method.is_empty() {
                "GET".to_string()
            } else {
                method.to_ascii_uppercase()
            },
            path: path.to_string(),
            query,
        }
    }

    fn query_bool(&self, key: &str, default: bool) -> Result<bool, RestError> {
        let Some(raw) = self.query.get(key) else {
            return Ok(default);
        };
        match raw {
            Value::Bool(value) => Ok(*value),
            Value::Number(number) if number.as_i64() == Some(0) => Ok(false),
            Value::Number(number) if number.as_i64() == Some(1) => Ok(true),
            Value::String(text) => match text.trim().to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" | "on" => Ok(true),
                "false" | "0" | "no" | "off" => Ok(false),
                _ => Err(RestError::BadRequest {
                    detail: format!("{key} must be a boolean"),
                }),
            },
            _ => Err(RestError::BadRequest {
                detail: format!("{key} must be a boolean"),
            }),
        }
    }

    fn query_i64(&self, key: &str, default: i64) -> Result<i64, RestError> {
        let Some(raw) = self.query.get(key) else {
            return Ok(default);
        };
        match raw {
            Value::Number(number) => number.as_i64().ok_or_else(|| RestError::BadRequest {
                detail: format!("{key} must be an integer"),
            }),
            Value::String(text) => text
                .trim()
                .parse::<i64>()
                .map_err(|_| RestError::BadRequest {
                    detail: format!("{key} must be an integer"),
                }),
            _ => Err(RestError::BadRequest {
                detail: format!("{key} must be an integer"),
            }),
        }
    }

    fn query_string(&self, key: &str) -> String {
        self.query
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string()
    }
}

// --------------------------------------------------------------------------- #
// Small, Python-defaulted value helpers (no panicking parse on a live path)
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

fn f64v(raw: &Value, key: &str) -> f64 {
    raw.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

fn opt_s(raw: &Value, key: &str) -> Option<String> {
    raw.get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn opt_i64(raw: &Value, key: &str) -> Option<i64> {
    raw.get(key)
        .and_then(Value::as_i64)
        .or_else(|| raw.get(key).and_then(Value::as_u64).map(|n| n as i64))
}

fn value_or_null(raw: &Value, key: &str) -> Value {
    raw.get(key).cloned().unwrap_or(Value::Null)
}

// --------------------------------------------------------------------------- #
// Typed facts (all caller-injected, Python-equivalent defaults)
// --------------------------------------------------------------------------- #

/// Raw saved config plus the defaults document used for the effective merge.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RestConfigFacts {
    #[serde(default)]
    pub config: Value,
    #[serde(default)]
    pub defaults: Value,
}

impl RestConfigFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            config: value_or_null(raw, "config"),
            defaults: value_or_null(raw, "defaults"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RestDefaultsFacts {
    #[serde(default)]
    pub defaults: Value,
}

impl RestDefaultsFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            defaults: value_or_null(raw, "defaults"),
        }
    }
}

/// One injected sidebar session row. The first fields are the wire projection; the
/// trailing fields are filtering inputs and never appear on the wire.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RestSessionRowFact {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub resolved_id: Option<String>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub preview: String,
    #[serde(default)]
    pub started_at: f64,
    #[serde(default)]
    pub message_count: i64,
    #[serde(default)]
    pub source: String,
    #[serde(default, rename = "_lineage_root_id")]
    pub lineage_root_id: Option<String>,
    #[serde(default)]
    pub live_message_count: Option<i64>,
    #[serde(skip)]
    pub last_active: f64,
    #[serde(skip)]
    pub hidden: bool,
    #[serde(skip)]
    pub archived: bool,
    #[serde(skip)]
    pub closed: bool,
}

impl RestSessionRowFact {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            id: s(raw, "id"),
            resolved_id: opt_s(raw, "resolved_id"),
            title: s(raw, "title"),
            preview: s(raw, "preview"),
            started_at: f64v(raw, "started_at"),
            message_count: i64v(raw, "message_count"),
            source: s(raw, "source"),
            lineage_root_id: opt_s(raw, "_lineage_root_id"),
            live_message_count: opt_i64(raw, "live_message_count"),
            last_active: f64v(raw, "last_active"),
            hidden: b(raw, "hidden"),
            archived: b(raw, "archived"),
            closed: b(raw, "closed"),
        }
    }

    fn recency(&self) -> f64 {
        if self.last_active != 0.0 {
            self.last_active
        } else {
            self.started_at
        }
    }

    /// `_session_row_summary`: fixed key order, optional `resolved_id` and an open
    /// `live_message_count` contribution (omitted by the bulk listing).
    fn to_wire(&self, include_live: bool) -> Value {
        let mut out = Map::new();
        out.insert("id".to_string(), json!(self.id));
        if let Some(resolved) = &self.resolved_id {
            out.insert("resolved_id".to_string(), json!(resolved));
        }
        out.insert("title".to_string(), json!(self.title));
        out.insert("preview".to_string(), json!(self.preview));
        out.insert("started_at".to_string(), json!(self.started_at));
        out.insert("message_count".to_string(), json!(self.message_count));
        out.insert("source".to_string(), json!(self.source));
        out.insert("_lineage_root_id".to_string(), json!(self.lineage_root_id));
        if include_live {
            if let Some(count) = self.live_message_count {
                out.insert("live_message_count".to_string(), json!(count));
            }
        }
        Value::Object(out)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RestSessionsFacts {
    #[serde(default)]
    pub rows: Vec<RestSessionRowFact>,
}

impl RestSessionsFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            rows: raw
                .get("rows")
                .and_then(Value::as_array)
                .map(|rows| rows.iter().map(RestSessionRowFact::from_value).collect())
                .unwrap_or_default(),
        }
    }
}

/// One roster row from `hermes_cli/web_routers/profiles.py::_profile_to_dict`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RestProfileRowFact {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub model: Value,
    #[serde(default)]
    pub provider: Value,
    #[serde(default)]
    pub has_env: bool,
    #[serde(default)]
    pub skill_count: i64,
    #[serde(default)]
    pub gateway_running: bool,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub description_auto: bool,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub bot_title: String,
    #[serde(default)]
    pub ui_meta: Value,
    #[serde(default)]
    pub distribution_name: Value,
    #[serde(default)]
    pub distribution_version: Value,
    #[serde(default)]
    pub distribution_source: Value,
    #[serde(default)]
    pub has_alias: bool,
}

impl RestProfileRowFact {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            name: s(raw, "name"),
            path: s(raw, "path"),
            is_default: b(raw, "is_default"),
            model: value_or_null(raw, "model"),
            provider: value_or_null(raw, "provider"),
            has_env: b(raw, "has_env"),
            skill_count: i64v(raw, "skill_count"),
            gateway_running: b(raw, "gateway_running"),
            description: s(raw, "description"),
            description_auto: b(raw, "description_auto"),
            display_name: s(raw, "display_name"),
            bot_title: s(raw, "bot_title"),
            ui_meta: value_or_null(raw, "ui_meta"),
            distribution_name: value_or_null(raw, "distribution_name"),
            distribution_version: value_or_null(raw, "distribution_version"),
            distribution_source: value_or_null(raw, "distribution_source"),
            has_alias: b(raw, "has_alias"),
        }
    }

    /// Field order is wire-visible; keep in lockstep with `_profile_to_dict`.
    fn to_wire(&self) -> Value {
        let mut out = Map::new();
        out.insert("name".to_string(), json!(self.name));
        out.insert("path".to_string(), json!(self.path));
        out.insert("is_default".to_string(), json!(self.is_default));
        out.insert("model".to_string(), self.model.clone());
        out.insert("provider".to_string(), self.provider.clone());
        out.insert("has_env".to_string(), json!(self.has_env));
        out.insert("skill_count".to_string(), json!(self.skill_count));
        out.insert("gateway_running".to_string(), json!(self.gateway_running));
        out.insert("description".to_string(), json!(self.description));
        out.insert("description_auto".to_string(), json!(self.description_auto));
        out.insert("display_name".to_string(), json!(self.display_name));
        out.insert("bot_title".to_string(), json!(self.bot_title));
        out.insert("ui_meta".to_string(), self.ui_meta.clone());
        out.insert(
            "distribution_name".to_string(),
            self.distribution_name.clone(),
        );
        out.insert(
            "distribution_version".to_string(),
            self.distribution_version.clone(),
        );
        out.insert(
            "distribution_source".to_string(),
            self.distribution_source.clone(),
        );
        out.insert("has_alias".to_string(), json!(self.has_alias));
        Value::Object(out)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RestProfilesFacts {
    #[serde(default)]
    pub profiles: Vec<RestProfileRowFact>,
}

impl RestProfilesFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            profiles: raw
                .get("profiles")
                .and_then(Value::as_array)
                .map(|rows| rows.iter().map(RestProfileRowFact::from_value).collect())
                .unwrap_or_default(),
        }
    }
}

/// `get_health` injects the boot-time version record; `ok` is the handler's literal.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RestHealthFacts {
    #[serde(default)]
    pub version: String,
    #[serde(default, rename = "displayVersion")]
    pub display_version: String,
    #[serde(default)]
    pub commit: String,
    #[serde(default)]
    pub auth_required: bool,
}

impl RestHealthFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            version: s(raw, "version"),
            display_version: s(raw, "displayVersion"),
            commit: s(raw, "commit"),
            auth_required: b(raw, "auth_required"),
        }
    }
}

/// Machine-level liveness facts for `GET /api/status`, mirrored from the public status dict in
/// `hermes_cli/web_routers/status.py`. The listener injects only facts it actually owns; the core
/// never fabricates a "running" answer.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RestStatusFacts {
    #[serde(default)]
    pub version: String,
    #[serde(default, rename = "release_date")]
    pub release_date: String,
    #[serde(default, rename = "config_version")]
    pub config_version: i64,
    #[serde(default, rename = "latest_config_version")]
    pub latest_config_version: i64,
    #[serde(default, rename = "can_update_hermes")]
    pub can_update_hermes: bool,
    #[serde(default, rename = "gateway_running")]
    pub gateway_running: bool,
    #[serde(default, rename = "gateway_state")]
    pub gateway_state: String,
    #[serde(default, rename = "active_sessions")]
    pub active_sessions: i64,
    #[serde(default, rename = "active_agents")]
    pub active_agents: i64,
    #[serde(default, rename = "gateway_busy")]
    pub gateway_busy: bool,
    #[serde(default, rename = "gateway_drainable")]
    pub gateway_drainable: bool,
    #[serde(default, rename = "import_keep_host")]
    pub import_keep_host: i64,
    #[serde(default, rename = "auth_required")]
    pub auth_required: bool,
    #[serde(default, rename = "nous_session_valid")]
    pub nous_session_valid: bool,
}

impl RestStatusFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            version: s(raw, "version"),
            release_date: s(raw, "release_date"),
            config_version: i64v(raw, "config_version"),
            latest_config_version: i64v(raw, "latest_config_version"),
            can_update_hermes: b(raw, "can_update_hermes"),
            gateway_running: b(raw, "gateway_running"),
            gateway_state: s(raw, "gateway_state"),
            active_sessions: i64v(raw, "active_sessions"),
            active_agents: i64v(raw, "active_agents"),
            gateway_busy: b(raw, "gateway_busy"),
            gateway_drainable: b(raw, "gateway_drainable"),
            import_keep_host: i64v(raw, "import_keep_host"),
            auth_required: b(raw, "auth_required"),
            nous_session_valid: b(raw, "nous_session_valid"),
        }
    }
}

/// Every fact group a listener injects. Missing groups take Python-equivalent defaults.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RestFacts {
    #[serde(default)]
    pub config: RestConfigFacts,
    #[serde(default)]
    pub defaults: RestDefaultsFacts,
    #[serde(default)]
    pub sessions: RestSessionsFacts,
    #[serde(default)]
    pub profiles: RestProfilesFacts,
    #[serde(default)]
    pub health: RestHealthFacts,
    #[serde(default)]
    pub status: RestStatusFacts,
}

impl RestFacts {
    pub fn from_value(raw: &Value) -> Self {
        let group = |key: &str| raw.get(key).cloned().unwrap_or(Value::Null);
        Self {
            config: RestConfigFacts::from_value(&group("config")),
            defaults: RestDefaultsFacts::from_value(&group("defaults")),
            sessions: RestSessionsFacts::from_value(&group("sessions")),
            profiles: RestProfilesFacts::from_value(&group("profiles")),
            health: RestHealthFacts::from_value(&group("health")),
            status: RestStatusFacts::from_value(&group("status")),
        }
    }
}

// --------------------------------------------------------------------------- #
// Typed verdicts (Serialize; field order == the real wire body)
// --------------------------------------------------------------------------- #

/// REST `/api/config` returns the config object itself, not `{config: ...}`.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(transparent)]
pub struct RestConfigVerdict {
    pub config: Value,
}

/// REST `/api/config/defaults` returns the defaults object itself.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(transparent)]
pub struct RestDefaultsVerdict {
    pub defaults: Value,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct RestSessionsVerdict {
    pub sessions: Vec<Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct RestProfilesVerdict {
    pub profiles: Vec<Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct RestHealthVerdict {
    pub ok: bool,
    pub version: String,
    #[serde(rename = "displayVersion")]
    pub display_version: String,
    pub commit: String,
    pub auth_required: bool,
}

/// Wire body of `GET /api/status`: the liveness/auth subset, in the Python dict's key order.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct RestStatusVerdict {
    pub version: String,
    #[serde(rename = "release_date")]
    pub release_date: String,
    #[serde(rename = "config_version")]
    pub config_version: i64,
    #[serde(rename = "latest_config_version")]
    pub latest_config_version: i64,
    #[serde(rename = "can_update_hermes")]
    pub can_update_hermes: bool,
    #[serde(rename = "gateway_running")]
    pub gateway_running: bool,
    #[serde(rename = "gateway_state")]
    pub gateway_state: String,
    #[serde(rename = "active_sessions")]
    pub active_sessions: i64,
    #[serde(rename = "active_agents")]
    pub active_agents: i64,
    #[serde(rename = "gateway_busy")]
    pub gateway_busy: bool,
    #[serde(rename = "gateway_drainable")]
    pub gateway_drainable: bool,
    #[serde(rename = "import_keep_host")]
    pub import_keep_host: i64,
    #[serde(rename = "auth_required")]
    pub auth_required: bool,
    #[serde(rename = "nous_session_valid")]
    pub nous_session_valid: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum RestVerdict {
    Config(RestConfigVerdict),
    Defaults(RestDefaultsVerdict),
    Sessions(RestSessionsVerdict),
    Profiles(RestProfilesVerdict),
    Health(RestHealthVerdict),
    Status(RestStatusVerdict),
}

impl RestVerdict {
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

// --------------------------------------------------------------------------- #
// Typed errors and dispatch outcome
// --------------------------------------------------------------------------- #

/// A REST refusal. `BootError` in `gateway_boot` is JSON-RPC-shaped (`-32601/-32602`)
/// and has no HTTP status or `detail` body, so REST needs its own typed error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RestError {
    /// No GET handler for this path (or a non-GET method reached the table).
    NotFound { detail: String },
    /// A query parameter is malformed / out of range.
    BadRequest { detail: String },
}

impl RestError {
    pub fn status(&self) -> u16 {
        match self {
            Self::NotFound { .. } => 404,
            Self::BadRequest { .. } => 400,
        }
    }

    pub fn detail(&self) -> &str {
        match self {
            Self::NotFound { detail } | Self::BadRequest { detail } => detail,
        }
    }

    /// FastAPI's `HTTPException(status_code, detail=...)` body.
    pub fn to_body(&self) -> Value {
        json!({"detail": self.detail()})
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RestResponse {
    pub status: u16,
    pub body: Value,
}

// --------------------------------------------------------------------------- #
// Pure decisions
// --------------------------------------------------------------------------- #

/// Python `_deep_merge`: dicts merge recursively, every other value is replaced.
fn deep_merge(base: &Value, overlay: &Value) -> Value {
    match (base, overlay) {
        (Value::Object(left), Value::Object(right)) => {
            let mut out = left.clone();
            for (key, value) in right {
                let merged = match out.get(key) {
                    Some(old) => deep_merge(old, value),
                    None => value.clone(),
                };
                out.insert(key.clone(), merged);
            }
            Value::Object(out)
        }
        _ => overlay.clone(),
    }
}

/// `web_server_config._normalize_config_for_web`: flatten a dict-form `model` and add the
/// top-level `model_context_length` (0 for the string form).
fn normalize_config(raw: &Value) -> Value {
    let mut out = match raw.as_object() {
        Some(object) => object.clone(),
        None => return raw.clone(),
    };
    let model_context_length = match out.get("model") {
        Some(Value::Object(model)) => {
            let length = model
                .get("context_length")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let name = model
                .get("default")
                .and_then(Value::as_str)
                .or_else(|| model.get("name").and_then(Value::as_str))
                .unwrap_or_default();
            out.insert("model".to_string(), json!(name));
            length
        }
        _ => 0,
    };
    out.insert(
        "model_context_length".to_string(),
        json!(model_context_length),
    );
    Value::Object(out)
}

fn is_env_placeholder(text: &str) -> bool {
    let Some(body) = text
        .strip_prefix("${")
        .and_then(|rest| rest.strip_suffix('}'))
    else {
        return false;
    };
    let mut chars = body.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `agent/redact.py:931-939`: strip display controls (including C1 and zero-width bytes),
/// shorter-than-floor -> `***`, otherwise first 4 / last 4; empty -> empty.
fn mask_secret_rest(value: &str) -> String {
    let stripped: String = value
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(
                    *c as u32,
                    0x200b..=0x200f | 0x202a..=0x202e | 0x2060..=0x2064
                )
        })
        .collect();
    let chars: Vec<char> = stripped.chars().collect();
    if chars.is_empty() {
        return String::new();
    }
    if chars.len() < 12 {
        return "***".to_string();
    }
    let tail: String = chars[chars.len() - 4..].iter().collect();
    let head: String = chars[..4].iter().collect();
    format!("{head}...{tail}")
}

fn maskable_text(value: &Value) -> String {
    match value {
        Value::Bool(_) | Value::Null => String::new(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => text.clone(),
        _ => String::new(),
    }
}

/// `hermes_cli/config_secret_display.py:20-37` with the shared secret-key predicate.
fn redact_value(value: &Value, depth: usize) -> Value {
    if depth > 20 {
        return value.clone();
    }
    match value {
        Value::Object(object) => {
            let mut out = Map::new();
            for (key, child) in object {
                let text = maskable_text(child);
                if is_secret_config_key(key) && !text.is_empty() && !is_env_placeholder(&text) {
                    out.insert(key.clone(), Value::String(mask_secret_rest(&text)));
                } else {
                    out.insert(key.clone(), redact_value(child, depth + 1));
                }
            }
            Value::Object(out)
        }
        Value::Array(values) => Value::Array(
            values
                .iter()
                .map(|item| redact_value(item, depth + 1))
                .collect(),
        ),
        _ => value.clone(),
    }
}

fn config_get(facts: &RestFacts, request: &RestRequest) -> Result<RestVerdict, RestError> {
    let include_defaults = request.query_bool("include_defaults", true)?;
    let effective = if include_defaults {
        deep_merge(&facts.config.defaults, &facts.config.config)
    } else {
        facts.config.config.clone()
    };
    let normalized = normalize_config(&effective);
    let mut visible = Map::new();
    if let Some(object) = normalized.as_object() {
        for (key, value) in object {
            if !key.starts_with('_') {
                visible.insert(key.clone(), value.clone());
            }
        }
    }
    // Redact the WHOLE object: the key names are the secret predicate's input, so
    // redacting each value in isolation would silently leak top-level `api_key`.
    let config = redact_value(&Value::Object(visible), 0);
    Ok(RestVerdict::Config(RestConfigVerdict { config }))
}

fn config_defaults(facts: &RestFacts, _request: &RestRequest) -> Result<RestVerdict, RestError> {
    let mut out = Map::new();
    for key in DESKTOP_DEFAULT_SECTIONS {
        if let Some(value) = facts.defaults.defaults.get(*key) {
            out.insert((*key).to_string(), value.clone());
        }
    }
    Ok(RestVerdict::Defaults(RestDefaultsVerdict {
        defaults: Value::Object(out),
    }))
}

fn denied_source(source: &str) -> bool {
    DENIED_SOURCES.contains(&source.trim().to_ascii_lowercase().as_str())
}

fn sessions_list(facts: &RestFacts, request: &RestRequest) -> Result<RestVerdict, RestError> {
    let title = request.query_string("title");
    let limit = request.query_i64("limit", 200)?;
    if limit < 0 {
        return Err(RestError::BadRequest {
            detail: "limit must be >= 0".to_string(),
        });
    }
    let include_hidden = request.query_bool("include_hidden", false)?;
    let include_subagents = request.query_bool("include_subagents", false)?;

    let sessions = if !title.is_empty() {
        // `_session_list_by_title`: exact title, hidden rows resolve, archived/denied do
        // not; lineages resolve to the injected tip (`resolved_id`). Window-free.
        facts
            .sessions
            .rows
            .iter()
            .find(|row| {
                row.title == title && !row.archived && !row.closed && !denied_source(&row.source)
            })
            .map(|row| vec![row.to_wire(true)])
            .unwrap_or_default()
    } else {
        let mut kept: Vec<&RestSessionRowFact> = facts
            .sessions
            .rows
            .iter()
            .filter(|row| {
                if denied_source(&row.source) && !include_subagents {
                    return false;
                }
                if !include_hidden && (row.hidden || row.archived) {
                    return false;
                }
                !row.closed
            })
            .collect();
        // Stable sort: equal recency keys keep the injected order, like Python's list.sort.
        kept.sort_by(|left, right| {
            right
                .recency()
                .partial_cmp(&left.recency())
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        kept.truncate(limit as usize);
        kept.iter().map(|row| row.to_wire(false)).collect()
    };
    Ok(RestVerdict::Sessions(RestSessionsVerdict { sessions }))
}

fn profiles_list(facts: &RestFacts, _request: &RestRequest) -> Result<RestVerdict, RestError> {
    Ok(RestVerdict::Profiles(RestProfilesVerdict {
        profiles: facts
            .profiles
            .profiles
            .iter()
            .map(RestProfileRowFact::to_wire)
            .collect(),
    }))
}

fn health(facts: &RestFacts, _request: &RestRequest) -> Result<RestVerdict, RestError> {
    Ok(RestVerdict::Health(RestHealthVerdict {
        ok: true,
        version: facts.health.version.clone(),
        display_version: facts.health.display_version.clone(),
        commit: facts.health.commit.clone(),
        auth_required: facts.health.auth_required,
    }))
}

/// Liveness projection. Every value is injected by the listener; the core never claims a
/// gateway is running just because it was asked.
fn status(facts: &RestFacts, _request: &RestRequest) -> Result<RestVerdict, RestError> {
    let f = &facts.status;
    Ok(RestVerdict::Status(RestStatusVerdict {
        version: f.version.clone(),
        release_date: f.release_date.clone(),
        config_version: f.config_version,
        latest_config_version: f.latest_config_version,
        can_update_hermes: f.can_update_hermes,
        gateway_running: f.gateway_running,
        gateway_state: f.gateway_state.clone(),
        active_sessions: f.active_sessions,
        active_agents: f.active_agents,
        gateway_busy: f.gateway_busy,
        gateway_drainable: f.gateway_drainable,
        import_keep_host: f.import_keep_host,
        auth_required: f.auth_required,
        nous_session_valid: f.nous_session_valid,
    }))
}

// --------------------------------------------------------------------------- #
// Path -> handler table and dispatch
// --------------------------------------------------------------------------- #

type Handler = fn(&RestFacts, &RestRequest) -> Result<RestVerdict, RestError>;

const REST_GET_HANDLERS: &[(&str, Handler)] = &[
    (PATH_CONFIG, config_get),
    (PATH_CONFIG_DEFAULTS, config_defaults),
    (PATH_SESSIONS, sessions_list),
    (PATH_PROFILES, profiles_list),
    (PATH_HEALTH, health),
    (PATH_STATUS, status),
];

/// All routed GET paths in table order; a listener can gate its REST surface on this list.
pub fn rest_paths() -> Vec<&'static str> {
    REST_GET_HANDLERS.iter().map(|(path, _)| *path).collect()
}

/// Decide one REST GET verdict. Anything outside the table (including a non-GET method)
/// is a typed `NotFound` Ã¢â‚¬â€ never a fabricated empty result.
pub fn decide(facts: &RestFacts, request: &RestRequest) -> Result<RestVerdict, RestError> {
    if request.method != "GET" {
        return Err(RestError::NotFound {
            detail: format!("No such API endpoint: {} {}", request.method, request.path),
        });
    }
    let handler = REST_GET_HANDLERS
        .iter()
        .find(|(path, _)| *path == request.path)
        .map(|(_, handler)| *handler);
    let Some(handler) = handler else {
        return Err(RestError::NotFound {
            detail: format!("No such API endpoint: {}", request.path),
        });
    };
    handler(facts, request)
}

/// One-call form for a listener: HTTP status plus the ready-to-send JSON body.
pub fn dispatch(facts: &RestFacts, request: &RestRequest) -> RestResponse {
    match decide(facts, request) {
        Ok(verdict) => RestResponse {
            status: 200,
            body: verdict.to_value(),
        },
        Err(error) => RestResponse {
            status: error.status(),
            body: error.to_body(),
        },
    }
}
