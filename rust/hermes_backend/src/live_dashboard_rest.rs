#![deny(warnings)]
#![forbid(unsafe_code)]

// Live REST write surface for the dashboard (settings, uploads/files, cron, MCP).
//
// This is the thin orchestration sibling of `gateway_dashboard`: that module is the pure
// write decision core (route -> surface -> auth -> profile -> body -> target -> verdict) and
// this module owns NO new decision logic for those steps. Every route in the table below is
// a real write route copied from the generated `dashboard_routes.rs` catalog; nothing is
// invented here and the parity test at the bottom re-checks that against the contract crate.
//
// The lifecycle is deliberately fixed and table driven:
//   route lookup (exact method + path; same path with a wrong method is a 405)
//   -> injected auth decision closure (the tier comes from `gateway_dashboard`)
//   -> bound-profile check (a foreign or unbound target is a 403, never a silent default)
//   -> `gateway_dashboard::dispatch` for catalog routes the core already owns
//   -> local shape validation for the catalog routes the core does not own
//   -> injected host seam for the real write (config / file / cron / MCP)
//   -> typed status + JSON body.
//
// Fail-closed rules: no seam is ever faked; an absent seam is a 501, and an absent seam on a
// secret-shaped write is a 403. Seam errors are fixed reason codes, never host strings, so a
// credential or a filesystem path can never be echoed through a refusal. Every value returned
// by a seam is passed through a key-based mask before it reaches the wire.
//
// Host ownership (deliberately NOT here): reading the request bytes, verifying tokens,
// resolving the bound profile home, opening files, spawning cron, touching MCP servers and
// binding the profile secret scope. The parent wires this module into the REST handler and
// injects all four seams.

use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::gateway_config_writes::is_secret_config_key;
use crate::gateway_dashboard::{
    AUTH_SESSION, DETAIL_CONFIG_SHAPE, DETAIL_REDACTED_WRITE, DETAIL_UNAUTHORIZED, WriteAuthFacts,
    WriteFacts, WriteProfileFacts, WriteRequest, WriteTargetFacts, dispatch as dashboard_dispatch,
    match_route as dashboard_match_route,
};

// Fixed refusal details. None of them contains a method, path, profile name or submitted
// value: the caller gets a reason code, never a reflection of its own input.
pub const DETAIL_NOT_FOUND: &str = "No such API endpoint";
pub const DETAIL_METHOD: &str = "Method Not Allowed";
pub const DETAIL_PROFILE_MISMATCH: &str = "Profile binding mismatch";
pub const DETAIL_PROFILE_UNBOUND: &str = "Profile binding required";
pub const DETAIL_NO_SEAM: &str = "write route not implemented by this backend";
pub const DETAIL_SECRET_NO_SEAM: &str = "secret writes are unavailable on this backend";
pub const DETAIL_FILE_TARGET: &str = "path is required";
pub const DETAIL_CRON_BLUEPRINT: &str = "blueprint is required";
pub const DETAIL_MCP_NAME: &str = "name is required";
pub const SECRET_MASK: &str = "***";

// Which injected seam performs the real write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeamKind {
    ConfigWrite,
    FileWrite,
    CronAdd,
    McpRegister,
}

// Which body gate runs before the seam. `Core` delegates to `gateway_dashboard::dispatch`;
// the other kinds cover write routes the pure core does not enumerate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyKind {
    Core,
    ConfigObject,
    FileTarget,
    CronBlueprint,
    McpRegister,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestRouteDef {
    pub id: &'static str,
    pub method: &'static str,
    pub path: &'static str,
    pub seam: SeamKind,
    pub body: BodyKind,
    pub auth: &'static str,
}

