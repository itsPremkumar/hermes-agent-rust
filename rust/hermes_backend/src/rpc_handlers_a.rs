//! Live config / session / profile JSON-RPC handlers ("batch A").
//!
//! This module grows the served surface beyond the read-only boot table. It owns a table of
//! method names and one table-driven dispatcher, [`dispatch_a`]. Every value it returns comes from
//! facts or a write seam the host injects into [`RpcFactsA`]: this module never reads the
//! environment, a home directory, a config file, a socket or a clock. Missing backing is a typed
//! `-32000` domain refusal — never an empty or fabricated success — and secret values are never
//! echoed in a result or an error message.
//!
//! The parent crate registers this module in `lib.rs` and adds one branch in `gateway_server.rs`
//! gated on [`METHOD_NAMES_A`]. Some names here overlap earlier tables (`config.get`,
//! `config.show`, `profiles.list`, the session spellings); the parent owns the branch order that
//! decides which handler serves an overlapping name.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::gateway_boot::{is_secret_config_key, mask_secret, project_full_config};
use crate::gateway_transport::{
    GatewayRpcRequest, GatewayRpcResponse, error_envelope, method_not_found_envelope,
    success_envelope,
};

// --------------------------------------------------------------------------- #
// Method names (table keys; the parent gates its branch on this slice)
// --------------------------------------------------------------------------- #

pub const METHOD_CONFIG_GET: &str = "config.get";
pub const METHOD_CONFIG_SHOW: &str = "config.show";
pub const METHOD_CONFIG_SET: &str = "config.set";
pub const METHOD_CONFIG_UNSET: &str = "config.unset";
pub const METHOD_SESSIONS_LIST: &str = "sessions.list";
pub const METHOD_SESSIONS_GET: &str = "sessions.get";
pub const METHOD_SESSIONS_CREATE: &str = "sessions.create";
pub const METHOD_SESSIONS_DELETE: &str = "sessions.delete";
pub const METHOD_PROFILES_LIST: &str = "profiles.list";
pub const METHOD_PROFILES_GET: &str = "profiles.get";
pub const METHOD_PROFILES_CREATE: &str = "profiles.create";

/// Every method this module owns, in table order. Used by the parent's dispatch gate and by the
/// table-completeness test, so an owned name can never silently fall through to `-32601`.
pub const METHOD_NAMES_A: &[&str] = &[
    METHOD_CONFIG_GET,
    METHOD_CONFIG_SHOW,
    METHOD_CONFIG_SET,
    METHOD_CONFIG_UNSET,
    METHOD_SESSIONS_LIST,
    METHOD_SESSIONS_GET,
    METHOD_SESSIONS_CREATE,
    METHOD_SESSIONS_DELETE,
    METHOD_PROFILES_LIST,
    METHOD_PROFILES_GET,
    METHOD_PROFILES_CREATE,
];

/// Typed domain-refusal code: an owned method whose backing store is unavailable or whose write
/// was refused. Fixed messages carry no submitted value, so an error can be logged verbatim.
pub const DOMAIN_REFUSAL_CODE: i32 = -32000;
/// Invalid request shape (missing key / session id / profile name).
pub const INVALID_PARAMS_CODE: i32 = -32602;

// --------------------------------------------------------------------------- #
// Injected facts
// --------------------------------------------------------------------------- #

/// One write seam. The host binds it to the served profile; the closure receives the normalized
/// write body and the bound profile id and returns the backing store's result or a refusal. The
/// module never inspects a home directory or a file itself.
pub type WriteSeamA = Box<dyn Fn(&Value, &str) -> Result<Value, String> + Send + Sync>;

/// One injected session row. Only display fields are kept; nothing is read from a store here.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionRowA {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub preview: String,
    #[serde(default)]
    pub message_count: i64,
    #[serde(default)]
    pub hidden: bool,
}

/// One injected profile roster row.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProfileRowA {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub model: Option<String>,
}

/// Every fact a batch-A handler reads. `None` on a backing field is an explicit "unavailable"
/// signal and always produces a typed refusal, never an empty list or a synthesized record.
#[derive(Default)]
pub struct RpcFactsA {
    /// Optional injected config projection, already scoped to the served profile by the host.
    pub config: Option<Value>,
    /// Optional injected profile roster.
    pub profiles: Option<Vec<ProfileRowA>>,
    /// Optional injected session list (also the source for `sessions.get`).
    pub sessions: Option<Vec<SessionRowA>>,
    /// Optional config write seam (`config.set` / `config.unset`).
    pub config_write: Option<WriteSeamA>,
    /// Optional session write seam (`sessions.create` / `sessions.delete`).
    pub session_write: Option<WriteSeamA>,
    /// Optional profile write seam (`profiles.create`).
    pub profile_write: Option<WriteSeamA>,
    /// The profile this connection is bound to. Empty means unbound: every method refuses.
    pub bound_profile: String,
}

// --------------------------------------------------------------------------- #
// Typed refusals
// --------------------------------------------------------------------------- #

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RpcRefusalA {
    /// Unbound profile, unavailable backing store, or a refused write (`-32000`).
    Domain(String),
    /// Missing or malformed request parameter (`-32602`).
    InvalidParams(String),
}

impl RpcRefusalA {
    pub fn code(&self) -> i32 {
        match self {
            Self::Domain(_) => DOMAIN_REFUSAL_CODE,
            Self::InvalidParams(_) => INVALID_PARAMS_CODE,
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::Domain(message) | Self::InvalidParams(message) => message.clone(),
        }
    }

    fn domain(message: &'static str) -> Self {
        Self::Domain(message.to_string())
    }
}

// --------------------------------------------------------------------------- #
// Small, value-free helpers
// --------------------------------------------------------------------------- #

fn domain(message: &'static str) -> RpcRefusalA {
    RpcRefusalA::domain(message)
}

/// Resolve a non-empty dotted key from the injected config.
fn lookup_dotted<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cursor = root;
    for segment in path.split('.') {
        cursor = cursor.get(segment)?;
    }
    Some(cursor)
}

/// Mask a secret-shaped leaf before it can reach the wire. Only the last path segment matters.
fn redact_leaf(key: &str, value: &Value) -> Value {
    if is_secret_config_key(key) {
        match value {
            Value::String(text) => Value::String(mask_secret(text)),
            Value::Number(number) => Value::String(mask_secret(&number.to_string())),
            _ => Value::String("***".to_string()),
        }
    } else {
        value.clone()
    }
}

/// Copy only allowlisted, value-free fields out of a write seam's result. In particular `value`
/// (and any unknown field) is dropped, so a credential can never be echoed through a set result.
fn safe_write_result(raw: &Value, key: &str, profile: &str) -> Value {
    let mut out = Map::new();
    let _ = out.insert(
        "ok".to_string(),
        json!(raw.get("ok").and_then(Value::as_bool).unwrap_or(true)),
    );
    let _ = out.insert("key".to_string(), json!(key));
    let _ = out.insert("profile".to_string(), json!(profile));
    if let Some(file) = raw.get("file").and_then(Value::as_str) {
        let _ = out.insert("file".to_string(), json!(file));
    }
    Value::Object(out)
}

fn session_row(row: &SessionRowA) -> Value {
    json!({
        "id": row.id.clone(),
        "title": row.title.clone(),
        "preview": row.preview.clone(),
        "message_count": row.message_count,
        "hidden": row.hidden,
    })
}

fn profile_row(row: &ProfileRowA) -> Value {
    json!({
        "name": row.name.clone(),
        "display_name": row.display_name.clone(),
        "is_default": row.is_default,
        "model": row.model.clone(),
    })
}