// Representative dashboard write routes, in stable declaration order. Each (method, path)
// pair is lifted verbatim from `hermes_contracts::dashboard_routes::DASHBOARD_ROUTES`.
pub static REST_ROUTES: &[RestRouteDef] = &[
    RestRouteDef {
        id: "config_set",
        method: "PUT",
        path: "/api/config",
        seam: SeamKind::ConfigWrite,
        body: BodyKind::Core,
        auth: AUTH_SESSION,
    },
    RestRouteDef {
        id: "config_raw_set",
        method: "PUT",
        path: "/api/config/raw",
        seam: SeamKind::ConfigWrite,
        body: BodyKind::ConfigObject,
        auth: AUTH_SESSION,
    },
    RestRouteDef {
        id: "config_env_set",
        method: "PUT",
        path: "/api/env",
        seam: SeamKind::ConfigWrite,
        body: BodyKind::Core,
        auth: AUTH_SESSION,
    },
    RestRouteDef {
        id: "config_env_unset",
        method: "DELETE",
        path: "/api/env",
        seam: SeamKind::ConfigWrite,
        body: BodyKind::Core,
        auth: AUTH_SESSION,
    },
    RestRouteDef {
        id: "upload_chat_image",
        method: "POST",
        path: "/api/chat/image-upload",
        seam: SeamKind::FileWrite,
        body: BodyKind::FileTarget,
        auth: AUTH_SESSION,
    },
    RestRouteDef {
        id: "delete_managed_file",
        method: "DELETE",
        path: "/api/files",
        seam: SeamKind::FileWrite,
        body: BodyKind::FileTarget,
        auth: AUTH_SESSION,
    },
    RestRouteDef {
        id: "create_managed_directory",
        method: "POST",
        path: "/api/files/mkdir",
        seam: SeamKind::FileWrite,
        body: BodyKind::FileTarget,
        auth: AUTH_SESSION,
    },
    RestRouteDef {
        id: "issue_file_ticket",
        method: "POST",
        path: "/api/files/ticket",
        seam: SeamKind::FileWrite,
        body: BodyKind::FileTarget,
        auth: AUTH_SESSION,
    },
    RestRouteDef {
        id: "upload_managed_file",
        method: "POST",
        path: "/api/files/upload",
        seam: SeamKind::FileWrite,
        body: BodyKind::FileTarget,
        auth: AUTH_SESSION,
    },
    RestRouteDef {
        id: "upload_managed_file_stream",
        method: "POST",
        path: "/api/files/upload-stream",
        seam: SeamKind::FileWrite,
        body: BodyKind::FileTarget,
        auth: AUTH_SESSION,
    },
    RestRouteDef {
        id: "fs_write_text",
        method: "POST",
        path: "/api/fs/write-text",
        seam: SeamKind::FileWrite,
        body: BodyKind::FileTarget,
        auth: AUTH_SESSION,
    },
    RestRouteDef {
        id: "instantiate_blueprint",
        method: "POST",
        path: "/api/cron/blueprints/instantiate",
        seam: SeamKind::CronAdd,
        body: BodyKind::CronBlueprint,
        auth: AUTH_SESSION,
    },
    RestRouteDef {
        id: "create_cron_job",
        method: "POST",
        path: "/api/cron/jobs",
        seam: SeamKind::CronAdd,
        body: BodyKind::Core,
        auth: AUTH_SESSION,
    },
    RestRouteDef {
        id: "install_mcp_catalog_entry",
        method: "POST",
        path: "/api/mcp/catalog/install",
        seam: SeamKind::McpRegister,
        body: BodyKind::McpRegister,
        auth: AUTH_SESSION,
    },
    RestRouteDef {
        id: "add_mcp_server",
        method: "POST",
        path: "/api/mcp/servers",
        seam: SeamKind::McpRegister,
        body: BodyKind::McpRegister,
        auth: AUTH_SESSION,
    },
    RestRouteDef {
        id: "replace_mcp_servers",
        method: "PUT",
        path: "/api/mcp/servers",
        seam: SeamKind::McpRegister,
        body: BodyKind::McpRegister,
        auth: AUTH_SESSION,
    },
];

// Injected by the listener. The argument is an auth tier spelled in the vocabulary of
// `gateway_dashboard` (AUTH_SESSION today); the closure owns token/principal verification.
pub type AuthDecision = Box<dyn Fn(&str) -> bool + Send + Sync>;

// One real write. The seam receives the already-validated body and the bound profile; it
// returns a value that is masked before it reaches the wire, or a fixed reason code.
pub type WriteSeam = Box<dyn Fn(&Value, &str) -> Result<Value, SeamError> + Send + Sync>;

// Fixed reason codes: no variant carries a host string, path or secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeamError {
    Invalid,
    Rejected,
    Conflict,
    Unavailable,
    Backend,
}

impl SeamError {
    pub fn status(self) -> u16 {
        match self {
            Self::Invalid => 400,
            Self::Rejected => 403,
            Self::Conflict => 409,
            Self::Unavailable => 503,
            Self::Backend => 500,
        }
    }

    pub fn detail(self) -> &'static str {
        match self {
            Self::Invalid => "write rejected: invalid request",
            Self::Rejected => "write rejected by backend policy",
            Self::Conflict => "write rejected: conflict",
            Self::Unavailable => "write backend unavailable",
            Self::Backend => "write backend error",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RestOutcome {
    pub status: u16,
    pub body: Value,
}

impl RestOutcome {
    fn refuse(status: u16, detail: &str) -> Self {
        Self {
            status,
            body: json!({"detail": detail}),
        }
    }

    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

pub struct DashboardRest {
    auth: AuthDecision,
    profile: String,
    config_write: Option<WriteSeam>,
    file_write: Option<WriteSeam>,
    cron_add: Option<WriteSeam>,
    mcp_register: Option<WriteSeam>,
}

impl DashboardRest {
    pub fn new(auth: AuthDecision, profile: &str) -> Self {
        Self {
            auth,
            profile: profile.to_string(),
            config_write: None,
            file_write: None,
            cron_add: None,
            mcp_register: None,
        }
    }

    pub fn with_config_write<F>(mut self, seam: F) -> Self
    where
        F: Fn(&Value, &str) -> Result<Value, SeamError> + Send + Sync + 'static,
    {
        self.config_write = Some(Box::new(seam));
        self
    }

    pub fn with_file_write<F>(mut self, seam: F) -> Self
    where
        F: Fn(&Value, &str) -> Result<Value, SeamError> + Send + Sync + 'static,
    {
        self.file_write = Some(Box::new(seam));
        self
    }

    pub fn with_cron_add<F>(mut self, seam: F) -> Self
    where
        F: Fn(&Value, &str) -> Result<Value, SeamError> + Send + Sync + 'static,
    {
        self.cron_add = Some(Box::new(seam));
        self
    }

    pub fn with_mcp_register<F>(mut self, seam: F) -> Self
    where
        F: Fn(&Value, &str) -> Result<Value, SeamError> + Send + Sync + 'static,
    {
        self.mcp_register = Some(Box::new(seam));
        self
    }

    pub fn bound_profile(&self) -> &str {
        &self.profile
    }

    pub fn route_defs() -> &'static [RestRouteDef] {
        REST_ROUTES
    }

    // The one entry point for the REST handler. `query` is the already-decoded query object.
    pub fn dispatch(&self, method: &str, path: &str, body: &Value, query: &Value) -> RestOutcome {
        let route = match route_for(method, path) {
            Ok(route) => route,
            Err(outcome) => return outcome,
        };
        if !(self.auth)(route.auth) {
            return RestOutcome::refuse(401, DETAIL_UNAUTHORIZED);
        }
        if self.profile.is_empty() {
            return RestOutcome::refuse(403, DETAIL_PROFILE_UNBOUND);
        }
        let requested = first_text(body, &["profile"]);
        let requested = if requested.is_empty() {
            first_text(query, &["profile"])
        } else {
            requested
        };
        if !requested.is_empty() && requested != self.profile {
            return RestOutcome::refuse(403, DETAIL_PROFILE_MISMATCH);
        }
        if let Some(outcome) = self.core_refusal(route, method, path, body) {
            return outcome;
        }
        if let Err(outcome) = validate_local(route, body, query) {
            return outcome;
        }
        let seam = match route.seam {
            SeamKind::ConfigWrite => self.config_write.as_ref(),
            SeamKind::FileWrite => self.file_write.as_ref(),
            SeamKind::CronAdd => self.cron_add.as_ref(),
            SeamKind::McpRegister => self.mcp_register.as_ref(),
        };
        let Some(seam) = seam else {
            return if has_secret_key(body) {
                RestOutcome::refuse(403, DETAIL_SECRET_NO_SEAM)
            } else {
                RestOutcome::refuse(501, DETAIL_NO_SEAM)
            };
        };
        match seam(body, &self.profile) {
            Ok(value) => {
                let body = sanitize(&value);
                let body = if body.is_null() {
                    json!({"ok": true})
                } else {
                    body
                };
                RestOutcome { status: 200, body }
            }
            Err(error) => RestOutcome::refuse(error.status(), error.detail()),
        }
    }

    // Reuse the pure write core for routes it already owns. Auth facts are set to "allowed"
    // because this module has just run its own injected auth decision; profile facts carry no
    // requested name because the bound-profile check above already answered that question.
    fn core_refusal(
        &self,
        route: &RestRouteDef,
        method: &str,
        path: &str,
        body: &Value,
    ) -> Option<RestOutcome> {
        if route.body != BodyKind::Core {
            return None;
        }
        let _ = dashboard_match_route(method, path)?;
        let facts = WriteFacts {
            auth: WriteAuthFacts {
                session_token: true,
                surface_enabled: true,
                ..WriteAuthFacts::default()
            },
            profile: WriteProfileFacts {
                known: vec![self.profile.clone()],
                ..WriteProfileFacts::default()
            },
            target: WriteTargetFacts::default(),
        };
        let response = dashboard_dispatch(&facts, &WriteRequest::new(method, path, body.clone()));
        if response.status == 200 {
            None
        } else {
            Some(RestOutcome {
                status: response.status,
                body: sanitize(&response.body),
            })
        }
    }
}

// Exact match first; a known path with a different method is a 405. The table is a fixed
// slice, so both results are deterministic and neither echoes the caller's method or path.
fn route_for(method: &str, path: &str) -> Result<&'static RestRouteDef, RestOutcome> {
    let method = method.to_ascii_uppercase();
    if let Some(route) = REST_ROUTES
        .iter()
        .find(|route| route.method == method.as_str() && route.path == path)
    {
        return Ok(route);
    }
    if REST_ROUTES.iter().any(|route| route.path == path) {
        return Err(RestOutcome::refuse(405, DETAIL_METHOD));
    }
    Err(RestOutcome::refuse(404, DETAIL_NOT_FOUND))
}

fn first_text(value: &Value, keys: &[&str]) -> String {
    for key in keys {
        if let Some(text) = value.get(*key).and_then(Value::as_str) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    String::new()
}

fn is_secret_key(key: &str) -> bool {
    if is_secret_config_key(key) {
        return true;
    }
    let low = key.to_ascii_lowercase().replace('-', "_");
    matches!(
        low.as_str(),
        "token"
            | "api_key"
            | "apikey"
            | "secret"
            | "password"
            | "authorization"
            | "credential"
            | "credentials"
            | "private_key"
            | "access_key"
            | "session_token"
            | "refresh_token"
            | "client_secret"
            | "cookie"
    )
}

fn has_secret_key(value: &Value) -> bool {
    match value {
        Value::Object(map) => map
            .iter()
            .any(|(key, child)| is_secret_key(key) || has_secret_key(child)),
        Value::Array(items) => items.iter().any(has_secret_key),
        _ => false,
    }
}

fn looks_masked(text: &str) -> bool {
    let low = text.to_ascii_lowercase();
    text.contains("***") || text.contains("...") || text.contains('…') || low.contains("redacted")
}

fn has_redacted_secret(value: &Value) -> bool {
    match value {
        Value::Object(map) => map.iter().any(|(key, child)| {
            (is_secret_key(key) && child.as_str().map(looks_masked).unwrap_or(false))
                || has_redacted_secret(child)
        }),
        Value::Array(items) => items.iter().any(has_redacted_secret),
        _ => false,
    }
}

// Mask by key at every depth. Nested values under a secret key are replaced whole, so a
// secret-shaped object can never leak a child value through a seam's reply.
fn sanitize(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = Map::new();
            for (key, child) in map {
                let next = if is_secret_key(key) {
                    Value::String(SECRET_MASK.to_string())
                } else {
                    sanitize(child)
                };
                out.insert(key.clone(), next);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(sanitize).collect()),
        other => other.clone(),
    }
}

fn named_in_object(map: &Map<String, Value>, keys: &[&str]) -> bool {
    keys.iter().any(|key| {
        map.get(*key)
            .and_then(Value::as_str)
            .map(|value| !value.trim().is_empty())
            .unwrap_or(false)
    })
}

// Body gate for the catalog routes the pure write core does not enumerate.
fn validate_local(route: &RestRouteDef, body: &Value, query: &Value) -> Result<(), RestOutcome> {
    let refuse = |detail: &str| Err(RestOutcome::refuse(400, detail));
    match route.body {
        BodyKind::Core => Ok(()),
        BodyKind::ConfigObject => {
            let shaped = matches!(body.get("config"), Some(Value::Object(_)))
                || body.as_object().map(|map| !map.is_empty()).unwrap_or(false);
            if !shaped {
                return refuse(DETAIL_CONFIG_SHAPE);
            }
            if has_redacted_secret(body) {
                return refuse(DETAIL_REDACTED_WRITE);
            }
            Ok(())
        }
        BodyKind::FileTarget => {
            let keys = ["path", "filename", "name", "target"];
            if first_text(body, &keys).is_empty() && first_text(query, &keys).is_empty() {
                return refuse(DETAIL_FILE_TARGET);
            }
            Ok(())
        }
        BodyKind::CronBlueprint => {
            if first_text(body, &["blueprint", "blueprint_id", "name"]).is_empty() {
                return refuse(DETAIL_CRON_BLUEPRINT);
            }
            Ok(())
        }
        BodyKind::McpRegister => {
            if !first_text(body, &["name", "server_name", "identifier"]).is_empty() {
                return Ok(());
            }
            let nested = body
                .get("server")
                .and_then(Value::as_object)
                .or_else(|| body.get("config").and_then(Value::as_object));
            if nested.map(|map| named_in_object(map, &["name", "server_name"])) == Some(true) {
                return Ok(());
            }
            if let Some(items) = body.as_array() {
                if items.iter().any(|item| {
                    item.as_object()
                        .map(|map| named_in_object(map, &["name", "server_name"]))
                        == Some(true)
                }) {
                    return Ok(());
                }
            }
            refuse(DETAIL_MCP_NAME)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn allow(_tier: &str) -> bool {
        true
    }

    fn deny(_tier: &str) -> bool {
        false
    }

    fn rest() -> DashboardRest {
        DashboardRest::new(Box::new(allow), "default")
    }

    fn no_seam(_body: &Value, _profile: &str) -> Result<Value, SeamError> {
        Ok(json!({"ok": true}))
    }

    fn flag() -> Arc<Mutex<bool>> {
        Arc::new(Mutex::new(false))
    }

    fn mark(flag: &Arc<Mutex<bool>>) {
        *flag.lock().expect("lock") = true;
    }

    fn marked(flag: &Arc<Mutex<bool>>) -> bool {
        *flag.lock().expect("lock")
    }

    #[test]
    fn authorized_config_write_calls_seam_with_bound_profile() {
        let seen = Arc::new(Mutex::new(String::new()));
        let observed = Arc::clone(&seen);
        let rest = rest().with_config_write(move |body: &Value, profile: &str| {
            *observed.lock().expect("lock") = format!(
                "{}|{}",
                profile,
                body["config"]["model"].as_str().unwrap_or("")
            );
            Ok(json!({"ok": true, "applied": 1}))
        });
        let outcome = rest.dispatch(
            "PUT",
            "/api/config",
            &json!({"config": {"model": "gpt"}}),
            &json!({}),
        );
        assert_eq!(outcome.status, 200);
        assert_eq!(outcome.body, json!({"ok": true, "applied": 1}));
        assert_eq!(*seen.lock().expect("lock"), "default|gpt");
    }

    #[test]
    fn unauthorized_refused_without_seam_call() {
        let called = flag();
        let observed = Arc::clone(&called);
        let rest = DashboardRest::new(Box::new(deny), "default").with_config_write(
            move |_body: &Value, _profile: &str| {
                mark(&observed);
                Ok(json!({"ok": true}))
            },
        );
        let outcome = rest.dispatch(
            "PUT",
            "/api/config",
            &json!({"config": {"model": "gpt"}}),
            &json!({}),
        );
        assert_eq!(outcome.status, 401);
        assert_eq!(outcome.body, json!({"detail": DETAIL_UNAUTHORIZED}));
        assert!(!marked(&called));
    }

    #[test]
    fn unknown_route_is_404_without_echo() {
        let outcome = rest().dispatch("POST", "/api/not-a-route", &json!({}), &json!({}));
        assert_eq!(outcome.status, 404);
        assert_eq!(outcome.body, json!({"detail": DETAIL_NOT_FOUND}));
        assert!(
            !serde_json::to_string(&outcome.body)
                .unwrap_or_default()
                .contains("not-a-route")
        );
    }

    #[test]
    fn wrong_method_is_405() {
        let outcome = rest().dispatch("GET", "/api/config", &json!({}), &json!({}));
        assert_eq!(outcome.status, 405);
        assert_eq!(outcome.body, json!({"detail": DETAIL_METHOD}));
        let outcome = rest().dispatch("GET", "/api/mcp/servers", &json!({}), &json!({}));
        assert_eq!(outcome.status, 405);
    }

    #[test]
    fn cross_profile_is_403_without_echo_or_seam() {
        let called = flag();
        let observed = Arc::clone(&called);
        let rest = rest().with_config_write(move |_body: &Value, _profile: &str| {
            mark(&observed);
            Ok(json!({"ok": true}))
        });
        let outcome = rest.dispatch(
            "PUT",
            "/api/config",
            &json!({"profile": "other", "config": {"model": "gpt"}}),
            &json!({}),
        );
        assert_eq!(outcome.status, 403);
        assert_eq!(outcome.body, json!({"detail": DETAIL_PROFILE_MISMATCH}));
        assert!(
            !serde_json::to_string(&outcome.body)
                .unwrap_or_default()
                .contains("other")
        );
        assert!(!marked(&called));

        let query_target = rest.dispatch(
            "PUT",
            "/api/config",
            &json!({"config": {"model": "gpt"}}),
            &json!({"profile": "other"}),
        );
        assert_eq!(query_target.status, 403);
    }

    #[test]
    fn unbound_profile_is_403() {
        let rest = DashboardRest::new(Box::new(allow), "");
        let outcome = rest.dispatch(
            "PUT",
            "/api/config",
            &json!({"config": {"model": "gpt"}}),
            &json!({}),
        );
        assert_eq!(outcome.status, 403);
        assert_eq!(outcome.body, json!({"detail": DETAIL_PROFILE_UNBOUND}));
    }

    #[test]
    fn missing_seam_is_501() {
        let outcome = rest().dispatch(
            "PUT",
            "/api/config",
            &json!({"config": {"model": "gpt"}}),
            &json!({}),
        );
        assert_eq!(outcome.status, 501);
        assert_eq!(outcome.body, json!({"detail": DETAIL_NO_SEAM}));
    }

    #[test]
    fn missing_secret_seam_is_403_and_never_leaks() {
        let secret = "sk-live-secret-value";
        let outcome = rest().dispatch(
            "PUT",
            "/api/config",
            &json!({"config": {"api_key": secret}}),
            &json!({}),
        );
        assert_eq!(outcome.status, 403);
        assert_eq!(outcome.body, json!({"detail": DETAIL_SECRET_NO_SEAM}));
        assert!(
            !serde_json::to_string(&outcome.body)
                .unwrap_or_default()
                .contains(secret)
        );
    }

    #[test]
    fn seam_reply_is_masked_and_errors_are_fixed() {
        let secret = "sk-reply-secret-value";
        let rest = rest().with_config_write(move |_body: &Value, _profile: &str| {
            Ok(json!({
                "ok": true,
                "api_key": secret,
                "nested": {"token": "another-secret", "label": "safe"}
            }))
        });
        let outcome = rest.dispatch(
            "PUT",
            "/api/config",
            &json!({"config": {"model": "gpt"}}),
            &json!({}),
        );
        assert_eq!(outcome.status, 200);
        assert_eq!(outcome.body["api_key"], json!(SECRET_MASK));
        assert_eq!(outcome.body["nested"]["token"], json!(SECRET_MASK));
        assert_eq!(outcome.body["nested"]["label"], json!("safe"));
        let text = serde_json::to_string(&outcome.body).unwrap_or_default();
        assert!(!text.contains(secret));
        assert!(!text.contains("another-secret"));

        let rejected = DashboardRest::new(Box::new(allow), "default")
            .with_config_write(|_body: &Value, _profile: &str| Err(SeamError::Rejected));
        let outcome = rejected.dispatch(
            "PUT",
            "/api/config",
            &json!({"config": {"model": "gpt"}}),
            &json!({}),
        );
        assert_eq!(outcome.status, 403);
        assert_eq!(
            outcome.body,
            json!({"detail": SeamError::Rejected.detail()})
        );
    }

    #[test]
    fn each_surface_uses_its_own_seam() {
        let file = rest().with_file_write(no_seam);
        let outcome = file.dispatch(
            "POST",
            "/api/files/upload",
            &json!({"path": "notes.txt"}),
            &json!({}),
        );
        assert_eq!(outcome.status, 200);

        let cron = rest().with_cron_add(no_seam);
        let outcome = cron.dispatch(
            "POST",
            "/api/cron/jobs",
            &json!({"schedule": "0 * * * *", "prompt": "hi"}),
            &json!({}),
        );
        assert_eq!(outcome.status, 200);

        let mcp = rest().with_mcp_register(no_seam);
        let outcome = mcp.dispatch(
            "POST",
            "/api/mcp/servers",
            &json!({"name": "local"}),
            &json!({}),
        );
        assert_eq!(outcome.status, 200);

        let no_file_seam = rest().dispatch(
            "POST",
            "/api/files/upload",
            &json!({"path": "notes.txt"}),
            &json!({}),
        );
        assert_eq!(no_file_seam.status, 501);
        let no_cron_seam = rest().dispatch(
            "POST",
            "/api/cron/jobs",
            &json!({"schedule": "0 * * * *", "prompt": "hi"}),
            &json!({}),
        );
        assert_eq!(no_cron_seam.status, 501);
        let no_mcp_seam = rest().dispatch(
            "POST",
            "/api/mcp/servers",
            &json!({"name": "local"}),
            &json!({}),
        );
        assert_eq!(no_mcp_seam.status, 501);
    }

    #[test]
    fn body_validation_refuses_invalid_writes_before_seam() {
        let called = flag();
        let observed_a = Arc::clone(&called);
        let observed_b = Arc::clone(&called);
        let rest = DashboardRest::new(Box::new(allow), "default")
            .with_config_write(move |_body: &Value, _profile: &str| {
                mark(&observed_a);
                Ok(json!({"ok": true}))
            })
            .with_file_write(move |_body: &Value, _profile: &str| {
                mark(&observed_b);
                Ok(json!({"ok": true}))
            });
        let cases = [
            ("PUT", "/api/config", json!({}), DETAIL_CONFIG_SHAPE),
            (
                "PUT",
                "/api/config",
                json!({"config": {"api_key": "***"}}),
                DETAIL_REDACTED_WRITE,
            ),
            ("PUT", "/api/config/raw", json!({}), DETAIL_CONFIG_SHAPE),
            ("POST", "/api/files/upload", json!({}), DETAIL_FILE_TARGET),
            (
                "POST",
                "/api/cron/blueprints/instantiate",
                json!({}),
                DETAIL_CRON_BLUEPRINT,
            ),
        ];
        for (method, path, body, detail) in cases {
            let outcome = rest.dispatch(method, path, &body, &json!({}));
            assert_eq!(outcome.status, 400, "{path}");
            assert_eq!(outcome.body, json!({"detail": detail}), "{path}");
        }
        assert!(!marked(&called));

        let masked_raw = rest.dispatch(
            "PUT",
            "/api/config/raw",
            &json!({"config": {"token": "sk-..."}}),
            &json!({}),
        );
        assert_eq!(masked_raw.status, 400);
        assert_eq!(masked_raw.body, json!({"detail": DETAIL_REDACTED_WRITE}));
    }

    #[test]
    fn file_path_may_come_from_query() {
        let rest = rest().with_file_write(no_seam);
        let outcome = rest.dispatch(
            "DELETE",
            "/api/files",
            &json!({}),
            &json!({"path": "notes.txt"}),
        );
        assert_eq!(outcome.status, 200);
    }

    #[test]
    fn route_table_order_is_deterministic_and_unique() {
        let ids: Vec<&str> = DashboardRest::route_defs().iter().map(|r| r.id).collect();
        let expected = [
            "config_set",
            "config_raw_set",
            "config_env_set",
            "config_env_unset",
            "upload_chat_image",
            "delete_managed_file",
            "create_managed_directory",
            "issue_file_ticket",
            "upload_managed_file",
            "upload_managed_file_stream",
            "fs_write_text",
            "instantiate_blueprint",
            "create_cron_job",
            "install_mcp_catalog_entry",
            "add_mcp_server",
            "replace_mcp_servers",
        ];
        assert_eq!(ids, expected);
        let mut keys: Vec<(&str, &str)> = REST_ROUTES.iter().map(|r| (r.method, r.path)).collect();
        let total = keys.len();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), total);
    }

    #[test]
    fn routes_are_in_generated_dashboard_catalog() {
        use hermes_contracts::dashboard_routes::DASHBOARD_ROUTES;
        for route in REST_ROUTES {
            let found = DASHBOARD_ROUTES.iter().any(|row| {
                let (_, _, methods, path, _, _, is_ws) = *row;
                !is_ws && path == route.path && methods.contains(&route.method)
            });
            assert!(
                found,
                "{} {} missing from catalog",
                route.method, route.path
            );
        }
    }
}