fn require_key(request: &GatewayRpcRequest) -> Result<String, RpcRefusalA> {
    request
        .params
        .get("key")
        .or_else(|| request.params.get("path"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .map(str::to_string)
        .ok_or_else(|| RpcRefusalA::InvalidParams("a non-empty key is required".to_string()))
}

fn require_session_id(request: &GatewayRpcRequest) -> Result<&str, RpcRefusalA> {
    request
        .params
        .get("session_id")
        .or_else(|| request.params.get("id"))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| RpcRefusalA::InvalidParams("a session id is required".to_string()))
}

fn require_profile_name(request: &GatewayRpcRequest) -> Result<&str, RpcRefusalA> {
    request
        .params
        .get("name")
        .or_else(|| request.params.get("profile"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| RpcRefusalA::InvalidParams("a profile name is required".to_string()))
}

// --------------------------------------------------------------------------- #
// Per-method handlers
// --------------------------------------------------------------------------- #

fn config_get(facts: &RpcFactsA, request: &GatewayRpcRequest) -> Result<Value, RpcRefusalA> {
    let config = facts
        .config
        .as_ref()
        .ok_or_else(|| domain("config backing unavailable"))?;
    let key = request
        .params
        .get("key")
        .and_then(Value::as_str)
        .unwrap_or("full");
    if key.is_empty() || key == "full" {
        // The shared projection allowlists top-level keys and masks secret-shaped leaves.
        let projected = project_full_config(config);
        let inner = projected.get("config").cloned();
        let inner = inner.unwrap_or(projected);
        return Ok(json!({ "config": inner }));
    }
    let value = lookup_dotted(config, key).ok_or_else(|| domain("config key not available"))?;
    let leaf = key.rsplit('.').next().unwrap_or(key);
    Ok(json!({ "key": key, "value": redact_leaf(leaf, value) }))
}

fn config_show(facts: &RpcFactsA, _request: &GatewayRpcRequest) -> Result<Value, RpcRefusalA> {
    let config = facts
        .config
        .as_ref()
        .ok_or_else(|| domain("config backing unavailable"))?;
    let projected = project_full_config(config);
    let inner = projected.get("config").cloned();
    let inner = inner.unwrap_or(projected);
    let mut keys: Vec<&str> = config
        .as_object()
        .map(|object| object.keys().map(String::as_str).collect())
        .unwrap_or_default();
    keys.sort_unstable();
    Ok(json!({ "config": inner, "keys": keys }))
}

fn config_set(facts: &RpcFactsA, request: &GatewayRpcRequest) -> Result<Value, RpcRefusalA> {
    let key = require_key(request)?;
    let value = request
        .params
        .get("value")
        .filter(|value| !value.is_null())
        .ok_or_else(|| RpcRefusalA::InvalidParams("a value is required".to_string()))?;
    let seam = facts
        .config_write
        .as_ref()
        .ok_or_else(|| domain("config write seam unavailable"))?;
    let body = json!({ "key": key, "value": value });
    let result = seam(&body, &facts.bound_profile)
        .map_err(|_| domain("config.set refused by backing store"))?;
    Ok(safe_write_result(&result, &key, &facts.bound_profile))
}

fn config_unset(facts: &RpcFactsA, request: &GatewayRpcRequest) -> Result<Value, RpcRefusalA> {
    let key = require_key(request)?;
    let seam = facts
        .config_write
        .as_ref()
        .ok_or_else(|| domain("config write seam unavailable"))?;
    let body = json!({ "key": key, "remove": true });
    let result = seam(&body, &facts.bound_profile)
        .map_err(|_| domain("config.unset refused by backing store"))?;
    Ok(safe_write_result(&result, &key, &facts.bound_profile))
}

fn sessions_list(facts: &RpcFactsA, request: &GatewayRpcRequest) -> Result<Value, RpcRefusalA> {
    let sessions = facts
        .sessions
        .as_ref()
        .ok_or_else(|| domain("session backing unavailable"))?;
    let include_hidden = request
        .params
        .get("include_hidden")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let limit = request
        .params
        .get("limit")
        .and_then(Value::as_u64)
        .map(|limit| limit as usize);
    let mut rows: Vec<Value> = sessions
        .iter()
        .filter(|row| include_hidden || !row.hidden)
        .map(session_row)
        .collect();
    if let Some(limit) = limit {
        rows.truncate(limit);
    }
    Ok(json!({ "sessions": rows }))
}

fn sessions_get(facts: &RpcFactsA, request: &GatewayRpcRequest) -> Result<Value, RpcRefusalA> {
    let sessions = facts
        .sessions
        .as_ref()
        .ok_or_else(|| domain("session backing unavailable"))?;
    let id = require_session_id(request)?;
    let row = sessions
        .iter()
        .find(|row| row.id == id)
        .ok_or_else(|| domain("session not found"))?;
    Ok(session_row(row))
}

fn sessions_create(facts: &RpcFactsA, request: &GatewayRpcRequest) -> Result<Value, RpcRefusalA> {
    let seam = facts
        .session_write
        .as_ref()
        .ok_or_else(|| domain("session write seam unavailable"))?;
    let result = seam(&request.params, &facts.bound_profile)
        .map_err(|_| domain("session create refused by backing store"))?;
    let mut out = Map::new();
    let _ = out.insert(
        "ok".to_string(),
        json!(result.get("ok").and_then(Value::as_bool).unwrap_or(true)),
    );
    if let Some(id) = result.get("session_id").and_then(Value::as_str) {
        let _ = out.insert("session_id".to_string(), json!(id));
    }
    Ok(Value::Object(out))
}

fn sessions_delete(facts: &RpcFactsA, request: &GatewayRpcRequest) -> Result<Value, RpcRefusalA> {
    let id = require_session_id(request)?;
    let seam = facts
        .session_write
        .as_ref()
        .ok_or_else(|| domain("session write seam unavailable"))?;
    let body = json!({ "session_id": id, "remove": true });
    let _ = seam(&body, &facts.bound_profile)
        .map_err(|_| domain("session delete refused by backing store"))?;
    Ok(json!({ "ok": true, "session_id": id }))
}

fn profiles_list(facts: &RpcFactsA, _request: &GatewayRpcRequest) -> Result<Value, RpcRefusalA> {
    let profiles = facts
        .profiles
        .as_ref()
        .ok_or_else(|| domain("profile roster unavailable"))?;
    Ok(json!({
        "profiles": profiles.iter().map(profile_row).collect::<Vec<_>>(),
    }))
}

fn profiles_get(facts: &RpcFactsA, request: &GatewayRpcRequest) -> Result<Value, RpcRefusalA> {
    let profiles = facts
        .profiles
        .as_ref()
        .ok_or_else(|| domain("profile roster unavailable"))?;
    let name = require_profile_name(request)?;
    let row = profiles
        .iter()
        .find(|row| row.name == name)
        .ok_or_else(|| domain("profile not found"))?;
    Ok(profile_row(row))
}

fn profiles_create(facts: &RpcFactsA, request: &GatewayRpcRequest) -> Result<Value, RpcRefusalA> {
    let name = require_profile_name(request)?;
    let seam = facts
        .profile_write
        .as_ref()
        .ok_or_else(|| domain("profile write seam unavailable"))?;
    let body = json!({ "name": name });
    let result = seam(&body, &facts.bound_profile)
        .map_err(|_| domain("profile create refused by backing store"))?;
    let mut out = Map::new();
    let _ = out.insert(
        "ok".to_string(),
        json!(result.get("ok").and_then(Value::as_bool).unwrap_or(true)),
    );
    let _ = out.insert("name".to_string(), json!(name));
    Ok(Value::Object(out))
}

// --------------------------------------------------------------------------- #
// Table-driven dispatch
// --------------------------------------------------------------------------- #

type Handler = fn(&RpcFactsA, &GatewayRpcRequest) -> Result<Value, RpcRefusalA>;

const METHOD_TABLE: &[(&str, Handler)] = &[
    (METHOD_CONFIG_GET, config_get),
    (METHOD_CONFIG_SHOW, config_show),
    (METHOD_CONFIG_SET, config_set),
    (METHOD_CONFIG_UNSET, config_unset),
    (METHOD_SESSIONS_LIST, sessions_list),
    (METHOD_SESSIONS_GET, sessions_get),
    (METHOD_SESSIONS_CREATE, sessions_create),
    (METHOD_SESSIONS_DELETE, sessions_delete),
    (METHOD_PROFILES_LIST, profiles_list),
    (METHOD_PROFILES_GET, profiles_get),
    (METHOD_PROFILES_CREATE, profiles_create),
];

/// Dispatch one validated request. An unowned method is a typed `-32601`; an owned method with an
/// unbound profile, a cross-profile request, unavailable backing or a refused write is a typed
/// `-32000`. No branch fabricates a config value, session or profile.
pub fn dispatch_a(facts: &RpcFactsA, request: &GatewayRpcRequest) -> GatewayRpcResponse {
    let handler = METHOD_TABLE
        .iter()
        .find(|(name, _)| *name == request.method)
        .map(|(_, handler)| *handler);
    let Some(handler) = handler else {
        return method_not_found_envelope(&request.id, &request.method);
    };
    let outcome = (|| {
        if facts.bound_profile.trim().is_empty() {
            return Err(domain("no bound profile for this connection"));
        }
        if let Some(requested) = request.params.get("profile").and_then(Value::as_str) {
            if !requested.trim().is_empty() && requested.trim() != facts.bound_profile.trim() {
                return Err(domain(
                    "profile mismatch: request targets a different profile",
                ));
            }
        }
        handler(facts, request)
    })();
    match outcome {
        Ok(result) => success_envelope(&request.id, result),
        Err(refusal) => error_envelope(&request.id, refusal.code(), &refusal.message()),
    }
}

// --------------------------------------------------------------------------- #
// Tests
// --------------------------------------------------------------------------- #

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "sk-DO-NOT-LEAK-9988776655";

    fn request(method: &str, params: Value) -> GatewayRpcRequest {
        GatewayRpcRequest {
            jsonrpc: "2.0".to_string(),
            id: json!(1),
            method: method.to_string(),
            params,
        }
    }

    fn ok_seam() -> WriteSeamA {
        Box::new(|body: &Value, profile: &str| -> Result<Value, String> {
            Ok(json!({
                "ok": true,
                "key": body.get("key").cloned().unwrap_or(Value::Null),
                "value": "<redacted>",
                "file": ".env",
                "profile": profile,
                "session_id": body.get("session_id").and_then(Value::as_str).unwrap_or("s-new"),
                "name": body.get("name").and_then(Value::as_str).unwrap_or("bob"),
            }))
        })
    }

    fn happy_facts() -> RpcFactsA {
        RpcFactsA {
            config: Some(json!({
                "model": "gpt-4o",
                "api_key": SECRET,
                "display": { "skin": "default", "api_key": SECRET },
                "voice": { "record_key": "ctrl+r" },
            })),
            profiles: Some(vec![
                ProfileRowA {
                    name: "alice".to_string(),
                    display_name: "Alice".to_string(),
                    is_default: true,
                    model: Some("gpt-4o".to_string()),
                },
                ProfileRowA {
                    name: "bob".to_string(),
                    display_name: "Bob".to_string(),
                    is_default: false,
                    model: None,
                },
            ]),
            sessions: Some(vec![
                SessionRowA {
                    id: "s-1".to_string(),
                    title: "First".to_string(),
                    preview: "hello".to_string(),
                    message_count: 3,
                    hidden: false,
                },
                SessionRowA {
                    id: "s-hidden".to_string(),
                    title: "Hidden".to_string(),
                    preview: "".to_string(),
                    message_count: 0,
                    hidden: true,
                },
            ]),
            config_write: Some(ok_seam()),
            session_write: Some(ok_seam()),
            profile_write: Some(ok_seam()),
            bound_profile: "alice".to_string(),
        }
    }

    fn params_for(method: &str) -> Value {
        match method {
            "config.get" => json!({ "key": "full" }),
            "config.set" => json!({ "key": "model", "value": "new-model" }),
            "config.unset" => json!({ "key": "model" }),
            "sessions.get" | "sessions.delete" => json!({ "session_id": "s-1" }),
            "profiles.get" => json!({ "name": "alice" }),
            "profiles.create" => json!({ "name": "carol" }),
            _ => json!({}),
        }
    }

    fn response_text(response: &GatewayRpcResponse) -> String {
        serde_json::to_string(response).expect("response serializes")
    }

    fn error_code(response: &GatewayRpcResponse) -> i32 {
        response
            .error
            .as_ref()
            .expect("expected a typed error")
            .code
    }

    #[test]
    fn method_table_matches_declared_names() {
        let table_names: Vec<&str> = METHOD_TABLE.iter().map(|(name, _)| *name).collect();
        assert_eq!(table_names, METHOD_NAMES_A);
        assert_eq!(METHOD_NAMES_A.len(), 11);
    }

    #[test]
    fn every_owned_method_is_served_by_the_table() {
        for method in METHOD_NAMES_A {
            let response = dispatch_a(&happy_facts(), &request(method, params_for(method)));
            assert_eq!(
                response.error,
                None,
                "{method} returned an error: {}",
                response_text(&response)
            );
            assert!(response.result.is_some(), "{method} had no result");
        }
    }

    #[test]
    fn unowned_method_is_method_not_found() {
        let response = dispatch_a(&happy_facts(), &request("bogus.method", json!({})));
        assert_eq!(error_code(&response), -32601);
        assert!(response.result.is_none());
    }

    #[test]
    fn every_owned_method_refuses_when_profile_is_unbound() {
        for method in METHOD_NAMES_A {
            let response = dispatch_a(&RpcFactsA::default(), &request(method, params_for(method)));
            assert_eq!(error_code(&response), DOMAIN_REFUSAL_CODE, "{method}");
            assert!(response.result.is_none(), "{method}");
        }
    }

    #[test]
    fn cross_profile_request_is_refused() {
        let response = dispatch_a(
            &happy_facts(),
            &request(
                METHOD_CONFIG_GET,
                json!({ "key": "full", "profile": "bob" }),
            ),
        );
        assert_eq!(error_code(&response), DOMAIN_REFUSAL_CODE);
        assert!(response.result.is_none());
    }

    #[test]
    fn read_methods_refuse_when_backing_is_missing() {
        let mut facts = happy_facts();
        facts.config = None;
        facts.sessions = None;
        facts.profiles = None;
        for method in [
            METHOD_CONFIG_GET,
            METHOD_CONFIG_SHOW,
            METHOD_SESSIONS_LIST,
            METHOD_SESSIONS_GET,
            METHOD_PROFILES_LIST,
            METHOD_PROFILES_GET,
        ] {
            let response = dispatch_a(&facts, &request(method, params_for(method)));
            assert_eq!(error_code(&response), DOMAIN_REFUSAL_CODE, "{method}");
            assert!(response.result.is_none(), "{method}");
        }
    }

    #[test]
    fn write_methods_refuse_when_the_write_seam_is_missing() {
        let mut facts = happy_facts();
        facts.config_write = None;
        facts.session_write = None;
        facts.profile_write = None;
        for method in [
            METHOD_CONFIG_SET,
            METHOD_CONFIG_UNSET,
            METHOD_SESSIONS_CREATE,
            METHOD_SESSIONS_DELETE,
            METHOD_PROFILES_CREATE,
        ] {
            let response = dispatch_a(&facts, &request(method, params_for(method)));
            assert_eq!(error_code(&response), DOMAIN_REFUSAL_CODE, "{method}");
            assert!(response.result.is_none(), "{method}");
        }
    }

    #[test]
    fn config_get_and_show_never_echo_secrets() {
        let facts = happy_facts();
        for (method, params) in [
            (METHOD_CONFIG_GET, json!({ "key": "full" })),
            (METHOD_CONFIG_GET, json!({ "key": "api_key" })),
            (METHOD_CONFIG_SHOW, json!({})),
        ] {
            let response = dispatch_a(&facts, &request(method, params));
            assert!(response.result.is_some(), "{method}");
            assert!(
                !response_text(&response).contains(SECRET),
                "{method} leaked a secret: {}",
                response_text(&response)
            );
        }
    }

    #[test]
    fn config_write_result_never_echoes_the_submitted_value() {
        let facts = happy_facts();
        let response = dispatch_a(
            &facts,
            &request(
                METHOD_CONFIG_SET,
                json!({ "key": "model", "value": SECRET }),
            ),
        );
        let text = response_text(&response);
        assert!(response.result.is_some());
        assert!(!text.contains(SECRET), "set leaked the value: {text}");
        let result = response.result.expect("result");
        assert!(result.get("value").is_none(), "value field must be dropped");
        assert_eq!(result["key"], json!("model"));
        assert_eq!(result["profile"], json!("alice"));
    }

    #[test]
    fn refused_writes_report_a_fixed_domain_error_with_no_value() {
        let mut facts = happy_facts();
        facts.config_write = Some(Box::new(
            |_body: &Value, _profile: &str| -> Result<Value, String> {
                Err(format!("secret {SECRET} refused"))
            },
        ));
        let response = dispatch_a(
            &facts,
            &request(
                METHOD_CONFIG_SET,
                json!({ "key": "model", "value": SECRET }),
            ),
        );
        assert_eq!(error_code(&response), DOMAIN_REFUSAL_CODE);
        assert!(
            !response_text(&response).contains(SECRET),
            "error leaked the value: {}",
            response_text(&response)
        );
    }

    #[test]
    fn session_and_profile_shapes_come_only_from_injected_rows() {
        let facts = happy_facts();
        let listed = dispatch_a(
            &facts,
            &request(METHOD_SESSIONS_LIST, json!({ "include_hidden": false })),
        );
        assert_eq!(
            listed.result.as_ref().expect("result")["sessions"]
                .as_array()
                .map(Vec::len),
            Some(1)
        );
        let got = dispatch_a(
            &facts,
            &request(METHOD_SESSIONS_GET, json!({ "session_id": "s-1" })),
        );
        assert_eq!(got.result.as_ref().expect("result")["id"], json!("s-1"));
        let missing = dispatch_a(
            &facts,
            &request(METHOD_SESSIONS_GET, json!({ "session_id": "none" })),
        );
        assert_eq!(error_code(&missing), DOMAIN_REFUSAL_CODE);
        let profiles = dispatch_a(&facts, &request(METHOD_PROFILES_LIST, json!({})));
        assert_eq!(
            profiles.result.as_ref().expect("result")["profiles"]
                .as_array()
                .map(Vec::len),
            Some(2)
        );
        let created = dispatch_a(
            &facts,
            &request(METHOD_PROFILES_CREATE, json!({ "name": "carol" })),
        );
        assert_eq!(
            created.result.as_ref().expect("result")["name"],
            json!("carol")
        );
    }
}
